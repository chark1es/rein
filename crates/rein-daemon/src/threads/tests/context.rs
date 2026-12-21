use super::super::context as recovery;
use super::*;

fn completion(status: TurnStatus) -> HarnessEvent {
    HarnessEvent::TurnCompleted {
        status,
        usage: Usage::default(),
    }
}

fn overflow() -> Vec<HarnessEvent> {
    vec![
        HarnessEvent::Error {
            message: "Prompt is too long".into(),
            retryable: true,
        },
        completion(TurnStatus::Failed),
    ]
}

#[tokio::test]
async fn context_overflow_retries_the_same_turn_once_with_history() {
    for second_fails in [false, true] {
        let host = HostId::new("host_context");
        let dir = tempfile::tempdir().unwrap();
        let mut first = vec![HarnessEvent::TextDelta {
            text: "partial work".into(),
        }];
        first.extend(overflow());
        let second = if second_fails {
            overflow()
        } else {
            vec![completion(TurnStatus::Completed)]
        };
        let (harness, starts) = FakeHarness::with_events(vec![]).with_session_starts();
        let (harness, injector) = harness.with_event_injector();
        let (harness, prompts) = harness.with_sent_prompts();
        let manager = open_test_manager(harness, host.clone()).await;
        let mut events = manager.subscribe();
        manager
            .create_thread(new_thread(host, dir.path(), "my request"))
            .await
            .unwrap();
        assert!(wait_until(|| prompts.get().len() == 1).await);
        for event in first {
            injector.emit(event);
        }
        assert!(wait_until(|| prompts.get().len() == 2).await);
        for event in second {
            injector.emit(event);
        }
        let mut notes = 0;
        let mut errors = Vec::new();
        let mut turns = 0;
        loop {
            match next_event(&mut events).await.event {
                Event::TurnStarted { .. } => turns += 1,
                Event::ItemCompleted {
                    item:
                        Item::Message {
                            role: MessageRole::System,
                            text,
                            ..
                        },
                    ..
                } => {
                    assert_eq!(text, recovery::NOTE);
                    notes += 1;
                }
                Event::Error { message, .. } => errors.push(message),
                Event::TurnCompleted { status, .. } => {
                    assert_eq!(
                        status,
                        if second_fails {
                            TurnStatus::Failed
                        } else {
                            TurnStatus::Completed
                        }
                    );
                    break;
                }
                _ => {}
            }
        }
        assert_eq!((notes, turns), (1, 1));
        assert_eq!(errors.len(), usize::from(second_fails));
        assert_eq!(starts.get().len(), 2);
        assert!(starts.get()[1].resume_id.is_none());
        let prompts = prompts.get();
        assert_eq!(prompts.len(), 2);
        assert!(prompts[1].contains("partial work"), "{prompts:?}");
        assert!(prompts[1].ends_with("my request"));
        assert_eq!(prompts[1].matches("my request").count(), 1);
        manager.shutdown().await;
    }
}

/// Every dispatched turn opens its snapshot manifest before the prompt
/// leaves, with the File rewind Labs switch off too, so Revert can write back
/// a pre-turn first observation (ADR-222). A recovered retry is the same turn:
/// it keeps the original start, never a later one.
#[tokio::test]
async fn a_dispatched_turn_opens_its_manifest_and_a_recovered_retry_keeps_its_start() {
    let host = HostId::new("host_snapshots");
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (harness, injector) = FakeHarness::with_events(vec![]).with_event_injector();
    let (harness, prompts) = harness.with_sent_prompts();
    let manager = open_test_manager(harness, host.clone()).await;
    let store = Arc::new(crate::fs::SnapshotStore::new(data.path()).unwrap());
    manager.set_snapshot_store(Arc::clone(&store));
    manager.set_file_rewind_enabled(false);
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host, dir.path(), "my request"))
        .await
        .unwrap();
    assert!(wait_until(|| prompts.get().len() == 1).await);
    let opened = store
        .turn_opened_at(&created.thread_id, &created.turn_id)
        .expect("the turn opened its manifest at dispatch with Labs off");

    for event in overflow() {
        injector.emit(event);
    }
    assert!(wait_until(|| prompts.get().len() == 2).await);
    assert_eq!(
        store.turn_opened_at(&created.thread_id, &created.turn_id),
        Some(opened),
        "the recovered retry keeps the original start"
    );
    injector.emit(completion(TurnStatus::Completed));
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    manager.shutdown().await;
}

