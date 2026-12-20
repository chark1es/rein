//! A session that dies, is detached or panics leaves nothing open behind it
//! (ADR-196): its approvals and questions are resolved, its tool calls are
//! closed, and the turn it was running settles.

use super::*;

pub(super) fn running_tool(id: &str, started_at: DateTime<Utc>) -> rein_protocol::ToolCall {
    rein_protocol::ToolCall {
        tool_call_id: id.into(),
        name: "Bash".into(),
        status: ToolCallStatus::Running,
        summary: "sleep 90".into(),
        input: Some(serde_json::json!({"command": "sleep 90"})),
        output: None,
        started_at,
        completed_at: None,
        stats: None,
        is_command: Some(true),
        mcp_app: None,
    }
}

pub(super) fn approval(provider_id: &str, kind: ApprovalKind) -> HarnessEvent {
    HarnessEvent::ApprovalRequested {
        approval_id: provider_id.into(),
        kind,
        prompt: "run the tests?".into(),
        options: Vec::new(),
        native_subagent: None,
        questions: Vec::new(),
    }
}

/// A turn whose prompt reached the fake session and that stays running.
pub(super) async fn running_thread(
    harness: FakeHarness,
) -> (
    ThreadManager,
    broadcast::Receiver<WireEvent>,
    ThreadId,
    TurnId,
    ThreadHandle,
    (tempfile::TempDir, rein_harness::SendCount),
) {
    let workspace = tempfile::tempdir().expect("tempdir");
    let kind = rein_harness::Harness::kind(&harness);
    let (harness, sends) = harness.with_send_count();
    let host = HostId::new("host_test");
    let manager = open_test_manager(harness, host.clone()).await;
    let events = manager.subscribe();
    let mut request = new_thread(host, workspace.path(), "first");
    request.harness = kind;
    if kind == HarnessKind::Acp {
        request.agent_id = Some("test-acp".into());
    }
    let created = manager.create_thread(request).await.expect("create");
    tokio::time::timeout(Duration::from_secs(10), sends.wait_for(1))
        .await
        .expect("the prompt reached the session");
    let handle = manager
        .inner
        .handle(&created.thread_id)
        .await
        .expect("handle");
    let turn_id = handle
        .lock()
        .await
        .active
        .as_ref()
        .map(|active| active.turn_id.clone())
        .expect("the first turn runs");
    (
        manager,
        events,
        created.thread_id,
        turn_id,
        handle,
        (workspace, sends),
    )
}

/// Every event up to and including the named turn's completion.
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

async fn wait_for_tool(handle: &ThreadHandle, tool_call_id: &str) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if handle
                .lock()
                .await
                .active
                .as_ref()
                .is_some_and(|active| active.tools.contains_key(tool_call_id))
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the tool call was recorded");
}

