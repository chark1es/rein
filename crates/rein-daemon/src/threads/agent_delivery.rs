//! What an agent in one thread does to another: the messages it sends there
//! and the turn it force-stops there.
//!
//! Every message an agent writes into a thread goes through
//! [`ThreadManager::deliver_agent_message`]. It says who wrote it, it is never
//! taken for the person's own word, and it does not get past the person's Stop
//! (ADR-225) unless they asked for that. The Stop is checked again under the
//! record lock that accepts the message, so one pressed while the message is
//! on its way still holds.
//!
//! An agent that changes a thread's queue or answers its question goes through
//! [`ThreadManager::queue_message_by_agent`] and
//! [`ThreadManager::answer_question_by_agent`], which keep to the same Stop.
//! What it wrote starts with [`attribution`].

use super::*;

/// The prefix of the force-stop target that names one turn.
const TURN_TARGET: &str = "turn:";
const FORCED_TURN_ENDED: &str = "that turn already ended; nothing was stopped";
const PERSON_STOPPED: &str =
    "the person stopped that thread and has not written to it since, so nothing was sent";

/// How the line that says an agent wrote a text ends.
const ATTRIBUTION_END: &str = "), not from the person]";

/// What an agent wrote, for [`attribution`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Written {
    Message,
    /// The new text of a message that waited in the queue.
    QueueEdit,
    /// An answer to a question in its own words.
    Answer,
}

impl Written {
    const ALL: [Self; 3] = [Self::Message, Self::QueueEdit, Self::Answer];

    /// How its [`attribution`] starts.
    const fn start(self) -> &'static str {
        match self {
            Self::Message => "[Message from the agent in rein thread \"",
            Self::QueueEdit => "[Queued message as edited by the agent in rein thread \"",
            Self::Answer => "[Answer from the agent in rein thread \"",
        }
    }
}

/// The line that says which thread's agent wrote what follows. `title` is
/// already redacted.
pub(crate) fn attribution(what: Written, from: &ThreadId, title: &str) -> String {
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    format!("{}{title}\" ({from}{ATTRIBUTION_END}", what.start())
}

/// `text` without the [`attribution`] lines it starts with: for names made
/// from a prompt, and for an agent that sends back a message it read.
pub(crate) fn without_attribution(text: &str) -> &str {
    let mut rest = text;
    while let Some((line, body)) = rest.split_once('\n') {
        let line = line.trim_end();
        if !line.ends_with(ATTRIBUTION_END)
            || !Written::ALL
                .iter()
                .any(|what| line.starts_with(what.start()))
        {
            break;
        }
        rest = body.trim_start_matches(['\r', '\n']);
    }
    rest
}

/// The row a restart-mode steer put first in the queue (ADR-183).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RestartSteer {
    pub(super) message_id: QueuedMessageId,
    pub(super) revision: u64,
    /// An agent asked for it, so a Stop that lands before the row starts
    /// keeps it waiting.
    pub(super) yields_to_stop: bool,
}

/// A message the agent of one thread writes into another.
pub(crate) struct AgentMessage<'a> {
    /// The thread whose agent wrote it.
    pub(crate) from: &'a ThreadId,
    /// That thread's title, already redacted.
    pub(crate) title: &'a str,
    /// A line of rein's own that must come first, so rein can recognise the
    /// message later.
    pub(crate) mark: Option<String>,
    pub(crate) text: &'a str,
    pub(crate) attachments: Vec<AttachmentId>,
    pub(crate) mode: SendMode,
    /// The turn a steer goes into.
    pub(crate) turn_id: Option<TurnId>,
    /// Names the message, so [`ThreadManager::client_message_receipt`] finds it.
    pub(crate) message_id: Option<&'a str>,
    /// The person asked to go on after their Stop. The message then lifts it,
    /// as one of their own does.
    pub(crate) after_stop: bool,
}

