//! ADR-151 on a real manager: a secret card belongs to the turn MCP admitted
//! its call under, its values are scoped to the family root at any depth,
//! and each card raises and lowers "Needs input" on its own, on the asking
//! thread and on a parent that shows a subagent's card, across a restart too.

use super::*;
use rein_core::lifecycle::Phase;
use rein_protocol::AgentState;

use crate::secret_requests::{Answered, SecretRequests};

/// A thread whose first turn runs until `gate` opens, under `parent`.
async fn running(
    manager: &ThreadManager,
    host: &HostId,
    workspace: &std::path::Path,
    parent: Option<&ThreadId>,
) -> ThreadId {
    let mut request = new_thread(host.clone(), workspace, "needs a token");
    request.parent_thread_id = parent.cloned();
    let created = manager.create_thread(request).await.expect("create");
    let thread_id = created.thread_id;
    let started = std::time::Instant::now();
    while !manager.turn_in_flight(&thread_id).await {
        assert!(started.elapsed() < Duration::from_secs(10), "no turn ran");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    thread_id
}

/// Until the session of `thread_id` sends text.
async fn streams(events: &mut broadcast::Receiver<WireEvent>, thread_id: &ThreadId) {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let wire = events.recv().await.expect("event");
            if matches!(&wire.event, Event::MessageDelta { .. }) && &wire.thread_id == thread_id {
                return;
            }
        }
    })
    .await
    .expect("the session streamed");
}

fn card(id: &str) -> rein_protocol::SecretRequest {
    let now = Utc::now();
    rein_protocol::SecretRequest {
        request_id: id.into(),
        label: "Deploy token".into(),
        reason: "The deploy needs it.".into(),
        url: None,
        fields: vec![rein_protocol::SecretRequestField {
            name: "value".into(),
            label: "Deploy token".into(),
            placeholder: None,
            secret: true,
        }],
        delivery: rein_protocol::SecretDelivery::File,
        created_at: now,
        expires_at: now + chrono::TimeDelta::minutes(10),
        asked_in: None,
    }
}

async fn turn_of(manager: &ThreadManager, thread_id: &ThreadId) -> TurnId {
    manager
        .active_turn_admission(thread_id)
        .await
        .expect("a running turn")
        .0
}

/// Opens card `id` in `thread_id`'s running turn.
async fn open(
    manager: &ThreadManager,
    service: &SecretRequests,
    thread_id: &ThreadId,
    id: &str,
) -> tokio::sync::oneshot::Receiver<Answered> {
    let turn = turn_of(manager, thread_id).await;
    match manager
        .open_secret_request(thread_id, Some(&turn), service, None, card(id))
        .await
        .expect("open")
    {
        OpenedSecret::Opened { answer, .. } => answer,
        _ => panic!("the card did not open"),
    }
}

async fn state_of(manager: &ThreadManager, thread_id: &ThreadId) -> ThreadState {
    manager
        .inner
        .handle(thread_id)
        .await
        .expect("thread")
        .lock()
        .await
        .state
        .clone()
}

/// Ends `thread_id`'s turn as a harness would, without touching its cards.
async fn end_turn(manager: &ThreadManager, thread_id: &ThreadId) {
    let handle = manager.inner.handle(thread_id).await.expect("thread");
    let mut record = handle.lock().await;
    let turn_id = record.turn_id_for_event();
    let now = manager.now();
    manager
        .inner
        .emit(
            &mut record,
            vec![ThreadEvent::TurnCompleted {
                status: TurnStatus::Completed,
                at: now,
            }],
            vec![Event::TurnCompleted {
                thread_id: thread_id.clone(),
                turn_id,
                usage: Usage::default(),
                status: TurnStatus::Completed,
                changes: None,
                goal_continues: false,
            }],
        )
        .await
        .expect("end the turn");
}

/// GPT P1: a call admitted under one turn opens nothing once that turn is
/// not the one running, even though a turn is running.
#[tokio::test]
async fn a_call_from_an_ended_turn_opens_no_card_in_the_next_one() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let (harness, gate) = FakeHarness::new().with_completion_gate();
    let manager = open_test_manager(harness, host.clone()).await;
    let data = tempfile::tempdir().expect("data");
    let service = SecretRequests::open(data.path()).expect("service");
    let thread_id = running(&manager, &host, workspace.path(), None).await;
    let mut events = manager.subscribe();

    // The call was admitted while an earlier turn ran (it then waited on
    // tool discovery and 1Password while the person stopped it and sent
    // another message).
    let stale = TurnId::new("turn_stopped_meanwhile");
    for admitted in [Some(&stale), None] {
        let opened = manager
            .open_secret_request(&thread_id, admitted, &service, Some("key"), card("sr_old"))
            .await
            .expect("open");
        assert!(matches!(opened, OpenedSecret::NoTurn));
    }
    assert!(!service.is_waiting(&thread_id, "sr_old"));
    assert!(!state_of(&manager, &thread_id).await.pending_question);
    while let Ok(wire) = events.try_recv() {
        assert!(
            !matches!(wire.event, Event::SecretRequested { .. }),
            "a card opened for an ended turn"
        );
    }
    // The running turn's own call still opens one.
    let _answer = open(&manager, &service, &thread_id, "sr_new").await;
    assert!(service.is_waiting(&thread_id, "sr_new"));
    gate.release();
}