/// The agent dies mid-turn with an approval up and a command running. The
/// approval can never be answered and the command will never report: both
/// must end with the turn, in the same append, before its completion.
#[tokio::test]
async fn a_dead_session_resolves_its_approval_and_closes_its_running_tool() {
    let (harness, injector) = FakeHarness::with_events(Vec::new()).with_event_injector();
    let (manager, mut events, thread_id, turn_id, handle, _workspace) =
        running_thread(harness).await;

    injector.emit(HarnessEvent::ToolCall {
        tool_call: running_tool("tool-1", Utc::now()),
    });
    wait_for_tool(&handle, "tool-1").await;
    injector.emit(approval("approval-1", ApprovalKind::Command));
    let cue = approval_cue(&handle, "approval-1").await;

    // The agent is killed: the adapter reports the exit, then the turn's
    // trailing failed completion, as a real one does.
    injector.close_transport();
    injector.emit(HarnessEvent::TransportClosed {
        message: "claude exited (signal: 9)".into(),
        retryable: false,
        kind: TransportCloseKind::Exit,
        reset_at: None,
    });
    injector.emit(HarnessEvent::TurnCompleted {
        status: TurnStatus::Failed,
        usage: Usage::default(),
    });
    let seen = until_completed(&mut events, &turn_id).await;

    let resolved = seen.iter().position(
        |event| matches!(event, Event::ApprovalResolved { approval_id, .. } if approval_id == &cue),
    );
    let closed = seen.iter().position(|event| {
        matches!(
            event,
            Event::ToolCall { tool_call, turn_id: owner, .. }
                if tool_call.tool_call_id == "tool-1"
                    && owner == &turn_id
                    && tool_call.status == ToolCallStatus::Failed
                    && tool_call.completed_at.is_some()
                    && tool_call.name == "Bash"
                    && tool_call.summary == "sleep 90"
        )
    });
    let completed = seen.len() - 1;
    assert!(
        resolved.is_some_and(|at| at < completed),
        "the dead session's approval was resolved before the turn ended: {seen:?}"
    );
    assert!(
        closed.is_some_and(|at| at < completed),
        "the running tool was closed before the turn ended: {seen:?}"
    );
    {
        let record = handle.lock().await;
        assert!(
            record.pending_approvals.is_empty(),
            "no approval of the dead session is left to block rewind or the reaper"
        );
        assert!(record.active.is_none(), "the turn settled");
    }
    // The journal agrees: a reload shows the approval answered and the tool
    // stopped, not a cue and a spinner.
    let wire = manager
        .inner
        .journal
        .read_wire_since(&thread_id, 0)
        .await
        .expect("wire rows");
    assert!(wire.iter().any(|row| matches!(
        &row.event,
        Event::ApprovalResolved { approval_id, .. } if approval_id == &cue
    )));
    let last_tool = wire
        .iter()
        .rev()
        .find_map(|row| match &row.event {
            Event::ToolCall { tool_call, .. } if tool_call.tool_call_id == "tool-1" => {
                Some(tool_call.status)
            }
            _ => None,
        })
        .expect("the tool row");
    assert_eq!(last_tool, ToolCallStatus::Failed);
    manager.shutdown().await;
}

#[tokio::test]
async fn a_stopped_tool_keeps_the_mask_from_its_running_report() {
    let (harness, injector) = FakeHarness::with_events(Vec::new()).with_event_injector();
    let (manager, mut events, thread_id, turn_id, handle, _workspace) =
        running_thread(harness).await;
    manager.set_redactor(Arc::new(crate::mcp_server::Redactor::new()));
    let secret = ["tool", &"Q7w".repeat(9)].concat();
    let later = ["later", &"V9k".repeat(9)].concat();
    let hold = |text: &str| {
        rein_mcp::references::live_values()
            .hold(vec![zeroize::Zeroizing::new(text.to_owned())])
            .expect("held")
    };
    let held = hold(&secret);
    let mut tool_call = running_tool("masked", Utc::now());
    tool_call.input = Some(serde_json::json!({"command": secret}));
    tool_call.output = Some(format!("{secret} {later}"));
    injector.emit(HarnessEvent::ToolCall { tool_call });
    wait_for_tool(&handle, "masked").await;
    drop(held);
    let _next = hold(&later);
    injector.emit(HarnessEvent::TurnCompleted {
        status: TurnStatus::Failed,
        usage: Usage::default(),
    });
    let live = until_completed(&mut events, &turn_id).await;
    let replay = manager
        .inner
        .journal
        .read_wire_since(&thread_id, 0)
        .await
        .expect("replay");
    let replay: Vec<_> = replay.into_iter().map(|row| row.event).collect();
    for rows in [&live, &replay] {
        let mut statuses = Vec::new();
        for event in rows {
            if let Event::ToolCall { tool_call, .. } = event {
                let text = serde_json::to_string(tool_call).expect("tool");
                assert!(!text.contains(&secret));
                assert_eq!(
                    text.contains(&later),
                    tool_call.status == ToolCallStatus::Running
                );
                statuses.push(tool_call.status);
            }
        }
        assert_eq!(statuses, [ToolCallStatus::Running, ToolCallStatus::Failed]);
    }
    manager.shutdown().await;
}

