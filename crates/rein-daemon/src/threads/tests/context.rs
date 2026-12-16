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

#[tokio::test]
async fn context_overflow_respects_capacity_and_background_tasks() {
    for busy in [true, false] {
        let host = HostId::new("host_context");
        let dir = tempfile::tempdir().unwrap();
        let mut script = if busy {
            vec![HarnessEvent::BackgroundWork {
                tasks: Vec::new(),
                wakeup_at: Some(Utc::now() + chrono::Duration::hours(1)),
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