#[tokio::test]
async fn context_overflow_respects_capacity_and_background_tasks() {
    for busy in [true, false] {
        let host = HostId::new("host_context");
        let dir = tempfile::tempdir().unwrap();
        let mut script = if busy {
            vec![HarnessEvent::BackgroundWork {
                tasks: Vec::new(),
                wakeup_at: Some(Utc::now() + chrono::Duration::hours(1)),
                crons: Vec::new(),
            }]
        } else {
            vec![HarnessEvent::ContextUsage {
                used_tokens: 8,
                window: Some(8),
                source: rein_harness::ContextSource::Request,
            }]
        };
        script.extend(overflow());
        let (harness, starts) = FakeHarness::with_events(vec![]).with_session_starts();
        let (harness, injector) = harness.with_event_injector();
        let (harness, prompts) = harness.with_sent_prompts();
        let manager = open_test_manager(harness, host.clone()).await;
        let mut events = manager.subscribe();
        let created = manager
            .create_thread(new_thread(host, dir.path(), "my request"))
            .await
            .unwrap();
        assert!(wait_until(|| prompts.get().len() == 1).await);
        for event in script {
            injector.emit(event);
        }
        let message = next_error(&mut events).await;
        assert_eq!(
            message,
            if busy {
                recovery::BUSY
            } else {
                recovery::TOO_LARGE
            }
        );
        assert_eq!(next_turn_status(&mut events).await, TurnStatus::Failed);
        assert_eq!(starts.get().len(), 1);
        let handle = manager.inner.handle(&created.thread_id).await.unwrap();
        let record = handle.lock().await;
        assert!(record.live_session().is_some());
        if busy {
            assert!(
                record
                    .waits
                    .holds_session(record.session.generation().unwrap())
            );
        }
        drop(record);
        manager.shutdown().await;
    }
}