/// A session detached under a running turn (a restart or a retirement takes
/// it) takes its approvals with it: nothing it raised can be answered any
/// more, so nothing it raised may keep the thread waiting.
#[tokio::test]
async fn a_detached_session_drops_its_approvals_on_the_next_append() {
    let (harness, injector) = FakeHarness::with_events(Vec::new()).with_event_injector();
    let (manager, mut events, thread_id, _turn_id, handle, _workspace) =
        running_thread(harness).await;
    injector.emit(approval("question-1", ApprovalKind::Question));
    let cue = approval_cue(&handle, "question-1").await;

    assert!(manager.detach_session_for_test(&thread_id).await);
    assert!(
        handle.lock().await.pending_approvals.is_empty(),
        "the detached session's question is no longer pending"
    );
    // The next append on the thread carries the resolution.
    manager
        .rename_thread(&thread_id, "renamed")
        .await
        .expect("rename");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut resolved = false;
    while let Ok(Ok(wire)) = tokio::time::timeout_at(deadline, events.recv()).await {
        if matches!(&wire.event, Event::ApprovalResolved { approval_id, .. } if approval_id == &cue)
        {
            resolved = true;
            break;
        }
    }
    assert!(resolved, "the clients were told the question is gone");
    manager.shutdown().await;
}

enum IdleExit {
    Restart,
    StreamEnd,
    Panic,
}

#[tokio::test]
async fn restarting_an_idle_session_resolves_its_background_approval_immediately() {
    check_idle_exit(IdleExit::Restart).await;
}

#[tokio::test]
async fn an_idle_stream_end_resolves_its_background_approval() {
    check_idle_exit(IdleExit::StreamEnd).await;
}

#[tokio::test]
async fn an_idle_pump_panic_resolves_its_background_approval() {
    check_idle_exit(IdleExit::Panic).await;
}

async fn check_idle_exit(exit: IdleExit) {
    let (harness, injector) = FakeHarness::with_events(Vec::new()).with_event_injector();
    let (harness, stream_end) = harness.with_stream_end_gate();
    let (manager, mut events, thread_id, turn_id, handle, _workspace) =
        running_thread(harness).await;
    injector.emit(HarnessEvent::ApprovalRequested {
        approval_id: "background".into(),
        kind: ApprovalKind::Command,
        prompt: "run the tests?".into(),
        options: Vec::new(),
        native_subagent: Some("task-1".into()),
        questions: Vec::new(),
    });
    let cue = approval_cue(&handle, "background").await;
    injector.emit(HarnessEvent::TurnCompleted {
        status: TurnStatus::Completed,
        usage: Usage::default(),
    });
    until_completed(&mut events, &turn_id).await;
    assert!(handle.lock().await.pending_approvals.contains_key(&cue));
    match exit {
        IdleExit::Restart => {
            let restarted = manager.restart_sessions(&[HarnessKind::ClaudeCode]).await;
            assert_eq!(
                restarted.restarted.as_slice(),
                std::slice::from_ref(&thread_id)
            );
        }
        IdleExit::StreamEnd => stream_end.release(),
        IdleExit::Panic => injector.emit(HarnessEvent::TextDelta {
            text: guarded::TEST_PANIC_MARKER.into(),
        }),
    }
    // No subsequent switch or rename to publish a stranded resolution.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if matches!(next_event(&mut events).await.event,
                Event::ApprovalResolved { approval_id, .. } if approval_id == cue)
            {
                break;
            }
        }
    })
    .await
    .expect("the idle session resolved its approval");
    assert!(handle.lock().await.pending_approvals.is_empty());
    let replay = manager
        .inner
        .journal
        .read_wire_since(&thread_id, 0)
        .await
        .expect("replay");
    assert!(replay.iter().any(|row| matches!(
        &row.event, Event::ApprovalResolved { approval_id, .. } if approval_id == &cue
    )));
    manager.shutdown().await;
}