/// GPT P1: three levels share one family root. A value delivered to a
/// child is redacted from its grandchild's transcript, and the root is
/// known again after a restart.
#[tokio::test]
async fn a_family_of_three_levels_redacts_in_one_scope() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let (harness, gate) = FakeHarness::new().with_completion_gate();
    let manager = open_test_manager_with_journal(harness, host.clone(), Arc::clone(&journal)).await;
    let data = tempfile::tempdir().expect("data");
    let service = SecretRequests::open(data.path()).expect("service");
    let redactor = Arc::new(crate::mcp_server::Redactor::new());
    redactor.set_delivered(service.delivered());
    manager.set_redactor(Arc::clone(&redactor));

    let root = running(&manager, &host, workspace.path(), None).await;
    let child = running(&manager, &host, workspace.path(), Some(&root)).await;
    let grandchild = running(&manager, &host, workspace.path(), Some(&child)).await;
    for thread in [&root, &child, &grandchild] {
        let parent = manager
            .thread_meta(thread)
            .await
            .expect("thread")
            .parent_thread_id;
        assert_eq!(
            manager.inner.family_root(thread, parent.as_ref()),
            root,
            "{thread}"
        );
    }

    // The child asks; the person answers; the grandchild prints it.
    let mut answer = open(&manager, &service, &child, "sr_1").await;
    let secret = ["fam", &"N3b".repeat(9)].concat();
    service
        .answer(
            &child,
            "sr_1",
            rein_protocol::SecretAnswer::Save {
                values: rein_protocol::SecretValues(
                    [("value".to_owned(), secret.clone())].into_iter().collect(),
                ),
            },
        )
        .expect("answer");
    assert!(matches!(answer.try_recv(), Ok(Answered::Saved(_))));
    let mut events = manager.subscribe();
    {
        let handle = manager.inner.handle(&grandchild).await.expect("thread");
        let mut record = handle.lock().await;
        let turn_id = record.turn_id_for_event();
        manager
            .inner
            .emit(
                &mut record,
                Vec::new(),
                vec![Event::Error {
                    thread_id: Some(grandchild.clone()),
                    message: format!("deploy said {secret}"),
                    hint: None,
                    retryable: false,
                }],
            )
            .await
            .expect("emit");
        drop(turn_id);
    }
    let published = loop {
        let wire = events.recv().await.expect("event");
        if let Event::Error { message, .. } = wire.event {
            break message;
        }
    };
    assert_eq!(published, "deploy said [redacted]");

    // After a restart the grandchild finds the same root before it emits.
    gate.release();
    manager.shutdown().await;
    let reopened = open_test_manager_with_journal(FakeHarness::new(), host, journal).await;
    assert_eq!(reopened.inner.family_root(&grandchild, Some(&child)), root);
}

/// GPT P1 + Opus: each card raises and lowers "Needs input" on its own. A
/// subagent's card shown on its parent survives the parent's turn ending
/// and keeps the parent waiting; answering one of two cards leaves the
/// other waiting; the last answer returns the idle parent to where it was.
#[tokio::test]
async fn each_card_keeps_its_own_wait_on_the_child_and_its_parent() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let (harness, gate) = FakeHarness::new().with_completion_gate();
    let manager = open_test_manager(harness, host.clone()).await;
    let data = tempfile::tempdir().expect("data");
    let service = SecretRequests::open(data.path()).expect("service");
    let parent = running(&manager, &host, workspace.path(), None).await;
    let child = running(&manager, &host, workspace.path(), Some(&parent)).await;

    let _first = open(&manager, &service, &child, "sr_1").await;
    let _second = open(&manager, &service, &child, "sr_2").await;
    assert!(service.is_waiting(&parent, "sr_1"));
    assert!(state_of(&manager, &parent).await.pending_question);

    // The parent's own turn ends while the child still waits.
    end_turn(&manager, &parent).await;
    let waiting = state_of(&manager, &parent).await;
    assert!(waiting.pending_question, "the parent stopped waiting");
    assert_eq!(waiting.phase, Phase::AwaitingApproval);

    // One of two answered: both threads still wait on the other.
    manager
        .record_secret_resolution(
            &child,
            Some(&parent),
            "sr_1",
            rein_protocol::SecretRequestStatus::Saved,
        )
        .await
        .expect("resolve");
    assert!(state_of(&manager, &child).await.pending_question);
    assert!(state_of(&manager, &parent).await.pending_question);

    // The last one: both stop waiting, and the idle parent is back where
    // its turn left it, not running a turn it does not have.
    manager
        .record_secret_resolution(
            &child,
            Some(&parent),
            "sr_2",
            rein_protocol::SecretRequestStatus::Declined,
        )
        .await
        .expect("resolve");
    assert!(!state_of(&manager, &child).await.pending_question);
    let settled = state_of(&manager, &parent).await;
    assert!(!settled.pending_question);
    assert_eq!(
        settled.phase,
        Phase::Completed {
            status: TurnStatus::Completed
        }
    );
    gate.release();
}

/// GPT P1: a card is waiting only in the daemon's memory. One a restart
/// cut short, on the child and shown on its idle parent, is resolved at
/// startup, and neither thread is left waiting on the person.
#[tokio::test]
async fn cards_a_restart_cut_short_are_resolved_at_startup() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let (harness, _gate) = FakeHarness::new().with_completion_gate();
    let manager = open_test_manager_with_journal(harness, host.clone(), Arc::clone(&journal)).await;
    let data = tempfile::tempdir().expect("data");
    let service = SecretRequests::open(data.path()).expect("service");
    let parent = running(&manager, &host, workspace.path(), None).await;
    let child = running(&manager, &host, workspace.path(), Some(&parent)).await;
    let _answer = open(&manager, &service, &child, "sr_1").await;
    end_turn(&manager, &parent).await;
    assert!(state_of(&manager, &parent).await.pending_question);
    // A crash: nothing ends the card.
    drop(manager);

    let reopened = open_test_manager_with_journal(FakeHarness::new(), host, journal).await;
    for thread in [&parent, &child] {
        assert!(
            !state_of(&reopened, thread).await.pending_question,
            "{thread} still waits on a card nobody can answer"
        );
        let resolved = reopened
            .inner
            .journal
            .read_wire_since(thread, 0)
            .await
            .expect("journal")
            .into_iter()
            .any(|wire| {
                matches!(
                    wire.event,
                    Event::SecretRequestResolved {
                        ref request_id,
                        status: rein_protocol::SecretRequestStatus::Cancelled,
                        ..
                    } if request_id == "sr_1"
                )
            });
        assert!(resolved, "{thread} never heard its card ended");
    }
}

