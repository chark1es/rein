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

/// The latest record of `thread_id` whose checkpoint is in the journal,
/// other than `not`.
async fn wait_for_checkpoint(
    journal: &Arc<dyn Journal>,
    thread_id: &ThreadId,
    not: Option<&str>,
) -> rein_protocol::CompactionRecord {
    let started = Instant::now();
    loop {
        if let Some(record) = latest_record(journal, thread_id).await
            && record.checkpoint.is_some()
            && not != Some(record.id.as_str())
        {
            return record;
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the checkpoint was never recorded"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A harness compaction that starts and never ends (the harness ended the
/// turn first, or the person stopped it) is closed with its turn, so no row
/// says "Compacting…" for good: failed with a reason, or stopped.
#[tokio::test]
async fn a_compaction_left_running_ends_with_its_turn() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let host = HostId::new("host_compaction");
    let (harness, injector) = FakeHarness::with_events(vec![]).with_event_injector();
    let (harness, prompts) = harness.with_sent_prompts();
    let manager = open_test_manager_with_journal(harness, host.clone(), Arc::clone(&journal)).await;
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host, workspace.path(), "go"))
        .await
        .expect("create");
    wait_for_prompts(&prompts, 1).await;
    injector.emit(compaction(rein_protocol::CompactionStatus::Running));
    injector.emit(HarnessEvent::TurnCompleted {
        status: TurnStatus::Failed,
        usage: Usage::default(),
    });
    assert_eq!(
        settled_turn(&mut events, &created.turn_id).await,
        TurnStatus::Failed
    );
    let failed = latest_record(&journal, &created.thread_id)
        .await
        .expect("the record");
    assert_eq!(failed.status, rein_protocol::CompactionStatus::Failed);
    assert!(
        failed.error.is_some() && failed.ended_at.is_some(),
        "{failed:?}"
    );

    let next = manager
        .send_message(&created.thread_id, "again".into(), Vec::new())
        .await
        .expect("send");
    wait_for_prompts(&prompts, 2).await;
    injector.emit(compaction(rein_protocol::CompactionStatus::Running));
    injector.emit(HarnessEvent::TurnCompleted {
        status: TurnStatus::Interrupted,
        usage: Usage::default(),
    });
    let ended = settled_turn(&mut events, &next.turn_id).await;
    let stopped = latest_record(&journal, &created.thread_id)
        .await
        .expect("the record");
    assert_ne!(stopped.id, failed.id);
    // An interrupted turn stops its compaction; however the turn settled,
    // the row is no longer running.
    let want = if ended == TurnStatus::Interrupted {
        rein_protocol::CompactionStatus::Stopped
    } else {
        rein_protocol::CompactionStatus::Failed
    };
    assert_eq!(stopped.status, want, "{stopped:?}");
    assert!(stopped.ended_at.is_some());
    manager.shutdown().await;
}

/// A `/` command on a fresh session that owes the thread's history carries
/// neither the checkpoint nor the history, and does not use them up: the
/// next plain prompt carries both, and the rein record is journaled once.
#[tokio::test]
async fn a_slash_command_leaves_the_fresh_checkpoint_for_the_next_plain_prompt() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let host = HostId::new("host_compaction");
    let (harness, prompts) = FakeHarness::new().with_sent_prompts();
    let manager = open_test_manager_with_journal(harness, host.clone(), Arc::clone(&journal)).await;
    checkpoints_on(&manager);
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host, workspace.path(), "never push to main"))
        .await
        .expect("create");
    settled_turn(&mut events, &created.turn_id).await;
    let fresh = manager
        .start_fresh(std::slice::from_ref(&created.thread_id))
        .await;
    assert_eq!(fresh.started, vec![created.thread_id.clone()]);

    let slash = manager
        .send_message(&created.thread_id, "/status".into(), Vec::new())
        .await
        .expect("send");
    settled_turn(&mut events, &slash.turn_id).await;
    assert_eq!(wait_for_prompts(&prompts, 2).await[1], "/status");

    let plain = manager
        .send_message(&created.thread_id, "next".into(), Vec::new())
        .await
        .expect("send");
    settled_turn(&mut events, &plain.turn_id).await;
    let carried = wait_for_prompts(&prompts, 3).await[2].clone();
    assert!(carried.contains("<rein_checkpoint id=\""), "{carried}");
    assert!(carried.contains("never push to main"), "{carried}");
    assert!(carried.ends_with("next"), "{carried}");
    let events = journal
        .read_wire_since(&created.thread_id, 0)
        .await
        .expect("journal");
    let rein: Vec<_> = checkpoints::visible_records(&events)
        .into_iter()
        .filter(|record| record.owner == rein_protocol::CompactionOwner::Rein)
        .collect();
    assert_eq!(rein.len(), 1, "{rein:?}");
    manager.shutdown().await;
}

