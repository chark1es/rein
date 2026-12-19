//! A turn whose provider goes silent ends (ADR-201): a retry that never comes
//! back fails the turn once and the queue moves on, while a provider that
//! keeps talking, or a long tool call, is left alone.

use super::*;

const WINDOW: chrono::Duration = chrono::Duration::minutes(15);

fn retry() -> HarnessEvent {
    HarnessEvent::ProviderRetry {
        message: "Codex is retrying a failed request: Reconnecting... 2/5".into(),
        attempt: Some(2),
        max_attempts: Some(5),
        delay_ms: None,
    }
}

/// A thread whose second turn ("turn-a") is running on a session that never
/// completes it, with the manager's clock in the test's hands.
struct Stalling {
    manager: ThreadManager,
    events: broadcast::Receiver<WireEvent>,
    thread_id: ThreadId,
    turn_id: TurnId,
    handle: ThreadHandle,
    clock: Arc<ManualClock>,
    injector: rein_harness::EventInjector,
    sessions: rein_harness::SessionCount,
    gate: rein_harness::Gate,
    _workspace: tempfile::TempDir,
}

impl Stalling {
    async fn start(harness: FakeHarness) -> Self {
        Self::start_with(harness, |_| {}).await
    }

    /// [`Self::start`] with `setup` run on the manager before the thread
    /// starts (a test killer or grace must be in place before the agent goes
    /// live).
    async fn start_with(harness: FakeHarness, setup: impl FnOnce(&ThreadManager)) -> Self {
        let workspace = tempfile::tempdir().expect("tempdir");
        // Every send after a session's first waits for the gate, so turn A
        // keeps running; a fresh session's first send completes at once.
        let (harness, gate) = harness.with_later_completion_gate();
        let (harness, injector) = harness.with_event_injector();
        let (harness, sessions) = harness.with_session_count();
        let host = HostId::new("host_test");
        let clock = Arc::new(ManualClock::new());
        let manager = open_test_manager_with_clock(
            harness,
            host.clone(),
            Arc::new(SqliteJournal::in_memory().await.expect("journal")),
            Some(clock.clone() as Arc<dyn Clock>),
        )
        .await;
        setup(&manager);
        let mut events = manager.subscribe();
        let created = manager
            .create_thread(new_thread(host, workspace.path(), "first"))
            .await
            .expect("create");
        let (_, status) = next_turn_completion(&mut events).await;
        assert_eq!(status, TurnStatus::Completed);
        let thread_id = created.thread_id;
        manager
            .send_message(&thread_id, "turn-a".into(), Vec::new())
            .await
            .expect("send A");
        wait_until_running(&manager, &thread_id).await;
        let handle = manager.inner.handle(&thread_id).await.expect("handle");
        let turn_id = handle
            .lock()
            .await
            .active
            .as_ref()
            .map(|active| active.turn_id.clone())
            .expect("A runs");
        // The first look arms A's window.
        manager.tick_now().await;
        Self {
            manager,
            events,
            thread_id,
            turn_id,
            handle,
            clock,
            injector,
            sessions,
            gate,
            _workspace: workspace,
        }
    }

    /// Moves the clock on and runs one tick.
    async fn after(&self, by: chrono::Duration) {
        self.clock.advance(by);
        self.manager.tick_now().await;
    }

