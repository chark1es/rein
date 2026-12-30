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

/// Installs a delivery pause on `manager`'s next first-prompt write.
fn install_pause(manager: &ThreadManager) -> Arc<DeliveryPause> {
    let pause = Arc::new(DeliveryPause::default());
    *manager
        .inner
        .deliver_pause
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(pause.clone());
    pause
}

/// Removes the delivery pause.
fn remove_pause(manager: &ThreadManager) {
    *manager
        .inner
        .deliver_pause
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
}

/// The start-up report of a session out of quota: usage, the limit with no
/// reset, then the failed end of the turn.
fn emit_startup_limit(injector: &rein_harness::EventInjector) {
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
}

/// Waits until the active turn's dispatch holds output the pump read.
async fn wait_for_held(handle: &ThreadHandle) {
    assert!(
        wait_until(|| handle.try_lock().is_ok_and(|record| {
            record
                .active
                .as_ref()
                .is_some_and(|active| active.dispatch.held_holds() > 0)
        }))
        .await,
        "the pump read the report while the write was pending"
    );
}

/// The turn `turn_id` ends with the limit published; returns its status.
async fn limited_end(
    events: &mut broadcast::Receiver<WireEvent>,
    thread_id: &ThreadId,
    turn_id: &TurnId,
) -> TurnStatus {
    let (mut limited, mut status) = (false, None);
    tokio::time::timeout(Duration::from_secs(10), async {
        while status.is_none() {
            let wire = next_event(events).await;
            match wire.event {
                Event::UsageLimitHit { thread_id: id, .. } if &id == thread_id => limited = true,
                Event::TurnCompleted {
                    turn_id: id,
                    status: s,
                    ..
                } if &id == turn_id => status = Some(s),
                _ => {}
            }
        }
    })
    .await
    .expect("the turn the session reported on never completed");
    assert!(limited, "the limit is published");
    status.expect("a status")
}

/// The turn that starts next whose id is not one of `known`.
async fn next_started_turn(
    events: &mut broadcast::Receiver<WireEvent>,
    known: &[&TurnId],
) -> TurnId {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let wire = next_event(events).await;
            if let Event::TurnStarted { turn_id, .. } = wire.event
                && !known.contains(&&turn_id)
            {
                return turn_id;
            }
        }
    })
    .await
    .expect("the queued message never started")
}

/// A queued message the settlement promotes onto a fresh session (the agent
/// that ran the turn before it exited) is reported on before its write, the
/// same way. The promoted-write hold used to tag that report with the current
/// write attempt; the write then started the next one and dropped it all, the
/// usage, the limit and the completion, so the turn stayed Working forever.
#[tokio::test]
async fn a_promoted_turn_on_a_fresh_session_ends_on_its_startup_limit() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let (harness, injector) = FakeHarness::with_events(Vec::new()).with_event_injector();
    let (harness, sends) = harness.with_send_count();
    let manager = open_test_manager(harness, host.clone()).await;
    let mut events = manager.subscribe();

    let created = manager
        .create_thread(new_thread(host, workspace.path(), "first"))
        .await
        .expect("create thread");
    tokio::time::timeout(Duration::from_secs(10), sends.wait_for(1))
        .await
        .expect("the first prompt was never written");
    manager
        .send_message(&created.thread_id, "queued".into(), Vec::new())
        .await
        .expect("queue");
    let handle = manager
        .inner
        .handle(&created.thread_id)
        .await
        .expect("thread handle");
    assert_eq!(handle.lock().await.meta.queued.len(), 1, "it waits");

    // The first turn's agent ends the turn and exits. The completion detaches
    // the dead session and promotes the queued message onto a fresh one.
    let pause = install_pause(&manager);
    injector.close_transport();
    injector.emit(HarnessEvent::TurnCompleted {
        status: TurnStatus::Completed,
        usage: Usage::default(),
    });
    let promoted = next_started_turn(&mut events, &[&created.turn_id]).await;
    reached(&pause.checked, "the promoted claim").await;
    pause.resume.notify_one();
    reached(&pause.claimed, "the promoted write").await;
    {
        let record = handle.lock().await;
        let active = record.active.as_ref().expect("the promoted turn");
        assert_eq!(active.turn_id, promoted);
        assert!(active.promoted, "the queue's message is a promoted turn");
        assert!(
            active.dispatch.started_generation().is_some(),
            "a session was started for it"
        );
    }

    emit_startup_limit(&injector);
    wait_for_held(&handle).await;
    pause.write.notify_one();

    let status = limited_end(&mut events, &created.thread_id, &promoted).await;
    assert_eq!(status, TurnStatus::Failed);
    let record = handle.lock().await;
    assert!(record.active.is_none(), "no turn is left running");
    assert_eq!(
        (
            record.meta.usage.input_tokens,
            record.meta.usage.output_tokens
        ),
        (10, 5),
        "the usage the fresh session reported first is counted once"
    );
    drop(record);

    remove_pause(&manager);
    manager.shutdown().await;
}

