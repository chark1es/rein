//! ADR-157 on a real manager: work another computer vouched for, under a
//! `peer:` grant family that computer confirms at each prompt write.

use super::*;

/// A family another computer vouched for, open on `manager`.
fn open_family(manager: &ThreadManager, name: &str) -> WorkGrant {
    let family = format!("{PEER_GRANT_PREFIX}host_laptop:{name}");
    manager.open_peer_grant(&family);
    WorkGrant {
        client_id: "client".into(),
        family,
        ceiling: Some(RuntimeMode::FullAccess),
    }
}

/// The computer that vouched, answering `answer` once a permit is added.
struct HeldConfirmer {
    asked: std::sync::atomic::AtomicUsize,
    release: tokio::sync::Semaphore,
    answer: bool,
}

impl HeldConfirmer {
    fn new(answer: bool) -> Arc<Self> {
        Arc::new(Self {
            asked: std::sync::atomic::AtomicUsize::new(0),
            release: tokio::sync::Semaphore::new(0),
            answer,
        })
    }

    fn asked(&self) -> usize {
        self.asked.load(Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl PeerGrantConfirmer for HeldConfirmer {
    async fn confirm(&self, _family: &str) -> bool {
        self.asked.fetch_add(1, Ordering::SeqCst);
        let _ = self.release.acquire().await;
        self.answer
    }
}

/// Opus P2 r4: the other computer is slow to confirm the first write. Stop
/// acts at once: the confirmation is asked before the session is locked,
/// so nothing waits on it, and the prompt it was for is never written.
#[tokio::test]
async fn a_stop_during_a_slow_confirmation_acts_at_once() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let (harness, sends) = FakeHarness::new().with_send_count();
    let manager = open_test_manager_with_journal(harness, host.clone(), journal).await;
    let confirmer = HeldConfirmer::new(true);
    manager.set_peer_confirmer(Arc::clone(&confirmer) as Arc<dyn PeerGrantConfirmer>);
    let grant = open_family(&manager, "slow");
    let mut events = manager.subscribe();
    let created = manager
        .create_thread_for_work(
            new_thread(host, workspace.path(), "work for the laptop"),
            Some(RuntimeMode::FullAccess),
            Some(grant),
        )
        .await
        .expect("create");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while confirmer.asked() == 0 {
        assert!(std::time::Instant::now() < deadline, "never asked");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let started = std::time::Instant::now();
    tokio::time::timeout(
        Duration::from_secs(2),
        manager.interrupt(&created.thread_id),
    )
    .await
    .expect("Stop waited on the other computer")
    .expect("stopped");
    let status = tokio::time::timeout(Duration::from_secs(2), next_turn_status(&mut events))
        .await
        .expect("the turn ended at once");
    assert_eq!(status, TurnStatus::Interrupted);
    assert!(started.elapsed() < Duration::from_secs(2));
    // The answer comes late; the write it was for is gone.
    confirmer.release.add_permits(1);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(sends.get(), 0, "the stopped prompt was written");
    manager.shutdown().await;
}

/// GPT P0 r4: a thread another computer's work started stays bound to that
/// computer's grant for its whole life here. Once its run ended (the family
/// closed), a tool call between turns still reads that grant, a turn the
/// provider starts by itself is stopped and says why, and the person's own
/// message is refused like any other write under it.
#[tokio::test]
async fn a_thread_a_peer_started_stays_under_its_grant_after_the_run() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let (harness, injector) = FakeHarness::new().with_event_injector();
    let (harness, interrupts) = harness.with_interrupt_count();
    let (harness, sends) = harness.with_send_count();
    let manager = open_test_manager_with_journal(harness, host.clone(), journal).await;
    let confirmer = HeldConfirmer::new(true);
    confirmer.release.add_permits(64);
    manager.set_peer_confirmer(Arc::clone(&confirmer) as Arc<dyn PeerGrantConfirmer>);
    let grant = open_family(&manager, "run-1");
    let mut events = manager.subscribe();
    let created = manager
        .create_thread_for_work(
            new_thread(host, workspace.path(), "work for the laptop"),
            Some(RuntimeMode::FullAccess),
            Some(grant.clone()),
        )
        .await
        .expect("create");
    let thread = created.thread_id;
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    assert_eq!(sends.get(), 1);
    assert_eq!(confirmer.asked(), 1, "the run's write was confirmed");
    // The run ended: the family closes, as the supervisor closes it.
    manager.close_peer_grant(&grant.family);

    // Between turns a tool call still reads the thread's grant.
    let (turn, admitted) = manager.tool_admission(&thread).await;
    assert!(turn.is_none());
    assert_eq!(
        admitted.map(|admitted| admitted.family),
        Some(grant.family.clone())
    );

    // A background task wakes the session: the provider's own turn is
    // stopped, and says why.
    injector.emit(HarnessEvent::ProviderTurnStarted);
    let said = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Event::Error { message, .. } = next_event(&mut events).await.event {
                return message;
            }
        }
    })
    .await
    .expect("the provider's turn was refused");
    assert!(said.contains("did not confirm"), "{said}");
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while interrupts.get() == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "the turn was not stopped"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let (_, admitted) = manager.tool_admission(&thread).await;
    assert_eq!(
        admitted.map(|admitted| admitted.family),
        Some(grant.family.clone()),
        "the provider's turn ran under the thread's grant"
    );
    let stopped = tokio::time::timeout(Duration::from_secs(5), next_turn_status(&mut events))
        .await
        .expect("the provider's turn ended");
    assert_eq!(stopped, TurnStatus::Interrupted);

    // The person's own message runs under the same grant, so it is refused.
    manager
        .send_message(&thread, "and one more thing".into(), Vec::new())
        .await
        .expect("accepted");
    let status = tokio::time::timeout(Duration::from_secs(5), next_turn_status(&mut events))
        .await
        .expect("the message's turn ended");
    assert_eq!(status, TurnStatus::Failed);
    assert_eq!(sends.get(), 1, "nothing more was written");
    manager.shutdown().await;
}