/// A scheduled job (`/loop`) is not work context recovery waits for
/// (ADR-228): a full context cannot run it either, and the person cannot ask
/// the agent to cancel it. Recovery starts the fresh session, and the thread
/// says the job stopped.
#[tokio::test]
async fn context_overflow_recovers_even_while_a_cron_job_keeps_the_session() {
    let host = HostId::new("host_context_cron");
    let dir = tempfile::tempdir().unwrap();
    let (harness, starts) = FakeHarness::with_events(vec![]).with_session_starts();
    let (harness, injector) = harness.with_event_injector();
    let (harness, prompts) = harness.with_sent_prompts();
    let manager = open_test_manager(harness, host.clone()).await;
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host, dir.path(), "my request"))
        .await
        .unwrap();
    assert!(wait_until(|| prompts.get().len() == 1).await);
    injector.emit(HarnessEvent::BackgroundWork {
        tasks: Vec::new(),
        wakeup_at: None,
        crons: vec![rein_harness::NativeCron {
            job_id: "j1".into(),
            fires_at: None,
        }],
    });
    for event in overflow() {
        injector.emit(event);
    }
    assert!(
        wait_until(|| prompts.get().len() == 2).await,
        "recovery retried the turn on a fresh session"
    );
    assert_eq!(starts.get().len(), 2);
    injector.emit(completion(TurnStatus::Completed));
    let mut notice = None;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match next_event(&mut events).await.event {
                Event::Error { message, .. } => {
                    assert_ne!(message, recovery::BUSY);
                    if message.contains("scheduled job") {
                        notice = Some(message);
                    }
                }
                Event::TurnCompleted { status, .. } => {
                    assert_eq!(status, TurnStatus::Completed);
                    return;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("the recovered turn completed");
    let notice = notice.expect("the thread says the scheduled job stopped");
    assert!(notice.contains("1 scheduled job"), "{notice}");
    let handle = manager.inner.handle(&created.thread_id).await.unwrap();
    let record = handle.lock().await;
    let generation = record.session.generation().unwrap();
    assert_eq!(record.waits.crons_of(generation), 0);
    drop(record);
    manager.shutdown().await;
}

#[tokio::test]
async fn context_overflow_on_write_reuses_earlier_turns_and_ignores_transport_text() {
    for protocol in [true, false] {
        let host = HostId::new("host_write");
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeHarness::new();
        let fake = if protocol {
            fake.with_protocol_failure_after(1, "context_length_exceeded")
        } else {
            fake.with_send_failure_after(1, "context_length_exceeded")
        };
        let (fake, starts) = fake.with_session_starts();
        let (fake, prompts) = fake.with_sent_prompts();
        let manager = open_test_manager(fake, host.clone()).await;
        let mut events = manager.subscribe();
        let created = manager
            .create_thread(new_thread(host, dir.path(), "initial brief"))
            .await
            .unwrap();
        assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
        let sent = manager
            .send_message(&created.thread_id, "follow-up".into(), vec![])
            .await
            .unwrap();
        let status = settled_turn(&mut events, &sent.turn_id).await;
        if protocol {
            assert_eq!(status, TurnStatus::Completed);
            assert_eq!(starts.get().len(), 2);
            let written = prompts.get();
            let retry = written.last().unwrap();
            assert!(retry.contains("User:\ninitial brief"));
            assert!(retry.contains("Assistant:\necho: initial brief"));
            assert_eq!(retry.matches("follow-up").count(), 1);
            assert!(retry.ends_with("follow-up"));
        } else {
            assert_eq!(status, TurnStatus::Failed);
            assert_eq!(starts.get().len(), 1);
        }
        manager.shutdown().await;
    }
}

#[tokio::test]
async fn context_overflow_numbers_disjoint_gaps_in_the_readable_transcript() {
    let host = HostId::new("host_gaps");
    let dir = tempfile::tempdir().unwrap();
    let (fake, injector) = FakeHarness::with_events(vec![]).with_event_injector();
    let (fake, prompts) = fake.with_sent_prompts();
    let manager = open_test_manager(fake, host.clone()).await;
    let mut events = manager.subscribe();
    let big = "x".repeat(70_000);
    let created = manager
        .create_thread(new_thread(host, dir.path(), &big))
        .await
        .unwrap();
    assert!(wait_until(|| prompts.get().len() == 1).await);
    injector.emit(HarnessEvent::TextDelta {
        text: "prior reply".into(),
    });
    injector.emit(completion(TurnStatus::Completed));
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    manager
        .send_message(&created.thread_id, "continue".into(), vec![])
        .await
        .unwrap();
    assert!(wait_until(|| prompts.get().len() == 2).await);
    injector.emit(HarnessEvent::TextDelta {
        text: format!("partial {big}"),
    });
    for event in overflow() {
        injector.emit(event);
    }
    assert!(wait_until(|| prompts.get().len() == 3).await);
    let history = manager.readable_history(&created.thread_id).await.unwrap();
    assert_eq!(history[0].text, big);
    assert_eq!(history[2].text, "continue");
    assert!(history[3].text.starts_with("partial"));
    let prompt = &prompts.get()[2];
    assert!(prompt.contains("prior reply"));
    assert!(
        prompt.contains("omitted: 1, 4. If you need an entry"),
        "{prompt}"
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn context_overflow_keeps_history_at_the_prompt_cap_and_a_pointer_without_room() {
    for window in [128_000, 32_000, 16_200] {
        let host = HostId::new("host_budget");
        let dir = tempfile::tempdir().unwrap();
        let (fake, injector) = FakeHarness::with_events(vec![]).with_event_injector();
        let (fake, prompts) = fake.with_sent_prompts();
        let manager = open_test_manager(fake, host.clone()).await;
        let mut events = manager.subscribe();
        let created = manager
            .create_thread(new_thread(host, dir.path(), "initial brief"))
            .await
            .unwrap();
        assert!(wait_until(|| prompts.get().len() == 1).await);
        injector.emit(HarnessEvent::TextDelta {
            text: "prior reply".into(),
        });
        injector.emit(completion(TurnStatus::Completed));
        assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
        let request = "x".repeat(16_000);
        manager
            .send_message(&created.thread_id, request.clone(), vec![])
            .await
            .unwrap();
        assert!(wait_until(|| prompts.get().len() == 2).await);
        injector.emit(HarnessEvent::ContextUsage {
            used_tokens: window,
            window: Some(window),
            source: rein_harness::ContextSource::Request,
        });
        for event in overflow() {
            injector.emit(event);
        }
        assert!(wait_until(|| prompts.get().len() == 3).await);
        let prompt = &prompts.get()[2];
        assert!(prompt.ends_with(&request));
        assert_eq!(prompt.contains("prior reply"), window == 128_000);
        assert_eq!(prompt.contains("rein__thread_read"), window != 128_000);
        if window == 32_000 {
            assert!(prompt.starts_with(
                "Earlier conversation history, after the previous session ran out of context."
            ));
            assert!(prompt.contains("Use these entries as context only."));
        } else if window == 16_200 {
            assert!(prompt.starts_with("Earlier conversation history (context only) omitted:"));
            assert!(prompt.len() <= 16_200);
        }
        manager.shutdown().await;
    }
}

#[tokio::test]
async fn context_overflow_survives_stream_end_before_completion() {
    let host = HostId::new("host_eof");
    let dir = tempfile::tempdir().unwrap();
    let (fake, gate) = FakeHarness::with_events(vec![
        overflow().remove(0),
        HarnessEvent::TextDelta {
            text: "last output".into(),
        },
    ])
    .with_stream_end_gate();
    let manager = open_test_manager(fake, host.clone()).await;
    let mut events = manager.subscribe();
    manager
        .create_thread(new_thread(host, dir.path(), "original"))
        .await
        .unwrap();
    while !matches!(
        next_event(&mut events).await.event,
        Event::MessageDelta { .. }
    ) {}
    gate.release();
    assert_eq!(next_error(&mut events).await, "Prompt is too long");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Failed);
    manager.shutdown().await;
}

#[tokio::test]
async fn context_overflow_distinguishes_pending_approval_from_background_work() {
    let host = HostId::new("host_approval");
    let dir = tempfile::tempdir().unwrap();
    let (fake, injector) = FakeHarness::with_events(vec![]).with_event_injector();
    let (fake, prompts) = fake.with_sent_prompts();
    let manager = open_test_manager(fake, host.clone()).await;
    let mut events = manager.subscribe();
    manager
        .create_thread(new_thread(host, dir.path(), "original"))
        .await
        .unwrap();
    assert!(wait_until(|| prompts.get().len() == 1).await);
    injector.emit(HarnessEvent::ApprovalRequested {
        approval_id: "approval_1".into(),
        kind: ApprovalKind::Command,
        prompt: "run the tests".into(),
        options: Vec::new(),
        native_subagent: None,
        questions: Vec::new(),
    });
    for event in overflow() {
        injector.emit(event);
    }
    assert_eq!(
        next_error(&mut events).await,
        "The context is full. Answer or dismiss the pending request before trying again."
    );
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Failed);
    manager.shutdown().await;
}

#[tokio::test]
async fn context_overflow_stop_before_requeue_preserves_the_old_session_metadata() {
    let host = HostId::new("host_stop");
    let dir = tempfile::tempdir().unwrap();
    let (fake, injector) = FakeHarness::with_events(vec![]).with_event_injector();
    let (fake, prompts) = fake.with_sent_prompts();
    let manager = open_test_manager(fake, host.clone()).await;
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host, dir.path(), "original"))
        .await
        .unwrap();
    let handle = manager.inner.handle(&created.thread_id).await.unwrap();
    assert!(
        wait_until(|| prompts.get().len() == 1
            && handle.try_lock().is_ok_and(|r| r.meta.resume_id.is_some()))
        .await
    );
    let dispatch = handle
        .lock()
        .await
        .active
        .as_ref()
        .unwrap()
        .dispatch
        .clone();
    let pause = Arc::new(RecoverPause::default());
    dispatch.pause_recovery_at(pause.clone());
    for event in overflow() {
        injector.emit(event);
    }
    tokio::time::timeout(Duration::from_secs(10), pause.inspected.notified())
        .await
        .unwrap();
    assert!(matches!(dispatch.stop(), StopOutcome::AlreadySent));
    pause.resume.notify_one();
    next_turn_status(&mut events).await;
    {
        let record = handle.lock().await;
        assert!(record.live_session().is_some());
        assert!(record.meta.resume_id.is_some());
        assert!(!record.meta.handoff_pending);
    }
    let saved = manager.inner.journal.list_threads().await.unwrap();
    assert!(saved[0].resume_id.is_some() && !saved[0].handoff_pending);
    manager.shutdown().await;
}