/// A Send on an idle thread with no live session whose queue front becomes
/// the turn: that turn is promoted and runs on a session started for it, so
/// its start-up report ends it too.
#[tokio::test]
async fn an_idle_send_whose_queue_front_runs_ends_on_its_startup_limit() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let (harness, injector) = FakeHarness::with_events(Vec::new()).with_event_injector();
    let (harness, sends) = harness.with_send_count();
    let manager = open_test_manager(harness, host.clone()).await;
    let mut events = manager.subscribe();

    let created = manager
        .create_thread(new_thread(host, workspace.path(), "first"))
        .await
        .expect("create thread");
    tokio::time::timeout(Duration::from_secs(10), sends.wait_for(1))
        .await
        .expect("the first prompt was never written");
    // The agent ends the turn and exits: the thread is idle with no session.
    injector.close_transport();
    injector.emit(HarnessEvent::TurnCompleted {
        status: TurnStatus::Completed,
        usage: Usage::default(),
    });
    let handle = manager
        .inner
        .handle(&created.thread_id)
        .await
        .expect("thread handle");
    let idle = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            {
                let record = handle.lock().await;
                if record.active.is_none() && record.live_session().is_none() {
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(idle.is_ok(), "the first turn never ended with its session");
    // A row left in the queue (as a restart leaves one): the next Send starts
    // that row and waits behind it.
    handle
        .lock()
        .await
        .meta
        .queued
        .push(crate::journal::StoredQueuedMessage {
            pr_news: Vec::new(),
            message: QueuedMessage {
                client_message_id: None,
                revision: 0,
                message_id: QueuedMessageId::new_uuid_v7(),
                text: "left in the queue".into(),
                attachments: Vec::new(),
                queued_at: Utc::now(),
                steerable: false,
                delivery_unknown: false,
            },
            ceiling: None,
            grant: None,
            item_id: None,
            automatic: false,
            replaces_binding: false,
            scheduled: None,
        });

    let pause = install_pause(&manager);
    tokio::time::timeout(
        Duration::from_secs(10),
        manager.send_message(&created.thread_id, "typed".into(), Vec::new()),
    )
    .await
    .expect("the send returns")
    .expect("send");
    reached(&pause.checked, "the front's claim").await;
    pause.resume.notify_one();
    reached(&pause.claimed, "the front's write").await;
    let front = {
        let record = tokio::time::timeout(Duration::from_secs(10), handle.lock())
            .await
            .expect("the record is free while the write waits");
        let active = record.active.as_ref().expect("the queue front's turn");
        assert!(active.promoted, "the queue's front is a promoted turn");
        assert!(
            active.dispatch.started_generation().is_some(),
            "a session was started for it"
        );
        active.turn_id.clone()
    };

    emit_startup_limit(&injector);
    wait_for_held(&handle).await;
    pause.write.notify_one();

    let status = limited_end(&mut events, &created.thread_id, &front).await;
    assert_eq!(status, TurnStatus::Failed);
    let record = handle.lock().await;
    assert_ne!(
        record.active.as_ref().map(|active| &active.turn_id),
        Some(&front),
        "the front's turn is not left running"
    );
    assert_eq!(
        (
            record.meta.usage.input_tokens,
            record.meta.usage.output_tokens
        ),
        (10, 5),
        "the usage the fresh session reported first is counted once"
    );
    drop(record);

    // The typed message waited behind the front and starts now; its own
    // delivery may be parked on the pause, which would hold the shutdown.
    remove_pause(&manager);
    pause.resume.notify_one();
    manager.shutdown().await;
}

/// The same report read before the claim, while the turn is still pending,
/// ends the turn directly: the session was started for it and has run no
/// other turn, so the turn fails with the limit and its prompt is not written.
#[tokio::test]
async fn a_limit_reported_before_the_claim_ends_the_turn_unwritten() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let (harness, injector) = FakeHarness::with_events(Vec::new()).with_event_injector();
    let (harness, sends) = harness.with_send_count();
    let manager = open_test_manager(harness, host.clone()).await;
    let mut events = manager.subscribe();

    let pause = install_pause(&manager);
    let created = manager
        .create_thread(new_thread(host, workspace.path(), "do the thing"))
        .await
        .expect("create thread");
    // The liveness check passed; the prompt is not claimed yet.
    reached(&pause.checked, "its claim").await;
    emit_startup_limit(&injector);
    let status = limited_end(&mut events, &created.thread_id, &created.turn_id).await;
    assert_eq!(status, TurnStatus::Failed);
    pause.resume.notify_one();

    let handle = manager
        .inner
        .handle(&created.thread_id)
        .await
        .expect("thread handle");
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
    // The delivery finds its turn gone and writes nothing.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(sends.get(), 0, "the ended turn's prompt is not written");

    remove_pause(&manager);
    manager.shutdown().await;
}

