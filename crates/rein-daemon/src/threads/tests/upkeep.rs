//! ADR-263 on a real manager: what a start reads after a crash, what a
//! repeated tool report costs, and when the journal's file may be rebuilt.

use super::*;

fn running_call(summary: &str) -> rein_protocol::ToolCall {
    rein_protocol::ToolCall {
        tool_call_id: "call_1".into(),
        name: "Edit".into(),
        status: ToolCallStatus::Running,
        summary: summary.into(),
        input: Some(serde_json::json!({ "path": "a.rs" })),
        is_command: None,
        output: None,
        started_at: Utc::now(),
        completed_at: None,
        stats: None,
        mcp_app: None,
    }
}

fn reported(tool_call: rein_protocol::ToolCall) -> HarnessEvent {
    HarnessEvent::ToolCall { tool_call }
}

async fn tool_rows(
    journal: &SqliteJournal,
    thread_id: &ThreadId,
) -> Vec<(TurnId, rein_protocol::ToolCall)> {
    journal
        .read_wire_since(thread_id, 0)
        .await
        .expect("journal")
        .into_iter()
        .filter_map(|wire| match wire.event {
            Event::ToolCall {
                turn_id, tool_call, ..
            } => Some((turn_id, tool_call)),
            _ => None,
        })
        .collect()
}

/// Threads a crash left running are closed from the rows of the turn that ran:
/// no start reads a whole transcript for them.
#[tokio::test]
async fn a_crash_is_recovered_without_reading_whole_threads() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let sqlite = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let journal: Arc<dyn Journal> = Arc::clone(&sqlite) as Arc<dyn Journal>;
    let host = HostId::new("host_upkeep");
    let first = open_test_manager_with_journal(
        FakeHarness::with_events(vec![reported(running_call("a.rs"))]),
        host.clone(),
        Arc::clone(&journal),
    )
    .await;
    let mut events = first.subscribe();
    let mut running = Vec::new();
    for prompt in ["one", "two", "three"] {
        let created = first
            .create_thread(new_thread(host.clone(), workspace.path(), prompt))
            .await
            .expect("create");
        while !matches!(next_event(&mut events).await.event, Event::ToolCall { .. }) {}
        running.push(created);
    }
    drop(first);

    let before = sqlite.whole_thread_reads();
    let second =
        open_test_manager_with_journal(FakeHarness::new(), host, Arc::clone(&journal)).await;
    assert_eq!(sqlite.whole_thread_reads(), before);
    for created in running {
        let wire = sqlite
            .read_wire_since(&created.thread_id, 0)
            .await
            .expect("journal");
        assert!(
            wire.iter().any(|wire| matches!(
                &wire.event,
                Event::TurnCompleted { turn_id, status: TurnStatus::Interrupted, .. }
                    if *turn_id == created.turn_id
            )),
            "the turn it was running has its end"
        );
        let calls = tool_rows(&sqlite, &created.thread_id).await;
        let (turn_id, call) = calls.last().expect("the call's last row");
        assert_eq!(turn_id, &created.turn_id);
        assert_ne!(call.status, ToolCallStatus::Running, "and so has its call");
    }
    second.shutdown().await;
}