#[tokio::test]
async fn context_overflow_injects_once_per_native_session_and_fences_uncertain_writes() {
    use rein_harness::HistoryFailure;
    for failure in [
        None,
        Some(HistoryFailure::Injection),
        Some(HistoryFailure::TurnStart),
    ] {
        let host = HostId::new("host_native");
        let dir = tempfile::tempdir().unwrap();
        let (fake, history) = FakeHarness::with_events(vec![])
            .with_kind(HarnessKind::Codex)
            .with_native_history(failure);
        let (fake, starts) = fake.with_session_starts();
        let (fake, prompts) = fake.with_sent_prompts();
        let (fake, injector) = fake.with_event_injector();
        let manager = open_test_manager(fake, host.clone()).await;
        let mut events = manager.subscribe();
        let mut spec = new_thread(host, dir.path(), "original");
        spec.harness = HarnessKind::Codex;
        let created = manager.create_thread(spec).await.unwrap();
        assert!(wait_until(|| prompts.get().len() == 1).await);
        injector.emit(HarnessEvent::TextDelta {
            text: "partial work".into(),
        });
        for event in overflow() {
            injector.emit(event);
        }
        let handle = manager.inner.handle(&created.thread_id).await.unwrap();
        if failure.is_some() {
            assert_eq!(next_turn_status(&mut events).await, TurnStatus::Failed);
            {
                let record = handle.lock().await;
                assert!(record.live_session().is_none());
                assert!(record.meta.resume_id.is_none());
                assert!(record.meta.handoff_pending);
            }
            let saved = manager.inner.journal.list_threads().await.unwrap();
            assert!(saved[0].resume_id.is_none() && saved[0].handoff_pending);
            manager
                .send_message(&created.thread_id, "retry".into(), vec![])
                .await
                .unwrap();
        }
        assert!(wait_until(|| prompts.get().len() == 2).await);
        assert_eq!(
            prompts.get()[1],
            if failure.is_some() {
                "retry"
            } else {
                "original"
            }
        );
        assert_eq!(history.get().len(), 1 + usize::from(failure.is_some()));
        for attempt in history.get() {
            assert_eq!(
                attempt
                    .iter()
                    .filter(|(_, text)| text.contains("partial work"))
                    .count(),
                1
            );
        }
        assert_eq!(starts.get().len(), history.get().len() + 1);
        assert!(starts.get().iter().all(|spec| spec.resume_id.is_none()));
        injector.emit(completion(TurnStatus::Completed));
        assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
        assert!(!handle.lock().await.meta.handoff_pending);
        manager.shutdown().await;
    }
}