    /// Injects `event` and waits until the pump applied it.
    async fn emit(&self, event: HarnessEvent, applied: impl Fn(&ThreadRecord) -> bool) {
        self.injector.emit(event);
        tokio::time::timeout(Duration::from_secs(5), async {
            while !applied(&*self.handle.lock().await) {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .expect("the pump applied the event");
    }

    async fn retry_shown(&self) -> Option<rein_protocol::ProviderRetry> {
        let record = self.handle.lock().await;
        record
            .summary(&self.manager.inner.options.settings, self.clock.now())
            .provider_retry
    }

    async fn still_running(&self) -> bool {
        self.handle
            .lock()
            .await
            .active
            .as_ref()
            .is_some_and(|active| active.turn_id == self.turn_id && active.stalled.is_none())
    }
}

/// Every event up to and including `turn_id`'s completion.
async fn until_completed(
    events: &mut broadcast::Receiver<WireEvent>,
    turn_id: &TurnId,
) -> Vec<Event> {
    let mut seen = Vec::new();
    loop {
        let Ok(Ok(wire)) = tokio::time::timeout(Duration::from_secs(10), events.recv()).await
        else {
            panic!("the turn never settled; saw {seen:?}");
        };
        let done = matches!(
            &wire.event,
            Event::TurnCompleted { turn_id: completed, .. } if completed == turn_id
        );
        seen.push(wire.event);
        if done {
            return seen;
        }
    }
}

fn completion(seen: &[Event]) -> TurnStatus {
    match seen.last() {
        Some(Event::TurnCompleted { status, .. }) => *status,
        other => panic!("not a completion: {other:?}"),
    }
}

fn errors(seen: &[Event]) -> Vec<(String, bool)> {
    seen.iter()
        .filter_map(|event| match event {
            Event::Error {
                message, retryable, ..
            } => Some((message.clone(), *retryable)),
            _ => None,
        })
        .collect()
}

/// A provider that announces a retry and then says nothing more fails its
/// turn once, with the retry's own words, not retryable; the message queued
/// behind it runs once, on a fresh session. Without the watchdog the turn ran
/// until someone pressed Stop.
#[tokio::test]
async fn a_retry_then_silence_fails_the_turn_once_and_the_queue_moves() {
    let mut run = Stalling::start(FakeHarness::new()).await;
    run.manager
        .send_message(&run.thread_id, "queued-b".into(), Vec::new())
        .await
        .expect("queue B");
    run.emit(retry(), |record| {
        record
            .active
            .as_ref()
            .is_some_and(|active| active.window.retry_view().is_some())
    })
    .await;
    assert_eq!(
        run.retry_shown().await,
        Some(rein_protocol::ProviderRetry {
            message: "Codex is retrying a failed request: Reconnecting... 2/5".into(),
            attempt: Some(2),
            max_attempts: Some(5),
        }),
        "the summary shows the retry"
    );

    run.after(WINDOW - chrono::Duration::minutes(1)).await;
    assert!(run.still_running().await, "inside the window A runs on");

    run.after(chrono::Duration::minutes(1)).await;
    let turn_id = run.turn_id.clone();
    let seen = until_completed(&mut run.events, &turn_id).await;
    assert_eq!(completion(&seen), TurnStatus::Failed);
    assert_eq!(
        errors(&seen),
        [(
            "Codex is retrying a failed request: Reconnecting... 2/5. Then nothing came back for 15 minutes, so rein stopped the turn. Send the message again to retry.".to_owned(),
            false
        )],
        "one row, the retry's words, not retryable"
    );

    // B runs to the end on a fresh session.
    let (_, b) = tokio::time::timeout(
        Duration::from_secs(10),
        next_turn_completion(&mut run.events),
    )
    .await
    .expect("B runs");
    assert_eq!(b, TurnStatus::Completed);
    assert_eq!(run.sessions.get(), 2, "B ran on a fresh session");

    // A's provider answering the interrupt late, and more ticks, change
    // nothing: A settled once.
    run.after(WINDOW * 2).await;
    while let Ok(wire) = run.events.try_recv() {
        assert!(
            !matches!(&wire.event, Event::TurnCompleted { turn_id, .. } if *turn_id == run.turn_id),
            "A settled twice"
        );
    }
    run.gate.release();
}

/// Output after a retry means the provider came back: the retry is no longer
/// shown, and the window counts from that output, not from the retry.
#[tokio::test]
async fn progress_after_a_retry_keeps_the_turn_alive() {
    let run = Stalling::start(FakeHarness::new()).await;
    run.emit(retry(), |record| {
        record
            .active
            .as_ref()
            .is_some_and(|active| active.window.retry_view().is_some())
    })
    .await;
    run.after(chrono::Duration::minutes(10)).await;
    run.emit(
        HarnessEvent::TextDelta {
            text: "back again".into(),
        },
        |record| {
            record
                .active
                .as_ref()
                .is_some_and(|active| active.window.retry_view().is_none())
        },
    )
    .await;
    assert_eq!(run.retry_shown().await, None, "the retry is over");

    // Ten more minutes: twenty since the retry, ten since the output.
    run.after(chrono::Duration::minutes(10)).await;
    assert!(run.still_running().await);
    // Unseen reasoning is proof of life too.
    run.emit(HarnessEvent::Progress, |_| true).await;
    tokio::task::yield_now().await;
    run.after(chrono::Duration::minutes(10)).await;
    assert!(run.still_running().await);
    run.gate.release();
}

/// A tool call that runs for an hour without a word is legitimate work, not
/// a stall. Once it finishes, the window counts from then.
#[tokio::test]
async fn a_long_silent_tool_call_is_not_killed() {
    let mut run = Stalling::start(FakeHarness::new()).await;
    let started = run.clock.now();
    run.emit(
        HarnessEvent::ToolCall {
            tool_call: super::session_cleanup::running_tool("build", started),
        },
        |record| {
            record
                .active
                .as_ref()
                .is_some_and(|active| active.tools.contains_key("build"))
        },
    )
    .await;
    for _ in 0..4 {
        run.after(WINDOW).await;
        assert!(run.still_running().await, "a running tool holds the window");
    }
    let mut done = super::session_cleanup::running_tool("build", started);
    done.status = ToolCallStatus::Completed;
    done.completed_at = Some(run.clock.now());
    run.emit(HarnessEvent::ToolCall { tool_call: done }, |record| {
        record
            .active
            .as_ref()
            .is_some_and(|active| active.tools.is_empty())
    })
    .await;
    run.after(WINDOW - chrono::Duration::minutes(1)).await;
    assert!(
        run.still_running().await,
        "the window starts when the tool ends"
    );
    run.after(chrono::Duration::minutes(1)).await;
    let turn_id = run.turn_id.clone();
    let seen = until_completed(&mut run.events, &turn_id).await;
    assert_eq!(completion(&seen), TurnStatus::Failed);
    assert_eq!(
        errors(&seen),
        [(
            "Claude Code sent nothing for 15 minutes, so rein stopped the turn. The provider or a gateway may not be responding. Send the message again to retry.".to_owned(),
            false
        )]
    );
    run.gate.release();
}

/// An agent that ignores the interrupt is ended through the force-stop path,
/// and the turn still fails with the stall, not with a transport death.
#[tokio::test]
async fn an_agent_that_ignores_the_interrupt_is_ended() {
    let killer = Arc::new(FakeKiller::default());
    killer.set(4242, Some(1));
    let run = Stalling::start_with(
        FakeHarness::new()
            .with_ignored_interrupt()
            .with_process_ids(4242),
        |manager| {
            assert!(
                manager
                    .inner
                    .agent_killer
                    .set(Arc::clone(&killer) as Arc<dyn crate::host_load::kill::AgentKiller>)
                    .is_ok()
            );
            assert!(
                manager
                    .inner
                    .force_stop_grace
                    .set(Duration::from_millis(100))
                    .is_ok()
            );
        },
    )
    .await;
    let mut events = run.manager.subscribe();
    run.after(WINDOW).await;
    let seen = until_completed(&mut events, &run.turn_id).await;
    assert_eq!(completion(&seen), TurnStatus::Failed);
    assert_eq!(killer.ended(), [4242], "the agent's processes were ended");
    let rows = errors(&seen);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(
        rows[0].0.starts_with("Claude Code sent nothing"),
        "{rows:?}"
    );
    run.gate.release();
}

/// When rein may not end the agent (no process it can verify), the turn is
/// still settled, so nothing waits on it forever.
#[tokio::test]
async fn a_stall_rein_cannot_kill_still_settles() {
    let run = Stalling::start_with(FakeHarness::new().with_ignored_interrupt(), |manager| {
        assert!(
            manager
                .inner
                .force_stop_grace
                .set(Duration::from_millis(100))
                .is_ok()
        );
    })
    .await;
    let mut events = run.manager.subscribe();
    run.after(WINDOW).await;
    let seen = until_completed(&mut events, &run.turn_id).await;
    assert_eq!(completion(&seen), TurnStatus::Failed);
    assert_eq!(errors(&seen).len(), 1);
    run.gate.release();
}

/// The watchdog is a setting: off, a silent turn runs on.
#[tokio::test]
async fn the_watchdog_can_be_turned_off() {
    let run = Stalling::start(FakeHarness::new()).await;
    run.manager.set_stall_window(None);
    run.emit(retry(), |record| {
        record
            .active
            .as_ref()
            .is_some_and(|active| active.window.retry_view().is_some())
    })
    .await;
    for _ in 0..4 {
        run.after(WINDOW).await;
    }
    assert!(run.still_running().await);
    run.gate.release();
}