/// The next plain prompt never goes out ahead of the checkpoint it owes: it
/// waits for a build still running, and builds one itself when that build
/// left nothing (a failed read, a slow git), sending it exactly once.
#[tokio::test]
async fn the_next_prompt_waits_for_or_builds_the_owed_checkpoint() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let host = HostId::new("host_compaction");
    let (harness, injector) = FakeHarness::with_events(vec![]).with_event_injector();
    let (harness, prompts) = harness.with_sent_prompts();
    let manager = open_test_manager_with_journal(harness, host.clone(), Arc::clone(&journal)).await;
    checkpoints_on(&manager);
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host, workspace.path(), "never push to main"))
        .await
        .expect("create");
    wait_for_prompts(&prompts, 1).await;
    injector.emit(compaction(rein_protocol::CompactionStatus::Running));
    injector.emit(compaction(rein_protocol::CompactionStatus::Completed));
    injector.emit(HarnessEvent::TurnCompleted {
        status: TurnStatus::Completed,
        usage: Usage::default(),
    });
    settled_turn(&mut events, &created.turn_id).await;
    // The background build is done (so it cannot race what follows).
    wait_for_checkpoint(&journal, &created.thread_id, None).await;

    // As if the background build were still running and then left nothing:
    // the owed record has no checkpoint, and its gate is held.
    let handle = manager
        .inner
        .handle(&created.thread_id)
        .await
        .expect("handle");
    let gate = Arc::new(tokio::sync::Mutex::new(()));
    let held = Arc::clone(&gate).lock_owned().await;
    // Counts who holds the gate: this probe, the held guard, the record,
    // and (once the prompt waits on it) the send.
    let probe = Arc::clone(&gate);
    {
        let mut record = handle.lock().await;
        let owed = record.compaction.owed.as_mut().expect("owed");
        owed.checkpoint = None;
        let id = owed.id.clone();
        record.compaction.building = Some((id, gate));
    }
    let sent = manager
        .send_message(&created.thread_id, "what next?".into(), Vec::new())
        .await
        .expect("send");
    // The send took its own handle on the gate and is parked on it (it
    // waits up to `BUILD_WAIT`, three seconds): nothing went out meanwhile.
    tokio::time::timeout(Duration::from_secs(2), async {
        while Arc::strong_count(&probe) < 4 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the prompt waits on the build's gate");
    assert_eq!(prompts.get().len(), 1, "the prompt waits for the build");
    drop(held);
    let carried = wait_for_prompts(&prompts, 2).await[1].clone();
    assert_eq!(
        carried.matches("<rein_checkpoint id=\"").count(),
        1,
        "{carried}"
    );
    assert!(carried.contains("never push to main"), "{carried}");
    assert!(carried.ends_with("what next?"), "{carried}");
    injector.emit(HarnessEvent::TurnCompleted {
        status: TurnStatus::Completed,
        usage: Usage::default(),
    });
    settled_turn(&mut events, &sent.turn_id).await;
    assert!(handle.lock().await.compaction.owed.is_none());
    manager.shutdown().await;
}

/// A checkpoint built before a rewind is not published after it: the
/// conversation it described is gone.
#[tokio::test]
async fn a_checkpoint_built_before_a_rewind_is_not_published_after_it() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let host = HostId::new("host_compaction");
    let manager =
        open_test_manager_with_journal(FakeHarness::new(), host.clone(), Arc::clone(&journal))
            .await;
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host, workspace.path(), "go"))
        .await
        .expect("create");
    settled_turn(&mut events, &created.turn_id).await;
    let handle = manager
        .inner
        .handle(&created.thread_id)
        .await
        .expect("handle");
    let built = rein_protocol::CompactionRecord {
        id: crate::compaction::new_id(),
        thread_id: created.thread_id.clone(),
        supersedes: None,
        owner: rein_protocol::CompactionOwner::Harness,
        harness: HarnessKind::ClaudeCode,
        trigger: rein_protocol::CompactionTrigger::Auto,
        status: rein_protocol::CompactionStatus::Completed,
        turn_id: None,
        pre_tokens: None,
        post_tokens: None,
        covers: None,
        native_summary: None,
        checkpoint: Some(rein_protocol::Checkpoint::default()),
        error: None,
        started_at: chrono::Utc::now(),
        ended_at: None,
    };
    {
        let mut record = handle.lock().await;
        let before = record.compaction.rewinds;
        record.compaction.rewound();
        manager
            .inner
            .publish_checkpoint(&mut record, built.clone(), before)
            .await;
    }
    let events = journal
        .read_wire_since(&created.thread_id, 0)
        .await
        .expect("journal");
    assert!(
        checkpoints::visible_records(&events)
            .iter()
            .all(|record| record.id != built.id)
    );
    manager.shutdown().await;
}

