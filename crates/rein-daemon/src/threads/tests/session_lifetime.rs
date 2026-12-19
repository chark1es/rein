//! A session's lifetime respects the work it still runs (ADR-228): a settings
//! change does not end background agents, a usage limit that lands after Stop
//! does not resume the thread, and scheduled jobs keep an idle session.

use super::*;
use rein_harness::{NativeBackgroundTask, NativeCron};

/// Waits, bounded, for the session shutdowns `wait` waits for.
async fn shut_down(wait: impl std::future::Future<Output = ()>) {
    tokio::time::timeout(Duration::from_secs(10), wait)
        .await
        .expect("the session was never shut down");
}

fn agent_task(id: &str) -> NativeBackgroundTask {
    NativeBackgroundTask {
        task_id: id.into(),
        kind: rein_protocol::WaitTaskKind::Agent,
        label: Some("review the diff".into()),
    }
}

fn background(tasks: Vec<NativeBackgroundTask>, crons: Vec<NativeCron>) -> HarnessEvent {
    HarnessEvent::BackgroundWork {
        tasks,
        wakeup_at: None,
        crons,
    }
}

/// Waits until the live session's waits satisfy `ready`.
async fn wait_for_waits(
    manager: &ThreadManager,
    thread_id: &ThreadId,
    ready: impl Fn(&crate::thread_waits::ThreadWaits, u64) -> bool,
) {
    let handle = manager.inner.handle(thread_id).await.expect("handle");
    assert!(
        wait_until(|| {
            handle.try_lock().is_ok_and(|record| {
                record
                    .session
                    .generation()
                    .is_some_and(|generation| ready(&record.waits, generation))
            })
        })
        .await,
        "the session's background work never arrived"
    );
}