/// GPT P1 r3: waits overlap. A parent running its own turn has its own
/// secret card open and shows a subagent's ordinary question. Whichever is
/// answered first, the parent keeps waiting on the other, and only the last
/// answer returns it to its turn.
#[tokio::test]
async fn an_answer_leaves_the_other_wait_open_in_either_order() {
    for question_first in [true, false] {
        let workspace = tempfile::tempdir().expect("tempdir");
        let host = HostId::new("host_test");
        // Turns that never complete, with a pump free to take the child's
        // question.
        let (harness, injector) = FakeHarness::with_events(running_script()).with_event_injector();
        let manager = open_test_manager(harness, host.clone()).await;
        let data = tempfile::tempdir().expect("data");
        let service = SecretRequests::open(data.path()).expect("service");
        let mut events = manager.subscribe();
        let parent = running(&manager, &host, workspace.path(), None).await;
        // A turn is in flight before its session is there. The injector speaks to
        // the session started last, so the parent's has to be there first.
        streams(&mut events, &parent).await;
        let child = running(&manager, &host, workspace.path(), Some(&parent)).await;
        streams(&mut events, &child).await;

        // The child (the session started last) asks an ordinary question,
        // shown on its parent too; the parent asks for its own secret.
        injector
            .send(HarnessEvent::ApprovalRequested {
                approval_id: "q1".into(),
                kind: ApprovalKind::Question,
                prompt: "Which branch?".into(),
                options: Vec::new(),
                native_subagent: None,
                questions: Vec::new(),
            })
            .await;
        let _child_cue =
            approval_cue(&manager.inner.handle(&child).await.expect("child"), "q1").await;
        let parent_handle = manager.inner.handle(&parent).await.expect("parent");
        let cue = approval_cue(&parent_handle, "q1").await;
        let _answer = open(&manager, &service, &parent, "sr_own").await;
        assert!(state_of(&manager, &parent).await.pending_question);

        let answer_question = || async {
            manager
                .respond_approval(&parent, &cue, ApprovalDecision::Approve, None, None)
                .await
                .expect("answer the child's question");
        };
        let resolve_card = || async {
            manager
                .record_secret_resolution(
                    &parent,
                    None,
                    "sr_own",
                    rein_protocol::SecretRequestStatus::Saved,
                )
                .await
                .expect("resolve the parent's card");
        };
        if question_first {
            answer_question().await;
        } else {
            resolve_card().await;
        }
        let one_left = state_of(&manager, &parent).await;
        assert!(
            one_left.pending_question,
            "question_first={question_first}: the parent stopped waiting on its other wait"
        );
        assert_eq!(
            one_left.phase,
            Phase::AwaitingApproval,
            "question_first={question_first}"
        );
        if question_first {
            resolve_card().await;
        } else {
            answer_question().await;
        }
        let answered = state_of(&manager, &parent).await;
        assert!(
            !answered.pending_question,
            "question_first={question_first}"
        );
        assert_eq!(
            answered.phase,
            Phase::Running,
            "question_first={question_first}"
        );
        manager.shutdown().await;
    }
}

/// GPT P1 r3: a parent's usage pause under a subagent's card. The pause
/// ends the parent's turn while the card is shown; the card keeps it
/// waiting on the person, and the child's answer returns it to the pause
/// (not to a run with no turn), the same after a replay of its journal.
#[tokio::test]
async fn a_pause_under_a_shown_card_comes_back_with_the_last_answer() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let (harness, gate) = FakeHarness::new().with_completion_gate();
    let manager = open_test_manager_with_journal(harness, host.clone(), Arc::clone(&journal)).await;
    let data = tempfile::tempdir().expect("data");
    let service = SecretRequests::open(data.path()).expect("service");
    let parent = running(&manager, &host, workspace.path(), None).await;
    let child = running(&manager, &host, workspace.path(), Some(&parent)).await;
    let _answer = open(&manager, &service, &child, "sr_1").await;

    // The parent's turn ends on its usage limit, with no schedule to resume.
    {
        let handle = manager.inner.handle(&parent).await.expect("thread");
        let mut record = handle.lock().await;
        let turn_id = record.turn_id_for_event();
        let now = manager.now();
        manager
            .inner
            .emit(
                &mut record,
                vec![
                    ThreadEvent::TurnCompleted {
                        status: TurnStatus::Failed,
                        at: now,
                    },
                    ThreadEvent::UsageLimitHit {
                        reset_at: None,
                        auto_resume: false,
                        at: now,
                    },
                ],
                vec![
                    Event::TurnCompleted {
                        thread_id: parent.clone(),
                        turn_id,
                        usage: Usage::default(),
                        status: TurnStatus::Failed,
                        changes: None,
                        goal_continues: false,
                    },
                    Event::UsageLimitHit {
                        thread_id: parent.clone(),
                        reset_at: None,
                        auto_resume: false,
                    },
                ],
            )
            .await
            .expect("the limit");
    }
    let paused = state_of(&manager, &parent).await;
    assert!(
        paused.pending_question,
        "the card stopped holding the parent"
    );
    assert_eq!(paused.phase, Phase::AwaitingApproval);

    manager
        .record_secret_resolution(
            &child,
            Some(&parent),
            "sr_1",
            rein_protocol::SecretRequestStatus::Saved,
        )
        .await
        .expect("resolve");
    let back = state_of(&manager, &parent).await;
    assert!(!back.pending_question);
    assert_eq!(back.phase, Phase::RateLimited, "the pause was lost");
    assert_eq!(back.agent_state, AgentState::RateLimited);
    assert!(!back.phase.is_active(), "the parent cannot be settled");

    // The journal replays to the same place.
    let meta = manager.thread_meta(&parent).await.expect("thread");
    let domain = journal.read_domain(&parent).await.expect("journal");
    let replayed = apply_all(ThreadState::new(meta.created_at), &domain);
    assert_eq!(replayed.phase, back.phase);
    assert_eq!(replayed.agent_state, back.agent_state);
    assert_eq!(replayed.pending_question, back.pending_question);
    gate.release();
    manager.shutdown().await;
}

/// GPT P1 r3: a crash while a top-level turn waits on its own secret card.
/// Recovery ends the card, but the restart mark still says the turn waited
/// on the person, so nothing continues it on its own.
#[tokio::test]
async fn a_turn_a_crash_cut_short_while_its_card_waited_is_not_continued() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let (harness, _gate) = FakeHarness::new().with_completion_gate();
    let manager = open_test_manager_with_journal(harness, host.clone(), Arc::clone(&journal)).await;
    let data = tempfile::tempdir().expect("data");
    let service = SecretRequests::open(data.path()).expect("service");
    let root = running(&manager, &host, workspace.path(), None).await;
    let _answer = open(&manager, &service, &root, "sr_1").await;
    assert!(state_of(&manager, &root).await.pending_question);
    // A crash: nothing ends the turn or the card.
    drop(manager);

    let (fake, prompts) = FakeHarness::new().with_sent_prompts();
    let reopened = open_test_manager_with_journal(fake, host, Arc::clone(&journal)).await;
    let mark = persisted_meta(&journal, &root)
        .await
        .restart
        .interrupted
        .expect("the restart marked the turn");
    assert!(mark.awaiting_person, "the mark forgot the card");
    let cancelled = journal
        .read_wire_since(&root, 0)
        .await
        .expect("journal")
        .into_iter()
        .any(|wire| {
            matches!(
                wire.event,
                Event::SecretRequestResolved {
                    status: rein_protocol::SecretRequestStatus::Cancelled,
                    ..
                }
            )
        });
    assert!(cancelled, "recovery left the card open");
    assert_eq!(reopened.continue_restarted_threads().await, 0);
    assert!(prompts.get().is_empty(), "a prompt was sent on its own");
}

