//! A turn never launches a harness CLI an update is replacing (ADR-227,
//! t3code #55391): its session start waits for the update, says so in the
//! thread, and starts once the update has finished. Other harnesses start as
//! usual. A launch in flight holds the update off until its process is up,
//! and every turn the startup carries waits against its own deadline.

use super::*;
use crate::harness_versions::{UpdateGate, is_update_wait_notice};

/// The next event for `thread`, skipping others.
async fn next_for(events: &mut broadcast::Receiver<WireEvent>, thread: &ThreadId) -> Event {
    loop {
        let wire = next_event(events).await;
        let mine = match &wire.event {
            Event::Error {
                thread_id: Some(id),
                ..
            } => id == thread,
            Event::TurnStarted { thread_id, .. } | Event::TurnCompleted { thread_id, .. } => {
                thread_id == thread
            }
            _ => false,
        };
        if mine {
            return wire.event;
        }
    }
}

/// Every event for `thread` that arrives within `window`.
async fn events_within(
    events: &mut broadcast::Receiver<WireEvent>,
    thread: &ThreadId,
    window: Duration,
) -> Vec<Event> {
    let mut seen = Vec::new();
    let deadline = tokio::time::Instant::now() + window;
    while let Ok(Ok(wire)) = tokio::time::timeout_at(deadline, events.recv()).await {
        let mine = match &wire.event {
            Event::Error {
                thread_id: Some(id),
                ..
            } => id == thread,
            Event::TurnStarted { thread_id, .. } | Event::TurnCompleted { thread_id, .. } => {
                thread_id == thread
            }
            _ => false,
        };
        if mine {
            seen.push(wire.event);
        }
    }
    seen
}

/// The wait notice the next events of `thread` carry.
async fn next_notice(events: &mut broadcast::Receiver<WireEvent>, thread: &ThreadId) -> String {
    loop {
        if let Event::Error {
            message, retryable, ..
        } = next_for(events, thread).await
        {
            assert!(!retryable, "a wait is not a failure");
            return message;
        }
    }
}

/// How `turn` ended.
async fn completion_of(
    events: &mut broadcast::Receiver<WireEvent>,
    thread: &ThreadId,
    turn: &TurnId,
) -> TurnStatus {
    loop {
        if let Event::TurnCompleted {
            turn_id, status, ..
        } = next_for(events, thread).await
            && &turn_id == turn
        {
            return status;
        }
    }
}

/// Polls `check` until it holds, for at most 10 s.
async fn until(check: impl Fn() -> bool) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !check() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the condition came true");
}

#[tokio::test]
async fn a_turn_waits_for_an_update_of_its_cli_while_another_harness_starts() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let (claude, claude_sessions) = FakeHarness::new().with_session_count();
    let (codex, codex_sessions) = FakeHarness::new()
        .with_kind(HarnessKind::Codex)
        .with_session_count();
    let manager = open_switch_manager(claude, codex).await;
    let gate = UpdateGate::new();
    manager.set_update_gate(gate.clone());
    let mut events = manager.subscribe();

    // Claude Code's CLI is being replaced.
    let updating = gate.close(HarnessKind::ClaudeCode);

    // A Codex thread is not held by it.
    let mut codex_thread = new_thread(host.clone(), workspace.path(), "codex");
    codex_thread.harness = HarnessKind::Codex;
    manager.create_thread(codex_thread).await.expect("codex");
    tokio::time::timeout(Duration::from_secs(10), codex_sessions.wait_for(1))
        .await
        .expect("a Codex session starts during a Claude Code update");

    // A Claude Code thread waits, and says why.
    let created = manager
        .create_thread(new_thread(host, workspace.path(), "claude"))
        .await
        .expect("claude");
    let notice = next_notice(&mut events, &created.thread_id).await;
    assert!(is_update_wait_notice(&notice), "{notice}");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        claude_sessions.get(),
        0,
        "no Claude Code process starts while its CLI is being replaced"
    );

    // The update ends: the turn starts on the new CLI and completes.
    drop(updating);
    tokio::time::timeout(Duration::from_secs(10), claude_sessions.wait_for(1))
        .await
        .expect("the session starts once the update finished");
    assert_eq!(
        completion_of(&mut events, &created.thread_id, &created.turn_id).await,
        TurnStatus::Completed
    );
    manager.shutdown().await;
}