fn compaction(phase: rein_protocol::CompactionStatus) -> HarnessEvent {
    HarnessEvent::Compaction {
        trigger: rein_protocol::CompactionTrigger::Manual,
        phase,
        pre_tokens: Some(190_000),
        post_tokens: (phase == rein_protocol::CompactionStatus::Completed).then_some(30_000),
        native_summary: None,
        error: None,
    }
}

/// What a test saw of one turn until it completed.
#[derive(Debug, Default)]
struct Seen {
    notes: usize,
    errors: Vec<String>,
    turns: usize,
    overflow_records: usize,
    status: Option<TurnStatus>,
}

async fn watch_turn(events: &mut broadcast::Receiver<WireEvent>) -> Seen {
    let mut seen = Seen::default();
    loop {
        match next_event(events).await.event {
            Event::TurnStarted { .. } => seen.turns += 1,
            Event::ItemCompleted {
                item:
                    Item::Message {
                        role: MessageRole::System,
                        text,
                        ..
                    },
                ..
            } if text == recovery::NOTE => seen.notes += 1,
            Event::Error { message, .. } => seen.errors.push(message),
            Event::CompactionRecorded { record, .. } | Event::CompactionUpdated { record, .. }
                if record.trigger == rein_protocol::CompactionTrigger::Overflow
                    && record.status == rein_protocol::CompactionStatus::Completed =>
            {
                seen.overflow_records += 1;
            }
            Event::TurnCompleted { status, .. } => {
                seen.status = Some(status);
                return seen;
            }
            _ => {}
        }
    }
}