impl AgentMessage<'_> {
    /// The text with where it came from: the other agent must not take it for
    /// the person's word, and the person sees who wrote it.
    fn attributed(&self) -> String {
        let mark = self
            .mark
            .as_ref()
            .map(|mark| format!("{mark}\n"))
            .unwrap_or_default();
        format!(
            "{mark}{}\n\n{}",
            attribution(Written::Message, self.from, self.title),
            self.text
        )
    }
}

impl ThreadRecord {
    /// Refuses work that yields to the person's Stop while that Stop stands.
    pub(super) fn check_person_stop(&self, yields_to_stop: bool) -> Result<(), ManagerError> {
        if yields_to_stop && self.meta.restart.stopped_at.is_some() {
            return Err(ManagerError::Refused {
                message: PERSON_STOPPED.into(),
                hint: Some("Ask them, then pass after_stop: true".into()),
            });
        }
        Ok(())
    }

    /// Whether a queued message may be delivered now. An agent
    /// (`yields_to_stop`) keeps to the person's Stop, and does not send a row
    /// that may have been delivered already: only the person repeats one.
    pub(super) fn check_queue_steer(
        &self,
        message_id: &QueuedMessageId,
        yields_to_stop: bool,
    ) -> Result<(), ManagerError> {
        self.check_person_stop(yields_to_stop)?;
        if yields_to_stop
            && self
                .meta
                .queued
                .iter()
                .any(|row| &row.message.message_id == message_id && row.message.delivery_unknown)
        {
            return Err(ManagerError::Refused {
                message: "that message may have been delivered already, so nothing was sent".into(),
                hint: Some("Only the person can send it again".into()),
            });
        }
        Ok(())
    }

    /// After an agent's steer: refused when the person's Stop put the row
    /// back in the queue, or kept it there.
    pub(super) fn check_steer_left_queue(
        &self,
        message_id: &QueuedMessageId,
        yields_to_stop: bool,
    ) -> Result<(), ManagerError> {
        if self
            .meta
            .queued
            .iter()
            .any(|row| &row.message.message_id == message_id)
        {
            self.check_person_stop(yields_to_stop)?;
        }
        Ok(())
    }

    /// Whether the person's Stop holds back the row a restart steer put
    /// first. A steer of their own starts it whatever Stop stands.
    pub(super) fn restart_steer_stopped(&self) -> bool {
        self.restart_steer
            .as_ref()
            .is_some_and(|steer| self.check_person_stop(steer.yields_to_stop).is_err())
    }

    /// Resolves a force-stop target that names a turn, under the lock that
    /// starts the stop: refused unless that turn is the one running. Then
    /// whichever agent runs it is the one meant, so no agent is named. Any
    /// other target is answered as it came.
    pub(super) fn resolve_forced_turn<'a>(
        &self,
        target: Option<&'a str>,
    ) -> Result<Option<&'a str>, ManagerError> {
        let Some(named) = target.and_then(|target| target.strip_prefix(TURN_TARGET)) else {
            return Ok(target);
        };
        if self
            .active
            .as_ref()
            .is_some_and(|active| active.turn_id.as_str() == named)
        {
            Ok(None)
        } else {
            Err(ManagerError::Conflict(FORCED_TURN_ENDED.into()))
        }
    }
}

/// The person's Stop as the queue and question tools report it: they have no
/// `after_stop`, so the hint for a message does not fit.
fn without_after_stop(error: ManagerError) -> ManagerError {
    match error {
        ManagerError::Refused { message, .. } if message == PERSON_STOPPED => {
            ManagerError::Refused {
                message,
                hint: Some("Only the person can continue it here".into()),
            }
        }
        other => other,
    }
}

impl ThreadManager {
    /// [`Self::queue_message`] for an agent: what it sends or steers yields
    /// to the person's Stop, checked under each lock that moves the message
    /// on, and does not end that Stop.
    pub(crate) async fn queue_message_by_agent(
        &self,
        thread_id: &ThreadId,
        message_id: &QueuedMessageId,
        action: QueueAction,
    ) -> Result<QueueUpdate, ManagerError> {
        self.change_queue(thread_id, QueueTarget::any(message_id), action, true)
            .await
            .map_err(without_after_stop)
    }

