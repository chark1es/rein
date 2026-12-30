//! What holds a thread's queue, and what waits behind it (ADR-251): a second
//! turn in a row that fails without working, and rein's own messages behind the
//! ones a Stop left waiting.

use super::*;

/// The waiting messages' texts, first to last.
async fn waiting(manager: &ThreadManager, thread_id: &ThreadId) -> Vec<String> {
    let page = manager.thread_queue(thread_id, 0).await.expect("queue");
    queued_texts(&page).into_iter().map(str::to_owned).collect()
}

async fn queue_held(manager: &ThreadManager, thread_id: &ThreadId) -> bool {
    manager
        .thread_summary(thread_id)
        .await
        .expect("summary")
        .turn_controls
        .expect("turn controls")
        .queue_held
}

/// A thread whose every session start fails, held at its first start with
/// `typed` queued behind the first message.
async fn failing_thread(
    typed: &[&str],
) -> (
    ThreadManager,
    broadcast::Receiver<WireEvent>,
    ThreadId,
    rein_harness::Gate,
    tempfile::TempDir,
) {
    let workspace = tempfile::tempdir().expect("tempdir");
    let (harness, gate) = FakeHarness::new().with_start_gate();
    let harness = harness.with_start_failure("not signed in");
    let host = HostId::new("host_test");
    let manager = open_test_manager(harness, host.clone()).await;
    let events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host, workspace.path(), "first"))
        .await
        .expect("create");
    for text in typed {
        manager
            .send_message(&created.thread_id, (*text).to_owned(), Vec::new())
            .await
            .expect("queue");
    }
    (manager, events, created.thread_id, gate, workspace)
}

#[tokio::test]
async fn a_second_failure_without_work_holds_the_typed_messages() {
    let (manager, mut events, thread_id, gate, _workspace) =
        failing_thread(&["a", "b", "c", "d"]).await;
    gate.release();
    // One failure moves the queue on (ADR-201); the second one stops it.
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Failed);
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Failed);
    assert_eq!(waiting(&manager, &thread_id).await, ["b", "c", "d"]);
    assert!(queue_held(&manager, &thread_id).await);

    // Send now tries again. The provider is still down, so only the message
    // the person sent is spent.
    let page = manager.thread_queue(&thread_id, 0).await.expect("queue");
    manager
        .queue_message(
            &thread_id,
            &page.queued[0].message_id,
            QueueAction::SendNow { turn_id: None },
        )
        .await
        .expect("send now");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Failed);
    assert_eq!(waiting(&manager, &thread_id).await, ["c", "d"]);
    assert!(queue_held(&manager, &thread_id).await);
    manager.shutdown().await;
}

#[tokio::test]
async fn one_failure_moves_the_queue_on() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let (harness, gate) = FakeHarness::new().with_start_gate();
    let harness = harness.with_start_failure_once("the harness could not start");
    let host = HostId::new("host_test");
    let manager = open_test_manager(harness, host.clone()).await;
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host, workspace.path(), "first"))
        .await
        .expect("create");
    for text in ["a", "b"] {
        manager
            .send_message(&created.thread_id, text.into(), Vec::new())
            .await
            .expect("queue");
    }
    gate.release();
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Failed);
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    assert!(waiting(&manager, &created.thread_id).await.is_empty());
    manager.shutdown().await;
}

/// Nobody presses Send now in a subagent's thread: its parent agent has to
/// hear that the work failed.
#[tokio::test]
async fn a_subagents_queue_is_not_held_for_failures() {
    let (manager, mut events, thread_id, gate, _workspace) = failing_thread(&["a", "b", "c"]).await;
    {
        let handle = manager.inner.handle(&thread_id).await.expect("handle");
        handle.lock().await.meta.subagent_id = Some(rein_protocol::SubagentId::new("sa_test"));
    }
    gate.release();
    for _ in 0..4 {
        assert_eq!(next_turn_status(&mut events).await, TurnStatus::Failed);
    }
    assert!(waiting(&manager, &thread_id).await.is_empty());
    manager.shutdown().await;
}

/// A thread the person stopped, with `typed` left waiting, and the prompts
/// its agent was sent.
async fn stopped_thread(
    typed: &[&str],
) -> (
    ThreadManager,
    ThreadId,
    rein_harness::SentPrompts,
    tempfile::TempDir,
) {
    let workspace = tempfile::tempdir().expect("tempdir");
    let (harness, sent) = FakeHarness::with_events(running_script())
        .with_kind(HarnessKind::Codex)
        .with_sent_prompts();
    let host = HostId::new("host_test");
    let manager = open_test_manager(harness, host.clone()).await;
    let mut events = manager.subscribe();
    let mut request = new_thread(host, workspace.path(), "first");
    request.harness = HarnessKind::Codex;
    let created = manager.create_thread(request).await.expect("create");
    wait_for_running_turn(&mut events).await;
    for text in typed {
        manager
            .send_message(&created.thread_id, (*text).to_owned(), Vec::new())
            .await
            .expect("queue");
    }
    manager.interrupt(&created.thread_id).await.expect("stop");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Interrupted);
    (manager, created.thread_id, sent, workspace)
}