/// Waits until the active turn's dispatch has held at least `count` events.
async fn wait_for_holds(handle: &ThreadHandle, count: usize) {
    assert!(
        wait_until(|| handle.try_lock().is_ok_and(|record| {
            record
                .active
                .as_ref()
                .is_some_and(|active| active.dispatch.held_holds() >= count)
        }))
        .await,
        "the pump never held {count} events for the pending write"
    );
}

/// A finished turn's late output held before a promoted turn's write on the
/// same session is dropped, and the promoted turn's own first output, read
/// after its write began, is published under it.
///
/// The late words are held for the write attempt current at the claim. Once
/// the write begins, that attempt is no longer held. The hold used to keep its
/// stale owner when the turn's own first event arrived, so that event joined
/// the stale output and was dropped with it: the reply lost its opening, and a
/// limit or completion arriving first was lost the same way. Before that, the
/// stale output was re-tagged and published under the new turn.
#[tokio::test]
async fn a_promoted_turns_own_output_survives_a_late_update_held_before_its_write() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let (harness, injector) = FakeHarness::with_events(Vec::new()).with_event_injector();
    let (harness, sends) = harness.with_send_count();
    let (harness, sessions) = harness.with_session_count();
    // The first prompt runs; the promoted one waits in its write.
    let (harness, write) = harness.with_send_gate_after(1);
    let manager = open_test_manager(harness, host.clone()).await;
    let mut events = manager.subscribe();

    let created = manager
        .create_thread(new_thread(host, workspace.path(), "first"))
        .await
        .expect("create thread");
    tokio::time::timeout(Duration::from_secs(10), sends.wait_for(1))
        .await
        .expect("the first prompt was never written");
    manager
        .send_message(&created.thread_id, "queued".into(), Vec::new())
        .await
        .expect("queue");
    let handle = manager
        .inner
        .handle(&created.thread_id)
        .await
        .expect("thread handle");
    assert_eq!(handle.lock().await.meta.queued.len(), 1, "it waits");

    // The first turn ends on a live session, which takes the queued message.
    let pause = install_pause(&manager);
    injector.emit(HarnessEvent::TurnCompleted {
        status: TurnStatus::Completed,
        usage: Usage::default(),
    });
    let promoted = next_started_turn(&mut events, &[&created.turn_id]).await;
    reached(&pause.checked, "the promoted claim").await;
    pause.resume.notify_one();
    reached(&pause.claimed, "the promoted write").await;
    {
        let record = handle.lock().await;
        let active = record.active.as_ref().expect("the promoted turn");
        assert_eq!(active.turn_id, promoted);
        assert!(active.promoted, "the queue's message is a promoted turn");
        assert!(
            active.dispatch.started_generation().is_none(),
            "it runs on the session the first turn used"
        );
    }

    // The finished turn's last words arrive after the claim, before the write.
    injector.emit(HarnessEvent::TextDelta {
        text: "late words".into(),
    });
    wait_for_holds(&handle, 1).await;

    // The write begins and waits in the adapter.
    remove_pause(&manager);
    pause.write.notify_one();
    tokio::time::timeout(Duration::from_secs(10), sends.wait_for(2))
        .await
        .expect("the promoted write never began");

    // The promoted turn's own reply arrives while its write is pending.
    injector.emit(HarnessEvent::TextDelta {
        text: "own words".into(),
    });
    injector.emit(HarnessEvent::TurnCompleted {
        status: TurnStatus::Completed,
        usage: Usage::default(),
    });
    wait_for_holds(&handle, 2).await;
    write.release();

    let (mut late, mut own) = (0, 0);
    let status = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let wire = next_event(&mut events).await;
            match wire.event {
                Event::MessageDelta { turn_id, text, .. } => {
                    if text.contains("late words") {
                        late += 1;
                    }
                    if text.contains("own words") {
                        assert_eq!(turn_id, promoted, "its own words are the promoted turn's");
                        own += 1;
                    }
                }
                Event::TurnCompleted {
                    turn_id, status, ..
                } if turn_id == promoted => return status,
                _ => {}
            }
        }
    })
    .await
    .expect("the promoted turn never completed");
    assert_eq!(status, TurnStatus::Completed);
    assert_eq!(late, 0, "the finished turn's late words were published");
    assert_eq!(own, 1, "the promoted turn's own words were published");
    assert_eq!(sessions.get(), 1, "the session was reused");
    let record = handle.lock().await;
    assert!(record.active.is_none(), "no turn is left running");
    drop(record);

    manager.shutdown().await;
}