/// Even if the detach's own append fails, a quiet thread needs no
/// further user action to clear the card.
#[tokio::test]
async fn a_tick_retries_a_detached_sessions_failed_resolution() {
    let (harness, injector) = FakeHarness::with_events(Vec::new()).with_event_injector();
    let (manager, mut events, _thread_id, turn_id, handle, _workspace) =
        running_thread(harness).await;
    injector.emit(HarnessEvent::TurnCompleted {
        status: TurnStatus::Completed,
        usage: Usage::default(),
    });
    until_completed(&mut events, &turn_id).await;
    injector.emit(approval("retry", ApprovalKind::Question));
    let cue = approval_cue(&handle, "retry").await;
    manager.fail_next_append("temporary failure");
    manager.restart_sessions(&[HarnessKind::ClaudeCode]).await;
    assert_eq!(handle.lock().await.dropped_approvals.len(), 1);
    manager.inner.tick().await;
    assert!(handle.lock().await.dropped_approvals.is_empty());
    assert!(
        std::iter::from_fn(|| events.try_recv().ok()).any(|row| matches!(
            row.event, Event::ApprovalResolved { approval_id, .. } if approval_id == cue
        ))
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn an_answer_in_flight_cannot_restore_a_dead_sessions_approval() {
    let (harness, injector) = FakeHarness::with_events(Vec::new()).with_event_injector();
    let (manager, mut events, thread_id, turn_id, handle, _workspace) =
        running_thread(harness).await;
    injector.emit(approval("in-flight", ApprovalKind::Question));
    let cue = approval_cue(&handle, "in-flight").await;
    let pause = Arc::new(ApprovalPause::default());
    *manager.inner.approval_pause.lock().expect("pause") = Some(Arc::clone(&pause));
    let answer = manager.respond_approval(&thread_id, &cue, ApprovalDecision::Approve, None, None);
    let die = async {
        pause.removed.notified().await;
        injector.close_transport();
        injector.emit(HarnessEvent::TurnCompleted {
            status: TurnStatus::Failed,
            usage: Usage::default(),
        });
        until_completed(&mut events, &turn_id).await;
        assert!(matches!(handle.lock().await.session, SessionSlot::None));
        pause.resume.notify_one();
    };
    let (result, ()) =
        tokio::time::timeout(Duration::from_secs(15), async { tokio::join!(answer, die) })
            .await
            .expect("the answer finished after session death");
    assert!(matches!(result, Err(ManagerError::Refused { .. })));
    assert!(handle.lock().await.pending_approvals.is_empty());
    assert!(
        std::iter::from_fn(|| events.try_recv().ok()).any(|row| matches!(
            row.event, Event::ApprovalResolved { approval_id, .. } if approval_id == cue
        ))
    );
    manager.shutdown().await;
}

/// A turn that settles while its own approval is still up (the provider
/// failed the turn without withdrawing it) takes the approval with it, even
/// though the session lives on.
#[tokio::test]
async fn a_settled_turn_resolves_its_own_open_approval() {
    let (harness, injector) = FakeHarness::with_events(Vec::new()).with_event_injector();
    let (manager, mut events, _thread_id, turn_id, handle, _workspace) =
        running_thread(harness).await;
    injector.emit(approval("approval-2", ApprovalKind::FileChange));
    let cue = approval_cue(&handle, "approval-2").await;
    injector.emit(HarnessEvent::TurnCompleted {
        status: TurnStatus::Failed,
        usage: Usage::default(),
    });
    let seen = until_completed(&mut events, &turn_id).await;
    assert!(
        seen.iter().any(|event| matches!(
            event,
            Event::ApprovalResolved { approval_id, .. } if approval_id == &cue
        )),
        "the settled turn's approval was resolved: {seen:?}"
    );
    assert!(handle.lock().await.pending_approvals.is_empty());
    manager.shutdown().await;
}

#[tokio::test]
async fn settlement_cancels_only_the_current_acp_permission_request() {
    for kind in [HarnessKind::Acp, HarnessKind::Antigravity] {
        let (harness, injector) = FakeHarness::with_events(Vec::new())
            .with_kind(kind)
            .with_instance("test-acp")
            .with_event_injector();
        let (harness, answers) = harness.with_approval_answers();
        let (manager, mut events, _thread_id, turn_id, handle, _workspace) =
            running_thread(harness).await;
        injector.emit(HarnessEvent::ApprovalRequested {
            approval_id: "permission".into(),
            kind: ApprovalKind::Command,
            prompt: "run the tests?".into(),
            options: ["reject_always", "reject_once"]
                .into_iter()
                .map(|id| rein_protocol::ApprovalOption {
                    id: id.into(),
                    label: id.into(),
                    decision: Some(ApprovalDecision::Deny),
                })
                .collect(),
            native_subagent: None,
            questions: Vec::new(),
        });
        approval_cue(&handle, "permission").await;
        injector.emit(HarnessEvent::TurnCompleted {
            status: TurnStatus::Failed,
            usage: Usage::default(),
        });
        until_completed(&mut events, &turn_id).await;
        tokio::time::timeout(Duration::from_secs(5), async {
            while answers.get().is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the session received a response");
        assert_eq!(
            answers.get(),
            [("permission".into(), ApprovalDecision::Cancel, None)]
        );
        manager.shutdown().await;
    }
}

/// A Claude background subagent (ADR-155) asks over stdio while the main
/// turn runs, so its hand is stamped with the main turn. The main turn then
/// completes while the subagent keeps running and waiting: its hand must stay
/// up and answerable. The main agent's own open request ends with the turn,
/// and the live session is refused it instead of being left blocked.
#[tokio::test]
async fn a_subagent_approval_outlives_the_main_turn_and_can_still_be_answered() {
    let (harness, injector) = FakeHarness::with_events(Vec::new()).with_event_injector();
    let (harness, answers) = harness.with_approval_answers();
    let (manager, mut events, thread_id, turn_id, handle, _workspace) =
        running_thread(harness).await;
    injector.emit(approval("approval-main", ApprovalKind::Command));
    injector.emit(HarnessEvent::ApprovalRequested {
        approval_id: "approval-sub".into(),
        kind: ApprovalKind::Command,
        prompt: "run the tests?".into(),
        options: Vec::new(),
        native_subagent: Some("task-1".into()),
        questions: Vec::new(),
    });
    let main_cue = approval_cue(&handle, "approval-main").await;
    let sub_cue = approval_cue(&handle, "approval-sub").await;
    injector.emit(HarnessEvent::TurnCompleted {
        status: TurnStatus::Completed,
        usage: Usage::default(),
    });
    let seen = until_completed(&mut events, &turn_id).await;
    let resolved: Vec<&String> = seen
        .iter()
        .filter_map(|event| match event {
            Event::ApprovalResolved { approval_id, .. } => Some(approval_id),
            _ => None,
        })
        .collect();
    assert_eq!(
        resolved,
        vec![&main_cue],
        "only the main agent's hand came down"
    );
    {
        let record = handle.lock().await;
        assert!(!record.pending_approvals.contains_key(&main_cue));
        assert!(record.pending_approvals.contains_key(&sub_cue));
    }

    manager
        .respond_approval(&thread_id, &sub_cue, ApprovalDecision::Approve, None, None)
        .await
        .expect("the subagent's hand is still answerable");
    assert!(handle.lock().await.pending_approvals.is_empty());

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let seen = answers.get();
            if seen.len() >= 2 {
                assert!(seen.contains(&("approval-main".into(), ApprovalDecision::Deny, None)));
                assert!(seen.contains(&("approval-sub".into(), ApprovalDecision::Approve, None)));
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("both answers reached the session");
    manager.shutdown().await;
}

/// An update for a tool the settlement already closed is late: it must not
/// put a running card back on a turn that has ended.
#[tokio::test]
async fn a_late_update_does_not_reopen_a_tool_the_settlement_closed() {
    let (harness, injector) = FakeHarness::with_events(Vec::new()).with_event_injector();
    let (manager, mut events, thread_id, turn_id, handle, (_workspace, sends)) =
        running_thread(harness).await;
    let started_at = Utc::now();
    injector.emit(HarnessEvent::ToolCall {
        tool_call: running_tool("tool-late", started_at),
    });
    wait_for_tool(&handle, "tool-late").await;
    injector.emit(HarnessEvent::TurnCompleted {
        status: TurnStatus::Completed,
        usage: Usage::default(),
    });
    let seen = until_completed(&mut events, &turn_id).await;
    assert!(seen.iter().any(|event| matches!(
        event,
        Event::ToolCall { tool_call, .. }
            if tool_call.tool_call_id == "tool-late" && tool_call.status == ToolCallStatus::Failed
    )));
    // The same session reports the call again, still running, and then the
    // next turn's own call: the pump reads them in that order, so seeing the
    // second proves it already handled the first.
    injector.emit(HarnessEvent::ToolCall {
        tool_call: running_tool("tool-late", started_at),
    });
    manager
        .send_message(&thread_id, "second".into(), Vec::new())
        .await
        .expect("send");
    // The next turn's output counts only once its prompt is on the wire.
    tokio::time::timeout(Duration::from_secs(10), sends.wait_for(2))
        .await
        .expect("the second prompt reached the session");
    injector.emit(HarnessEvent::ToolCall {
        tool_call: running_tool("tool-next", Utc::now()),
    });
    loop {
        let wire = tokio::time::timeout(Duration::from_secs(10), next_event(&mut events))
            .await
            .expect("the next turn's tool arrived");
        if let Event::ToolCall { tool_call, .. } = &wire.event {
            assert_ne!(
                tool_call.tool_call_id, "tool-late",
                "a late update reopened the closed tool"
            );
            if tool_call.tool_call_id == "tool-next" {
                break;
            }
        }
    }
    manager.shutdown().await;
}

/// A pump that panics used to end only its own task: the turn stayed active,
/// the slot stayed live, and every Send queued behind a turn nothing would
/// finish. The guard ends the turn as failed and frees the slot, so the next
/// Send starts a fresh session.
#[tokio::test]
async fn a_panic_in_the_pump_fails_the_turn_and_the_next_send_starts_fresh() {
    let (harness, injector) = FakeHarness::with_events(Vec::new()).with_event_injector();
    let (harness, sessions) = harness.with_session_count();
    let (manager, mut events, thread_id, turn_id, handle, _workspace) =
        running_thread(harness).await;
    injector.emit(HarnessEvent::ToolCall {
        tool_call: running_tool("tool-p", Utc::now()),
    });
    wait_for_tool(&handle, "tool-p").await;
    injector.emit(HarnessEvent::TextDelta {
        text: guarded::TEST_PANIC_MARKER.into(),
    });
    let seen = until_completed(&mut events, &turn_id).await;
    assert!(
        matches!(
            seen.last(),
            Some(Event::TurnCompleted {
                status: TurnStatus::Failed,
                ..
            })
        ),
        "the turn failed: {seen:?}"
    );
    assert!(
        seen.iter().any(|event| matches!(
            event,
            Event::Error { message, retryable: true, .. } if message == guarded::PANIC_MESSAGE
        )),
        "the person is told to send again: {seen:?}"
    );
    assert!(
        seen.iter().any(|event| matches!(
            event,
            Event::ToolCall { tool_call, .. }
                if tool_call.tool_call_id == "tool-p" && tool_call.status == ToolCallStatus::Failed
        )),
        "the panicked turn's running tool was stopped: {seen:?}"
    );
    {
        let record = handle.lock().await;
        assert!(record.active.is_none(), "no turn is left running");
        assert!(
            matches!(record.session, SessionSlot::None),
            "the panicked session left the slot"
        );
    }
    assert_eq!(sessions.get(), 1);

    let next = manager
        .send_message(&thread_id, "again".into(), Vec::new())
        .await
        .expect("send");
    assert_ne!(next.turn_id, turn_id);
    tokio::time::timeout(Duration::from_secs(10), async {
        while sessions.get() < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the next Send started a fresh session");
    assert!(
        handle
            .lock()
            .await
            .active
            .as_ref()
            .is_some_and(|active| active.turn_id == next.turn_id),
        "the new turn runs"
    );
    manager.shutdown().await;
}

/// A daemon that died under a turn left its running tool calls in the
/// journal as running. The restart that ends the turn stops them too, before
/// the turn's completion, so a reload never shows a spinner for good.
#[tokio::test]
async fn a_restart_stops_the_tool_calls_its_cut_short_turn_left_running() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let host = HostId::new("host_test");
    let script = vec![
        HarnessEvent::TextDelta {
            text: "working".into(),
        },
        HarnessEvent::ToolCall {
            tool_call: running_tool("tool-r", Utc::now()),
        },
    ];
    let first = open_test_manager_with_journal(
        FakeHarness::with_events(script),
        host.clone(),
        Arc::clone(&journal),
    )
    .await;
    let mut events = first.subscribe();
    let created = first
        .create_thread(new_thread(host.clone(), workspace.path(), "build it"))
        .await
        .expect("create");
    loop {
        let wire = tokio::time::timeout(Duration::from_secs(10), next_event(&mut events))
            .await
            .expect("the tool started");
        if matches!(&wire.event, Event::ToolCall { tool_call, .. } if tool_call.tool_call_id == "tool-r")
        {
            break;
        }
    }
    // A crash: nothing settles the turn.
    drop(first);

    let second =
        open_test_manager_with_journal(FakeHarness::new(), host, Arc::clone(&journal)).await;
    let wire = journal
        .read_wire_since(&created.thread_id, 0)
        .await
        .expect("wire rows");
    let stopped = wire.iter().position(|row| {
        matches!(
            &row.event,
            Event::ToolCall { tool_call, turn_id, .. }
                if tool_call.tool_call_id == "tool-r"
                    && turn_id == &created.turn_id
                    && tool_call.status == ToolCallStatus::Failed
        )
    });
    let completed = wire.iter().position(|row| {
        matches!(
            &row.event,
            Event::TurnCompleted { turn_id, .. } if turn_id == &created.turn_id
        )
    });
    assert!(
        stopped.is_some() && completed.is_some() && stopped < completed,
        "the restart stopped the tool before ending its turn"
    );
    second.shutdown().await;
}

/// The two rewind-fallback notices hold the publish lane like every other
/// append: one appended while another append waits to publish is not
/// broadcast ahead of it.
#[tokio::test]
async fn every_publish_holds_the_publish_lane() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host, workspace.path(), "first"))
        .await
        .expect("create");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    // Hold the lane the way an append waiting on its commit does.
    let lane = manager.inner.emit_lock.clone().lock_owned().await;
    let inner = Arc::clone(&manager.inner);
    let thread_id = created.thread_id.clone();
    let mut notice = tokio::spawn(async move {
        inner.publish_rewind_fallback(&thread_id).await;
    });
    assert!(
        tokio::time::timeout(Duration::from_millis(200), &mut notice)
            .await
            .is_err(),
        "the notice waited for the lane"
    );
    drop(lane);
    notice.await.expect("the notice task");
    manager.shutdown().await;
}