    /// Answers a question for an agent. `answer` is the card's own encoding.
    /// The caller has checked that the card is a question and not an approval.
    pub(crate) async fn answer_question_by_agent(
        &self,
        thread_id: &ThreadId,
        approval_id: &str,
        answer: String,
    ) -> Result<(), ManagerError> {
        // For a question, Approve only delivers the answer.
        self.answer_approval(
            thread_id,
            approval_id,
            ApprovalDecision::Approve,
            Some(answer),
            None,
            true,
        )
        .await
        .map_err(without_after_stop)
    }

    /// A tail read can contain only a late row from a much older turn.
    /// Its rewind is outside that page, so consult the journal's index.
    pub(crate) async fn removed_agent_turns(
        &self,
        thread: &ThreadId,
    ) -> Result<std::collections::HashSet<TurnId>, ManagerError> {
        self.inner
            .journal
            .removed_turns(thread)
            .await
            .map_err(|error| ManagerError::Internal(error.to_string()))
    }

    /// A later turn's usage pause must not hold a completed named run.
    pub(crate) async fn newer_turn_started(
        &self,
        thread: &ThreadId,
        target: &TurnId,
        check_restored: bool,
    ) -> bool {
        let Ok(handle) = self.inner.handle(thread).await else {
            return false;
        };
        let record = handle.lock().await;
        let parked = record
            .scheduled_limit
            .as_ref()
            .and_then(|limit| limit.parked_turn.as_ref());
        if record
            .meta
            .restart
            .interrupted
            .as_ref()
            .is_some_and(|mark| &mark.turn_id == target)
        {
            return false;
        }
        if let Some(latest) = parked.or(record.last_turn_id.as_ref()) {
            return latest != target;
        }
        if !check_restored {
            return false;
        }
        drop(record);
        // Recovery can restore a usage pause without restoring a parked
        // prompt. Order actual turn starts, not queued prompts or late events.
        let Ok(turns) = self.inner.journal.read_journaled_turns(thread).await else {
            return false;
        };
        let Some(start) = turns
            .iter()
            .find(|turn| &turn.turn_id == target)
            .and_then(|turn| turn.started_seq)
        else {
            return false;
        };
        turns
            .iter()
            .any(|turn| turn.started_seq.is_some_and(|seq| seq > start))
    }

    /// A mirrored question can belong to a different thread. Peers
    /// currently treat every answer as the person's own.
    pub(crate) async fn local_question(&self, thread: &ThreadId, approval: &str) -> bool {
        let Ok(handle) = self.inner.handle(thread).await else {
            return false;
        };
        let owner = {
            let record = handle.lock().await;
            let Some(pending) = record.pending_approvals.get(approval) else {
                return false;
            };
            if !pending.mirror {
                return pending.remote.is_none();
            }
            pending.forward.clone()
        };
        let Some(owner) = owner else { return false };
        let Ok(handle) = self.inner.handle(&owner.thread_id).await else {
            return false;
        };
        let record = handle.lock().await;
        record
            .pending_approvals
            .get(&owner.approval_id)
            .is_some_and(|pending| pending.remote.is_none() && !pending.mirror)
    }

    /// Stable item ids for pending transfers, including visible steers.
    /// The editable text is neither an identity nor proof of a transfer.
    pub(crate) async fn queued_item_ids(
        &self,
        thread_id: &ThreadId,
    ) -> Result<Vec<(String, bool)>, ManagerError> {
        let handle = self.inner.handle(thread_id).await?;
        let record = handle.lock().await;
        Ok(record
            .meta
            .queued
            .iter()
            .chain(record.steering_rows().map(|claim| &claim.message))
            .filter_map(|row| Some((row.item_id.clone()?, row.message.delivery_unknown)))
            .collect())
    }

