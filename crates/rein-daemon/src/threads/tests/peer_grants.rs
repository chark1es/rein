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