/// A failed compaction after a completed one cut nothing: the nudge epoch
/// and the owed checkpoint stay, and a restart still sends that checkpoint.
#[tokio::test]
async fn a_failed_compaction_keeps_the_owed_checkpoint_and_the_epoch() {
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
    let thread_id = created.thread_id.clone();
    wait_for_prompts(&prompts, 1).await;
    injector.emit(compaction(rein_protocol::CompactionStatus::Running));
    injector.emit(compaction(rein_protocol::CompactionStatus::Completed));
    let cut = wait_for_checkpoint(&journal, &thread_id, None).await;
    let handle = first.inner.handle(&thread_id).await.expect("handle");
    let epoch = nudge::epoch_of(&*handle.lock().await);
    injector.emit(compaction(rein_protocol::CompactionStatus::Running));
    injector.emit(HarnessEvent::Compaction {
        trigger: rein_protocol::CompactionTrigger::Auto,
        phase: rein_protocol::CompactionStatus::Failed,
        pre_tokens: None,
        post_tokens: None,
        native_summary: None,
        error: Some("remote compaction failed".into()),
    });
    injector.emit(HarnessEvent::TurnCompleted {
        status: TurnStatus::Completed,
        usage: Usage::default(),
    });
    settled_turn(&mut events, &created.turn_id).await;
    {
        let record = handle.lock().await;
        assert_ne!(record.compaction.last_id.as_deref(), Some(cut.id.as_str()));
        assert_eq!(record.compaction.last_cut.as_deref(), Some(cut.id.as_str()));
        assert_eq!(
            nudge::epoch_of(&record),
            epoch,
            "a failed attempt keeps the epoch"
        );
    }
    assert_eq!(
        persisted_meta(&journal, &thread_id)
            .await
            .instructions
            .checkpoint_owed
            .as_deref(),
        Some(cut.id.as_str())
    );
    first.shutdown().await;

    let (harness, prompts) = FakeHarness::new().with_sent_prompts();
    let second = open_test_manager_with_journal(harness, host, Arc::clone(&journal)).await;
    checkpoints_on(&second);
    second
        .send_message(&thread_id, "what next?".into(), Vec::new())
        .await
        .expect("send");
    let carried = wait_for_prompts(&prompts, 1).await[0].clone();
    assert!(
        carried.contains(&format!("<rein_checkpoint id=\"{}\"", cut.id)),
        "{carried}"
    );
    second.shutdown().await;
}

