//! A Stop or an approval answer the client sends again after a dropped
//! connection does what the first one meant, once (ADR-210).

use super::session_cleanup::{approval, running_thread};
use super::*;

#[tokio::test]
async fn a_resent_approval_answer_is_answered_ok_and_another_choice_is_refused() {
    let (harness, injector) = FakeHarness::with_events(Vec::new()).with_event_injector();
    let (manager, _events, thread_id, _turn_id, handle, _workspace) = running_thread(harness).await;
    injector.emit(approval("again", ApprovalKind::Command));
    let cue = approval_cue(&handle, "again").await;

    manager
        .respond_approval(&thread_id, &cue, ApprovalDecision::Approve, None, None)
        .await
        .expect("the first answer is taken");
    // The client never saw that answer come back and sends it again.
    manager
        .respond_approval(&thread_id, &cue, ApprovalDecision::Approve, None, None)
        .await
        .expect("the same answer again is answered Ok");
    // Another choice for a card already answered is still refused.
    let other = manager
        .respond_approval(&thread_id, &cue, ApprovalDecision::Deny, None, None)
        .await;
    assert!(matches!(other, Err(ManagerError::NotFound(_))), "{other:?}");
    // The resend resolved nothing a second time.
    let resolved = manager
        .inner
        .journal
        .read_wire_since(&thread_id, 0)
        .await
        .expect("replay")
        .into_iter()
        .filter(|row| matches!(&row.event, Event::ApprovalResolved { approval_id, .. } if approval_id == &cue))
        .count();
    assert_eq!(resolved, 1);
    manager.shutdown().await;
}

#[tokio::test]
async fn an_answer_for_a_card_this_daemon_never_answered_is_still_refused() {
    let (harness, _injector) = FakeHarness::with_events(Vec::new()).with_event_injector();
    let (manager, _events, thread_id, _turn_id, _handle, _workspace) =
        running_thread(harness).await;
    let unknown = manager
        .respond_approval(
            &thread_id,
            "ap_never_raised",
            ApprovalDecision::Approve,
            None,
            None,
        )
        .await;
    assert!(
        matches!(unknown, Err(ManagerError::NotFound(_))),
        "{unknown:?}"
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn a_resend_that_arrives_while_the_first_answer_is_delivered_waits_for_it() {
    let (harness, injector) = FakeHarness::with_events(Vec::new()).with_event_injector();
    let (manager, _events, thread_id, _turn_id, handle, _workspace) = running_thread(harness).await;
    injector.emit(approval("racing", ApprovalKind::Command));
    let cue = approval_cue(&handle, "racing").await;
    let pause = Arc::new(ApprovalPause::default());
    *manager.inner.approval_pause.lock().expect("pause") = Some(Arc::clone(&pause));

    let first = manager.respond_approval(&thread_id, &cue, ApprovalDecision::Approve, None, None);
    let resend = async {
        // The first answer has left the card and is on its way to the harness.
        pause.removed.notified().await;
        *manager.inner.approval_pause.lock().expect("pause") = None;
        let resend =
            manager.respond_approval(&thread_id, &cue, ApprovalDecision::Approve, None, None);
        tokio::pin!(resend);
        // It waits for the first instead of answering "not pending".
        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut resend)
                .await
                .is_err(),
            "the resend waits for the answer in flight"
        );
        pause.resume.notify_one();
        resend.await
    };
    let (first, resend) = tokio::time::timeout(Duration::from_secs(15), async {
        tokio::join!(first, resend)
    })
    .await
    .expect("both answers finished");
    first.expect("the first answer is taken");
    resend.expect("the resend reads the first answer's outcome");
    assert!(handle.lock().await.pending_approvals.is_empty());
    manager.shutdown().await;
}

