//! ADR-124 on a real manager: what a streamed reply costs the journal, and
//! what an idle thread costs the tick.

use super::*;

/// `count` small text chunks and the completion that ends the turn, with the
/// text they spell.
fn streamed(count: usize) -> (Vec<HarnessEvent>, String) {
    let mut events = Vec::with_capacity(count + 1);
    let mut text = String::new();
    for index in 0..count {
        let chunk = format!("t{index} ");
        text.push_str(&chunk);
        events.push(HarnessEvent::TextDelta { text: chunk });
    }
    events.push(HarnessEvent::TurnCompleted {
        status: TurnStatus::Completed,
        usage: Usage::default(),
    });
    (events, text)
}

fn delta_text(wire: &[WireEvent]) -> String {
    wire.iter()
        .filter_map(|wire| match &wire.event {
            Event::MessageDelta { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

/// A file-backed journal (on the real disk, so a commit costs what it costs
/// in use) and a manager whose harness replays `script`.
async fn streaming_manager(
    dir: &std::path::Path,
    script: Vec<HarnessEvent>,
) -> (ThreadManager, Arc<SqliteJournal>, HostId) {
    let sqlite = Arc::new(
        SqliteJournal::connect(dir.join("events.db"))
            .await
            .expect("journal"),
    );
    let journal: Arc<dyn Journal> = Arc::clone(&sqlite) as Arc<dyn Journal>;
    let host = HostId::new("host_write_path");
    let manager =
        open_test_manager_with_journal(FakeHarness::with_events(script), host.clone(), journal)
            .await;
    (manager, sqlite, host)
}

/// The write-path budget in docs/performance.md: a reply streamed as 10,000
/// chunks costs a handful of commits, not 10,000, and every byte of it is
/// journaled in order. Before ADR-124 each chunk was its own commit with a
/// rewritten thread row and a fresh summary.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_streamed_reply_costs_a_few_commits_not_one_per_chunk() {
    const CHUNKS: usize = 10_000;
    let dir = tempfile::tempdir().expect("dir");
    let (script, expected) = streamed(CHUNKS);
    let (manager, sqlite, host) = streaming_manager(dir.path(), script).await;
    let mut events = manager.subscribe();

    let before = sqlite.write_counts();
    let started = std::time::Instant::now();
    let created = manager
        .create_thread(new_thread(host.clone(), dir.path(), "stream a long reply"))
        .await
        .expect("create");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    let elapsed = started.elapsed();
    let after = sqlite.write_counts();

    let wire = sqlite
        .read_wire_since(&created.thread_id, 0)
        .await
        .expect("wire");
    assert_eq!(delta_text(&wire), expected, "every chunk, in order");
    let completed = wire.iter().find_map(|wire| match &wire.event {
        Event::ItemCompleted {
            item: Item::Message { role, text, .. },
            ..
        } if *role == rein_protocol::MessageRole::Assistant => Some(text.clone()),
        _ => None,
    });
    assert_eq!(completed.as_deref(), Some(expected.as_str()));

    let commits = after.commits - before.commits;
    let rows = after.thread_rows - before.thread_rows;
    let deltas = wire
        .iter()
        .filter(|wire| matches!(wire.event, Event::MessageDelta { .. }))
        .count();
    let summaries = wire
        .iter()
        .filter(|wire| matches!(wire.event, Event::ThreadUpserted(_)))
        .count();
    eprintln!(
        "write path: {CHUNKS} chunks -> {commits} commits, {rows} thread rows, \
         {deltas} delta rows, {summaries} summaries in {elapsed:?}"
    );
    assert!(commits <= 100, "{commits} commits for {CHUNKS} chunks");
    assert!(rows <= 20, "{rows} thread rows for {CHUNKS} chunks");
    assert!(summaries <= 20, "{summaries} summaries for {CHUNKS} chunks");
    manager.shutdown().await;
}

/// Gathered text never crosses another event: text before a plan stays
/// before it, text after stays after, and nothing is lost at the turn's end.
#[tokio::test]
async fn gathered_text_keeps_its_place_around_other_events() {
    let dir = tempfile::tempdir().expect("dir");
    let script = vec![
        HarnessEvent::TextDelta { text: "a".into() },
        HarnessEvent::TextDelta { text: "b".into() },
        HarnessEvent::Plan {
            entries: Vec::new(),
        },
        HarnessEvent::TextDelta { text: "c".into() },
        HarnessEvent::TextDelta { text: "d".into() },
        HarnessEvent::TurnCompleted {
            status: TurnStatus::Completed,
            usage: Usage::default(),
        },
    ];
    let (manager, sqlite, host) = streaming_manager(dir.path(), script).await;
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host.clone(), dir.path(), "order"))
        .await
        .expect("create");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);

    let wire = sqlite
        .read_wire_since(&created.thread_id, 0)
        .await
        .expect("wire");
    let shape: Vec<String> = wire
        .iter()
        .filter_map(|wire| match &wire.event {
            Event::MessageDelta { text, .. } => Some(format!("text:{text}")),
            Event::Plan { .. } => Some("plan".to_owned()),
            Event::TurnCompleted { .. } => Some("completed".to_owned()),
            _ => None,
        })
        .collect();
    assert_eq!(shape, vec!["text:ab", "plan", "text:cd", "completed"]);
    manager.shutdown().await;
}