/// A Claude Code `prompt_too_long` first asks the session to compact in
/// place (ADR-245, DESIGN §5.1): `/compact` goes on the same session, and
/// once the harness reports the compaction the refused prompt goes again
/// there, with no fresh session and no handoff.
#[tokio::test]
async fn a_context_refusal_compacts_in_place_and_sends_the_prompt_again_on_the_same_session() {
    let host = HostId::new("host_context");
    let dir = tempfile::tempdir().unwrap();
    let (harness, starts) = FakeHarness::with_events(vec![])
        .with_overflow_compaction()
        .with_session_starts();
    let (harness, injector) = harness.with_event_injector();
    let (harness, prompts) = harness.with_sent_prompts();
    let manager = open_test_manager(harness, host.clone()).await;
    let mut events = manager.subscribe();
    manager
        .create_thread(new_thread(host, dir.path(), "my request"))
        .await
        .unwrap();
    assert!(wait_until(|| prompts.get().len() == 1).await);
    injector.emit(HarnessEvent::TextDelta {
        text: "partial work".into(),
    });
    for event in overflow() {
        injector.emit(event);
    }
    assert!(wait_until(|| prompts.get().len() == 2).await);
    assert_eq!(prompts.get()[1], "/compact");
    injector.emit(compaction(rein_protocol::CompactionStatus::Running));
    injector.emit(compaction(rein_protocol::CompactionStatus::Completed));
    injector.emit(completion(TurnStatus::Completed));
    assert!(wait_until(|| prompts.get().len() == 3).await);
    let again = prompts.get()[2].clone();
    assert!(again.ends_with("my request"), "{again}");
    assert!(!again.contains("partial work"), "no handoff: {again}");
    injector.emit(completion(TurnStatus::Completed));
    let seen = watch_turn(&mut events).await;
    assert_eq!(seen.status, Some(TurnStatus::Completed), "{seen:?}");
    assert_eq!((seen.turns, seen.notes), (1, 0), "{seen:?}");
    assert!(seen.errors.is_empty(), "{seen:?}");
    assert!(seen.overflow_records >= 1, "{seen:?}");
    assert_eq!(starts.get().len(), 1, "the same session");
    manager.shutdown().await;
}

/// A `/compact` that fails, or a refused prompt that the compacted session
/// refuses again, falls back to the ADR-177 fresh session with history.
#[tokio::test]
async fn a_failed_native_compaction_falls_back_to_a_fresh_session() {
    for refused_again in [false, true] {
        let host = HostId::new("host_context");
        let dir = tempfile::tempdir().unwrap();
        let (harness, starts) = FakeHarness::with_events(vec![])
            .with_overflow_compaction()
            .with_session_starts();
        let (harness, injector) = harness.with_event_injector();
        let (harness, prompts) = harness.with_sent_prompts();
        let manager = open_test_manager(harness, host.clone()).await;
        let mut events = manager.subscribe();
        manager
            .create_thread(new_thread(host, dir.path(), "my request"))
            .await
            .unwrap();
        assert!(wait_until(|| prompts.get().len() == 1).await);
        injector.emit(HarnessEvent::TextDelta {
            text: "partial work".into(),
        });
        for event in overflow() {
            injector.emit(event);
        }
        assert!(wait_until(|| prompts.get().len() == 2).await);
        assert_eq!(prompts.get()[1], "/compact");
        let fresh_at = if refused_again {
            // The compaction works, the prompt goes again, and the provider
            // still refuses it: no second `/compact`.
            injector.emit(compaction(rein_protocol::CompactionStatus::Completed));
            injector.emit(completion(TurnStatus::Completed));
            assert!(wait_until(|| prompts.get().len() == 3).await);
            for event in overflow() {
                injector.emit(event);
            }
            3
        } else {
            injector.emit(compaction(rein_protocol::CompactionStatus::Failed));
            injector.emit(completion(TurnStatus::Failed));
            2
        };
        assert!(wait_until(|| starts.get().len() == 2).await);
        assert!(wait_until(|| prompts.get().len() == fresh_at + 1).await);
        let fresh = prompts.get()[fresh_at].clone();
        assert!(fresh.contains("partial work"), "{fresh}");
        assert!(fresh.ends_with("my request"), "{fresh}");
        assert!(starts.get()[1].resume_id.is_none());
        injector.emit(completion(TurnStatus::Completed));
        let seen = watch_turn(&mut events).await;
        assert_eq!(seen.status, Some(TurnStatus::Completed), "{seen:?}");
        assert_eq!((seen.turns, seen.notes), (1, 1), "{seen:?}");
        manager.shutdown().await;
    }
}