async fn send_scheduled(
    manager: &ThreadManager,
    thread_id: &ThreadId,
    text: &str,
) -> AcceptedMessage {
    manager
        .send_automatic_message(thread_id, text.to_owned(), Vec::new(), None, None)
        .await
        .expect("automatic message")
}

#[tokio::test]
async fn an_automatic_message_waits_behind_the_messages_a_stop_holds() {
    let (manager, thread_id, sent, _workspace) = stopped_thread(&["one", "two"]).await;

    let first = send_scheduled(&manager, &thread_id, "nightly").await;
    assert!(first.queued_message_id.is_some(), "it waits");
    let again = send_scheduled(&manager, &thread_id, "nightly").await;
    assert_eq!(
        again.queued_message_id, first.queued_message_id,
        "a schedule's next fire does not add a second copy"
    );
    assert_eq!(
        waiting(&manager, &thread_id).await,
        ["one", "two", "nightly"]
    );
    let summary = manager.thread_summary(&thread_id).await.expect("summary");
    assert!(summary.active_turn_id.is_none(), "nothing started");
    assert_eq!(sent.get().len(), 1, "only the stopped turn's prompt");

    // Send now runs the person's message; the automatic one keeps its place.
    let page = manager.thread_queue(&thread_id, 0).await.expect("queue");
    manager
        .queue_message(
            &thread_id,
            &page.queued[0].message_id,
            QueueAction::SendNow { turn_id: None },
        )
        .await
        .expect("send now");
    assert!(
        wait_until(|| sent.get().iter().any(|text| text.contains("one"))).await,
        "the person's message runs first"
    );
    assert_eq!(waiting(&manager, &thread_id).await, ["two", "nightly"]);
    manager.shutdown().await;
}

#[tokio::test]
async fn an_automatic_message_still_runs_on_a_stopped_thread_with_nothing_waiting() {
    let (manager, thread_id, _sent, _workspace) = stopped_thread(&[]).await;
    let accepted = send_scheduled(&manager, &thread_id, "nightly").await;
    assert!(accepted.queued_message_id.is_none(), "a turn of its own");
    let summary = manager.thread_summary(&thread_id).await.expect("summary");
    assert_eq!(summary.active_turn_id, Some(accepted.turn_id));
    manager.shutdown().await;
}

/// A fresh-session run would drop the conversation the held messages belong
/// to and then wait behind them, so it is refused before it touches either.
#[tokio::test]
async fn a_fresh_session_run_is_refused_while_messages_are_held() {
    let (manager, thread_id, _sent, _workspace) = stopped_thread(&["one"]).await;
    let refused = manager
        .send_message_fresh(&thread_id, "nightly".into(), None)
        .await
        .expect_err("the queue is held");
    assert!(
        matches!(&refused, ManagerError::Conflict(message) if message.contains("paused")),
        "{refused:?}"
    );
    assert_eq!(waiting(&manager, &thread_id).await, ["one"]);
    assert!(session_is_live(&manager, &thread_id).await);
    manager.shutdown().await;
}

fn scheduled_run(task: &str, model: &str) -> ScheduledRun {
    ScheduledRun {
        provider: Some((HarnessKind::ClaudeCode, None)),
        task_id: rein_protocol::ScheduleTaskId::new(task),
        model: model.into(),
        reasoning_effort: None,
        fast: None,
    }
}

#[tokio::test]
async fn a_task_rechecks_the_agent_after_waiting_for_the_switch_gate() {
    let workspace = tempfile::tempdir().unwrap();
    let host = HostId::new("host_test");
    let (fake, prompts) = FakeHarness::new().with_sent_prompts();
    let manager = open_test_manager(fake, host.clone()).await;
    let mut events = manager.subscribe();
    let id = manager
        .create_thread(new_thread(host, workspace.path(), "first"))
        .await
        .unwrap()
        .thread_id;
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    let handle = manager.inner.handle(&id).await.unwrap();
    let gate = handle.lock().await.switch_lock.clone();
    let switching = gate.lock().await;
    let run = scheduled_run("task", "fake-model");
    let send = manager.send_scheduled_message(&id, "private prompt".into(), None, run, None);
    tokio::pin!(send);
    // Hold the switch through the first read. Change only the agent
    // before the accepting lock is reacquired.
    assert!(futures::poll!(&mut send).is_pending());
    handle.lock().await.meta.agent_id = Some("replacement".into());
    drop(switching);
    assert!(matches!(
        send.await,
        Err(ManagerError::ScheduledProviderChanged)
    ));
    assert_eq!(prompts.get().len(), 1);
    manager.shutdown().await;
}