/// An ACP agent that advertises `/compact` and compacts without reporting
/// it (VT: Antigravity's silent success): rein records the compaction when
/// the turn ends, which starts the new epoch, and the next plain prompt
/// carries the checkpoint.
#[tokio::test]
async fn an_acp_agents_silent_compact_is_recorded_and_its_checkpoint_goes_next() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let host = HostId::new("host_compaction");
    let (harness, injector) = FakeHarness::new()
        .with_kind(HarnessKind::Acp)
        .with_instance("demo")
        .with_event_injector();
    let (harness, prompts) = harness.with_sent_prompts();
    let manager = open_test_manager_with_journal(harness, host.clone(), Arc::clone(&journal)).await;
    checkpoints_on(&manager);
    let mut request = new_thread(host, workspace.path(), "never push to main");
    request.harness = HarnessKind::Acp;
    request.agent_id = Some("demo".into());
    let created = manager.create_thread(request).await.expect("create");
    let thread_id = created.thread_id.clone();
    wait_for_idle(&manager, &thread_id).await;
    injector.emit(HarnessEvent::CommandsAdvertised {
        commands: vec![rein_protocol::HarnessCommand {
            name: "compact".into(),
            kind: rein_protocol::HarnessCommandKind::Command,
            invocation: "/compact".into(),
            description: None,
            argument_hint: None,
        }],
    });
    assert!(wait_until(|| manager.advertised_commands(&thread_id).is_some()).await);
    let handle = manager.inner.handle(&thread_id).await.expect("handle");
    let epoch = handle.lock().await.memory_epoch;

    let owner = manager
        .compact_thread(&thread_id, None)
        .await
        .expect("compact");
    assert_eq!(owner, rein_protocol::CompactionOwner::Harness);
    assert_eq!(wait_for_prompts(&prompts, 2).await[1], "/compact");
    let started = Instant::now();
    let record = loop {
        if let Some(record) = latest_record(&journal, &thread_id).await {
            break record;
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "never recorded"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(record.owner, rein_protocol::CompactionOwner::Harness);
    assert_eq!(record.status, rein_protocol::CompactionStatus::Completed);
    assert_eq!(record.trigger, rein_protocol::CompactionTrigger::Manual);
    wait_for_idle(&manager, &thread_id).await;
    assert!(handle.lock().await.memory_epoch > epoch, "a new epoch");

    manager
        .send_message(&thread_id, "what next?".into(), Vec::new())
        .await
        .expect("send");
    let carried = wait_for_prompts(&prompts, 3).await[2].clone();
    assert!(
        carried.contains(&format!("<rein_checkpoint id=\"{}\"", record.id)),
        "{carried}"
    );
    assert!(carried.contains("never push to main"), "{carried}");
    manager.shutdown().await;
}

/// A fork's first checkpoint supersedes the latest one it inherited, not
/// one its source wrote after the fork; `checkpoint_get` on the fork finds
/// the inherited one, by default and by id, and never the source's later one.
#[tokio::test]
async fn a_forks_checkpoint_supersedes_what_it_inherited_not_the_sources_later_work() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let host = HostId::new("host_compaction");
    let (harness, injector) = FakeHarness::new().with_event_injector();
    let (harness, prompts) = harness.with_sent_prompts();
    let manager = open_test_manager_with_journal(harness, host.clone(), Arc::clone(&journal)).await;
    checkpoints_on(&manager);
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host, workspace.path(), "never push to main"))
        .await
        .expect("create");
    settled_turn(&mut events, &created.turn_id).await;
    // Compacted between turns, before the fork: the fork inherits it.
    injector.emit(compaction(rein_protocol::CompactionStatus::Completed));
    let inherited = wait_for_checkpoint(&journal, &created.thread_id, None).await;
    let forked = manager
        .fork_thread(&created.thread_id, &created.turn_id)
        .await
        .expect("fork");
    // The source goes on and compacts again after the fork.
    let later = manager
        .send_message(&created.thread_id, "rename the parser".into(), Vec::new())
        .await
        .expect("send");
    settled_turn(&mut events, &later.turn_id).await;
    injector.emit(compaction(rein_protocol::CompactionStatus::Completed));
    let after = wait_for_checkpoint(&journal, &created.thread_id, Some(&inherited.id)).await;

    let view = manager
        .checkpoint_get(&forked.thread_id, None)
        .await
        .expect("get")
        .expect("the inherited checkpoint");
    assert_eq!(view.record.id, inherited.id);
    assert!(
        manager
            .checkpoint_get(&forked.thread_id, Some(&inherited.id))
            .await
            .expect("get")
            .is_some()
    );
    assert!(
        manager
            .checkpoint_get(&forked.thread_id, Some(&after.id))
            .await
            .expect("get")
            .is_none(),
        "the source's later work is not the fork's"
    );
    // The source itself still finds both.
    assert!(
        manager
            .checkpoint_get(&created.thread_id, Some(&after.id))
            .await
            .expect("get")
            .is_some()
    );

    // The fork's first message starts a fresh session with the history: a
    // rein compaction whose record supersedes what the fork inherited.
    let count = prompts.get().len();
    let first = manager
        .send_message(&forked.thread_id, "go on".into(), Vec::new())
        .await
        .expect("send");
    settled_turn(&mut events, &first.turn_id).await;
    wait_for_prompts(&prompts, count + 1).await;
    let own = latest_record(&journal, &forked.thread_id)
        .await
        .expect("the fork's own record");
    assert_eq!(own.owner, rein_protocol::CompactionOwner::Rein);
    assert_eq!(own.trigger, rein_protocol::CompactionTrigger::Fork);
    assert_eq!(own.supersedes.as_deref(), Some(inherited.id.as_str()));
    manager.shutdown().await;
}