/// A settled thread that waits on nothing costs the tick nothing between
/// its slow-lane re-checks, and the Labs switch still republishes it at
/// once (ADR-124).
#[tokio::test]
async fn a_quiet_settled_thread_is_left_to_the_slow_lane() {
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_write_path");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host.clone(), workspace.path(), "settle me"))
        .await
        .expect("create");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    manager
        .settle_thread(&created.thread_id)
        .await
        .expect("settle");

    // The first ticks find it unchanged and mark it quiet.
    manager.inner.ticks.store(1, Ordering::Relaxed);
    manager.inner.tick().await;
    let skipped = manager.inner.quiet_skips.load(Ordering::Relaxed);
    manager.inner.tick().await;
    assert_eq!(
        manager.inner.quiet_skips.load(Ordering::Relaxed),
        skipped + 1,
        "a quiet thread is skipped between slow-lane checks"
    );

    // The Labs switch changes every summary without an event: the next tick
    // looks at every thread again.
    manager.set_file_rewind_enabled(true);
    manager.inner.tick().await;
    assert_eq!(
        manager.inner.quiet_skips.load(Ordering::Relaxed),
        skipped + 1,
        "a new epoch re-checks every thread"
    );
    // And once it has, the thread is quiet again.
    manager.inner.tick().await;
    assert_eq!(
        manager.inner.quiet_skips.load(Ordering::Relaxed),
        skipped + 2
    );
    manager.shutdown().await;
}

/// A shutdown in the middle of a text window keeps the text: the pump applies
/// what it gathered before the turn is settled and the session stopped, so a
/// reply a restart interrupts has no gap in the transcript (ADR-124).
#[tokio::test]
async fn a_shutdown_mid_window_journals_the_gathered_text() {
    let workspace = tempfile::tempdir().expect("workspace");
    let (harness, injector) = FakeHarness::with_events(Vec::new()).with_event_injector();
    let (harness, sends) = harness.with_send_count();
    let host = HostId::new("host_write_path");
    let manager = open_test_manager(harness, host.clone()).await;
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host.clone(), workspace.path(), "keep talking"))
        .await
        .expect("create");
    // The prompt is on the wire and its acceptance durable: the turn owns
    // whatever the agent says next.
    tokio::time::timeout(Duration::from_secs(10), sends.wait_for(1))
        .await
        .expect("the prompt reached the fake");
    let handle = manager
        .inner
        .handle(&created.thread_id)
        .await
        .expect("handle");
    let dispatch = {
        let record = handle.lock().await;
        Arc::clone(&record.active.as_ref().expect("a running turn").dispatch)
    };
    assert!(
        wait_until(|| dispatch.write_durable()).await,
        "the prompt's acceptance was recorded"
    );

    // A first chunk is applied normally.
    injector
        .send(HarnessEvent::TextDelta {
            text: "first ".into(),
        })
        .await;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Event::MessageDelta { thread_id, .. } = next_event(&mut events).await.event
                && thread_id == created.thread_id
            {
                return;
            }
        }
    })
    .await
    .expect("the first chunk was applied");

    // The next window is long, so the shutdown lands inside it.
    *manager
        .inner
        .gather_window
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Duration::from_secs(30));
    injector
        .send(HarnessEvent::TextDelta {
            text: "words cut off by a restart".into(),
        })
        .await;
    assert!(
        wait_until(|| manager.inner.gathering.holding.load(Ordering::SeqCst) > 0).await,
        "the pump is gathering"
    );
    let started = std::time::Instant::now();
    manager.shutdown().await;
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "the shutdown did not wait out the window"
    );

    let wire = manager
        .inner
        .journal
        .read_wire_since(&created.thread_id, 0)
        .await
        .expect("wire");
    assert_eq!(
        delta_text(&wire),
        "first words cut off by a restart",
        "the gathered text is journaled"
    );
}

/// A settled thread whose snooze ends is published by the tick that sees it
/// end, not up to 4 seconds later on the slow lane (ADR-124).
#[tokio::test]
async fn a_settled_threads_snooze_end_is_published_on_the_next_tick() {
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_write_path");
    let clock = Arc::new(ManualClock::new());
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let manager = open_test_manager_with_clock(
        FakeHarness::new(),
        host.clone(),
        journal,
        Some(Arc::clone(&clock) as Arc<dyn Clock>),
    )
    .await;
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host.clone(), workspace.path(), "snooze me"))
        .await
        .expect("create");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    manager
        .settle_thread(&created.thread_id)
        .await
        .expect("settle");
    let until = clock.now() + chrono::Duration::seconds(10);
    manager
        .snooze(&created.thread_id, Some(until))
        .await
        .expect("snooze");

    // Ticks while the snooze runs find nothing changed.
    manager.inner.ticks.store(1, Ordering::Relaxed);
    manager.inner.tick().await;
    manager.inner.tick().await;

    // The snooze ends; the next tick is not a slow-lane one.
    clock.advance(chrono::Duration::seconds(11));
    while events.try_recv().is_ok() {}
    manager.inner.tick().await;
    let mut published = None;
    while let Ok(wire) = events.try_recv() {
        if let Event::ThreadUpserted(summary) = wire.event
            && summary.thread_id == created.thread_id
        {
            published = Some(summary);
        }
    }
    let summary = published.expect("the woken thread is published on the next tick");
    assert_eq!(summary.snoozed_until, None);
    manager.shutdown().await;
}