/// A Stop settles a turn whose session is still launching, but the launch
/// itself goes on: until its process is up, an update of that CLI is held
/// off (Astra P0, WP52 r1).
#[tokio::test]
async fn a_launch_a_stop_settled_still_holds_the_update_off() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let (claude, start) = FakeHarness::new().with_start_gate();
    let manager =
        open_switch_manager(claude, FakeHarness::new().with_kind(HarnessKind::Codex)).await;
    let gate = UpdateGate::new();
    manager.set_update_gate(gate.clone());
    let mut events = manager.subscribe();

    let created = manager
        .create_thread(new_thread(host, workspace.path(), "claude"))
        .await
        .expect("claude");
    // Past the gate, and blocked inside the harness's own start.
    until(|| gate.launching(HarnessKind::ClaudeCode)).await;

    manager.interrupt(&created.thread_id).await.expect("stop");
    assert_eq!(
        completion_of(&mut events, &created.thread_id, &created.turn_id).await,
        TurnStatus::Interrupted
    );
    // No turn is active, yet the launch is still in flight: an update that
    // closes the gate now finds it and is refused (`run_update`).
    assert!(!manager.harness_busy(HarnessKind::ClaudeCode).await);
    let closing = gate.close(HarnessKind::ClaudeCode);
    assert!(
        gate.launching(HarnessKind::ClaudeCode),
        "the update sees the launch and is refused"
    );
    drop(closing);

    // The launch ends; only then may an update run.
    start.release();
    until(|| !gate.launching(HarnessKind::ClaudeCode)).await;
    manager.shutdown().await;
}

/// A Stop while a turn waits for an update ends the turn and releases the
/// startup: nothing launches when the update ends, and the next message
/// starts its own session.
#[tokio::test]
async fn a_stop_while_waiting_for_an_update_releases_the_startup() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let (claude, sessions) = FakeHarness::new().with_session_count();
    let manager =
        open_switch_manager(claude, FakeHarness::new().with_kind(HarnessKind::Codex)).await;
    let gate = UpdateGate::new();
    manager.set_update_gate(gate.clone());
    let mut events = manager.subscribe();
    let updating = gate.close(HarnessKind::ClaudeCode);

    let created = manager
        .create_thread(new_thread(host, workspace.path(), "claude"))
        .await
        .expect("claude");
    next_notice(&mut events, &created.thread_id).await;
    manager.interrupt(&created.thread_id).await.expect("stop");
    assert_eq!(
        completion_of(&mut events, &created.thread_id, &created.turn_id).await,
        TurnStatus::Interrupted
    );
    // The startup lets go within a wait slice, holding no launch.
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(!gate.launching(HarnessKind::ClaudeCode));
    drop(updating);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(sessions.get(), 0, "a stopped turn launches nothing");

    let next = manager
        .send_message(&created.thread_id, "again".into(), Vec::new())
        .await
        .expect("send");
    tokio::time::timeout(Duration::from_secs(10), sessions.wait_for(1))
        .await
        .expect("the next message starts a session");
    assert!(next.queued_message_id.is_none(), "a turn of its own");
    assert_eq!(
        completion_of(&mut events, &created.thread_id, &next.turn_id).await,
        TurnStatus::Completed
    );
    manager.shutdown().await;
}