/// Polls the journal until `thread_id`'s latest record matches `done`.
async fn wait_for_record(
    journal: &Arc<dyn Journal>,
    thread_id: &ThreadId,
    done: impl Fn(&rein_protocol::CompactionRecord) -> bool,
) -> rein_protocol::CompactionRecord {
    let started = Instant::now();
    loop {
        if let Some(record) = latest_record(journal, thread_id).await
            && done(&record)
        {
            return record;
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the record never got there: {:?}",
            latest_record(journal, thread_id).await
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Claude reports Running for each compacting status: two starts of one
/// compaction are one record, and its end closes it, so no second record is
/// left saying "Compacting…".
#[tokio::test]
async fn a_repeated_compaction_start_is_one_record_that_its_end_closes() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let host = HostId::new("host_compaction");
    let (harness, injector) = FakeHarness::with_events(vec![]).with_event_injector();
    let (harness, prompts) = harness.with_sent_prompts();
    let manager = open_test_manager_with_journal(harness, host.clone(), Arc::clone(&journal)).await;
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host, workspace.path(), "go"))
        .await
        .expect("create");
    wait_for_prompts(&prompts, 1).await;
    injector.emit(compaction(rein_protocol::CompactionStatus::Running));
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
    let journaled = journal
        .read_wire_since(&created.thread_id, 0)
        .await
        .expect("journal");
    let started: std::collections::HashSet<String> = journaled
        .iter()
        .filter_map(|wire| match &wire.event {
            Event::CompactionRecorded { record, .. } => Some(record.id.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(started.len(), 1, "one record for one compaction");
    let records = checkpoints::visible_records(&journaled);
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(
        records[0].status,
        rein_protocol::CompactionStatus::Completed
    );
    assert!(records[0].ended_at.is_some());
    manager.shutdown().await;
}

/// A compaction the agent reported between turns has no turn to settle it:
/// when that session dies, the record ends failed with the reason.
#[tokio::test]
async fn a_compaction_started_between_turns_ends_when_the_session_dies() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let host = HostId::new("host_compaction");
    let (harness, injector) = FakeHarness::new().with_event_injector();
    let manager = open_test_manager_with_journal(harness, host.clone(), Arc::clone(&journal)).await;
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host, workspace.path(), "go"))
        .await
        .expect("create");
    settled_turn(&mut events, &created.turn_id).await;
    injector.emit(compaction(rein_protocol::CompactionStatus::Running));
    let running = wait_for_record(&journal, &created.thread_id, |record| {
        record.status == rein_protocol::CompactionStatus::Running
    })
    .await;
    assert!(running.turn_id.is_none(), "{running:?}");
    injector.emit(HarnessEvent::TransportClosed {
        message: "the agent exited".into(),
        retryable: false,
        kind: rein_harness::TransportCloseKind::Exit,
        reset_at: None,
    });
    let ended = wait_for_record(&journal, &created.thread_id, |record| {
        record.status != rein_protocol::CompactionStatus::Running
    })
    .await;
    assert_eq!(ended.id, running.id);
    assert_eq!(ended.status, rein_protocol::CompactionStatus::Failed);
    assert_eq!(ended.error.as_deref(), Some(checkpoints::SESSION_ENDED));
    assert!(ended.ended_at.is_some());
    manager.shutdown().await;
}