/// A held queue keeps one run per task, with the newer prompt, and neither the
/// thread nor the messages ahead take the task's model (ADR-268).
#[tokio::test]
async fn a_held_queue_keeps_one_run_per_task() {
    let (manager, thread_id, _sent, _workspace) = stopped_thread(&["one"]).await;
    let send = async |task: &str, text: &str, model: &str| {
        let run = ScheduledRun {
            provider: Some((HarnessKind::Codex, None)),
            ..scheduled_run(task, model)
        };
        manager
            .send_scheduled_message(&thread_id, text.to_owned(), None, run, None)
            .await
            .expect("scheduled run")
            .queued_message_id
            .expect("it waits")
    };
    let first = send("sch_a", "nightly", "task-model").await;
    assert_eq!(send("sch_a", "nightly, edited", "task-model").await, first);
    assert_ne!(send("sch_b", "nightly, edited", "other").await, first);
    assert_eq!(
        waiting(&manager, &thread_id).await,
        ["one", "nightly, edited", "nightly, edited"]
    );
    let meta = manager.thread_meta(&thread_id).await.expect("meta");
    assert_ne!(meta.model, "task-model");
    assert_eq!(
        meta.queued[1].scheduled.as_ref().unwrap().model,
        "task-model"
    );
    assert_eq!(meta.queued[2].scheduled.as_ref().unwrap().model, "other");
    manager.shutdown().await;
}

#[tokio::test]
async fn a_scheduled_run_does_not_wait_behind_a_pause_or_a_question() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let manager = open_test_manager(FakeHarness::with_events(running_script()), host.clone()).await;
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host, workspace.path(), "first"))
        .await
        .expect("create");
    wait_for_running_turn(&mut events).await;
    let thread_id = created.thread_id;
    let task = rein_protocol::ScheduleTaskId::new("sch_a");
    let handle = manager.inner.handle(&thread_id).await.expect("handle");
    let working = handle.lock().await.state.agent_state;

    for (state, place) in [
        (working, ScheduledRunPlace::BehindTurn),
        (AgentState::AwaitingApproval, ScheduledRunPlace::NeedsPerson),
        (AgentState::RateLimited, ScheduledRunPlace::LimitPaused),
        (AgentState::Scheduled, ScheduledRunPlace::LimitPaused),
    ] {
        handle.lock().await.state.agent_state = state;
        assert_eq!(
            manager.scheduled_run_place(&thread_id, &task).await,
            place,
            "{state:?}"
        );
    }
    handle.lock().await.state.agent_state = working;
    manager
        .note_scheduled_turn(&thread_id, &created.turn_id, &task)
        .await;
    assert_eq!(
        manager.scheduled_run_place(&thread_id, &task).await,
        ScheduledRunPlace::OwnRun
    );
    manager.shutdown().await;
}

/// A start the journal refuses leaves the thread on the person's settings.
#[tokio::test]
async fn a_start_that_is_not_recorded_gives_the_settings_back() {
    let (manager, thread_id, _sent, _workspace) = stopped_thread(&[]).await;
    let handle = manager.inner.handle(&thread_id).await.expect("handle");
    let mut record = handle.lock().await;
    let before = ThreadSettings::of(&record.meta);
    let snapshot = record.start_snapshot();
    let mut run = scheduled_run("sch_a", "task-model");
    run.reasoning_effort = Some("high".into());
    run.fast = Some(true);
    let window = record.context_window;
    let harness = record.meta.harness;
    manager
        .inner
        .learn_context_window(harness, "task-model", 400_000);
    let learned = manager.inner.run_window(&record, Some(&run));
    record.take_run_settings(&run, learned);
    assert_eq!(record.meta.model, "task-model");
    assert_eq!(record.context_window, Some(400_000), "the meter has a size");
    assert_eq!(record.meta.reasoning_effort.as_deref(), Some("high"));
    assert!(record.meta.fast);
    record.restore_start(snapshot);
    assert_eq!(ThreadSettings::of(&record.meta), before);
    assert_eq!(record.context_window, window);
    drop(record);
    manager.shutdown().await;
}
