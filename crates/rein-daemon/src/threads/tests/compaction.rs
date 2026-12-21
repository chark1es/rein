//! ADR-245 on a real manager: what a native compaction leaves owed outlives
//! a daemon restart.

use rein_harness::SentPrompts;

use super::*;

/// Settings → Labs → Compaction checkpoints, on.
fn checkpoints_on(manager: &ThreadManager) {
    let store = Arc::new(crate::compaction::CompactionSettingsStore::in_memory());
    store.set_checkpoints(true).expect("switch");
    manager.set_compaction_settings(store);
}

fn compaction(phase: rein_protocol::CompactionStatus) -> HarnessEvent {
    HarnessEvent::Compaction {
        trigger: rein_protocol::CompactionTrigger::Auto,
        phase,
        pre_tokens: Some(180_000),
        post_tokens: (phase == rein_protocol::CompactionStatus::Completed).then_some(40_000),
        native_summary: None,
        error: None,
    }
}

async fn latest_record(
    journal: &Arc<dyn Journal>,
    thread_id: &ThreadId,
) -> Option<rein_protocol::CompactionRecord> {
    let events = journal
        .read_wire_since(thread_id, 0)
        .await
        .expect("journal");
    checkpoints::visible_records(&events).pop()
}

async fn wait_for_prompts(prompts: &SentPrompts, count: usize) -> Vec<String> {
    assert!(
        wait_until(|| prompts.get().len() >= count).await,
        "{:?}",
        prompts.get()
    );
    prompts.get()
}

/// A checkpoint the next plain message owes after a harness compaction is
/// named on the thread row, so a daemon that restarts before that message
/// reads it back from the journal and still sends it, once.
#[tokio::test]
async fn a_checkpoint_owed_after_a_native_compaction_survives_a_restart() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let host = HostId::new("host_compaction");
    let (harness, injector) = FakeHarness::with_events(vec![]).with_event_injector();
    let (harness, prompts) = harness.with_sent_prompts();
    let first = open_test_manager_with_journal(harness, host.clone(), Arc::clone(&journal)).await;
    checkpoints_on(&first);
    let mut events = first.subscribe();
    let created = first
        .create_thread(new_thread(
            host.clone(),
            workspace.path(),
            "never push to main",
        ))
        .await
        .expect("create");
    wait_for_prompts(&prompts, 1).await;
    injector.emit(compaction(rein_protocol::CompactionStatus::Running));
    injector.emit(compaction(rein_protocol::CompactionStatus::Completed));
    injector.emit(HarnessEvent::TurnCompleted {
        status: TurnStatus::Completed,
        usage: Usage::default(),
    });
    assert_eq!(
        settled_turn(&mut events, &created.turn_id).await,
        TurnStatus::Completed
    );
    // The record and its checkpoint are journaled, and the row names the
    // debt.
    let thread_id = created.thread_id.clone();
    let started = Instant::now();
    loop {
        let owed = persisted_meta(&journal, &thread_id)
            .await
            .instructions
            .checkpoint_owed;
        let record = latest_record(&journal, &thread_id).await;
        if let (Some(owed), Some(record)) = (owed, record)
            && record.checkpoint.is_some()
        {
            assert_eq!(owed, record.id);
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the checkpoint was never recorded"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    first.shutdown().await;

    let (harness, prompts) = FakeHarness::new().with_sent_prompts();
    let second = open_test_manager_with_journal(harness, host, Arc::clone(&journal)).await;
    checkpoints_on(&second);
    let mut events = second.subscribe();
    let sent = second
        .send_message(&thread_id, "what next?".into(), Vec::new())
        .await
        .expect("send");
    let carried = wait_for_prompts(&prompts, 1).await[0].clone();
    assert!(carried.contains("<rein_checkpoint id=\""), "{carried}");
    assert!(carried.contains("kind=\"full\""), "{carried}");
    assert!(carried.contains("never push to main"), "{carried}");
    assert!(carried.ends_with("what next?"), "{carried}");
    assert_eq!(
        settled_turn(&mut events, &sent.turn_id).await,
        TurnStatus::Completed
    );
    // Delivered: the row forgets it, and the next message does not carry it.
    assert!(
        persisted_meta(&journal, &thread_id)
            .await
            .instructions
            .checkpoint_owed
            .is_none()
    );
    second
        .send_message(&thread_id, "and then?".into(), Vec::new())
        .await
        .expect("send");
    let next = wait_for_prompts(&prompts, 2).await[1].clone();
    assert!(!next.contains("<rein_checkpoint"), "{next}");
    second.shutdown().await;
}

/// A row that names a checkpoint the journal no longer shows as the latest
/// (a later compaction replaced it) forgets it instead of sending it.
#[tokio::test]
async fn a_moot_owed_checkpoint_is_forgotten() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let host = HostId::new("host_compaction");
    let (harness, prompts) = FakeHarness::new().with_sent_prompts();
    let manager = open_test_manager_with_journal(harness, host.clone(), Arc::clone(&journal)).await;
    checkpoints_on(&manager);
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host, workspace.path(), "hello"))
        .await
        .expect("create");
    assert_eq!(
        settled_turn(&mut events, &created.turn_id).await,
        TurnStatus::Completed
    );
    {
        let handle = manager
            .inner
            .handle(&created.thread_id)
            .await
            .expect("handle");
        let mut record = handle.lock().await;
        record.meta.instructions.checkpoint_owed = Some("cp_gone".into());
    }
    let sent = manager
        .send_message(&created.thread_id, "next".into(), Vec::new())
        .await
        .expect("send");
    assert_eq!(
        settled_turn(&mut events, &sent.turn_id).await,
        TurnStatus::Completed
    );
    let carried = wait_for_prompts(&prompts, 2).await[1].clone();
    assert!(!carried.contains("<rein_checkpoint"), "{carried}");
    let handle = manager
        .inner
        .handle(&created.thread_id)
        .await
        .expect("handle");
    assert!(
        handle
            .lock()
            .await
            .meta
            .instructions
            .checkpoint_owed
            .is_none()
    );
    manager.shutdown().await;
}