/// A daemon that stops (a crash, an update, a quit) while a harness
/// compaction runs leaves it open in the journal; the next start stops it,
/// so the replayed record never says "Compacting…" for good.
#[tokio::test]
async fn a_daemon_restart_stops_a_compaction_left_running() {
    for crash in [false, true] {
        let workspace = tempfile::tempdir().expect("tempdir");
        let journal: Arc<dyn Journal> =
            Arc::new(SqliteJournal::in_memory().await.expect("journal"));
        let host = HostId::new("host_compaction");
        let (harness, injector) = FakeHarness::with_events(vec![]).with_event_injector();
        let (harness, prompts) = harness.with_sent_prompts();
        let first =
            open_test_manager_with_journal(harness, host.clone(), Arc::clone(&journal)).await;
        let created = first
            .create_thread(new_thread(host.clone(), workspace.path(), "go"))
            .await
            .expect("create");
        wait_for_prompts(&prompts, 1).await;
        injector.emit(compaction(rein_protocol::CompactionStatus::Running));
        let running = wait_for_record(&journal, &created.thread_id, |record| {
            record.status == rein_protocol::CompactionStatus::Running
        })
        .await;
        if crash {
            // Nothing settles the turn: the next start finds it still open.
            drop(first);
        } else {
            first.shutdown().await;
            drop(first);
        }

        let second =
            open_test_manager_with_journal(FakeHarness::new(), host, Arc::clone(&journal)).await;
        let ended = wait_for_record(&journal, &created.thread_id, |record| {
            record.status != rein_protocol::CompactionStatus::Running
        })
        .await;
        assert_eq!(ended.id, running.id, "crash {crash}");
        assert!(ended.ended_at.is_some(), "crash {crash}: {ended:?}");
        if crash {
            assert_eq!(ended.status, rein_protocol::CompactionStatus::Stopped);
            assert_eq!(ended.error.as_deref(), Some(checkpoints::DAEMON_RESTARTED));
        }
        let journaled = journal
            .read_wire_since(&created.thread_id, 0)
            .await
            .expect("journal");
        assert!(
            checkpoints::visible_records(&journaled)
                .iter()
                .all(|record| record.status != rein_protocol::CompactionStatus::Running),
            "crash {crash}"
        );
        second.shutdown().await;
    }
}