#[tokio::test]
async fn a_stop_for_a_turn_that_ended_leaves_the_running_turn_alone() {
    let (manager, _events, thread_id, turn_id, handle, _workspace) =
        running_thread(FakeHarness::with_events(Vec::new())).await;
    let earlier = TurnId::new("turn_that_already_ended");

    manager
        .interrupt_observed(&thread_id, Some(&earlier))
        .await
        .expect("a stale Stop is answered Ok");
    {
        let record = handle.lock().await;
        let active = record.active.as_ref().expect("the running turn is kept");
        assert_eq!(active.turn_id, turn_id);
        assert!(!active.dispatch.stopping.load(Ordering::SeqCst));
        assert!(
            record.meta.restart.stopped_at.is_none(),
            "a stale Stop leaves no Stop mark"
        );
    }

    // A Stop for the turn that runs still stops it.
    manager
        .interrupt_observed(&thread_id, Some(&turn_id))
        .await
        .expect("stop");
    {
        let record = handle.lock().await;
        assert!(record.meta.restart.stopped_at.is_some());
        assert!(
            record
                .active
                .as_ref()
                .is_none_or(|active| active.dispatch.stopping.load(Ordering::SeqCst)),
            "the observed turn is stopping or already ended"
        );
    }
    manager.shutdown().await;
}

/// A thread whose first turn has ended, and that turn's id.
async fn ended_thread(
    manager: &ThreadManager,
    host: &HostId,
    workspace: &std::path::Path,
    parent: Option<&ThreadId>,
    prompt: &str,
) -> CreatedThread {
    let mut events = manager.subscribe();
    let mut request = new_thread(host.clone(), workspace, prompt);
    request.parent_thread_id = parent.cloned();
    let created = manager.create_thread(request).await.expect("create");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    created
}

#[tokio::test]
async fn a_stop_for_a_turn_that_ended_never_ends_a_wait_that_began_since() {
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_test");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    let created = ended_thread(&manager, &host, workspace.path(), None, "build it").await;
    let handle = manager
        .inner
        .handle(&created.thread_id)
        .await
        .expect("handle");
    // The turn the person pressed Stop on ended on its own, and the thread
    // now waits on work the person never saw a Stop for.
    {
        let mut record = handle.lock().await;
        let until = manager.now() + chrono::TimeDelta::hours(1);
        record.waits.mark(
            &["build".into()],
            true,
            Some("the build".into()),
            until,
            None,
            false,
        );
    }

    // The resent Stop names the ended turn: Ok, and nothing is touched.
    manager
        .interrupt_observed(&created.thread_id, Some(&created.turn_id))
        .await
        .expect("a Stop for an ended turn is answered Ok");
    {
        let mut record = handle.lock().await;
        assert!(
            record.meta.restart.stopped_at.is_none(),
            "a stale Stop leaves no Stop mark"
        );
        assert!(record.waits.release(), "the wait is still there");
        // Put it back for the Stop below.
        let until = manager.now() + chrono::TimeDelta::hours(1);
        record.waits.mark(
            &["build".into()],
            true,
            Some("the build".into()),
            until,
            None,
            false,
        );
    }
    assert!(
        !manager
            .inner
            .waits_stopped
            .lock()
            .expect("waits")
            .contains(created.thread_id.as_str()),
        "no wait was reported as stopped"
    );

    // A Stop on the Waiting thread names no turn and ends the wait (ADR-078).
    manager
        .interrupt_observed(&created.thread_id, None)
        .await
        .expect("a Stop on a Waiting thread");
    {
        let mut record = handle.lock().await;
        assert!(!record.waits.release(), "the person's Stop ended the wait");
        assert!(record.meta.restart.stopped_at.is_some());
    }
    manager.shutdown().await;
}

/// Answers a subagent's approvals on "another computer", counting each call.
#[derive(Default)]
struct CountingPeer(std::sync::atomic::AtomicUsize);

