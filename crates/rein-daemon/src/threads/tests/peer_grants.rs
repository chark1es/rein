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