#[tokio::test]
async fn a_settings_change_keeps_a_session_whose_background_agent_the_thread_waits_on() {
    let (harness, injector) = FakeHarness::new()
        .with_resumable_sessions()
        .with_unswitchable_settings()
        .with_event_injector();
    let (harness, shutdowns) = harness.with_shutdown_count();
    let (harness, sessions) = harness.with_session_count();
    let (manager, _clock, thread_id, _workspace) = idle_session_manager(harness).await;
    assert_eq!(sessions.get(), 1);

    // The turn ended, but a background agent still runs inside the process:
    // the thread is Waiting on it.
    injector.emit(background(vec![agent_task("a1")], Vec::new()));
    wait_for_waits(&manager, &thread_id, |waits, generation| {
        waits.runs_waited_work(generation)
    })
    .await;

    // The session cannot take the effort in place. Before ADR-228 the change
    // shut it down at once, killing the agent and losing its result.
    let summary = manager
        .set_thread_reasoning_effort(&thread_id, Some("high".into()))
        .await
        .expect("the change is recorded");
    assert_eq!(summary.reasoning_effort.as_deref(), Some("high"));
    tokio::task::yield_now().await;
    assert!(
        session_is_live(&manager, &thread_id).await,
        "the session running the background agent is kept"
    );
    assert_eq!(shutdowns.get(), 0);

    // The person's message would need a fresh session: it is refused with
    // what to do, not run on an effort they did not pick.
    let refused = manager
        .send_message(&thread_id, "next".into(), Vec::new())
        .await
        .expect_err("the send is refused while the agent runs");
    match refused {
        ManagerError::Refused { message, hint } => {
            assert_eq!(message, BACKGROUND_WORK_BLOCKS_CHANGE);
            assert!(hint.is_some_and(|hint| hint.contains("press Stop")));
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert_eq!(shutdowns.get(), 0);

    // The agent finished: the next message starts a session with the effort.
    injector.emit(background(Vec::new(), Vec::new()));
    wait_for_waits(&manager, &thread_id, |waits, generation| {
        !waits.runs_waited_work(generation)
    })
    .await;
    manager
        .send_message(&thread_id, "next".into(), Vec::new())
        .await
        .expect("the send starts a fresh session");
    wait_for_idle(&manager, &thread_id).await;
    assert!(wait_until(|| sessions.get() == 2).await);
    shut_down(shutdowns.wait_for(1)).await;
}

/// The refusal's other way out: Stop on the Waiting thread releases the
/// wait (ADR-078), and the next message starts a fresh session with the new
/// effort, which ends the old work.
#[tokio::test]
async fn stop_on_the_waiting_thread_lets_the_next_message_start_a_session_with_the_change() {
    let (harness, injector) = FakeHarness::new()
        .with_resumable_sessions()
        .with_unswitchable_settings()
        .with_event_injector();
    let (harness, shutdowns) = harness.with_shutdown_count();
    let (harness, sessions) = harness.with_session_count();
    let (manager, _clock, thread_id, _workspace) = idle_session_manager(harness).await;
    injector.emit(background(vec![agent_task("a1")], Vec::new()));
    wait_for_waits(&manager, &thread_id, |waits, generation| {
        waits.runs_waited_work(generation)
    })
    .await;
    manager
        .set_thread_reasoning_effort(&thread_id, Some("high".into()))
        .await
        .expect("the change is recorded");
    manager
        .send_message(&thread_id, "next".into(), Vec::new())
        .await
        .expect_err("the send is refused while the agent runs");

    // Stop on the Waiting thread ends the wait only; the session stays.
    manager.interrupt(&thread_id).await.expect("stop waiting");
    assert!(session_is_live(&manager, &thread_id).await);
    assert_eq!(shutdowns.get(), 0);

    manager
        .send_message(&thread_id, "next".into(), Vec::new())
        .await
        .expect("after Stop the send starts a fresh session");
    wait_for_idle(&manager, &thread_id).await;
    assert!(wait_until(|| sessions.get() == 2).await);
    shut_down(shutdowns.wait_for(1)).await;
    let handle = manager.inner.handle(&thread_id).await.expect("handle");
    let record = handle.lock().await;
    assert_eq!(
        record
            .session_settings
            .as_ref()
            .and_then(|settings| settings.reasoning_effort.as_deref()),
        Some("high"),
        "the fresh session runs the effort the person picked"
    );
}

#[tokio::test]
async fn a_dev_server_alone_does_not_hold_back_a_settings_change() {
    // A plain background command (as often a dev server) is not something the
    // thread waits on, and nothing would tell the person what to wait for.
    let (harness, injector) = FakeHarness::new()
        .with_resumable_sessions()
        .with_unswitchable_settings()
        .with_event_injector();
    let (harness, shutdowns) = harness.with_shutdown_count();
    let (manager, _clock, thread_id, _workspace) = idle_session_manager(harness).await;
    injector.emit(background(
        vec![NativeBackgroundTask {
            task_id: "srv".into(),
            kind: rein_protocol::WaitTaskKind::Command,
            label: Some("npm run dev".into()),
        }],
        Vec::new(),
    ));
    wait_for_waits(&manager, &thread_id, |waits, generation| {
        waits.holds_session(generation)
    })
    .await;
    manager
        .set_thread_reasoning_effort(&thread_id, Some("high".into()))
        .await
        .expect("the change is recorded");
    shut_down(shutdowns.wait_for(1)).await;
    assert!(!session_is_live(&manager, &thread_id).await);
}

/// A thread whose second turn is running on a fake session that ignores
/// interrupts, with a meter to arm resumes on.
async fn limited_thread(
    ignore_interrupt: bool,
) -> (
    ThreadManager,
    broadcast::Receiver<WireEvent>,
    ThreadId,
    TurnId,
    rein_harness::EventInjector,
    Arc<rein_meter::MeterHub>,
    tempfile::TempDir,
) {
    let workspace = tempfile::tempdir().expect("tempdir");
    let harness = FakeHarness::new();
    let harness = if ignore_interrupt {
        harness.with_ignored_interrupt()
    } else {
        harness
    };
    let (harness, injector) = harness.with_event_injector();
    let (harness, _completion) = harness.with_later_completion_gate();
    let (harness, sends) = harness.with_send_count();
    let host = HostId::new("host_test");
    let manager = open_test_manager(harness, host.clone()).await;
    let meter = Arc::new(rein_meter::MeterHub::in_memory().await.expect("meter"));
    manager.set_meter(Arc::clone(&meter));
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host, workspace.path(), "first"))
        .await
        .expect("create");
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(10), next_turn_status(&mut events))
            .await
            .expect("the first turn completed"),
        TurnStatus::Completed
    );
    let second = manager
        .send_message(&created.thread_id, "second".into(), Vec::new())
        .await
        .expect("send");
    sends.wait_for(2).await;
    (
        manager,
        events,
        created.thread_id,
        second.turn_id,
        injector,
        meter,
        workspace,
    )
}