/// Council D P1-1 round 3: a compaction the agent reported between turns,
/// then a crash before its session ended. The thread is idle, so no turn is
/// interrupted at the next start, but the record is still closed: the
/// journal's index names the thread, and only the stopped update is written.
#[tokio::test]
async fn a_restart_after_an_idle_crash_stops_a_compaction_without_inventing_a_turn() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let host = HostId::new("host_compaction");
    let (harness, injector) = FakeHarness::new().with_event_injector();
    let first = open_test_manager_with_journal(harness, host.clone(), Arc::clone(&journal)).await;
    let mut events = first.subscribe();
    let created = first
        .create_thread(new_thread(host.clone(), workspace.path(), "go"))
        .await
        .expect("create");
    assert_eq!(
        settled_turn(&mut events, &created.turn_id).await,
        TurnStatus::Completed
    );
    injector.emit(compaction(rein_protocol::CompactionStatus::Running));
    let running = wait_for_record(&journal, &created.thread_id, |record| {
        record.status == rein_protocol::CompactionStatus::Running
    })
    .await;
    assert!(running.turn_id.is_none(), "{running:?}");
    assert!(
        journal
            .threads_with_running_compaction()
            .await
            .expect("index")
            .contains(&created.thread_id),
        "the indexed read finds the idle thread's open record"
    );
    // A crash: nothing closes the session, so the record stays open.
    drop(first);

    let second =
        open_test_manager_with_journal(FakeHarness::new(), host, Arc::clone(&journal)).await;
    let ended = wait_for_record(&journal, &created.thread_id, |record| {
        record.status != rein_protocol::CompactionStatus::Running
    })
    .await;
    assert_eq!(ended.id, running.id);
    assert_eq!(ended.status, rein_protocol::CompactionStatus::Stopped);
    assert_eq!(ended.error.as_deref(), Some(checkpoints::DAEMON_RESTARTED));
    assert!(ended.ended_at.is_some(), "{ended:?}");
    let journaled = journal
        .read_wire_since(&created.thread_id, 0)
        .await
        .expect("journal");
    assert!(
        checkpoints::visible_records(&journaled)
            .iter()
            .all(|record| record.status != rein_protocol::CompactionStatus::Running),
        "{journaled:?}"
    );
    // Only the record's end was written: no turn interrupted and no
    // restart error, since no turn was running.
    assert!(
        journaled.iter().all(|wire| !matches!(
            &wire.event,
            Event::Error { message, .. } if message.contains("restarted while this turn")
        )),
        "{journaled:?}"
    );
    assert!(
        journaled.iter().all(|wire| !matches!(
            &wire.event,
            Event::TurnCompleted {
                status: TurnStatus::Interrupted,
                ..
            }
        )),
        "{journaled:?}"
    );
    assert!(
        journal
            .threads_with_running_compaction()
            .await
            .expect("index")
            .is_empty()
    );
    second.shutdown().await;
}