/// The same report again is neither journaled nor sent; one that says
/// something new, or that the call ended, always is.
#[tokio::test]
async fn a_repeated_tool_report_is_written_once() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let sqlite = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let journal: Arc<dyn Journal> = Arc::clone(&sqlite) as Arc<dyn Journal>;
    let host = HostId::new("host_upkeep");
    let done = rein_protocol::ToolCall {
        status: ToolCallStatus::Completed,
        completed_at: Some(Utc::now()),
        ..running_call("a.rs, 2 lines")
    };
    let manager = open_test_manager_with_journal(
        FakeHarness::with_events(vec![
            reported(running_call("a.rs")),
            // Only its time differs.
            reported(running_call("a.rs")),
            reported(running_call("a.rs")),
            reported(running_call("a.rs, 2 lines")),
            reported(running_call("a.rs, 2 lines")),
            reported(done),
            HarnessEvent::TurnCompleted {
                status: TurnStatus::Completed,
                usage: Usage::default(),
            },
        ]),
        host.clone(),
        journal,
    )
    .await;
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host, workspace.path(), "edit it"))
        .await
        .expect("create");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    let shown: Vec<(String, ToolCallStatus)> = tool_rows(&sqlite, &created.thread_id)
        .await
        .into_iter()
        .map(|(_, call)| (call.summary, call.status))
        .collect();
    assert_eq!(
        shown,
        [
            ("a.rs".to_owned(), ToolCallStatus::Running),
            ("a.rs, 2 lines".to_owned(), ToolCallStatus::Running),
            ("a.rs, 2 lines".to_owned(), ToolCallStatus::Completed),
        ]
    );
    manager.shutdown().await;
}

/// The file is rebuilt only when nothing runs, and the answer says when it is
/// done.
#[tokio::test]
async fn the_journal_is_rebuilt_only_while_no_agent_works() {
    let dir = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_upkeep");
    let open = |script: Vec<HarnessEvent>, name: &'static str| {
        let (path, host) = (dir.path().join(name), host.clone());
        async move {
            let journal: Arc<dyn Journal> =
                Arc::new(SqliteJournal::connect(path).await.expect("journal"));
            open_test_manager_with_journal(FakeHarness::with_events(script), host, journal).await
        }
    };

    let busy = open(running_script(), "busy.db").await;
    let mut events = busy.subscribe();
    busy.create_thread(new_thread(host.clone(), dir.path(), "work"))
        .await
        .expect("create");
    wait_for_running_turn(&mut events).await;
    assert!(matches!(
        busy.reclaim_journal_space().await,
        Err(ManagerError::Refused { .. })
    ));
    assert!(!busy.journal_space().await.expect("space").reclaiming);
    busy.shutdown().await;

    let done = HarnessEvent::TurnCompleted {
        status: TurnStatus::Completed,
        usage: Usage::default(),
    };
    let idle = open(vec![done], "idle.db").await;
    let mut events = idle.subscribe();
    idle.create_thread(new_thread(host.clone(), dir.path(), "work"))
        .await
        .expect("create");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    let mut space = idle.reclaim_journal_space().await.expect("started");
    while space.reclaiming {
        tokio::time::sleep(Duration::from_millis(10)).await;
        space = idle.journal_space().await.expect("space");
    }
    assert_eq!(space.failed, None);
    assert!(space.file_bytes > 0);
    assert!(!space.worth_reclaiming, "a small file is never offered");
    idle.shutdown().await;
}