fn limit(reset_at: DateTime<Utc>) -> HarnessEvent {
    HarnessEvent::LimitHit {
        reset_at: Some(reset_at),
        auto_resume: true,
    }
}

/// Waits until the thread records a usage limit.
async fn wait_for_limit(manager: &ThreadManager, thread_id: &ThreadId) {
    let handle = manager.inner.handle(thread_id).await.expect("handle");
    assert!(
        wait_until(|| handle.try_lock().is_ok_and(|record| record.limit.is_some())).await,
        "the limit was never recorded"
    );
}

#[tokio::test]
async fn a_limit_that_lands_after_stop_does_not_resume_the_thread() {
    let (manager, mut events, thread_id, turn_id, injector, meter, _workspace) =
        limited_thread(false).await;
    manager.interrupt(&thread_id).await.expect("stop");
    let (stopped, status) =
        tokio::time::timeout(Duration::from_secs(10), next_turn_completion(&mut events))
            .await
            .expect("the stopped turn settled");
    assert_eq!((stopped, status), (turn_id, TurnStatus::Interrupted));

    // The CLI's last frames still carry the limit the stopped run hit.
    injector.emit(limit(Utc::now() + chrono::Duration::minutes(30)));
    wait_for_limit(&manager, &thread_id).await;
    assert!(
        meter.schedules().await.expect("schedules").is_empty(),
        "a stopped thread must not restart its work at the reset"
    );
    let handle = manager.inner.handle(&thread_id).await.expect("handle");
    assert!(!handle.lock().await.auto_resume_armed());
}

#[tokio::test]
async fn a_limit_that_lands_while_stop_is_on_its_way_does_not_resume_the_thread() {
    // The CLI has not answered the interrupt yet when the limit arrives.
    let (manager, mut events, thread_id, turn_id, injector, meter, _workspace) =
        limited_thread(true).await;
    manager.interrupt(&thread_id).await.expect("stop");
    injector.emit(limit(Utc::now() + chrono::Duration::minutes(30)));
    wait_for_limit(&manager, &thread_id).await;
    assert!(meter.schedules().await.expect("schedules").is_empty());
    injector.emit(HarnessEvent::TurnCompleted {
        status: TurnStatus::Interrupted,
        usage: Usage::default(),
    });
    let (stopped, _) =
        tokio::time::timeout(Duration::from_secs(10), next_turn_completion(&mut events))
            .await
            .expect("the stopped turn settled");
    assert_eq!(stopped, turn_id);
    assert!(meter.schedules().await.expect("schedules").is_empty());
}

#[tokio::test]
async fn a_limit_without_a_stop_still_arms_the_resume() {
    let (manager, _events, thread_id, _turn_id, injector, meter, _workspace) =
        limited_thread(false).await;
    injector.emit(limit(Utc::now() + chrono::Duration::minutes(30)));
    wait_for_limit(&manager, &thread_id).await;
    let handle = manager.inner.handle(&thread_id).await.expect("handle");
    assert!(
        wait_until(|| handle
            .try_lock()
            .is_ok_and(|record| record.auto_resume_armed()))
        .await,
        "a limit the person did not stop arms the resume"
    );
    assert_eq!(meter.schedules().await.expect("schedules").len(), 1);
}

fn cron(id: &str) -> NativeCron {
    NativeCron {
        job_id: id.into(),
        fires_at: None,
    }
}

#[tokio::test]
async fn a_cron_job_keeps_an_idle_session_past_the_timeout_and_a_settle() {
    let (harness, injector) = FakeHarness::new()
        .with_resumable_sessions()
        .with_event_injector();
    let (harness, shutdowns) = harness.with_shutdown_count();
    let (manager, clock, thread_id, _workspace) = idle_session_manager(harness).await;
    // `/loop 15m check the deploy`: the job lives only in this process.
    injector.emit(background(Vec::new(), vec![cron("j1")]));
    wait_for_waits(&manager, &thread_id, |waits, generation| {
        waits.crons_of(generation) == 1
    })
    .await;

    manager.inner.tick().await;
    clock.advance(chrono::Duration::minutes(30));
    manager.inner.tick().await;
    assert!(
        session_is_live(&manager, &thread_id).await,
        "the idle reaper keeps a session whose cron job would die with it"
    );
    manager.settle_thread(&thread_id).await.expect("settle");
    assert!(
        session_is_live(&manager, &thread_id).await,
        "a settle does not end it either"
    );
    assert_eq!(shutdowns.get(), 0);

    // Claude reports the job deleted: the session is an ordinary idle one.
    injector.emit(background(Vec::new(), Vec::new()));
    wait_for_waits(&manager, &thread_id, |waits, generation| {
        !waits.holds_session(generation)
    })
    .await;
    // The reaper looks at most every few seconds: this look starts the idle
    // stretch, the next one ends it.
    clock.advance(chrono::Duration::minutes(1));
    manager.inner.tick().await;
    clock.advance(chrono::Duration::minutes(11));
    manager.inner.tick().await;
    shut_down(shutdowns.wait_for(1)).await;
}

