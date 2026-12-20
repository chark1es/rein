//! A Stop or an approval answer the client sends again after a dropped
//! connection does what the first one meant, once (ADR-210).

use super::session_cleanup::{approval, running_thread};
use super::*;

#[tokio::test]
async fn a_resent_approval_answer_is_answered_ok_and_another_choice_is_refused() {
    let (harness, injector) = FakeHarness::with_events(Vec::new()).with_event_injector();
    let (manager, _events, thread_id, _turn_id, handle, _workspace) =
        running_thread(harness).await;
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
    let (manager, _events, thread_id, _turn_id, handle, _workspace) =
        running_thread(harness).await;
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
    let (first, resend) =
        tokio::time::timeout(Duration::from_secs(15), async { tokio::join!(first, resend) })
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