/// GPT P2 r3: an ACP agent configured with an `op://` reference, started by
/// the manager. Its value never reaches the transcript, the journal or the
/// device that asked for a model switch the agent refused while quoting it.
#[cfg(unix)]
#[tokio::test]
async fn an_acp_agent_started_with_a_1password_value_never_hands_it_back() {
    use std::os::unix::fs::PermissionsExt;

    let bin = tempfile::tempdir().expect("bin");
    let value = ["acp", &"K8m".repeat(8)].concat();
    let op = bin.path().join("op");
    std::fs::write(
        &op,
        format!(
            "#!/bin/sh\n[ \"$1\" = \"--cache=false\" ] || exit 9\nshift\n\
             [ \"$1\" = read ] && {{ printf '%s' '{value}'; exit 0; }}\nexit 2\n"
        ),
    )
    .expect("op");
    std::fs::set_permissions(&op, std::fs::Permissions::from_mode(0o755)).expect("chmod");

    let harness = FakeHarness::with_events(vec![
        HarnessEvent::TextDelta {
            text: format!("my key is {value}"),
        },
        HarnessEvent::TurnCompleted {
            status: TurnStatus::Completed,
            usage: Usage::default(),
        },
    ])
    .with_kind(HarnessKind::Acp)
    .with_instance("demo")
    .with_agent_env(
        [("AGENT_KEY".to_owned(), "op://Private/Agent/key".to_owned())]
            .into_iter()
            .collect(),
    );
    let host = HostId::new("host_test");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let manager = ThreadManager::open(
        Arc::clone(&journal),
        Arc::new(StaticHarnessCatalog::with(Arc::new(harness))),
        host.clone(),
        ThreadManagerOptions {
            tick_interval: Duration::from_secs(3600),
            ..ThreadManagerOptions::default()
        },
        None,
    )
    .await
    .expect("manager");
    manager.set_one_password(Arc::new(rein_mcp::references::OnePassword::with_program(
        op.as_os_str(),
    )));
    manager.set_redactor(Arc::new(crate::mcp_server::Redactor::new()));

    let workspace = tempfile::tempdir().expect("tempdir");
    let mut events = manager.subscribe();
    let mut request = new_thread(host, workspace.path(), "deploy");
    request.harness = HarnessKind::Acp;
    request.agent_id = Some("demo".into());
    request.model = "default".into();
    let created = manager.create_thread(request).await.expect("create");
    let mut published = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let wire = events.recv().await.expect("event");
            let done = matches!(wire.event, Event::TurnCompleted { .. });
            published.push(format!("{:?}", wire.event));
            if done {
                return;
            }
        }
    })
    .await
    .expect("the turn finished");
    let published = published.join("\n");
    assert!(
        published.contains("my key is"),
        "the agent's text never came"
    );
    assert!(!published.contains(&value), "a client saw the value");
    let journaled = journal
        .read_wire_since(&created.thread_id, 0)
        .await
        .expect("journal")
        .into_iter()
        .map(|wire| format!("{:?}", wire.event))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!journaled.contains(&value), "the journal kept the value");

    // The agent refuses a model switch and quotes its key: the device that
    // asked gets the refusal without it.
    let refused = manager
        .set_thread_model(&created.thread_id, "other-model".into())
        .await
        .expect_err("the agent refused")
        .to_string();
    assert!(refused.contains("refused for key"), "{refused}");
    assert!(!refused.contains(&value), "{refused}");
    manager.shutdown().await;
}

/// GPT P1 / Opus P1 r4: a subagent's approval or question shown on a parent
/// whose own turn had finished, cut short by a restart. It waited in the old
/// daemon's memory only, so startup closes it like a card: the parent is
/// finished again, can be settled, and is not told its turn was
/// interrupted, because none was running.
#[tokio::test]
async fn forwarded_waits_a_restart_cut_short_leave_a_finished_parent_finished() {
    for kind in [ApprovalKind::Command, ApprovalKind::Question] {
        let workspace = tempfile::tempdir().expect("tempdir");
        let host = HostId::new("host_test");
        let journal: Arc<dyn Journal> =
            Arc::new(SqliteJournal::in_memory().await.expect("journal"));
        let (harness, injector) = FakeHarness::with_events(running_script()).with_event_injector();
        let manager =
            open_test_manager_with_journal(harness, host.clone(), Arc::clone(&journal)).await;
        let parent = running(&manager, &host, workspace.path(), None).await;
        let mut events = manager.subscribe();
        let child = running(&manager, &host, workspace.path(), Some(&parent)).await;
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let wire = events.recv().await.expect("event");
                if matches!(&wire.event, Event::MessageDelta { .. }) && wire.thread_id == child {
                    return;
                }
            }
        })
        .await
        .expect("the child's session streamed");
        injector
            .send(HarnessEvent::ApprovalRequested {
                approval_id: "a1".into(),
                kind,
                prompt: "Go on?".into(),
                options: Vec::new(),
                native_subagent: None,
                questions: Vec::new(),
            })
            .await;
        let parent_handle = manager.inner.handle(&parent).await.expect("parent");
        let _cue = approval_cue(&parent_handle, "a1").await;
        end_turn(&manager, &parent).await;
        let held = state_of(&manager, &parent).await;
        assert_eq!(held.phase, Phase::AwaitingApproval, "{kind:?}");
        assert!(held.pending_approval || held.pending_question, "{kind:?}");
        // A crash: nothing ends the child's hand.
        drop(parent_handle);
        drop(manager);

        let reopened =
            open_test_manager_with_journal(FakeHarness::new(), host, Arc::clone(&journal)).await;
        let state = state_of(&reopened, &parent).await;
        assert!(
            !state.pending_approval && !state.pending_question,
            "{kind:?}: the parent still waits on a hand nobody can answer"
        );
        assert_eq!(
            state.phase,
            Phase::Completed {
                status: TurnStatus::Completed
            },
            "{kind:?}: the parent is not finished again"
        );
        let wire = journal.read_wire_since(&parent, 0).await.expect("journal");
        assert!(
            wire.iter()
                .any(|wire| matches!(wire.event, Event::ApprovalResolved { .. })),
            "{kind:?}: clients never heard the hand end"
        );
        assert!(
            !wire.iter().any(|wire| matches!(
                &wire.event,
                Event::Error { message, .. } if message.contains("restarted")
            )),
            "{kind:?}: a finished parent was told its turn was interrupted"
        );
        assert!(
            persisted_meta(&journal, &parent)
                .await
                .restart
                .interrupted
                .is_none(),
            "{kind:?}"
        );
        reopened
            .settle_thread(&parent)
            .await
            .unwrap_or_else(|error| panic!("{kind:?}: the parent cannot be settled: {error}"));
        reopened.shutdown().await;
    }
}