/// The computer that vouched, answering whatever it is set to now.
struct SwitchConfirmer {
    asked: std::sync::atomic::AtomicUsize,
    answer: AtomicBool,
}

impl SwitchConfirmer {
    fn new(answer: bool) -> Arc<Self> {
        Arc::new(Self {
            asked: std::sync::atomic::AtomicUsize::new(0),
            answer: AtomicBool::new(answer),
        })
    }

    fn asked(&self) -> usize {
        self.asked.load(Ordering::SeqCst)
    }

    fn answer(&self, answer: bool) {
        self.answer.store(answer, Ordering::SeqCst);
    }
}

#[async_trait::async_trait]
impl PeerGrantConfirmer for SwitchConfirmer {
    async fn confirm(&self, _family: &str) -> bool {
        self.asked.fetch_add(1, Ordering::SeqCst);
        self.answer.load(Ordering::SeqCst)
    }
}

/// A Codex turn a peer vouched for under `family`, running and taking
/// steers, on `manager`; with its turn.
async fn running_peer_turn(
    manager: &ThreadManager,
    events: &mut broadcast::Receiver<WireEvent>,
    workspace: &std::path::Path,
    family: &str,
) -> (ThreadId, TurnId) {
    let grant = open_family(manager, family);
    let mut request = new_thread(HostId::new("host_test"), workspace, "work for the laptop");
    request.harness = HarnessKind::Codex;
    let created = manager
        .create_thread_for_work(request, Some(RuntimeMode::FullAccess), Some(grant))
        .await
        .expect("create");
    loop {
        let wire = next_event(events).await;
        if wire.thread_id == created.thread_id && matches!(wire.event, Event::MessageDelta { .. }) {
            break;
        }
    }
    (created.thread_id, created.turn_id)
}

/// GPT P1 r5: the person steering a peer's running child, directly or from
/// the queue, writes into a turn that runs under that peer's grant, so the
/// steer answers to the thread's binding as well as to its sender's grant.
/// A refused confirmation writes nothing and leaves the queued message where
/// it was; a confirmed one is delivered.
#[tokio::test]
async fn a_steer_into_a_peers_child_asks_that_computer() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let (harness, steers) = FakeHarness::with_events(vec![HarnessEvent::TextDelta {
        text: "working".into(),
    }])
    .with_kind(HarnessKind::Codex)
    .with_steer_count();
    let manager = open_test_manager_with_journal(harness, host, journal).await;
    let confirmer = SwitchConfirmer::new(true);
    manager.set_peer_confirmer(Arc::clone(&confirmer) as Arc<dyn PeerGrantConfirmer>);
    let mut events = manager.subscribe();

    // Refused, from the queue: nothing is written, the row stays.
    let (thread, turn) = running_peer_turn(&manager, &mut events, workspace.path(), "q").await;
    let queued = manager
        .send_message(&thread, "from the queue".into(), Vec::new())
        .await
        .expect("queued behind the running turn");
    let message_id = queued.queued_message_id.expect("a queued row");
    confirmer.answer(false);
    let asked = confirmer.asked();
    let error = manager
        .queue_message(
            &thread,
            &message_id,
            QueueAction::Steer {
                turn_id: Some(turn.clone()),
            },
        )
        .await
        .expect_err("the laptop said no");
    assert!(error.to_string().contains("did not confirm"), "{error}");
    assert!(confirmer.asked() > asked, "the binding was never asked");
    assert_eq!(steers.get(), 0, "a refused steer was written");
    let queue = manager.thread_queue(&thread, 0).await.expect("queue");
    assert_eq!(
        queue
            .queued
            .iter()
            .map(|row| (row.message_id.clone(), row.text.as_str()))
            .collect::<Vec<_>>(),
        [(message_id, "from the queue")],
        "the queued message is intact"
    );

    // Refused, directly.
    confirmer.answer(true);
    let (thread, turn) = running_peer_turn(&manager, &mut events, workspace.path(), "d").await;
    confirmer.answer(false);
    let asked = confirmer.asked();
    let error = manager
        .send_message_with(
            &thread,
            "go left".into(),
            Vec::new(),
            SendMode::Steer,
            Some(turn),
        )
        .await
        .expect_err("the laptop said no");
    assert!(error.to_string().contains("did not confirm"), "{error}");
    assert!(confirmer.asked() > asked, "the binding was never asked");
    assert_eq!(steers.get(), 0, "a refused steer was written");

    // Confirmed: both are delivered.
    confirmer.answer(true);
    let (thread, turn) = running_peer_turn(&manager, &mut events, workspace.path(), "ok").await;
    let asked = confirmer.asked();
    manager
        .send_message_with(
            &thread,
            "go right".into(),
            Vec::new(),
            SendMode::Steer,
            Some(turn.clone()),
        )
        .await
        .expect("steered");
    let queued = manager
        .send_message(&thread, "and then".into(), Vec::new())
        .await
        .expect("queued");
    manager
        .queue_message(
            &thread,
            &queued.queued_message_id.expect("a queued row"),
            QueueAction::Steer {
                turn_id: Some(turn),
            },
        )
        .await
        .expect("steered from the queue");
    steers.wait_for(2).await;
    assert_eq!(
        steers.texts(),
        vec!["go right".to_owned(), "and then".to_owned()]
    );
    assert_eq!(confirmer.asked(), asked + 2, "each steer was confirmed");
    manager.shutdown().await;
}
