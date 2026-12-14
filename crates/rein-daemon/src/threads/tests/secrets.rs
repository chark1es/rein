//! ADR-151 on a real manager: a secret card belongs to the turn MCP admitted
//! its call under, its values are scoped to the family root at any depth,
//! and each card raises and lowers "Needs input" on its own, on the asking
//! thread and on a parent that shows a subagent's card, across a restart too.

use super::*;
use rein_core::lifecycle::Phase;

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