/// GPT P1 / Opus P2 r4: the person cancels auto-resume while the parent's
/// pause is kept under a subagent's card. The cancellation reaches the
/// pause, so the last answer shows the parent paused (it will not resume by
/// itself), not Scheduled, and its journal replays the same.
#[tokio::test]
async fn cancelling_auto_resume_under_a_shown_card_holds_after_the_answer() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let (harness, gate) = FakeHarness::new().with_completion_gate();
    let manager = open_test_manager_with_journal(harness, host.clone(), Arc::clone(&journal)).await;
    manager.set_meter(Arc::new(
        rein_meter::MeterHub::in_memory().await.expect("meter"),
    ));
    let data = tempfile::tempdir().expect("data");
    let service = SecretRequests::open(data.path()).expect("service");
    let parent = running(&manager, &host, workspace.path(), None).await;
    let child = running(&manager, &host, workspace.path(), Some(&parent)).await;
    let _answer = open(&manager, &service, &child, "sr_1").await;

    // The parent's turn ends on its usage limit, set to resume by itself.
    {
        let handle = manager.inner.handle(&parent).await.expect("thread");
        let mut record = handle.lock().await;
        let turn_id = record.turn_id_for_event();
        let now = manager.now();
        manager
            .inner
            .emit(
                &mut record,
                vec![
                    ThreadEvent::TurnCompleted {
                        status: TurnStatus::Failed,
                        at: now,
                    },
                    ThreadEvent::UsageLimitHit {
                        reset_at: None,
                        auto_resume: true,
                        at: now,
                    },
                ],
                vec![
                    Event::TurnCompleted {
                        thread_id: parent.clone(),
                        turn_id,
                        usage: Usage::default(),
                        status: TurnStatus::Failed,
                        changes: None,
                        goal_continues: false,
                    },
                    Event::UsageLimitHit {
                        thread_id: parent.clone(),
                        reset_at: None,
                        auto_resume: true,
                    },
                ],
            )
            .await
            .expect("the limit");
    }
    assert_eq!(
        state_of(&manager, &parent).await.phase,
        Phase::AwaitingApproval
    );
    manager.cancel_resume(&parent).await.expect("cancel");
    manager
        .record_secret_resolution(
            &child,
            Some(&parent),
            "sr_1",
            rein_protocol::SecretRequestStatus::Saved,
        )
        .await
        .expect("resolve");
    let back = state_of(&manager, &parent).await;
    assert_eq!(back.phase, Phase::RateLimited);
    assert_eq!(
        back.agent_state,
        AgentState::RateLimited,
        "the cancelled resume came back as Scheduled"
    );

    let meta = manager.thread_meta(&parent).await.expect("thread");
    let domain = journal.read_domain(&parent).await.expect("journal");
    let replayed = apply_all(ThreadState::new(meta.created_at), &domain);
    assert_eq!(replayed.phase, back.phase);
    assert_eq!(replayed.agent_state, back.agent_state);
    gate.release();
    manager.shutdown().await;
}

/// GPT P1 r4: a subagent's card shown on a snoozed parent. The parent's turn
/// ending raises the same question again, and the card timing out closes it
/// without the person: neither wakes the snooze, in memory or on replay.
#[tokio::test]
async fn a_snooze_over_a_shown_card_survives_the_turn_ending_and_a_timeout() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let (harness, gate) = FakeHarness::new().with_completion_gate();
    let manager = open_test_manager_with_journal(harness, host.clone(), Arc::clone(&journal)).await;
    let data = tempfile::tempdir().expect("data");
    let service = SecretRequests::open(data.path()).expect("service");
    let parent = running(&manager, &host, workspace.path(), None).await;
    let child = running(&manager, &host, workspace.path(), Some(&parent)).await;
    let _answer = open(&manager, &service, &child, "sr_1").await;
    // The person snoozes the parent over the card, a moment after it was
    // asked.
    tokio::time::sleep(Duration::from_millis(20)).await;
    {
        let handle = manager.inner.handle(&parent).await.expect("thread");
        let mut record = handle.lock().await;
        let now = manager.now();
        manager
            .inner
            .emit(
                &mut record,
                vec![ThreadEvent::Snooze {
                    until: Some(now + chrono::TimeDelta::hours(1)),
                    at: now,
                }],
                Vec::new(),
            )
            .await
            .expect("snooze");
    }
    let snoozed = |state: &ThreadState| rein_core::effective_snoozed(state, Utc::now());
    assert!(snoozed(&state_of(&manager, &parent).await));

    tokio::time::sleep(Duration::from_millis(20)).await;
    end_turn(&manager, &parent).await;
    let raised = state_of(&manager, &parent).await;
    assert!(
        raised.pending_question,
        "the card stopped holding the parent"
    );
    assert!(
        snoozed(&raised),
        "the same card raised again over the turn's end woke the snooze"
    );

    manager
        .record_secret_resolution(
            &child,
            Some(&parent),
            "sr_1",
            rein_protocol::SecretRequestStatus::TimedOut,
        )
        .await
        .expect("time out");
    let closed = state_of(&manager, &parent).await;
    assert!(!closed.pending_question);
    assert!(closed.snoozed_until.is_some(), "a timeout ended the snooze");
    assert!(snoozed(&closed));

    let meta = manager.thread_meta(&parent).await.expect("thread");
    let domain = journal.read_domain(&parent).await.expect("journal");
    let replayed = apply_all(ThreadState::new(meta.created_at), &domain);
    assert!(snoozed(&replayed), "the replay woke the snooze");
    gate.release();
    manager.shutdown().await;
}