/// An update that outlasts the wait limit fails the waiting turn, retryable,
/// and the queue moves on to the next message (Opus P2, WP52 r1).
#[tokio::test]
async fn a_wait_past_the_limit_fails_the_turn_retryable_and_the_queue_moves_on() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let manager = open_switch_manager(
        FakeHarness::new(),
        FakeHarness::new().with_kind(HarnessKind::Codex),
    )
    .await;
    let gate = UpdateGate::new();
    manager.set_update_gate(gate.clone());
    manager.set_update_wait_limit(Duration::from_millis(400));
    let mut events = manager.subscribe();
    let updating = gate.close(HarnessKind::ClaudeCode);

    let created = manager
        .create_thread(new_thread(host, workspace.path(), "first"))
        .await
        .expect("claude");
    next_notice(&mut events, &created.thread_id).await;
    let queued = manager
        .send_message(&created.thread_id, "second".into(), Vec::new())
        .await
        .expect("queue");
    assert!(queued.queued_message_id.is_some(), "queued behind the wait");

    // The first turn fails at the limit, retryable.
    let mut failure = None;
    let first_status = loop {
        match next_for(&mut events, &created.thread_id).await {
            Event::Error {
                message,
                hint,
                retryable,
                ..
            } if !is_update_wait_notice(&message) => failure = Some((message, hint, retryable)),
            Event::TurnCompleted {
                turn_id, status, ..
            } if turn_id == created.turn_id => break status,
            _ => {}
        }
    };
    assert_eq!(first_status, TurnStatus::Failed);
    let (message, hint, retryable) = failure.expect("the turn says why");
    assert!(
        message.contains("update on this computer is still running"),
        "{message}"
    );
    assert!(hint.is_some_and(|hint| hint.contains("once the update finishes")));
    assert!(retryable);

    // The queued message starts its own turn, which waits too, and runs once
    // the update ends.
    let second = loop {
        if let Event::TurnStarted { turn_id, .. } = next_for(&mut events, &created.thread_id).await
            && turn_id != created.turn_id
        {
            break turn_id;
        }
    };
    drop(updating);
    assert_eq!(
        completion_of(&mut events, &created.thread_id, &second).await,
        TurnStatus::Completed
    );
    manager.shutdown().await;
}

/// A turn promoted into a startup that is already waiting (a promotion keeps
/// the generation) gets its own wait notice and its own full deadline, not
/// what is left of the turn before it (Astra P1, WP52 r1).
#[tokio::test]
async fn a_promoted_turn_gets_its_own_update_wait() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let manager = open_switch_manager(
        FakeHarness::new(),
        FakeHarness::new().with_kind(HarnessKind::Codex),
    )
    .await;
    let gate = UpdateGate::new();
    manager.set_update_gate(gate.clone());
    let limit = Duration::from_millis(1500);
    manager.set_update_wait_limit(limit);
    let mut events = manager.subscribe();
    let updating = gate.close(HarnessKind::ClaudeCode);

    let created = manager
        .create_thread(new_thread(host, workspace.path(), "first"))
        .await
        .expect("claude");
    let waiting_since = tokio::time::Instant::now();
    next_notice(&mut events, &created.thread_id).await;
    manager
        .send_message(&created.thread_id, "second".into(), Vec::new())
        .await
        .expect("queue");

    // Near the first turn's limit, it ends and the next message is promoted
    // into the same startup.
    tokio::time::sleep_until(waiting_since + Duration::from_millis(1000)).await;
    let handle = manager
        .inner
        .handle(&created.thread_id)
        .await
        .expect("handle");
    let generation = handle.lock().await.session.generation();
    assert!(
        manager
            .inner
            .settle_turn(
                &handle,
                &created.turn_id,
                TurnEnd::new(TurnStatus::Interrupted, Usage::default()),
            )
            .await
    );
    let mut promoted = None;
    let mut noticed = false;
    while promoted.is_none() || !noticed {
        match next_for(&mut events, &created.thread_id).await {
            Event::TurnStarted { turn_id, .. } if turn_id != created.turn_id => {
                promoted = Some(turn_id);
            }
            Event::Error { message, .. } if is_update_wait_notice(&message) => noticed = true,
            _ => {}
        }
    }
    let promoted = promoted.expect("promoted");
    assert_eq!(
        handle.lock().await.session.generation(),
        generation,
        "the same startup carries the promoted turn"
    );

    // Past the first turn's deadline, the promoted turn still waits.
    let seen = events_within(
        &mut events,
        &created.thread_id,
        (waiting_since + limit + Duration::from_millis(400))
            .saturating_duration_since(tokio::time::Instant::now()),
    )
    .await;
    assert!(
        !seen.iter().any(
            |event| matches!(event, Event::TurnCompleted { turn_id, .. } if turn_id == &promoted)
        ),
        "the promoted turn did not inherit the first turn's deadline: {seen:?}"
    );

    drop(updating);
    assert_eq!(
        completion_of(&mut events, &created.thread_id, &promoted).await,
        TurnStatus::Completed
    );
    manager.shutdown().await;
}
