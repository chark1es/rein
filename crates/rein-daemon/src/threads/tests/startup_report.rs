//! What a session reports before its first prompt is written.
//!
//! A session started for a turn can end that turn before the daemon has
//! written the prompt: an agent that is out of quota says so as it starts, and
//! its turn ends failed right after. The daemon claims the prompt, then writes
//! it; a report that lands between the two belongs to this turn, since the
//! session has run no other.

use super::*;

/// Waits, bounded, for one of the delivery pause's signals.
async fn reached(signal: &tokio::sync::Notify, step: &str) {
    tokio::time::timeout(Duration::from_secs(10), signal.notified())
        .await
        .unwrap_or_else(|_| panic!("the delivery never reached {step}"));
}

/// Usage, a limit and a failed completion read after the claim, before the
/// write, still end the turn and count. The completion used to be held for the
/// write attempt that was current at the claim; the write then started the next
/// attempt, so the hold read as an earlier turn's late output and was dropped,
/// while the limit beside it was applied: the turn stayed Working forever. The
/// usage was dropped as late output too.
#[tokio::test]
async fn a_limit_reported_between_the_claim_and_the_first_write_ends_the_turn() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    // A scripted session with an empty script: the prompt write itself
    // reports nothing, so only the injected events can end the turn.
    let (harness, injector) = FakeHarness::with_events(Vec::new()).with_event_injector();
    let manager = open_test_manager(harness, host.clone()).await;
    let mut events = manager.subscribe();

    let pause = Arc::new(DeliveryPause::default());
    *manager
        .inner
        .deliver_pause
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(pause.clone());
    let created = manager
        .create_thread(new_thread(host, workspace.path(), "do the thing"))
        .await
        .expect("create thread");
    reached(&pause.checked, "its claim").await;
    pause.resume.notify_one();
    // The prompt is claimed and not written yet.
    reached(&pause.claimed, "its write").await;

    injector.emit(HarnessEvent::Usage {
        usage: Usage {
            input_tokens: 10,
            output_tokens: 5,
            ..Usage::default()
        },
    });
    injector.emit(HarnessEvent::LimitHit {
        reset_at: None,
        auto_resume: false,
    });
    injector.emit(HarnessEvent::TurnCompleted {
        status: TurnStatus::Failed,
        usage: Usage::default(),
    });
    let handle = manager
        .inner
        .handle(&created.thread_id)
        .await
        .expect("thread handle");
    assert!(
        wait_until(|| handle.try_lock().is_ok_and(|record| {
            record
                .active
                .as_ref()
                .is_some_and(|active| active.dispatch.held_holds() > 0)
        }))
        .await,
        "the pump read the completion while the write was pending"
    );
    pause.write.notify_one();

    let (mut limited, mut status) = (false, None);
    tokio::time::timeout(Duration::from_secs(10), async {
        while status.is_none() {
            let wire = next_event(&mut events).await;
            match wire.event {
                Event::UsageLimitHit { thread_id, .. } if thread_id == created.thread_id => {
                    limited = true;
                }
                Event::TurnCompleted {
                    turn_id, status: s, ..
                } if turn_id == created.turn_id => status = Some(s),
                _ => {}
            }
        }
    })
    .await
    .expect("the turn the session reported on never completed");
    assert!(limited, "the limit is published");
    assert_eq!(status, Some(TurnStatus::Failed));
    let record = handle.lock().await;
    assert!(record.active.is_none(), "no turn is left running");
    assert_eq!(
        (
            record.meta.usage.input_tokens,
            record.meta.usage.output_tokens
        ),
        (10, 5),
        "the usage the session reported first is the turn's"
    );
    drop(record);

    *manager
        .inner
        .deliver_pause
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    manager.shutdown().await;
}