#[tokio::test]
async fn a_cron_hold_ends_at_its_ceiling_and_says_so_in_the_thread() {
    let (harness, injector) = FakeHarness::new()
        .with_resumable_sessions()
        .with_event_injector();
    let (harness, shutdowns) = harness.with_shutdown_count();
    let (manager, clock, thread_id, _workspace) = idle_session_manager(harness).await;
    let mut events = manager.subscribe();
    injector.emit(background(Vec::new(), vec![cron("j1"), cron("j2")]));
    wait_for_waits(&manager, &thread_id, |waits, generation| {
        waits.crons_of(generation) == 2
    })
    .await;

    manager.inner.tick().await;
    clock.advance(crate::thread_waits::CRON_HOLD_CEILING - chrono::Duration::minutes(1));
    manager.inner.tick().await;
    assert!(session_is_live(&manager, &thread_id).await);
    // Past the ceiling the jobs no longer hold it, and after the ordinary
    // idle timeout the reaper ends it.
    clock.advance(chrono::Duration::minutes(2));
    manager.inner.tick().await;
    clock.advance(chrono::Duration::minutes(11));
    manager.inner.tick().await;
    shut_down(shutdowns.wait_for(1)).await;
    assert!(!session_is_live(&manager, &thread_id).await);

    let notice = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Event::Error { message, hint, .. } = next_event(&mut events).await.event
                && message.contains("scheduled jobs")
            {
                return (message, hint);
            }
        }
    })
    .await
    .expect("the thread says its scheduled jobs stopped");
    assert!(notice.0.contains("2 scheduled jobs"), "{}", notice.0);
    assert!(notice.0.contains("24 hours"), "{}", notice.0);
    assert!(
        notice
            .1
            .is_some_and(|hint| hint.contains("schedule them again"))
    );
}

#[tokio::test]
async fn a_session_replaced_after_the_cron_ceiling_does_not_blame_the_ceiling() {
    // The hold passed its ceiling, but a settings change, not the idle
    // reaper, ended the session: the notice must not say it was ended after
    // 24 hours.
    let (harness, injector) = FakeHarness::new()
        .with_resumable_sessions()
        .with_unswitchable_settings()
        .with_event_injector();
    let (harness, shutdowns) = harness.with_shutdown_count();
    let (manager, clock, thread_id, _workspace) = idle_session_manager(harness).await;
    let mut events = manager.subscribe();
    injector.emit(background(Vec::new(), vec![cron("j1")]));
    wait_for_waits(&manager, &thread_id, |waits, generation| {
        waits.crons_of(generation) == 1
    })
    .await;
    manager.inner.tick().await;
    clock.advance(crate::thread_waits::CRON_HOLD_CEILING + chrono::Duration::minutes(1));
    manager.inner.tick().await;
    wait_for_waits(&manager, &thread_id, |waits, generation| {
        waits.crons_past_ceiling(generation)
    })
    .await;
    assert!(session_is_live(&manager, &thread_id).await);

    manager
        .set_thread_reasoning_effort(&thread_id, Some("high".into()))
        .await
        .expect("the change is recorded");
    shut_down(shutdowns.wait_for(1)).await;
    let notice = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Event::Error { message, .. } = next_event(&mut events).await.event
                && message.contains("scheduled job")
            {
                return message;
            }
        }
    })
    .await
    .expect("the thread says its scheduled job stopped");
    assert!(notice.starts_with("The agent's session ended"), "{notice}");
    assert!(!notice.contains("hours"), "{notice}");
}