/// A `/compact` that hangs past its deadline does not hold the turn: the
/// hung session is shut down and a fresh session carries the prompt.
#[tokio::test]
async fn a_hung_native_compaction_falls_back_at_its_deadline() {
    let host = HostId::new("host_context");
    let dir = tempfile::tempdir().unwrap();
    let (harness, starts) = FakeHarness::with_events(vec![])
        .with_overflow_compaction()
        .with_session_starts();
    let (harness, injector) = harness.with_event_injector();
    let (harness, prompts) = harness.with_sent_prompts();
    let manager = open_test_manager(harness, host.clone()).await;
    manager.set_overflow_compact_deadline(Duration::from_millis(200));
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host, dir.path(), "my request"))
        .await
        .unwrap();
    assert!(wait_until(|| prompts.get().len() == 1).await);
    for event in overflow() {
        injector.emit(event);
    }
    assert!(wait_until(|| prompts.get().len() == 2).await);
    assert_eq!(prompts.get()[1], "/compact");
    injector.emit(compaction(rein_protocol::CompactionStatus::Running));
    // Nothing more: the compaction hangs.
    assert!(wait_until(|| starts.get().len() == 2).await);
    assert!(wait_until(|| prompts.get().len() == 3).await);
    assert!(prompts.get()[2].ends_with("my request"));
    injector.emit(completion(TurnStatus::Completed));
    let seen = watch_turn(&mut events).await;
    assert_eq!(seen.status, Some(TurnStatus::Completed), "{seen:?}");
    assert_eq!((seen.turns, seen.notes), (1, 1), "{seen:?}");
    // The hung compaction's row ended failed when the fallback took the
    // turn (ADR-245): it does not say "Compacting…" for good.
    let journaled = manager
        .inner
        .journal
        .read_wire_since(&created.thread_id, 0)
        .await
        .unwrap();
    let records = super::super::checkpoints::visible_records(&journaled);
    let harness = records
        .iter()
        .find(|record| record.owner == rein_protocol::CompactionOwner::Harness)
        .expect("the harness's record");
    assert_eq!(harness.status, rein_protocol::CompactionStatus::Failed);
    assert!(harness.ended_at.is_some());
    assert!(
        records
            .iter()
            .all(|record| record.status != rein_protocol::CompactionStatus::Running),
        "{records:?}"
    );
    manager.shutdown().await;
}

/// A retry after a compaction cut the context (a new memory session key)
/// gets its own memory budget; a retry under the same key shares the first,
/// however long ago it started.
#[tokio::test(start_paused = true)]
async fn a_retry_after_a_cut_gets_its_own_memory_budget() {
    let dispatch = TurnDispatch::new_for_work(
        TurnId::new("turn_memory"),
        rein_harness::UserInput {
            text: "go".into(),
            attachments: Vec::new(),
        },
        None,
        None,
    );
    let budget = Duration::from_millis(150);
    let first = dispatch.memory_deadline(budget, "thread:boot:0");
    tokio::time::advance(Duration::from_secs(5)).await;
    // The same key: the deadline that already passed.
    assert_eq!(dispatch.memory_deadline(budget, "thread:boot:0"), first);
    // A compaction moved the epoch: a whole new budget from now.
    let after_cut = dispatch.memory_deadline(budget, "thread:boot:1");
    assert_eq!(after_cut, tokio::time::Instant::now() + budget);
    assert!(after_cut > first);
}