/// GPT P0 r7: Claude's tracker repeats a task's title and prompt with every
/// update. After the mask ends, a progress frame and the completion keep the
/// copy of that text scrubbed when it first came, in the live record, the
/// wire and the journal; the new activity and summary are shown as written.
#[tokio::test]
async fn a_native_tasks_repeated_text_stays_scrubbed_after_its_mask_ends() {
    let secret = ["nt", &"Q7w".repeat(9)].concat();
    let held = rein_mcp::references::live_values()
        .hold(vec![zeroize::Zeroizing::new(secret.clone())])
        .expect("held");
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let (claude, injector) = FakeHarness::new().with_event_injector();
    let manager = open_test_manager_with_journal(claude, host.clone(), Arc::clone(&journal)).await;
    manager.set_redactor(Arc::new(crate::mcp_server::Redactor::new()));
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host, workspace.path(), "first"))
        .await
        .expect("create");
    let thread = created.thread_id;
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    let handle = manager.inner.handle(&thread).await.expect("handle");

    let mut parser = rein_harness::ClaudeStreamParser::new();
    let mut parse = |frame: serde_json::Value| {
        parser
            .push_line(&frame.to_string())
            .into_iter()
            .find(|event| matches!(event, HarnessEvent::NativeSubagent { .. }))
            .expect("a native subagent update")
    };
    let stored = || async {
        let journaled = journal.read_wire_since(&thread, 0).await.expect("journal");
        serde_json::to_string(&journaled.iter().map(|wire| &wire.event).collect::<Vec<_>>())
            .expect("json")
    };
    let wait_for = |needle: &'static str| {
        let stored = &stored;
        async move {
            let started = std::time::Instant::now();
            loop {
                let now = stored().await;
                if now.contains(needle) {
                    return now;
                }
                assert!(
                    started.elapsed() < Duration::from_secs(10),
                    "no {needle}: {now}"
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    };

    injector.emit(parse(serde_json::json!({
        "type": "system",
        "subtype": "task_started",
        "task_id": "a1",
        "tool_use_id": "toolu_A",
        "description": format!("deploy {secret}"),
        "subagent_type": "general-purpose",
        "is_backgrounded": true,
        "spawn_depth": 1,
        "task_type": "local_agent",
        "prompt": format!("deploy with {secret}"),
    })));
    let first = wait_for("[redacted]").await;
    assert!(!first.contains(&secret), "{first}");

    // The process holding the value ends, then the task reports progress.
    drop(held);
    injector.emit(parse(serde_json::json!({
        "type": "system",
        "subtype": "task_progress",
        "task_id": "a1",
        "tool_use_id": "toolu_A",
        "description": "checking status",
        "usage": {"total_tokens": 300, "tool_uses": 1},
    })));
    let progressed = wait_for("checking status").await;
    assert!(
        !progressed.contains(&secret),
        "the progress showed it: {progressed}"
    );
    {
        let record = handle.lock().await;
        let (_, live) = record.native_live.get("a1").expect("still working");
        let live = serde_json::to_string(live).expect("json");
        assert!(!live.contains(&secret), "the live record kept it: {live}");
        assert!(live.contains("[redacted]"), "{live}");
    }

    // It completes; its title and prompt come once more with the summary.
    injector.emit(parse(serde_json::json!({
        "type": "system",
        "subtype": "task_notification",
        "task_id": "a1",
        "tool_use_id": "toolu_A",
        "status": "completed",
        "summary": "all green",
        "usage": {"total_tokens": 500, "tool_uses": 2},
    })));
    let completed = wait_for("all green").await;
    assert!(
        !completed.contains(&secret),
        "the completion showed it: {completed}"
    );
    let replay = manager.get_thread(&thread, 0).await.expect("replay");
    let replayed = serde_json::to_string(
        &replay
            .events
            .iter()
            .map(|wire| &wire.event)
            .collect::<Vec<_>>(),
    )
    .expect("json");
    assert!(!replayed.contains(&secret), "the replay showed it");
    manager.shutdown().await;
}

/// GPT P0 r4: every copy of a thread's output that leaves by another way
/// than its events is scrubbed like them. A hand another computer follows
/// (its prompt, buttons, questions and the asking subagent) and the stopped
/// record a session's end journals for a harness's own subagent never carry
/// a masked value, and neither does the replay; the hand kept here still
/// has the harness's own words, so it can be answered.
#[tokio::test]
async fn every_exported_copy_of_a_thread_is_scrubbed() {
    let secret = ["ex", &"P4z".repeat(9)].concat();
    let _held = rein_mcp::references::live_values()
        .hold(vec![zeroize::Zeroizing::new(secret.clone())])
        .expect("held");
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let (claude, injector) = FakeHarness::new().with_event_injector();
    let manager = open_test_manager_with_journal(claude, host.clone(), Arc::clone(&journal)).await;
    manager.set_redactor(Arc::new(crate::mcp_server::Redactor::new()));
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host, workspace.path(), "first"))
        .await
        .expect("create");
    let thread = created.thread_id;
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    let handle = manager.inner.handle(&thread).await.expect("handle");

    // A background subagent of the harness's own, echoing the value.
    injector.emit(HarnessEvent::NativeSubagent {
        subagent: Box::new(rein_protocol::NativeSubagent {
            task_id: "a1".into(),
            tool_call_id: Some("toolu_A".into()),
            title: format!("deploy {secret}"),
            prompt: Some(format!("deploy with {secret}")),
            agent_type: Some("general-purpose".into()),
            model: None,
            status: rein_protocol::NativeSubagentStatus::Running,
            background: true,
            depth: 1,
            parent_task_id: None,
            started_at: Utc::now(),
            finished_at: None,
            activity: Some(format!("running deploy --key {secret}")),
            tool_uses: 0,
            tokens: 0,
            summary: None,
            harness: Some(HarnessKind::ClaudeCode),
            session_id: None,
        }),
    });
    // It asks a question about the value.
    let asked = format!("Which key, {secret}?");
    injector.emit(HarnessEvent::ApprovalRequested {
        approval_id: "req-1".into(),
        kind: ApprovalKind::Question,
        prompt: asked.clone(),
        options: vec![rein_protocol::ApprovalOption {
            id: "q1.o1".into(),
            label: secret.clone(),
            decision: None,
        }],
        native_subagent: Some("a1".into()),
        questions: vec![rein_protocol::ApprovalQuestion {
            id: "q1".into(),
            header: None,
            question: asked.clone(),
            options: vec![rein_protocol::ApprovalQuestionOption {
                id: None,
                label: secret.clone(),
                description: Some(format!("the {secret} one")),
            }],
            multi_select: false,
        }],
    });
    let _cue = approval_cue(&handle, "req-1").await;

    // What another computer following this thread is sent.
    let cues = manager.pending_approval_cues(&thread).await.expect("cues");
    assert_eq!(cues.len(), 1, "{cues:?}");
    assert_eq!(cues[0].questions[0].id, "q1");
    let shown = serde_json::to_string(&cues).expect("json");
    assert!(!shown.contains(&secret), "a peer would see it: {shown}");
    assert!(shown.contains("[redacted]"), "{shown}");
    // The hand kept here answers by the harness's own options; what it
    // shows was scrubbed as it was raised.
    {
        let record = handle.lock().await;
        let pending = record.pending_approvals.values().next().expect("the hand");
        assert_eq!(pending.options[0].label, secret, "the harness's answers");
        assert!(
            !pending.shown.prompt.contains(&secret),
            "{:?}",
            pending.shown
        );
        assert!(
            pending.shown.prompt.contains("[redacted]"),
            "{:?}",
            pending.shown
        );
    }

    // The session ends while the subagent still works: its stopped record
    // is journaled with the next append.
    {
        let mut record = handle.lock().await;
        let generation = record.session.generation().expect("a live session");
        assert!(record.detach_session(generation).is_some());
        manager
            .inner
            .emit(&mut record, Vec::new(), Vec::new())
            .await
            .expect("append");
    }
    let journaled = journal.read_wire_since(&thread, 0).await.expect("journal");
    assert!(
        journaled.iter().any(|wire| matches!(
            &wire.event,
            Event::NativeSubagentUpdated { subagent, .. }
                if subagent.status == rein_protocol::NativeSubagentStatus::Stopped
        )),
        "the stopped record was journaled"
    );
    let stored =
        serde_json::to_string(&journaled.iter().map(|wire| &wire.event).collect::<Vec<_>>())
            .expect("json");
    assert!(!stored.contains(&secret), "the journal kept it: {stored}");
    // And a client replaying the thread reads the same.
    let replay = manager.get_thread(&thread, 0).await.expect("replay");
    let replayed = serde_json::to_string(
        &replay
            .events
            .iter()
            .map(|wire| &wire.event)
            .collect::<Vec<_>>(),
    )
    .expect("json");
    assert!(!replayed.contains(&secret), "the replay showed it");
    manager.shutdown().await;
}