/// While the file is rebuilt a write waits before any lock (D4 of the PR 1
/// read): the lists, the health check's counts, one thread and a client that
/// connects all answer, and what waited is written in the order it came.
#[tokio::test]
async fn a_write_that_waits_for_the_rebuild_holds_nobody_else_up() {
    let dir = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_upkeep");
    let sqlite = Arc::new(
        SqliteJournal::connect(dir.path().join("events.db"))
            .await
            .expect("journal"),
    );
    let manager = open_test_manager_with_journal(
        FakeHarness::new(),
        host.clone(),
        Arc::clone(&sqlite) as Arc<dyn Journal>,
    )
    .await;
    let created = manager
        .create_thread(new_thread(host, dir.path(), "first"))
        .await
        .expect("create");
    let thread_id = created.thread_id.clone();
    wait_for_idle(&manager, &thread_id).await;

    // The rebuild takes as long as the test keeps the writer.
    let writer = sqlite.hold_writer().await;
    assert!(
        manager
            .reclaim_journal_space()
            .await
            .expect("started")
            .reclaiming
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    let send = |text: &'static str| {
        let (manager, thread_id) = (manager.clone(), thread_id.clone());
        tokio::spawn(async move {
            manager
                .send_message(&thread_id, text.into(), Vec::new())
                .await
                .expect("send")
        })
    };
    let mut second = send("second");
    tokio::time::sleep(Duration::from_millis(50)).await;
    let third = send("third");
    // The tick writes on its own, and so does a row outside any record lock.
    let ticking = {
        let inner = Arc::clone(&manager.inner);
        let thread_id = thread_id.clone();
        tokio::spawn(async move {
            inner.publish_rewind_fallback(&thread_id).await;
            inner.tick().await;
        })
    };
    assert!(
        tokio::time::timeout(Duration::from_millis(200), &mut second)
            .await
            .is_err(),
        "a message is accepted once the rebuild is done"
    );

    tokio::time::timeout(Duration::from_secs(5), async {
        assert_eq!(
            manager.list_threads(&ThreadFilter::default()).await.len(),
            1
        );
        assert_eq!(manager.active_turn_count().await, 0);
        assert!(manager.thread_summary(&thread_id).await.is_some());
        manager.get_thread(&thread_id, 0).await.expect("the thread");
        // What `Subscribe` holds to fix where a client's replay ends.
        let _lane = manager.lock_append().await;
        manager.journal_head().await.expect("head");
    })
    .await
    .expect("a reader waited for the rebuild");

    drop(writer);
    let second = second.await.expect("second");
    let third = third.await.expect("third");
    assert!(
        second.seq < third.seq,
        "written in the order they were sent"
    );
    ticking.await.expect("tick");
    manager.shutdown().await;
}

/// A turn that starts after the look at the agents, and before the writes are
/// held back, ends the rebuild before it began: its events would wait for all
/// of it.
#[tokio::test]
async fn a_turn_that_starts_just_before_the_rebuild_goes_first() {
    let dir = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_upkeep");
    let journal: Arc<dyn Journal> = Arc::new(
        SqliteJournal::connect(dir.path().join("events.db"))
            .await
            .expect("journal"),
    );
    // It never says that its turn ended.
    let harness = FakeHarness::with_events(vec![reported(running_call("a.rs"))]);
    let manager = open_test_manager_with_journal(harness, host.clone(), journal).await;
    let mut events = manager.subscribe();

    let writing = manager.inner.write_gate.pass().await;
    let space = manager.reclaim_journal_space().await.expect("nobody works");
    assert!(space.reclaiming);
    manager
        .create_thread(new_thread(host, dir.path(), "go"))
        .await
        .expect("create");
    while !matches!(next_event(&mut events).await.event, Event::ToolCall { .. }) {}
    drop(writing);

    let mut space = space;
    for _ in 0..500 {
        space = manager.journal_space().await.expect("space");
        if !space.reclaiming {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!space.reclaiming);
    let failed = space.failed.expect("it says why");
    assert!(failed.contains("agent"), "{failed}");
    // And writes go on.
    drop(manager.hold_writes().await);
    manager.shutdown().await;
}

/// A daemon that stops during a rebuild does not wait for it.
#[tokio::test]
async fn a_shutdown_does_not_wait_for_a_rebuild() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_upkeep");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    let created = manager
        .create_thread(new_thread(host, workspace.path(), "first"))
        .await
        .expect("create");
    wait_for_idle(&manager, &created.thread_id).await;
    let _rebuild = manager.hold_writes().await;
    let waiting = {
        let (manager, thread_id) = (manager.clone(), created.thread_id.clone());
        tokio::spawn(async move {
            manager
                .send_message(&thread_id, "late".into(), Vec::new())
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    tokio::time::timeout(Duration::from_secs(10), manager.shutdown())
        .await
        .expect("the shutdown waited for the rebuild");
    let late = tokio::time::timeout(Duration::from_secs(5), waiting)
        .await
        .expect("the message hears of it")
        .expect("send task");
    assert!(late.is_err(), "nothing starts on a stopped daemon");
}