#[async_trait::async_trait]
impl RemoteApprovalSink for CountingPeer {
    async fn respond(
        &self,
        _subagent: &SubagentId,
        _approval_id: &str,
        _decision: ApprovalDecision,
        _option_id: Option<String>,
    ) -> Result<(), ManagerError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[tokio::test]
async fn a_remote_grandchilds_approval_answered_twice_from_the_root_reaches_its_computer_once() {
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_test");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    let peer = Arc::new(CountingPeer::default());
    manager.set_remote_approvals(Arc::clone(&peer) as Arc<dyn RemoteApprovalSink>);
    let root = ended_thread(&manager, &host, workspace.path(), None, "root").await;
    let child = ended_thread(
        &manager,
        &host,
        workspace.path(),
        Some(&root.thread_id),
        "child",
    )
    .await;

    // The child's subagent runs on another computer and asks; the hand is
    // shown on the child and, as a copy, on the root.
    let subagent = SubagentId::new("sa_remote");
    manager
        .sync_remote_approvals(
            &child.thread_id,
            &subagent,
            &[RemoteApprovalCue {
                approval_id: "ap_remote".into(),
                kind: ApprovalKind::Command,
                prompt: "run the tests?".into(),
                options: Vec::new(),
                questions: Vec::new(),
                native_subagent: None,
                subagent_id: None,
            }],
        )
        .await
        .expect("sync");
    let owner_id = "remote:ap_remote".to_owned();
    let root_copy = {
        let handle = manager.inner.handle(&root.thread_id).await.expect("root");
        let record = handle.lock().await;
        let mut ids: Vec<String> = record.pending_approvals.keys().cloned().collect();
        assert_eq!(ids.len(), 1, "one copy on the root");
        ids.remove(0)
    };

    // Answered on the root; the reply is lost and the client resends it.
    for _ in 0..2 {
        manager
            .respond_approval(
                &root.thread_id,
                &root_copy,
                ApprovalDecision::Approve,
                None,
                None,
            )
            .await
            .expect("the root's answer, and its resend, are Ok");
    }
    assert_eq!(
        peer.0.load(Ordering::SeqCst),
        1,
        "the other computer is asked once"
    );
    // The owning card's id remembers the answer too.
    manager
        .respond_approval(
            &child.thread_id,
            &owner_id,
            ApprovalDecision::Approve,
            None,
            None,
        )
        .await
        .expect("the same answer on the owning card is Ok");
    assert_eq!(peer.0.load(Ordering::SeqCst), 1);
    // Another choice is still refused.
    let other = manager
        .respond_approval(
            &root.thread_id,
            &root_copy,
            ApprovalDecision::Deny,
            None,
            None,
        )
        .await;
    assert!(matches!(other, Err(ManagerError::NotFound(_))), "{other:?}");
    manager.shutdown().await;
}

#[tokio::test]
async fn a_remote_answer_is_remembered_on_the_copies_its_computer_took_down_first() {
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_test");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    // The other computer's update reaches this one before its answer does:
    // the hand, with its copy on the root, comes down first.
    struct WithdrawingPeer {
        manager: ThreadManager,
        parent: ThreadId,
    }
    #[async_trait::async_trait]
    impl RemoteApprovalSink for WithdrawingPeer {
        async fn respond(
            &self,
            subagent: &SubagentId,
            _approval_id: &str,
            _decision: ApprovalDecision,
            _option_id: Option<String>,
        ) -> Result<(), ManagerError> {
            self.manager
                .sync_remote_approvals(&self.parent, subagent, &[])
                .await
        }
    }
    let root = ended_thread(&manager, &host, workspace.path(), None, "root").await;
    let child = ended_thread(
        &manager,
        &host,
        workspace.path(),
        Some(&root.thread_id),
        "child",
    )
    .await;
    manager.set_remote_approvals(Arc::new(WithdrawingPeer {
        manager: manager.clone(),
        parent: child.thread_id.clone(),
    }));
    let subagent = SubagentId::new("sa_remote");
    manager
        .sync_remote_approvals(
            &child.thread_id,
            &subagent,
            &[RemoteApprovalCue {
                approval_id: "ap_remote".into(),
                kind: ApprovalKind::Command,
                prompt: "run the tests?".into(),
                options: Vec::new(),
                questions: Vec::new(),
                native_subagent: None,
                subagent_id: None,
            }],
        )
        .await
        .expect("sync");
    let root_copy = {
        let handle = manager.inner.handle(&root.thread_id).await.expect("root");
        let record = handle.lock().await;
        record
            .pending_approvals
            .keys()
            .next()
            .cloned()
            .expect("a copy on the root")
    };

    manager
        .respond_approval(
            &child.thread_id,
            "remote:ap_remote",
            ApprovalDecision::Approve,
            None,
            None,
        )
        .await
        .expect("answered on the child");
    // A client that saw the root's copy and resends there is answered Ok.
    manager
        .respond_approval(
            &root.thread_id,
            &root_copy,
            ApprovalDecision::Approve,
            None,
            None,
        )
        .await
        .expect("the same answer on the withdrawn copy is Ok");
    manager.shutdown().await;
}