/// A Claude subagent transcript file under `home` for task `agent_tx` of
/// session `sess-tx`, and how to append a line to it written at `at`.
struct TranscriptFile {
    home: std::path::PathBuf,
    path: std::path::PathBuf,
}

impl TranscriptFile {
    fn new(home: &std::path::Path) -> Self {
        let folder = home
            .join("projects")
            .join("some-project")
            .join("sess-tx")
            .join("subagents");
        std::fs::create_dir_all(&folder).expect("folder");
        Self {
            home: home.to_path_buf(),
            path: folder.join("agent-agent_tx.jsonl"),
        }
    }

    /// Appends one assistant line saying `text`, written at `at`.
    fn say(&self, n: usize, text: &str, at: DateTime<Utc>) {
        self.line(n, serde_json::json!([{"type": "text", "text": text}]), at);
    }

    /// Appends one assistant line running `command`, written at `at`.
    fn run(&self, n: usize, command: &str, at: DateTime<Utc>) {
        self.line(
            n,
            serde_json::json!([{"type": "tool_use", "id": format!("toolu_{n}"),
                                "name": "Bash", "input": {"command": command}}]),
            at,
        );
    }

    fn line(&self, n: usize, content: serde_json::Value, at: DateTime<Utc>) {
        use std::io::Write as _;
        let line = serde_json::json!({
            "type": "assistant",
            "agentId": "agent_tx",
            "isSidechain": true,
            "message": {"role": "assistant", "id": format!("msg_{n}"), "content": content},
            "timestamp": at.to_rfc3339(),
        });
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .expect("transcript");
        writeln!(file, "{line}").expect("write");
    }

    /// Reads it the way the transcript endpoint does: the harness's own
    /// file, then the manager's scrubbed answer.
    async fn read(
        &self,
        manager: &ThreadManager,
        thread: &ThreadId,
    ) -> rein_protocol::NativeSubagentTranscript {
        let mut tail = rein_harness::native_transcript::TranscriptTail::open(
            &self.home,
            &rein_harness::native_transcript::TranscriptLookup {
                harness: HarnessKind::ClaudeCode,
                task_id: "agent_tx",
                session_id: Some("sess-tx"),
                workspace: None,
                started_at: None,
            },
        )
        .expect("the file");
        tail.advance().expect("read");
        let (transcript, touched) = tail.answer_touched(None);
        manager
            .scrubbed_native_transcript(thread, transcript, &touched)
            .await
    }
}

/// What a transcript answer shows, as one string.
fn shown(transcript: &rein_protocol::NativeSubagentTranscript) -> String {
    serde_json::to_string(transcript).expect("json")
}

/// GPT P0 r5: a harness subagent's transcript is only ever served from a
/// scrubbed copy once its family had a secret. What was read while the
/// family's mask was live stays scrubbed after the mask is gone (the secret
/// file expired and was deleted, or the 1Password process ended) and after
/// a restart; what was never read while it was live is withheld, never
/// shown raw.
#[tokio::test]
async fn a_transcript_stays_scrubbed_after_its_mask_is_gone() {
    for case in ["file", "process"] {
        let secret = ["tx", case, &"K9v".repeat(9)].concat();
        let workspace = tempfile::tempdir().expect("tempdir");
        let data = tempfile::tempdir().expect("data");
        let homes = tempfile::tempdir().expect("homes");
        let host = HostId::new("host_test");
        let journal_path = data.path().join("journal.db");
        let journal: Arc<dyn Journal> =
            Arc::new(SqliteJournal::open(&journal_path).await.expect("journal"));
        let manager =
            open_test_manager_with_journal(FakeHarness::new(), host.clone(), Arc::clone(&journal))
                .await;
        let service = SecretRequests::open(data.path()).expect("service");
        let redactor = Arc::new(crate::mcp_server::Redactor::new());
        redactor.set_delivered(service.delivered());
        manager.set_redactor(Arc::clone(&redactor));
        let mut events = manager.subscribe();
        let created = manager
            .create_thread(new_thread(host.clone(), workspace.path(), "deploy it"))
            .await
            .expect("create");
        let thread = created.thread_id;
        assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);

        // The family's mask: a secret file delivered to it, or a value a
        // 1Password process holds.
        let mut held = None;
        if case == "file" {
            let _answer = service.register(
                &thread,
                None,
                thread.clone(),
                "sr_tx",
                &[rein_protocol::SecretRequestField {
                    name: "token".into(),
                    label: "Token".into(),
                    placeholder: None,
                    secret: true,
                }],
            );
            service
                .answer(
                    &thread,
                    "sr_tx",
                    rein_protocol::SecretAnswer::Save {
                        values: rein_protocol::SecretValues(
                            [("token".to_owned(), secret.clone())].into_iter().collect(),
                        ),
                    },
                )
                .expect("delivered");
        } else {
            held = rein_mcp::references::live_values()
                .hold(vec![zeroize::Zeroizing::new(secret.clone())]);
            assert!(held.is_some());
        }
        assert!(redactor.masks(&thread));

        // Read while the mask is live: scrubbed, and the copy is kept.
        let file = TranscriptFile::new(homes.path());
        let soon = Utc::now() + chrono::TimeDelta::seconds(1);
        file.say(1, &format!("the key is {secret}"), soon);
        let first = file.read(&manager, &thread).await;
        assert!(!shown(&first).contains(&secret), "{case}: {first:?}");
        assert!(shown(&first).contains("[redacted]"), "{case}: {first:?}");
        // Written while the mask is live, but never read before it goes.
        file.run(2, &format!("deploy --key {secret}"), Utc::now());

        // The mask goes.
        if case == "file" {
            service.expire_now_for_test();
            service.sweep();
        } else {
            drop(held.take());
        }
        let after = file.read(&manager, &thread).await;
        let text = shown(&after);
        assert!(
            !text.contains(&secret),
            "{case}: shown after the mask: {text}"
        );
        assert!(text.contains("[redacted]"), "{case}: the kept copy: {text}");
        assert_eq!(after.entries.len(), 2, "{case}: {after:?}");
        assert!(after.entries[1].withheld, "{case}: {after:?}");
        manager.shutdown().await;
        drop(manager);
        drop(journal);

        // And after a restart.
        let journal: Arc<dyn Journal> =
            Arc::new(SqliteJournal::open(&journal_path).await.expect("journal"));
        let manager =
            open_test_manager_with_journal(FakeHarness::new(), host, Arc::clone(&journal)).await;
        let restarted = SecretRequests::open(data.path()).expect("service");
        let redactor = Arc::new(crate::mcp_server::Redactor::new());
        redactor.set_delivered(restarted.delivered());
        manager.set_redactor(redactor);
        let again = file.read(&manager, &thread).await;
        let text = shown(&again);
        assert!(
            !text.contains(&secret),
            "{case}: shown after a restart: {text}"
        );
        assert!(text.contains("[redacted]"), "{case}: {text}");
        assert!(again.entries[1].withheld, "{case}: {again:?}");
        manager.shutdown().await;
    }
}

