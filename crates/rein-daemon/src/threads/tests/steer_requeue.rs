//! A steer still on its way when its turn settles (ADR-183): the settlement
//! that would have promoted it is over, so putting it back has to start it,
//! unless something holds the queue or the agent may already have it.

use super::*;

/// A steer held right before its write, whose turn has settled meanwhile.
struct LateSteer {
    manager: ThreadManager,
    thread_id: ThreadId,
    /// The id a receipt names.
    tag: QueuedMessageId,
    sent: rein_harness::SentPrompts,
    injector: rein_harness::EventInjector,
    pause: Arc<DeliveryPause>,
    steering: JoinHandle<Result<AcceptedMessage, ManagerError>>,
    _workspace: tempfile::TempDir,
}

impl LateSteer {
    async fn new() -> Self {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (harness, sent) = FakeHarness::with_events(running_script())
            .with_kind(HarnessKind::Codex)
            .with_sent_prompts();
        let (harness, injector) = harness.with_pending_steers().with_event_injector();
        let host = HostId::new("host_test");
        let manager = open_test_manager(harness, host.clone()).await;
        let mut events = manager.subscribe();
        let mut request = new_thread(host, workspace.path(), "first");
        request.harness = HarnessKind::Codex;
        let created = manager.create_thread(request).await.expect("create");
        wait_for_running_turn(&mut events).await;

        let pause = Arc::new(DeliveryPause::default());
        let hold = |held: Option<Arc<DeliveryPause>>| {
            *manager
                .inner
                .deliver_pause
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = held;
        };
        hold(Some(pause.clone()));
        let steering = tokio::spawn({
            let manager = manager.clone();
            let thread_id = created.thread_id.clone();
            let turn_id = created.turn_id.clone();
            async move {
                manager
                    .send_message_with(
                        &thread_id,
                        "go left".into(),
                        Vec::new(),
                        SendMode::Steer,
                        Some(turn_id),
                    )
                    .await
            }
        });
        tokio::time::timeout(Duration::from_secs(5), pause.checked.notified())
            .await
            .expect("the steer reached its write");
        // Only the steer is held, not the turn it may become.
        hold(None);
        injector
            .send(HarnessEvent::TurnCompleted {
                status: TurnStatus::Completed,
                usage: Usage::default(),
            })
            .await;
        let status = tokio::time::timeout(
            Duration::from_secs(5),
            settled_turn(&mut events, &created.turn_id),
        )
        .await
        .expect("the turn settled while the steer was on its way");
        assert_eq!(status, TurnStatus::Completed);
        let tag = {
            let handle = manager
                .inner
                .handle(&created.thread_id)
                .await
                .expect("handle");
            let record = handle.lock().await;
            assert!(record.active.is_none(), "nothing else was waiting");
            record.awaiting_steers[0].clone()
        };
        Self {
            manager,
            thread_id: created.thread_id,
            tag,
            sent,
            injector,
            pause,
            steering,
            _workspace: workspace,
        }
    }

    async fn decline(&self) {
        self.injector
            .send(HarnessEvent::SteerReceipt {
                steer_id: self.tag.as_str().to_owned(),
                accepted: false,
            })
            .await;
    }

    async fn change(&self, change: impl FnOnce(&mut ThreadRecord)) {
        let handle = self
            .manager
            .inner
            .handle(&self.thread_id)
            .await
            .expect("handle");
        let mut record = handle.lock().await;
        change(&mut record);
    }

    /// The waiting rows, once the decline has put the steer back.
    async fn requeued(&self) -> QueueUpdate {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let handle = self
                    .manager
                    .inner
                    .handle(&self.thread_id)
                    .await
                    .expect("handle");
                if handle.lock().await.awaiting_steers.is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the receipt was read");
        self.manager
            .thread_queue(&self.thread_id, 0)
            .await
            .expect("queue")
    }

    /// Lets the held write go and waits for the steer's own answer.
    async fn answer(&mut self) -> Result<AcceptedMessage, ManagerError> {
        self.pause.resume.notify_one();
        tokio::time::timeout(Duration::from_secs(5), &mut self.steering)
            .await
            .expect("the steer finished")
            .expect("the steer task")
    }

    fn times_sent(&self) -> usize {
        self.sent
            .get()
            .iter()
            .filter(|text| text.contains("go left"))
            .count()
    }
}

/// The queue advance alone returned on the idle thread, so the message waited
/// for the next turn.
#[tokio::test]
async fn a_steer_declined_after_its_turn_ended_starts_the_next_turn() {
    let mut late = LateSteer::new().await;
    late.decline().await;
    // The turn starts while the steer's call still holds the session.
    let started = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let summary = late.manager.thread_summary(&late.thread_id).await.unwrap();
            if let Some(turn_id) = summary.active_turn_id {
                break turn_id;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the declined steer started");
    let page = late.requeued().await;
    assert!(page.queued.is_empty(), "{page:?}");
    // One write at a time: its prompt waits for that call to let go.
    assert_eq!(late.times_sent(), 0);

    // The held call returns after that: it must not touch the new turn.
    late.answer().await.expect("the steer was answered");
    tokio::time::timeout(Duration::from_secs(5), async {
        while late.times_sent() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the new turn's prompt was sent");
    let page = late.requeued().await;
    assert!(page.queued.is_empty(), "{page:?}");
    assert_eq!(late.times_sent(), 1);
    let summary = late.manager.thread_summary(&late.thread_id).await.unwrap();
    assert_eq!(summary.active_turn_id, Some(started), "its turn runs");
    late.manager.shutdown().await;
}

#[tokio::test]
async fn a_held_queue_keeps_a_steer_declined_after_its_turn_ended() {
    // A Stop's hold (ADR-182), then failures that would have held it (ADR-251).
    let holds: [fn(&mut ThreadRecord); 2] = [
        |record| record.meta.restart.queue_held = true,
        |record| record.workless_failures = WORKLESS_FAILURES_HOLD,
    ];
    for hold in holds {
        let mut late = LateSteer::new().await;
        late.change(hold).await;
        late.decline().await;
        let page = late.requeued().await;
        assert_eq!(queued_texts(&page), ["go left"]);
        assert!(!page.queued[0].delivery_unknown);
        late.answer().await.expect("the steer was answered");
        let summary = late.manager.thread_summary(&late.thread_id).await.unwrap();
        assert!(summary.active_turn_id.is_none(), "nothing started");
        assert!(summary.turn_controls.unwrap().queue_held);
        assert_eq!(late.times_sent(), 0);
        late.manager.shutdown().await;
    }
}

/// The transport took it and nobody said whether the agent read it: starting
/// it could give the agent the words twice.
#[tokio::test]
async fn a_steer_without_a_receipt_after_its_turn_ended_is_never_sent_again() {
    let mut late = LateSteer::new().await;
    let answer = late.answer().await;
    assert!(
        matches!(answer, Err(ManagerError::DeliveryUnclear(_))),
        "{answer:?}"
    );
    let page = late
        .manager
        .thread_queue(&late.thread_id, 0)
        .await
        .expect("queue");
    assert_eq!(queued_texts(&page), ["go left"]);
    assert!(page.queued[0].delivery_unknown);
    let summary = late.manager.thread_summary(&late.thread_id).await.unwrap();
    assert!(summary.active_turn_id.is_none(), "nothing started");
    late.manager.shutdown().await;
}