    /// Whether an agent's message may go to `thread_id` now. For work that
    /// comes before the send; [`Self::deliver_agent_message`] checks by itself.
    pub(crate) async fn check_agent_delivery(
        &self,
        thread_id: &ThreadId,
        after_stop: bool,
    ) -> Result<(), ManagerError> {
        let handle = self.inner.handle(thread_id).await?;
        let record = handle.lock().await;
        record.check_person_stop(!after_stop)
    }

    /// Sends what the agent of another thread wrote.
    pub(crate) async fn deliver_agent_message(
        &self,
        thread_id: &ThreadId,
        message: AgentMessage<'_>,
    ) -> Result<AcceptedMessage, ManagerError> {
        // Before the attachments are taken into the thread.
        self.check_agent_delivery(thread_id, message.after_stop)
            .await?;
        let text = message.attributed();
        self.send_message_with_work(
            thread_id,
            text,
            message.attachments,
            SendWork {
                mode: message.mode,
                turn_id: message.turn_id,
                item_id: message.message_id.map(client_item_id),
                client_message_id: message.message_id.map(str::to_owned),
                automatic: !message.after_stop,
                yields_to_stop: !message.after_stop,
                ..SendWork::default()
            },
        )
        .await
    }

    /// [`Self::force_stop_agent`] for the agent that runs `turn_id`.
    /// `Ok(false)` when that turn no longer runs: nothing was stopped, and a
    /// turn that took its place goes on.
    pub(crate) async fn force_stop_turn(
        &self,
        thread_id: &ThreadId,
        turn_id: &TurnId,
    ) -> Result<bool, ManagerError> {
        let target = format!("{TURN_TARGET}{turn_id}");
        match self.force_stop_agent(thread_id, Some(&target)).await {
            Ok(()) => Ok(true),
            Err(ManagerError::Conflict(message)) if message == FORCED_TURN_ENDED => Ok(false),
            Err(error) => Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use rein_harness::FakeHarness;

    use super::*;
    use crate::harnesses::StaticHarnessCatalog;
    use crate::journal::SqliteJournal;

    struct Rig {
        manager: ThreadManager,
        thread: ThreadId,
        turn: TurnId,
        _workspace: tempfile::TempDir,
    }

    impl Rig {
        async fn new(harness: FakeHarness) -> Self {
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
            Self {
                manager,
                thread: created.thread_id,
                turn: created.turn_id,
                _workspace: workspace,
            }
        }

        /// A thread whose first turn is over.
        async fn idle() -> Self {
            let rig = Self::new(FakeHarness::new()).await;
            rig.until(|record| record.active.is_none()).await;
            rig
        }

        /// A thread whose first turn runs until it is stopped.
        async fn running() -> Self {
            // The fake takes steers only while it counts them.
            let (harness, _) = FakeHarness::with_events(Vec::new()).with_steer_count();
            let rig = Self::new(harness).await;
            rig.until(ThreadRecord::steer_ready).await;
            rig
        }

        async fn handle(&self) -> ThreadHandle {
            self.manager
                .inner
                .handle(&self.thread)
                .await
                .expect("handle")
        }

        async fn until(&self, ready: impl Fn(&ThreadRecord) -> bool) {
            let handle = self.handle().await;
            tokio::time::timeout(Duration::from_secs(10), async {
                while !ready(&*handle.lock().await) {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("the thread gets there");
        }

        /// Leaves the mark a Stop does, without the rest of it, so a test
        /// chooses exactly when it lands.
        async fn mark_stopped(&self) {
            let now = self.manager.now();
            self.handle().await.lock().await.meta.restart.stopped_at = Some(now);
        }

        /// The send itself, past the look `deliver_agent_message` takes first.
        async fn send_past_the_first_look(
            &self,
            mode: SendMode,
            turn_id: Option<TurnId>,
        ) -> Result<AcceptedMessage, ManagerError> {
            self.manager
                .send_message_with_work(
                    &self.thread,
                    "go on".into(),
                    Vec::new(),
                    SendWork {
                        mode,
                        turn_id,
                        automatic: true,
                        yields_to_stop: true,
                        ..SendWork::default()
                    },
                )
                .await
        }

        /// A message of the person's, waiting behind the running turn.
        async fn queue(&self, text: &str) -> QueuedMessageId {
            self.manager
                .send_message(&self.thread, text.into(), Vec::new())
                .await
                .expect("queue")
                .queued_message_id
                .expect("it waits")
        }

        fn steer(&self) -> QueueAction {
            QueueAction::Steer {
                turn_id: Some(self.turn.clone()),
            }
        }

        async fn queued(&self) -> Vec<QueuedMessageId> {
            let handle = self.handle().await;
            let record = handle.lock().await;
            record
                .meta
                .queued
                .iter()
                .map(|row| row.message.message_id.clone())
                .collect()
        }

        fn message<'a>(&self, from: &'a ThreadId, after_stop: bool) -> AgentMessage<'a> {
            AgentMessage {
                from,
                title: "Caller",
                mark: None,
                text: "go on",
                attachments: Vec::new(),
                mode: SendMode::Queue,
                turn_id: None,
                message_id: None,
                after_stop,
            }
        }
    }

    fn assert_stopped<T: std::fmt::Debug>(result: Result<T, ManagerError>) {
        assert!(
            matches!(&result, Err(ManagerError::Refused { message, .. }) if message.contains("the person stopped")),
            "{result:?}"
        );
    }

    #[test]
    fn a_message_says_which_thread_wrote_it() {
        let from = ThreadId::new("th_1");
        let mut message = AgentMessage {
            from: &from,
            title: "Fix\nthe  build",
            mark: None,
            text: "/clear",
            attachments: Vec::new(),
            mode: SendMode::Queue,
            turn_id: None,
            message_id: None,
            after_stop: false,
        };
        let text = message.attributed();
        // Never a slash command: the header comes first.
        assert!(
            text.starts_with("[Message from the agent in rein thread \"Fix the build\" (th_1)")
        );
        assert!(text.ends_with("\n\n/clear"));

        message.mark = Some("[rein mark]".into());
        assert_eq!(message.attributed(), format!("[rein mark]\n{text}"));
    }

    #[test]
    fn an_attribution_is_taken_off_again_and_nothing_else_is() {
        let from = ThreadId::new("th_1");
        for what in Written::ALL {
            let line = attribution(what, &from, "Fix\nthe \"build\"");
            assert!(line.contains("not from the person"), "{line}");
            assert!(!line.contains('\n'), "{line}");
            assert_eq!(without_attribution(&format!("{line}\n\ngo on")), "go on");
        }
        let twice = format!(
            "{}\n\n{}\n\ngo on\n\nthen stop",
            attribution(Written::QueueEdit, &from, "B"),
            attribution(Written::Message, &from, "A"),
        );
        assert_eq!(without_attribution(&twice), "go on\n\nthen stop");
        for own in ["go on", "[note]\n\ngo on", "", "[Message from the agent\nx"] {
            assert_eq!(without_attribution(own), own);
        }
    }

    #[tokio::test]
    async fn a_restored_thread_orders_turns_even_without_a_parked_prompt() {
        let rig = Rig::idle().await;
        let newer = rig
            .manager
            .send_message(&rig.thread, "later".into(), vec![])
            .await
            .unwrap();
        rig.until(|record| record.active.is_none()).await;
        rig.handle().await.lock().await.last_turn_id = None;
        assert!(
            rig.manager
                .newer_turn_started(&rig.thread, &rig.turn, true)
                .await
        );
        assert!(
            !rig.manager
                .newer_turn_started(&rig.thread, &newer.turn_id, true)
                .await
        );
        rig.manager.shutdown().await;
    }

    /// The person's Stop holds an agent's steer of a queued row wherever it
    /// lands: before the call, between the read and the claim, and between
    /// the `sending` write and the adapter.
    #[tokio::test]
    async fn a_stop_holds_an_agents_queue_steer_at_every_step() {
        for step in 0..3 {
            let (harness, steers) = FakeHarness::with_events(Vec::new()).with_steer_count();
            let rig = Rig::new(harness).await;
            rig.until(ThreadRecord::steer_ready).await;
            let first = rig.queue("first").await;
            let second = rig.queue("second").await;
            let pause = Arc::new(QueueReadPause::default());
            let slot = match step {
                0 => None,
                1 => Some(&rig.manager.inner.queue_pause),
                _ => Some(&rig.manager.inner.steer_sending_pause),
            };
            if let Some(slot) = slot {
                *slot.lock().unwrap() = Some(Arc::clone(&pause));
            } else {
                rig.mark_stopped().await;
            }
            let (steered, ()) = tokio::join!(
                rig.manager
                    .queue_message_by_agent(&rig.thread, &second, rig.steer()),
                async {
                    if slot.is_some() {
                        pause.read.notified().await;
                        rig.mark_stopped().await;
                        pause.resume.notify_one();
                    }
                }
            );
            assert_stopped(steered);
            assert_eq!(steers.get(), 0, "step {step}: the agent got it");
            assert_eq!(rig.queued().await, [first, second], "step {step}");
            assert!(rig.manager.stopped_by_person(&rig.thread).await);
            let handle = rig.handle().await;
            assert!(handle.lock().await.meta.claimed.is_empty(), "step {step}");
            rig.manager.shutdown().await;
        }
    }

    #[tokio::test]
    async fn the_persons_own_queue_steer_still_ends_their_stop() {
        let (harness, steers) = FakeHarness::with_events(Vec::new()).with_steer_count();
        let rig = Rig::new(harness).await;
        rig.until(ThreadRecord::steer_ready).await;
        let row = rig.queue("go left").await;
        rig.mark_stopped().await;
        rig.manager
            .queue_message(&rig.thread, &row, rig.steer())
            .await
            .expect("their steer goes in");
        assert_eq!(steers.texts(), ["go left"]);
        assert!(!rig.manager.stopped_by_person(&rig.thread).await);
        rig.manager.shutdown().await;
    }

    /// The last look for a Stop and the start of the write share the fence a
    /// Stop's cancel takes, so no cancel fits between them.
    #[tokio::test]
    async fn an_agents_steer_looks_for_a_stop_under_the_cancel_fence() {
        let (harness, steers) = FakeHarness::with_events(Vec::new()).with_steer_count();
        let rig = Rig::new(harness).await;
        rig.until(ThreadRecord::steer_ready).await;
        let row = rig.queue("go left").await;
        let gate = Arc::new(QueueReadPause::default());
        *rig.manager.inner.steer_sending_pause.lock().unwrap() = Some(Arc::clone(&gate));
        let session = rig.handle().await.lock().await.live_session().cloned();
        let session = session.expect("a session");
        let (steered, ()) = tokio::join!(
            rig.manager
                .queue_message_by_agent(&rig.thread, &row, rig.steer()),
            async {
                gate.read.notified().await;
                let fence = session.cancel.lock().await;
                gate.resume.notify_one();
                tokio::time::sleep(Duration::from_millis(50)).await;
                assert_eq!(steers.get(), 0, "the write waits for the fence");
                rig.mark_stopped().await;
                drop(fence);
            }
        );
        assert_stopped(steered);
        assert_eq!(steers.get(), 0);
        assert!(rig.manager.stopped_by_person(&rig.thread).await);
        assert_eq!(rig.queued().await, [row]);
        rig.manager.shutdown().await;
    }

    #[tokio::test]
    async fn an_agent_never_repeats_a_row_that_may_have_been_delivered() {
        let rig = Rig::running().await;
        let row = rig.queue("go left").await;
        rig.handle().await.lock().await.meta.queued[0].set_delivery_unknown(true);
        let refused = rig
            .manager
            .queue_message_by_agent(&rig.thread, &row, rig.steer())
            .await
            .expect_err("only the person repeats it");
        assert!(refused.to_string().contains("may have been delivered"));
        assert_eq!(rig.queued().await, [row]);
        rig.manager.shutdown().await;
    }

    #[tokio::test]
    async fn an_edit_during_restart_cannot_lift_a_held_queue() {
        let rig = Rig::running().await;
        let row = rig.queue("go left").await;
        let handle = rig.handle().await;
        {
            let mut record = handle.lock().await;
            record.restart_steer = Some(RestartSteer {
                message_id: row.clone(),
                revision: record.meta.queued[0].message.revision,
                yields_to_stop: false,
            });
            record.meta.restart.queue_held = true;
        }
        rig.manager
            .queue_message(
                &rig.thread,
                &row,
                QueueAction::Edit {
                    text: "go right".into(),
                    attachments: vec![],
                },
            )
            .await
            .unwrap();
        rig.manager
            .request_stop(handle.clone(), Some(&rig.turn), None)
            .await
            .unwrap();
        rig.until(|record| record.active.as_ref().is_none_or(|a| a.turn_id != rig.turn))
            .await;
        assert!(handle.lock().await.active.is_none());
        assert_eq!(rig.queued().await, [row]);
        rig.manager.shutdown().await;
    }

    /// A restart-mode steer interrupts the turn and starts its row when that
    /// turn settles. A Stop in between holds an agent's row, never the
    /// person's own.
    #[tokio::test]
    async fn a_stop_before_the_settlement_holds_only_an_agents_restart_row() {
        for by_agent in [true, false] {
            let rig = Rig::running().await;
            let row = rig.queue("go left").await;
            let handle = rig.handle().await;
            {
                let mut record = handle.lock().await;
                record.restart_steer = Some(RestartSteer {
                    message_id: row.clone(),
                    revision: record.meta.queued[0].message.revision,
                    yields_to_stop: by_agent,
                });
                record.meta.restart.queue_held = true;
            }
            rig.mark_stopped().await;
            rig.manager
                .request_stop(handle.clone(), Some(&rig.turn), None)
                .await
                .expect("the restart's own stop");
            rig.until(|record| {
                record
                    .active
                    .as_ref()
                    .is_none_or(|active| active.turn_id != rig.turn)
            })
            .await;
            let record = handle.lock().await;
            assert_eq!(record.active.is_none(), by_agent);
            assert_eq!(record.meta.queued.len(), usize::from(by_agent));
            if by_agent {
                assert!(record.meta.restart.queue_held);
                assert!(record.meta.restart.stopped_at.is_some());
            }
            drop(record);
            rig.manager.shutdown().await;
        }
    }

    /// The daemon stops after an agent's steer claimed the row and the person
    /// pressed Stop: the row waits again, and the Stop still holds it.
    #[tokio::test]
    async fn a_claimed_agent_steer_waits_behind_the_stop_after_a_restart() {
        let rig = Rig::running().await;
        let row = rig.queue("go left").await;
        let handle = rig.handle().await;
        rig.manager
            .claim_queued_for_steer(
                &handle,
                QueueTarget::any(&row),
                &rig.turn,
                &SteerGrants::default(),
                true,
            )
            .await
            .expect("claim")
            .expect("the turn takes messages");
        rig.manager.interrupt(&rig.thread).await.expect("Stop");
        rig.until(|record| record.active.is_none()).await;
        let journal = Arc::clone(&rig.manager.inner.journal);
        rig.manager.shutdown().await;

        let (harness, steers) = FakeHarness::with_events(Vec::new()).with_steer_count();
        let manager = ThreadManager::open(
            journal,
            Arc::new(StaticHarnessCatalog::with(Arc::new(harness))),
            HostId::new("host_test"),
            ThreadManagerOptions {
                tick_interval: Duration::from_secs(3600),
                ..ThreadManagerOptions::default()
            },
            None,
        )
        .await
        .expect("reopen");
        assert!(manager.stopped_by_person(&rig.thread).await);
        let page = manager.thread_queue(&rig.thread, 0).await.expect("queue");
        assert_eq!(page.queued.len(), 1);
        assert_eq!(page.queued[0].message_id, row);
        assert_stopped(
            manager
                .queue_message_by_agent(&rig.thread, &row, rig.steer())
                .await,
        );
        assert!(!manager.turn_in_flight(&rig.thread).await);
        assert_eq!(steers.get(), 0);
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn a_stop_that_lands_after_the_first_look_still_refuses_the_message() {
        let idle = Rig::idle().await;
        idle.mark_stopped().await;
        assert_stopped(idle.send_past_the_first_look(SendMode::Queue, None).await);
        assert!(!idle.manager.turn_in_flight(&idle.thread).await);
        assert!(idle.manager.stopped_by_person(&idle.thread).await);
        idle.manager.shutdown().await;

        let running = Rig::running().await;
        running.mark_stopped().await;
        assert_stopped(
            running
                .send_past_the_first_look(SendMode::Queue, None)
                .await,
        );
        assert_stopped(
            running
                .send_past_the_first_look(SendMode::Steer, Some(running.turn.clone()))
                .await,
        );
        let handle = running.handle().await;
        assert!(handle.lock().await.meta.queued.is_empty());
        assert!(running.manager.stopped_by_person(&running.thread).await);
        running.manager.shutdown().await;
    }

    #[tokio::test]
    async fn a_stop_that_lands_while_the_message_waits_to_start_refuses_it() {
        let rig = Rig::idle().await;
        let gate = rig.handle().await.lock().await.switch_lock.clone();
        let held = gate.lock().await;
        let (sent, ()) = tokio::join!(rig.send_past_the_first_look(SendMode::Queue, None), async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            rig.mark_stopped().await;
            drop(held);
        });
        assert_stopped(sent);
        assert!(!rig.manager.turn_in_flight(&rig.thread).await);
        rig.manager.shutdown().await;
    }

    #[tokio::test]
    async fn a_stop_that_lands_before_a_restart_steer_keeps_its_row_waiting() {
        let rig = Rig::running().await;
        let handle = rig.handle().await;
        rig.queue("wait").await;
        let message = handle.lock().await.meta.queued[0].message.clone();
        rig.mark_stopped().await;
        rig.manager
            .restart_after_queue(&handle, &rig.turn, &message, true)
            .await;
        assert!(handle.lock().await.restart_steer.is_none());
        rig.manager.shutdown().await;
    }

    #[tokio::test]
    async fn only_a_message_the_person_asked_for_lifts_their_stop() {
        let rig = Rig::idle().await;
        let from = ThreadId::new("th_caller");
        rig.manager.interrupt(&rig.thread).await.expect("Stop");
        assert_stopped(
            rig.manager
                .deliver_agent_message(&rig.thread, rig.message(&from, false))
                .await,
        );
        assert!(rig.manager.stopped_by_person(&rig.thread).await);

        rig.manager
            .deliver_agent_message(&rig.thread, rig.message(&from, true))
            .await
            .expect("they asked for it");
        assert!(!rig.manager.stopped_by_person(&rig.thread).await);
        rig.manager.shutdown().await;
    }

    #[tokio::test]
    async fn a_force_stop_that_names_a_turn_leaves_every_other_turn_running() {
        let rig = Rig::running().await;
        let stopped = rig
            .manager
            .force_stop_turn(&rig.thread, &TurnId::new("turn_before"))
            .await
            .expect("no error");
        assert!(!stopped);
        {
            let handle = rig.handle().await;
            let record = handle.lock().await;
            assert_eq!(
                record.active.as_ref().map(|active| &active.turn_id),
                Some(&rig.turn)
            );
            assert_eq!(record.force_stopping, None);
        }

        let stopped = rig
            .manager
            .force_stop_turn(&rig.thread, &rig.turn)
            .await
            .expect("force stop");
        assert!(stopped);
        rig.until(|record| {
            record
                .active
                .as_ref()
                .is_none_or(|active| active.turn_id != rig.turn)
        })
        .await;
        rig.manager.shutdown().await;
    }
}