/// A fork of a fork that copied less than its own source sees of the first
/// source only what it copied: parent P compacts after A and after B, F forks
/// P through B, G forks F's copied A. G's lookup ends at A on P too (not at
/// F's wider fork point B), by default and by id, and G's own first record
/// supersedes the one it inherited through A.
#[tokio::test]
async fn a_nested_fork_keeps_its_narrowest_boundary_on_every_ancestor() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let host = HostId::new("host_compaction");
    let (harness, injector) = FakeHarness::new().with_event_injector();
    let (harness, prompts) = harness.with_sent_prompts();
    let manager = open_test_manager_with_journal(harness, host.clone(), Arc::clone(&journal)).await;
    checkpoints_on(&manager);
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host, workspace.path(), "never push to main"))
        .await
        .expect("create");
    let a = created.turn_id.clone();
    settled_turn(&mut events, &a).await;
    injector.emit(compaction(rein_protocol::CompactionStatus::Completed));
    let after_a = wait_for_checkpoint(&journal, &created.thread_id, None).await;
    let b = manager
        .send_message(&created.thread_id, "rename the parser".into(), Vec::new())
        .await
        .expect("send");
    settled_turn(&mut events, &b.turn_id).await;
    injector.emit(compaction(rein_protocol::CompactionStatus::Completed));
    let after_b = wait_for_checkpoint(&journal, &created.thread_id, Some(&after_a.id)).await;

    let f = manager
        .fork_thread(&created.thread_id, &b.turn_id)
        .await
        .expect("fork through B");
    let g = manager
        .fork_thread(&f.thread_id, &a)
        .await
        .expect("fork F's copied A");

    // F copied through B: it sees the record after B.
    let view = manager
        .checkpoint_get(&f.thread_id, None)
        .await
        .expect("get")
        .expect("F's inherited checkpoint");
    assert_eq!(view.record.id, after_b.id);
    // G copied only A: the record after B is not its, by default or by id.
    let view = manager
        .checkpoint_get(&g.thread_id, None)
        .await
        .expect("get")
        .expect("G's inherited checkpoint");
    assert_eq!(view.record.id, after_a.id);
    assert!(
        manager
            .checkpoint_get(&g.thread_id, Some(&after_b.id))
            .await
            .expect("get")
            .is_none(),
        "the work after A is not G's"
    );
    assert!(
        manager
            .checkpoint_get(&g.thread_id, Some(&after_a.id))
            .await
            .expect("get")
            .is_some()
    );

    // G's first message starts a fresh session: its record supersedes the
    // one it inherited through A, not the one after B.
    let count = prompts.get().len();
    let first = manager
        .send_message(&g.thread_id, "go on".into(), Vec::new())
        .await
        .expect("send");
    settled_turn(&mut events, &first.turn_id).await;
    wait_for_prompts(&prompts, count + 1).await;
    let own = latest_record(&journal, &g.thread_id)
        .await
        .expect("G's own record");
    assert_eq!(own.owner, rein_protocol::CompactionOwner::Rein);
    assert_eq!(own.supersedes.as_deref(), Some(after_a.id.as_str()));
    manager.shutdown().await;
}

/// A real rewind (the manager's, not a bumped counter) hides the record it
/// cut away from `checkpoint_get`, by default and by id, before and after a
/// daemon restart; the record before the rewound message stays.
#[tokio::test]
async fn a_rewind_hides_a_checkpoint_from_the_lookup_across_a_restart() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let host = HostId::new("host_compaction");
    let (harness, injector) = FakeHarness::new().with_event_injector();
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
    let thread_id = created.thread_id.clone();
    settled_turn(&mut events, &created.turn_id).await;
    injector.emit(compaction(rein_protocol::CompactionStatus::Completed));
    let kept = wait_for_checkpoint(&journal, &thread_id, None).await;
    let b = first
        .send_message(&thread_id, "rename the parser".into(), Vec::new())
        .await
        .expect("send");
    settled_turn(&mut events, &b.turn_id).await;
    injector.emit(compaction(rein_protocol::CompactionStatus::Completed));
    let cut = wait_for_checkpoint(&journal, &thread_id, Some(&kept.id)).await;
    assert_eq!(
        first
            .checkpoint_get(&thread_id, None)
            .await
            .expect("get")
            .expect("the latest")
            .record
            .id,
        cut.id
    );

    first
        .rewind_thread(&thread_id, &user_item_id(&b.turn_id), false)
        .await
        .expect("rewind");

    async fn check(manager: &ThreadManager, thread_id: &ThreadId, kept: &str, cut: &str) {
        let latest = manager
            .checkpoint_get(thread_id, None)
            .await
            .expect("get")
            .expect("the record before the rewound message");
        assert_eq!(latest.record.id, kept);
        assert!(
            manager
                .checkpoint_get(thread_id, Some(cut))
                .await
                .expect("get")
                .is_none(),
            "a rewound record is not found by id"
        );
        assert!(
            manager
                .checkpoint_get(thread_id, Some(kept))
                .await
                .expect("get")
                .is_some()
        );
    }
    check(&first, &thread_id, &kept.id, &cut.id).await;
    first.shutdown().await;

    let second =
        open_test_manager_with_journal(FakeHarness::new(), host, Arc::clone(&journal)).await;
    checkpoints_on(&second);
    check(&second, &thread_id, &kept.id, &cut.id).await;
    second.shutdown().await;
}