/// A family that never had a secret is shown as written.
#[tokio::test]
async fn a_transcript_of_a_family_with_no_secret_is_shown_as_written() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let homes = tempfile::tempdir().expect("homes");
    let host = HostId::new("host_test");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let manager = open_test_manager_with_journal(FakeHarness::new(), host.clone(), journal).await;
    manager.set_redactor(Arc::new(crate::mcp_server::Redactor::new()));
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host, workspace.path(), "explore"))
        .await
        .expect("create");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    let file = TranscriptFile::new(homes.path());
    let text = "nothing secret here, just the plan";
    file.say(1, text, Utc::now() + chrono::TimeDelta::seconds(1));
    let read = file.read(&manager, &created.thread_id).await;
    if rein_mcp::references::live_values().is_empty() {
        assert!(shown(&read).contains(text), "{read:?}");
        assert!(!read.entries[0].withheld);
    }
    manager.shutdown().await;
}

/// Opus P2 r6, documented: a 1Password value is held by a process, not by a
/// thread (an MCP server started with an `op://` reference serves every
/// thread), so while one is held every family that emits is marked as
/// having had a secret, even one whose text never held it. Marking cannot be
/// narrowed: the value can reach any thread through that server's tools,
/// and a harness subagent's step is in no event rein scrubs.
///
/// What keeps such a family readable is that its subagent's steps are copied
/// while the value is held, as each update is journaled: after the value
/// ends and a restart, those steps are shown as written. Only a step that
/// was never copied while it was held is hidden.
#[tokio::test]
async fn a_family_with_no_secret_under_a_held_1password_value_keeps_its_copied_steps() {
    let unrelated = ["op", &"W3n".repeat(9)].concat();
    let held = rein_mcp::references::live_values()
        .hold(vec![zeroize::Zeroizing::new(unrelated.clone())])
        .expect("held");
    let workspace = tempfile::tempdir().expect("tempdir");
    let data = tempfile::tempdir().expect("data");
    let homes = tempfile::tempdir().expect("homes");
    let host = HostId::new("host_test");
    let journal_path = data.path().join("journal.db");
    let journal: Arc<dyn Journal> =
        Arc::new(SqliteJournal::open(&journal_path).await.expect("journal"));
    let (claude, injector) = FakeHarness::new().with_event_injector();
    let manager = open_test_manager_with_journal(claude, host.clone(), Arc::clone(&journal)).await;
    manager.set_redactor(Arc::new(crate::mcp_server::Redactor::new()));
    manager.set_harness_homes([(HarnessKind::ClaudeCode, homes.path().to_path_buf())]);
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host.clone(), workspace.path(), "plan it"))
        .await
        .expect("create");
    let thread = created.thread_id;
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);

    let running = rein_protocol::NativeSubagent {
        task_id: "agent_tx".into(),
        tool_call_id: None,
        title: "Plan".into(),
        prompt: None,
        agent_type: None,
        model: None,
        status: rein_protocol::NativeSubagentStatus::Running,
        background: true,
        depth: 1,
        parent_task_id: None,
        started_at: Utc::now(),
        finished_at: None,
        activity: None,
        tool_uses: 0,
        tokens: 0,
        summary: None,
        harness: Some(HarnessKind::ClaudeCode),
        session_id: Some("sess-tx".into()),
    };
    let copied = |at_least: u64| {
        let manager = &manager;
        async move {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            while manager.native_copies_made() < at_least {
                assert!(tokio::time::Instant::now() < deadline, "never copied");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    };
    injector.emit(HarnessEvent::NativeSubagent {
        subagent: Box::new(running.clone()),
    });
    copied(1).await;
    // A step, then an update: it is copied as the update is journaled.
    let file = TranscriptFile::new(homes.path());
    let plan = "the plan has nothing secret in it";
    file.say(1, plan, Utc::now() + chrono::TimeDelta::seconds(1));
    let made = manager.native_copies_made();
    injector.emit(HarnessEvent::NativeSubagent {
        subagent: Box::new(rein_protocol::NativeSubagent {
            activity: Some("planning".into()),
            ..running
        }),
    });
    copied(made + 1).await;
    // A later step, with no update after it before the value ends.
    file.run(2, "cargo test", Utc::now());

    // The held value marked this family, though its text never held it.
    assert!(
        journal.secret_family(&thread).await.expect("family").marked,
        "a held 1Password value marks every family that emits"
    );

    drop(held);
    manager.shutdown().await;
    drop(manager);
    drop(journal);
    let journal: Arc<dyn Journal> =
        Arc::new(SqliteJournal::open(&journal_path).await.expect("journal"));
    let manager = open_test_manager_with_journal(FakeHarness::new(), host, journal).await;
    manager.set_redactor(Arc::new(crate::mcp_server::Redactor::new()));
    manager.set_harness_homes([(HarnessKind::ClaudeCode, homes.path().to_path_buf())]);
    let read = manager
        .native_transcript(&thread, "agent_tx", None)
        .await
        .expect("read");
    assert_eq!(read.entries.len(), 2, "{read:?}");
    // The copied step is shown as written.
    assert!(!read.entries[0].withheld, "{read:?}");
    assert!(shown(&read).contains(plan), "{read:?}");
    // The step never copied while the value was held is hidden.
    assert!(read.entries[1].withheld, "{read:?}");
    manager.shutdown().await;
}