/// A manager on a hand-moved clock whose harness says nothing on its own,
/// with a thread whose prompt is on the wire and accepted.
async fn live_turn_on_clock(
    workspace: &std::path::Path,
) -> (
    ThreadManager,
    Arc<ManualClock>,
    rein_harness::EventInjector,
    CreatedThread,
    broadcast::Receiver<WireEvent>,
) {
    let (harness, injector) = FakeHarness::with_events(Vec::new()).with_event_injector();
    let (harness, sends) = harness.with_send_count();
    let host = HostId::new("host_write_path");
    let clock = Arc::new(ManualClock::new());
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let manager = open_test_manager_with_clock(
        harness,
        host.clone(),
        journal,
        Some(Arc::clone(&clock) as Arc<dyn Clock>),
    )
    .await;
    let events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host, workspace, "talk"))
        .await
        .expect("create");
    tokio::time::timeout(Duration::from_secs(10), sends.wait_for(1))
        .await
        .expect("the prompt reached the fake");
    let handle = manager
        .inner
        .handle(&created.thread_id)
        .await
        .expect("handle");
    let dispatch = {
        let record = handle.lock().await;
        Arc::clone(&record.active.as_ref().expect("a running turn").dispatch)
    };
    assert!(
        wait_until(|| dispatch.write_durable()).await,
        "the prompt's acceptance was recorded"
    );
    (manager, clock, injector, created, events)
}

/// The first-token time is when the first chunk was read, not when its text
/// window closed (ADR-124).
#[tokio::test]
async fn time_to_first_token_is_read_when_the_first_chunk_arrives() {
    let workspace = tempfile::tempdir().expect("workspace");
    let (manager, clock, injector, created, mut events) =
        live_turn_on_clock(workspace.path()).await;
    *manager
        .inner
        .gather_window
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Duration::from_secs(30));

    // The first chunk arrives a second into the turn.
    clock.advance(chrono::Duration::seconds(1));
    injector
        .send(HarnessEvent::TextDelta {
            text: "hello".into(),
        })
        .await;
    assert!(
        wait_until(|| manager.inner.gathering.holding.load(Ordering::SeqCst) > 0).await,
        "the pump is gathering"
    );
    // The window stays open while five more seconds pass; the completion
    // ends it.
    clock.advance(chrono::Duration::seconds(5));
    injector
        .send(HarnessEvent::TurnCompleted {
            status: TurnStatus::Completed,
            usage: Usage::default(),
        })
        .await;
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);

    let handle = manager
        .inner
        .handle(&created.thread_id)
        .await
        .expect("handle");
    assert_eq!(handle.lock().await.ttft_ms, Some(1_000));
    manager.shutdown().await;
}

/// Text that arrives when no turn is running is not shown, so it does not
/// make the thread look busy either.
#[tokio::test]
async fn text_with_no_turn_does_not_set_the_thread_thinking() {
    let workspace = tempfile::tempdir().expect("workspace");
    let (manager, _clock, injector, created, mut events) =
        live_turn_on_clock(workspace.path()).await;
    injector
        .send(HarnessEvent::TurnCompleted {
            status: TurnStatus::Completed,
            usage: Usage::default(),
        })
        .await;
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    let handle = manager
        .inner
        .handle(&created.thread_id)
        .await
        .expect("handle");
    assert!(handle.lock().await.active.is_none(), "the turn is over");

    // Late text, then a plan: once the plan is out, the text was handled.
    injector
        .send(HarnessEvent::TextDelta {
            text: "late".into(),
        })
        .await;
    injector
        .send(HarnessEvent::Plan {
            entries: Vec::new(),
        })
        .await;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Event::Plan { .. } = next_event(&mut events).await.event {
                return;
            }
        }
    })
    .await
    .expect("the plan after the late text was applied");
    assert_ne!(
        handle.lock().await.state.agent_state,
        AgentState::Thinking,
        "late text did not start the thread thinking"
    );
    let domain = manager
        .inner
        .journal
        .read_domain(&created.thread_id)
        .await
        .expect("domain");
    let completed = domain
        .iter()
        .rposition(|event| matches!(event, ThreadEvent::TurnCompleted { .. }))
        .expect("the completion");
    assert!(
        !domain[completed..].iter().any(|event| matches!(
            event,
            ThreadEvent::AgentStateChanged {
                state: AgentState::Thinking,
                ..
            }
        )),
        "no thinking state was journaled after the turn ended"
    );
    manager.shutdown().await;
}
