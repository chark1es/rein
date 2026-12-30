//! ADR-117 on a real manager: a turn a restart cut short continues exactly
//! once after the daemon comes back, for each harness family, after a planned
//! stop or a crash, and never where the harness cannot resume on its own.

use rein_harness::SentPrompts;

use super::*;
use crate::journal::RestartCause;
use crate::thread_lifecycle::ThreadLifecycleSettingsStore;

/// The ACP agent the tests run, and whether its probe says it resumes.
const AGENT: &str = "demo";

/// A fake for `kind` whose turns run until the daemon stops under them.
fn running_fake(kind: HarnessKind, resumes: bool) -> FakeHarness {
    with_family(FakeHarness::with_events(running_script()), kind, resumes)
}

/// A fake for `kind` whose turns finish at once.
fn finishing_fake(kind: HarnessKind, resumes: bool) -> FakeHarness {
    with_family(FakeHarness::new(), kind, resumes)
}

fn with_family(fake: FakeHarness, kind: HarnessKind, resumes: bool) -> FakeHarness {
    let fake = fake.with_kind(kind);
    if kind != HarnessKind::Acp {
        return fake;
    }
    let fake = fake.with_instance(AGENT);
    if resumes {
        fake.with_resumable_sessions()
    } else {
        fake
    }
}

/// Opens a manager on `journal`, with the ACP agent's probe answering
/// `resumes` the way a configured agent's does after a restart.
async fn reopen(fake: FakeHarness, stopped: &Stopped, resumes: bool) -> ThreadManager {
    let manager =
        open_test_manager_with_journal(fake, stopped.host.clone(), Arc::clone(&stopped.journal))
            .await;
    manager.set_reported_efforts(Arc::new(AgentProbe {
        levels: Vec::new(),
        resumes: Some(resumes),
    }));
    manager
}

/// A daemon that stopped while a thread's turn ran.
struct Stopped {
    journal: Arc<dyn Journal>,
    host: HostId,
    thread_id: ThreadId,
    /// The turn the stop cut short.
    turn_id: TurnId,
    /// The provider session the turn ran in.
    resume_id: Option<String>,
    _workspace: tempfile::TempDir,
}

/// Starts a thread on `kind`, lets its turn run, then stops the daemon under
/// it: gracefully (an update, a quit) or by dropping it (a crash).
async fn cut_short(kind: HarnessKind, resumes: bool, crash: bool) -> Stopped {
    cut_short_with(kind, resumes, crash, None).await
}

/// [`cut_short`], with `queued` waiting behind the running turn.
async fn cut_short_with(
    kind: HarnessKind,
    resumes: bool,
    crash: bool,
    queued: Option<&str>,
) -> Stopped {
    cut_short_as(kind, resumes, crash, queued, None).await
}

/// [`cut_short_with`] for a thread that is the child `subagent` another
/// computer asked for (ADR-157): it has a subagent id and no parent here.
async fn cut_short_as(
    kind: HarnessKind,
    resumes: bool,
    crash: bool,
    queued: Option<&str>,
    subagent: Option<SubagentId>,
) -> Stopped {
    let workspace = tempfile::tempdir().expect("tempdir");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let host = HostId::new("host_test");
    let first = open_test_manager_with_journal(
        running_fake(kind, resumes),
        host.clone(),
        Arc::clone(&journal),
    )
    .await;
    let mut events = first.subscribe();
    let mut request = new_thread(host.clone(), workspace.path(), "build the parser");
    request.harness = kind;
    request.subagent_id = subagent;
    if kind == HarnessKind::Acp {
        request.agent_id = Some(AGENT.into());
    }
    let created = first.create_thread(request).await.expect("create");
    wait_for_running_turn(&mut events).await;
    if let Some(text) = queued {
        first
            .send_message(&created.thread_id, text.into(), Vec::new())
            .await
            .expect("queue behind the running turn");
    }
    let resume_id = first
        .inner
        .handle(&created.thread_id)
        .await
        .expect("handle")
        .lock()
        .await
        .meta
        .resume_id
        .clone();
    if crash {
        // Nothing settles the turn: the next start finds it still open.
        drop(first);
    } else {
        first.shutdown().await;
        drop(first);
    }
    Stopped {
        journal,
        host,
        thread_id: created.thread_id,
        turn_id: created.turn_id,
        resume_id,
        _workspace: workspace,
    }
}

/// The continuations in what a harness was sent.
fn continuations(prompts: &SentPrompts) -> usize {
    prompts
        .get()
        .iter()
        .filter(|text| text.contains(RESTART_CONTINUE_PROMPT))
        .count()
}

async fn summary(manager: &ThreadManager, thread_id: &ThreadId) -> ThreadSummary {
    manager
        .get_thread(thread_id, 0)
        .await
        .expect("thread")
        .summary
}

/// A planned stop under a running turn continues it once on the next start,
/// in the same provider conversation, and never again: not on a second pass,
/// not on the person's Continue for the same turn, not after another restart.
async fn a_stop_mid_turn_continues_once(kind: HarnessKind) {
    let stopped = cut_short(kind, true, false).await;
    let meta = persisted_meta(&stopped.journal, &stopped.thread_id).await;
    let mark = meta.restart.interrupted.expect("the stop marked the turn");
    assert_eq!(mark.turn_id, stopped.turn_id);
    assert_eq!(mark.cause, RestartCause::Stopped);
    assert_eq!(mark.chain, 1);
    assert!(stopped.resume_id.is_some(), "the turn ran in a session");

    let (fake, starts) = finishing_fake(kind, true).with_session_starts();
    let (fake, prompts) = fake.with_sent_prompts();
    let second = reopen(fake, &stopped, true).await;
    let shown = summary(&second, &stopped.thread_id)
        .await
        .restart_interrupted
        .expect("the client is told what was cut short");
    assert_eq!(shown.turn_id, stopped.turn_id);
    assert!(shown.native_resume);

    let mut events = second.subscribe();
    assert_eq!(second.continue_restarted_threads().await, 1);
    let (continuation, status) =
        tokio::time::timeout(Duration::from_secs(10), next_turn_completion(&mut events))
            .await
            .expect("the continuation finished");
    assert_eq!(status, TurnStatus::Completed);
    assert_ne!(continuation, stopped.turn_id);
    assert_eq!(
        starts.get().first().map(|start| start.resume_id.clone()),
        Some(stopped.resume_id.clone()),
        "the continuation resumed the conversation the turn ran in"
    );
    assert_eq!(continuations(&prompts), 1);
    assert!(
        summary(&second, &stopped.thread_id)
            .await
            .restart_interrupted
            .is_none()
    );

    // Every later ask is the same continuation, never a second one.
    assert_eq!(second.continue_restarted_threads().await, 0);
    let again = second
        .continue_thread(&stopped.thread_id, &stopped.turn_id)
        .await
        .expect("a second Continue answers with the first");
    assert_eq!(again.turn_id, continuation);
    assert_eq!(continuations(&prompts), 1);
    second.shutdown().await;
    drop(second);

    let (fake, later) = finishing_fake(kind, true).with_sent_prompts();
    let third = reopen(fake, &stopped, true).await;
    assert_eq!(third.continue_restarted_threads().await, 0);
    assert!(later.get().is_empty(), "a finished continuation stays done");
    let meta = persisted_meta(&stopped.journal, &stopped.thread_id).await;
    assert!(meta.restart.interrupted.is_none());
    third.shutdown().await;
}

#[tokio::test]
async fn a_claude_turn_cut_short_by_a_stop_continues_once() {
    a_stop_mid_turn_continues_once(HarnessKind::ClaudeCode).await;
}

#[tokio::test]
async fn a_codex_turn_cut_short_by_a_stop_continues_once() {
    a_stop_mid_turn_continues_once(HarnessKind::Codex).await;
}

#[tokio::test]
async fn an_acp_turn_cut_short_by_a_stop_continues_once() {
    a_stop_mid_turn_continues_once(HarnessKind::Acp).await;
}

/// A child another computer asked for is never continued after a restart
/// (ADR-157), even a working one whose harness could resume it: the run it was
/// vouched for ended with the daemon, and its computer decides what next.
#[tokio::test]
async fn a_peer_child_cut_short_is_never_continued() {
    for crash in [false, true] {
        let stopped = cut_short_as(
            HarnessKind::ClaudeCode,
            true,
            crash,
            None,
            Some(SubagentId::new("sa_for_the_laptop")),
        )
        .await;
        assert!(
            stopped.resume_id.is_some(),
            "the child was working in a session"
        );
        let (fake, prompts) = finishing_fake(HarnessKind::ClaudeCode, true).with_sent_prompts();
        let second = reopen(fake, &stopped, true).await;
        let meta = persisted_meta(&stopped.journal, &stopped.thread_id).await;
        assert!(
            meta.restart.interrupted.is_none(),
            "crash {crash}: no continuation was marked"
        );
        assert_eq!(
            second.continue_restarted_threads().await,
            0,
            "crash {crash}"
        );
        assert_eq!(continuations(&prompts), 0, "crash {crash}");
        assert!(
            second
                .continue_thread(&stopped.thread_id, &stopped.turn_id)
                .await
                .is_err(),
            "crash {crash}: nor is it continued by hand"
        );
        assert_eq!(continuations(&prompts), 0, "crash {crash}");
        second.shutdown().await;
    }
}

/// A crash leaves the turn open in the journal; the next start records it as
/// interrupted and continues it.
#[tokio::test]
async fn a_turn_cut_short_by_a_crash_continues_once() {
    let stopped = cut_short(HarnessKind::ClaudeCode, true, true).await;
    let (fake, prompts) = finishing_fake(HarnessKind::ClaudeCode, true).with_sent_prompts();
    let second = reopen(fake, &stopped, true).await;
    let meta = persisted_meta(&stopped.journal, &stopped.thread_id).await;
    let mark = meta
        .restart
        .interrupted
        .expect("the restart marked the turn");
    assert_eq!(mark.turn_id, stopped.turn_id);
    assert_eq!(mark.cause, RestartCause::Crashed);

    let mut events = second.subscribe();
    assert_eq!(second.continue_restarted_threads().await, 1);
    let (_, status) =
        tokio::time::timeout(Duration::from_secs(10), next_turn_completion(&mut events))
            .await
            .expect("the continuation finished");
    assert_eq!(status, TurnStatus::Completed);
    assert_eq!(continuations(&prompts), 1);
    second.shutdown().await;
}

/// The daemon dies after it recorded the continuation and before any harness
/// took it. The next start must not send the original turn's continuation
/// again; it continues the continuation, one restart further along.
#[tokio::test]
async fn a_crash_while_the_continuation_starts_never_sends_it_twice() {
    let stopped = cut_short(HarnessKind::ClaudeCode, true, false).await;
    let (fake, gate) = finishing_fake(HarnessKind::ClaudeCode, true).with_start_gate();
    let (fake, held) = fake.with_sent_prompts();
    let second = reopen(fake, &stopped, true).await;
    assert_eq!(second.continue_restarted_threads().await, 1);
    let meta = persisted_meta(&stopped.journal, &stopped.thread_id).await;
    assert!(meta.restart.interrupted.is_none(), "cleared with the send");
    let continued = meta
        .restart
        .continued
        .expect("the continuation is recorded");
    assert_eq!(continued.chain, 1);
    // The session never started, so nothing reached a harness.
    assert!(held.get().is_empty());
    drop(second);
    drop(gate);

    let (fake, prompts) = finishing_fake(HarnessKind::ClaudeCode, true).with_sent_prompts();
    let third = reopen(fake, &stopped, true).await;
    let meta = persisted_meta(&stopped.journal, &stopped.thread_id).await;
    let mark = meta
        .restart
        .interrupted
        .expect("the continuation itself was cut short");
    assert_eq!(mark.turn_id, continued.turn_id);
    assert_eq!(mark.cause, RestartCause::Crashed);
    assert_eq!(mark.chain, 2, "the same work, one restart further along");

    // The first turn's continuation is spent; asking again sends nothing.
    let spent = third
        .continue_thread(&stopped.thread_id, &stopped.turn_id)
        .await
        .expect("the first continuation answers");
    assert_eq!(spent.turn_id, continued.turn_id);
    assert!(prompts.get().is_empty());

    let mut events = third.subscribe();
    assert_eq!(third.continue_restarted_threads().await, 1);
    let (_, status) =
        tokio::time::timeout(Duration::from_secs(10), next_turn_completion(&mut events))
            .await
            .expect("the continuation finished");
    assert_eq!(status, TurnStatus::Completed);
    assert_eq!(
        prompts.get().len(),
        1,
        "exactly one prompt: the new continuation"
    );
    assert_eq!(continuations(&prompts), 1);
    third.shutdown().await;
}

/// An agent that cannot resume its conversation is never sent "continue" on
/// its own: the turn waits for the person's Continue, which hands the fresh
/// session the thread's history.
#[tokio::test]
async fn a_harness_without_resume_waits_for_continue() {
    let stopped = cut_short(HarnessKind::Acp, false, false).await;
    let (fake, prompts) = finishing_fake(HarnessKind::Acp, false).with_sent_prompts();
    let second = reopen(fake, &stopped, false).await;
    let shown = summary(&second, &stopped.thread_id)
        .await
        .restart_interrupted
        .expect("the turn waits for Continue");
    assert!(!shown.native_resume);
    assert_eq!(second.continue_restarted_threads().await, 0);
    assert!(prompts.get().is_empty(), "nothing was sent on its own");

    let mut events = second.subscribe();
    second
        .continue_thread(&stopped.thread_id, &stopped.turn_id)
        .await
        .expect("the person's Continue");
    let (_, status) =
        tokio::time::timeout(Duration::from_secs(10), next_turn_completion(&mut events))
            .await
            .expect("the continuation finished");
    assert_eq!(status, TurnStatus::Completed);
    let sent = prompts.get();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].contains(RESTART_CONTINUE_PROMPT));
    assert!(
        sent[0].contains("build the parser"),
        "the fresh session gets the thread's history: {}",
        sent[0]
    );
    second.shutdown().await;
}

/// A message queued behind the turn the restart cut short runs after the
/// continuation, once, in order.
#[tokio::test]
async fn a_message_queued_during_the_restart_runs_after_the_continuation() {
    let stopped = cut_short_with(
        HarnessKind::Codex,
        true,
        false,
        Some("QUEUED-THEN-RESTARTED"),
    )
    .await;
    let meta = persisted_meta(&stopped.journal, &stopped.thread_id).await;
    assert_eq!(meta.queued.len(), 1, "the queue survived the stop");

    let (fake, prompts) = finishing_fake(HarnessKind::Codex, true).with_sent_prompts();
    let second = reopen(fake, &stopped, true).await;
    let mut events = second.subscribe();
    assert_eq!(second.continue_restarted_threads().await, 1);
    for _ in 0..2 {
        let (_, status) =
            tokio::time::timeout(Duration::from_secs(10), next_turn_completion(&mut events))
                .await
                .expect("both turns finished");
        assert_eq!(status, TurnStatus::Completed);
    }
    let sent = prompts.get();
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(sent[0].contains(RESTART_CONTINUE_PROMPT), "{sent:?}");
    assert!(sent[1].contains("QUEUED-THEN-RESTARTED"), "{sent:?}");
    second.shutdown().await;
}

/// Nothing continues on its own when the machine's setting is off or the
/// thread opted out; Continue still works, and a message the person sends
/// instead clears the turn for good.
#[tokio::test]
async fn the_setting_and_a_thread_opt_out_leave_it_to_the_person() {
    let stopped = cut_short(HarnessKind::ClaudeCode, true, false).await;
    let (fake, prompts) = finishing_fake(HarnessKind::ClaudeCode, true).with_sent_prompts();
    let second = reopen(fake, &stopped, true).await;
    second.set_lifecycle_settings_store(Arc::new(ThreadLifecycleSettingsStore::in_memory(
        rein_protocol::ThreadLifecycleSettings {
            continue_after_restart: false,
            ..Default::default()
        },
    )));
    assert_eq!(second.continue_restarted_threads().await, 0);

    second.set_lifecycle_settings_store(Arc::new(ThreadLifecycleSettingsStore::in_memory(
        rein_protocol::ThreadLifecycleSettings::default(),
    )));
    let opted_out = second
        .set_thread_continue_after_restart(&stopped.thread_id, false)
        .await
        .expect("opt out");
    assert!(!opted_out.continue_after_restart);
    assert!(
        persisted_meta(&stopped.journal, &stopped.thread_id)
            .await
            .restart
            .opt_out
    );
    assert_eq!(second.continue_restarted_threads().await, 0);
    assert!(prompts.get().is_empty());

    // The person writes their own message instead: the cut-short turn no
    // longer waits, and no continuation can follow it.
    let mut events = second.subscribe();
    second
        .send_message(&stopped.thread_id, "do something else".into(), Vec::new())
        .await
        .expect("send");
    tokio::time::timeout(Duration::from_secs(10), next_turn_completion(&mut events))
        .await
        .expect("the turn finished");
    assert!(
        summary(&second, &stopped.thread_id)
            .await
            .restart_interrupted
            .is_none()
    );
    let refused = second
        .continue_thread(&stopped.thread_id, &stopped.turn_id)
        .await
        .expect_err("the thread moved on");
    assert!(matches!(refused, ManagerError::Conflict(_)), "{refused:?}");
    assert_eq!(continuations(&prompts), 0);
    second.shutdown().await;
}

/// A turn that keeps getting cut short stops continuing on its own after
/// three restarts in a row (T3 Code's limit), so a turn that crashes the
/// daemon cannot restart it forever.
#[tokio::test]
async fn a_turn_cut_short_again_and_again_stops_continuing_on_its_own() {
    let stopped = cut_short(HarnessKind::ClaudeCode, true, false).await;
    for chain in 1..=MAX_RESTART_CHAIN {
        let meta = persisted_meta(&stopped.journal, &stopped.thread_id).await;
        assert_eq!(meta.restart.interrupted.expect("cut short").chain, chain);
        // The continuation runs until the daemon stops under it again.
        let manager = reopen(running_fake(HarnessKind::ClaudeCode, true), &stopped, true).await;
        let mut events = manager.subscribe();
        assert_eq!(manager.continue_restarted_threads().await, 1);
        wait_for_running_turn(&mut events).await;
        manager.shutdown().await;
    }
    let meta = persisted_meta(&stopped.journal, &stopped.thread_id).await;
    let mark = meta.restart.interrupted.expect("cut short once more");
    assert_eq!(mark.chain, MAX_RESTART_CHAIN + 1);

    let (fake, prompts) = finishing_fake(HarnessKind::ClaudeCode, true).with_sent_prompts();
    let manager = reopen(fake, &stopped, true).await;
    assert_eq!(manager.continue_restarted_threads().await, 0);
    assert!(prompts.get().is_empty());
    assert!(
        summary(&manager, &stopped.thread_id)
            .await
            .restart_interrupted
            .is_some(),
        "it waits for Continue"
    );
    manager.shutdown().await;
}

/// Each condition that must wait for the person's Continue keeps the
/// automatic pass from sending anything. A subagent's child of a thread here
/// is marked like any thread (ADR-225); one another computer asked for never
/// is (ADR-157).
#[tokio::test]
async fn the_conditions_that_wait_for_continue_block_the_automatic_pass() {
    let stopped = cut_short(HarnessKind::Codex, true, false).await;
    let (fake, prompts) = finishing_fake(HarnessKind::Codex, true).with_sent_prompts();
    let second = reopen(fake, &stopped, true).await;
    let settings = second.inner.options.settings;
    let now = second.now();
    let handle = second
        .inner
        .handle(&stopped.thread_id)
        .await
        .expect("handle");
    {
        let mut record = handle.lock().await;
        let mark = record
            .meta
            .restart
            .interrupted
            .clone()
            .expect("the stop left a mark");
        let block = |record: &ThreadRecord| automatic_continue_block(record, true, &settings, now);
        assert_eq!(block(&record), None, "nothing holds this one back");

        if let Some(waiting) = record.meta.restart.interrupted.as_mut() {
            waiting.awaiting_person = true;
        }
        assert_eq!(
            block(&record),
            Some("it was waiting for an approval or an answer")
        );
        record.meta.restart.interrupted = Some(mark.clone());

        let phase = record.state.phase.clone();
        record.state.phase = rein_core::Phase::RateLimited;
        assert_eq!(block(&record), Some("a usage limit paused it"));
        record.state.phase = phase;

        record.state.snoozed_until = Some(now + chrono::Duration::hours(1));
        assert_eq!(block(&record), Some("the thread is snoozed or settled"));
        record.state.snoozed_until = None;

        record.closed = true;
        assert_eq!(block(&record), Some("the thread is closed"));
        record.closed = false;
        assert_eq!(block(&record), None);

        // A stop while an approval is pending leaves a mark that waits.
        record.state.pending_approval = true;
        let held = restart_mark(&record, &mark.turn_id, RestartCause::Stopped, now)
            .expect("a top-level thread is marked");
        assert!(held.awaiting_person);
        record.state.pending_approval = false;

        // A subagent's child of a thread here is marked, so its record can
        // keep running through the continuation (ADR-225).
        record.meta.parent_thread_id = Some(ThreadId::new("th_parent"));
        record.meta.subagent_id = Some(SubagentId::new("sa_local"));
        assert!(restart_mark(&record, &mark.turn_id, RestartCause::Stopped, now).is_some());
        assert!(restart_mark(&record, &mark.turn_id, RestartCause::Crashed, now).is_some());
        // One another computer asked for has no parent here, and never is.
        record.meta.parent_thread_id = None;
        assert!(restart_mark(&record, &mark.turn_id, RestartCause::Stopped, now).is_none());
        assert!(restart_mark(&record, &mark.turn_id, RestartCause::Crashed, now).is_none());
        record.meta.subagent_id = None;

        // Leave it waiting on an approval for the real pass below.
        if let Some(waiting) = record.meta.restart.interrupted.as_mut() {
            waiting.awaiting_person = true;
        }
    }
    assert_eq!(second.continue_restarted_threads().await, 0);
    assert!(prompts.get().is_empty(), "nothing was sent on its own");
    assert!(
        summary(&second, &stopped.thread_id)
            .await
            .restart_interrupted
            .is_some(),
        "the turn still offers Continue"
    );
    second.shutdown().await;
}

/// The last record of each of `thread_id`'s harness subagents, as the
/// journal holds it.
async fn last_native_status(
    journal: &Arc<dyn Journal>,
    thread_id: &ThreadId,
) -> Option<rein_protocol::NativeSubagentStatus> {
    journal
        .read_wire_since(thread_id, 0)
        .await
        .expect("journal")
        .into_iter()
        .rev()
        .find_map(|wire| match wire.event {
            Event::NativeSubagentUpdated { subagent, .. } => Some(subagent.status),
            _ => None,
        })
}

/// GPT P1 r4: a harness's own background subagent still working when the
/// daemon stops, after the turn that started it ended (a child's result is
/// in, its background Agent is not), is never left working in the journal:
/// a clean stop writes its stopped record before it exits, and the next
/// start writes it after a crash, whatever phase the thread is in. Nothing
/// then follows a task that died with the daemon.
#[tokio::test]
async fn a_background_subagent_left_working_is_stopped_across_a_restart() {
    for crash in [false, true] {
        let workspace = tempfile::tempdir().expect("tempdir");
        let journal: Arc<dyn Journal> =
            Arc::new(SqliteJournal::in_memory().await.expect("journal"));
        let host = HostId::new("host_test");
        let (fake, injector) = finishing_fake(HarnessKind::ClaudeCode, true).with_event_injector();
        let first = open_test_manager_with_journal(fake, host.clone(), Arc::clone(&journal)).await;
        let mut events = first.subscribe();
        let created = first
            .create_thread(new_thread(host.clone(), workspace.path(), "delegate"))
            .await
            .expect("create");
        assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
        injector.emit(HarnessEvent::NativeSubagent {
            subagent: Box::new(rein_protocol::NativeSubagent {
                task_id: "bg1".into(),
                tool_call_id: Some("toolu_bg".into()),
                title: "Watch the build".into(),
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
                session_id: None,
            }),
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while last_native_status(&journal, &created.thread_id).await
            != Some(rein_protocol::NativeSubagentStatus::Running)
        {
            assert!(std::time::Instant::now() < deadline, "never recorded");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        {
            let handle = first
                .inner
                .handle(&created.thread_id)
                .await
                .expect("handle");
            let record = handle.lock().await;
            assert!(
                record.active.is_none() && !record.state.phase.is_active(),
                "crash {crash}: the turn itself had ended"
            );
        }
        if crash {
            drop(first);
        } else {
            first.shutdown().await;
            drop(first);
            assert_eq!(
                last_native_status(&journal, &created.thread_id).await,
                Some(rein_protocol::NativeSubagentStatus::Stopped),
                "a clean stop wrote the stopped record before it exited"
            );
        }
        let second = open_test_manager_with_journal(
            finishing_fake(HarnessKind::ClaudeCode, true),
            host,
            Arc::clone(&journal),
        )
        .await;
        assert_eq!(
            last_native_status(&journal, &created.thread_id).await,
            Some(rein_protocol::NativeSubagentStatus::Stopped),
            "crash {crash}: the next start left it working"
        );
        let listed = second
            .native_subagents(&created.thread_id)
            .await
            .expect("listed");
        assert_eq!(listed.len(), 1, "crash {crash}: {listed:?}");
        assert_eq!(
            listed[0].status,
            rein_protocol::NativeSubagentStatus::Stopped
        );
        second.shutdown().await;
    }
}

/// Four agents work when the daemon stops. The first one takes a moment to
/// save its conversation, and the others report a tool call meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_working_agent_is_marked_when_the_daemon_stops_them_one_by_one() {
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let host = HostId::new("host_test");
    let (fake, injector) = running_fake(HarnessKind::ClaudeCode, true).with_event_injector();
    let first = open_test_manager_with_journal(fake, host.clone(), Arc::clone(&journal)).await;
    let mut workspaces = Vec::new();
    let mut ids = Vec::new();
    let mut sessions = Vec::new();
    for index in 0..4 {
        let workspace = tempfile::tempdir().expect("tempdir");
        let mut events = first.subscribe();
        let created = first
            .create_thread(new_thread(
                host.clone(),
                workspace.path(),
                &format!("job {index}"),
            ))
            .await
            .expect("create");
        wait_for_running_turn(&mut events).await;
        let handle = first
            .inner
            .handle(&created.thread_id)
            .await
            .expect("handle");
        sessions.push(handle.lock().await.live_session().cloned().expect("live"));
        ids.push(created.thread_id);
        workspaces.push(workspace);
    }
    // A CLI that takes a second to end: its session stays busy meanwhile.
    let mut busy = Vec::new();
    for session in &sessions {
        busy.push(session.lock().await);
    }
    let first = Arc::new(first);
    let stopping = tokio::spawn({
        let first = Arc::clone(&first);
        async move { first.shutdown().await }
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    for index in 0..4 {
        injector.emit_to(
            index,
            HarnessEvent::Plan {
                entries: Vec::new(),
            },
        );
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    drop(busy);
    stopping.await.expect("shutdown");
    let mut marked = 0;
    for id in &ids {
        let meta = persisted_meta(&journal, id).await;
        marked += usize::from(meta.restart.interrupted.is_some());
    }
    assert_eq!(
        marked, 4,
        "only {marked} of 4 working agents will be continued"
    );
}

/// The person sends a message, the agent is still starting, the daemon stops.
#[tokio::test]
async fn a_message_sent_just_before_a_restart_still_reaches_the_agent() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let host = HostId::new("host_test");
    let first = open_test_manager_with_journal(
        finishing_fake(HarnessKind::ClaudeCode, true),
        host.clone(),
        Arc::clone(&journal),
    )
    .await;
    let mut events = first.subscribe();
    let mut request = new_thread(host.clone(), workspace.path(), "build the parser");
    request.runtime_mode = RuntimeMode::FullAccess;
    let created = first.create_thread(request).await.expect("create");
    tokio::time::timeout(Duration::from_secs(10), next_turn_completion(&mut events))
        .await
        .expect("first turn");
    first.shutdown().await;
    drop(first);

    let (fake, gate) = finishing_fake(HarnessKind::ClaudeCode, true).with_start_gate();
    let (fake, held) = fake.with_sent_prompts();
    let second = open_test_manager_with_journal(fake, host.clone(), Arc::clone(&journal)).await;
    second
        .send_message_at_most(
            &created.thread_id,
            "now delete the old lexer".into(),
            Vec::new(),
            Some(RuntimeMode::ApprovalRequired),
        )
        .await
        .expect("send");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(held.get().is_empty(), "the agent has not seen it yet");
    second.shutdown().await;
    drop(second);
    drop(gate);

    let (fake, prompts) = finishing_fake(HarnessKind::ClaudeCode, true).with_sent_prompts();
    let (fake, settings) = fake.with_session_settings();
    let third = open_test_manager_with_journal(fake, host, Arc::clone(&journal)).await;
    let mut events = third.subscribe();
    assert_eq!(third.continue_restarted_threads().await, 1);
    tokio::time::timeout(Duration::from_secs(10), next_turn_completion(&mut events))
        .await
        .expect("continuation");
    let sent = prompts.get();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].starts_with(RESTART_UNDELIVERED_PROMPT), "{sent:?}");
    assert!(sent[0].contains("now delete the old lexer"), "{sent:?}");
    assert!(
        settings.get().iter().any(|step| matches!(
            step,
            rein_harness::SettingChange::Started {
                runtime_mode: RuntimeMode::ApprovalRequired,
                ..
            }
        )),
        "the continued prompt keeps its own cap: {:?}",
        settings.get()
    );
    third.shutdown().await;
}

/// The same for a message that waited in the queue: its turn had started, but
/// no agent was given it, so a planned stop puts it back in the queue.
#[tokio::test]
async fn a_queued_message_no_agent_was_given_waits_again_after_a_stop() {
    check_promoted_before_delivery(false).await;
}

#[tokio::test]
async fn only_the_queue_owns_a_promoted_message_after_a_crash_before_delivery() {
    check_promoted_before_delivery(true).await;
}

async fn check_promoted_before_delivery(crash: bool) {
    let workspace = tempfile::tempdir().expect("tempdir");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let host = HostId::new("host_test");
    let (fake, injector) = running_fake(HarnessKind::ClaudeCode, true).with_event_injector();
    let (fake, gate) = fake.with_start_gate_after(1);
    let first = open_test_manager_with_journal(fake, host.clone(), Arc::clone(&journal)).await;
    let mut events = first.subscribe();
    let mut request = new_thread(host.clone(), workspace.path(), "build the parser");
    request.runtime_mode = RuntimeMode::FullAccess;
    let created = first.create_thread(request).await.expect("create");
    wait_for_running_turn(&mut events).await;
    // A lower mode needs a session of its own, whose start this test holds.
    first
        .send_message_at_most(
            &created.thread_id,
            "then the printer".into(),
            Vec::new(),
            Some(RuntimeMode::ApprovalRequired),
        )
        .await
        .expect("queue");
    injector.emit(HarnessEvent::TurnCompleted {
        status: TurnStatus::Completed,
        usage: Usage::default(),
    });
    let handle = first
        .inner
        .handle(&created.thread_id)
        .await
        .expect("handle");
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let record = handle.lock().await;
            if record.meta.claimed.iter().any(|claim| {
                claim.from_queue && claim.state == crate::journal::QueuedClaimState::Claimed
            }) {
                assert!(record.meta.queued.is_empty(), "it left the queue");
                return;
            }
            drop(record);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the queued message's turn started");
    if crash {
        let second = open_test_manager_with_journal(
            FakeHarness::new().with_kind(HarnessKind::ClaudeCode),
            host,
            journal.clone(),
        )
        .await;
        assert!(
            second
                .restart_continuation(&created.thread_id)
                .await
                .is_none()
        );
        assert_eq!(second.continue_restarted_threads().await, 0);
        second.shutdown().await;
    } else {
        first.shutdown().await;
    }
    let meta = persisted_meta(&journal, &created.thread_id).await;
    let waiting: Vec<_> = meta
        .queued
        .iter()
        .map(|message| {
            (
                message.message.text.as_str(),
                message.message.delivery_unknown,
            )
        })
        .collect();
    assert_eq!(waiting, [("then the printer", false)]);
    assert!(meta.claimed.is_empty());
    assert!(
        meta.restart.interrupted.is_none(),
        "only the queue owns the promoted item"
    );
    drop(gate);
}

#[tokio::test]
async fn a_restart_keeps_the_owners_question_for_exactly_one_message() {
    for crash in [true, false] {
        let workspace = tempfile::tempdir().unwrap();
        let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.unwrap());
        let host = HostId::new("host_test");
        let (fake, injector) = FakeHarness::with_events(running_script()).with_event_injector();
        let first = open_test_manager_with_journal(fake, host.clone(), journal.clone()).await;
        let mut events = first.subscribe();
        let created = first
            .create_thread(new_thread(host.clone(), workspace.path(), "color"))
            .await
            .unwrap();
        let (thread, turn) = (&created.thread_id, &created.turn_id);
        wait_for_running_turn(&mut events).await;
        injector.emit(HarnessEvent::ApprovalRequested {
            approval_id: "provider".into(),
            kind: ApprovalKind::Question,
            prompt: "Color".into(),
            native_subagent: None,
            options: vec![],
            questions: vec![rein_protocol::ApprovalQuestion {
                id: "q".into(),
                header: None,
                question: "Which colors?".into(),
                multi_select: true,
                options: ["Red", "Green"]
                    .into_iter()
                    .enumerate()
                    .map(|(n, label)| rein_protocol::ApprovalQuestionOption {
                        id: Some(format!("o{n}")),
                        label: label.into(),
                        description: None,
                    })
                    .collect(),
            }],
        });
        let cue = approval_cue(&first.inner.handle(thread).await.unwrap(), "provider").await;
        if !crash {
            first.shutdown().await;
        }
        drop(first);
        let (fake, gate) = FakeHarness::new().with_send_gate();
        let manager = open_test_manager_with_journal(fake, host.clone(), journal.clone()).await;
        let mark = summary(&manager, thread).await.restart_interrupted.unwrap();
        assert_eq!(mark.question_id.as_ref(), Some(&cue));
        assert_eq!(manager.continue_restarted_threads().await, 0);
        let invalid = [(vec!["wrong".into()], String::new())];
        assert!(
            manager
                .answer_interrupted_question(thread, turn, &cue, &invalid)
                .await
                .is_err()
        );
        let answers = [(vec!["o0".into(), "o1".into()], "muted".into())];
        let answer = || manager.answer_interrupted_question(thread, turn, &cue, &answers);
        manager.fail_next_append("disk full");
        assert!(answer().await.is_err());
        let (a, b) = tokio::join!(answer(), answer());
        assert_ne!(a.is_ok(), b.is_ok(), "{a:?}, {b:?}");
        drop(manager);
        let last =
            open_test_manager_with_journal(FakeHarness::new(), host.clone(), journal.clone()).await;
        assert!(
            last.answer_interrupted_question(thread, turn, &cue, &answers)
                .await
                .is_err()
        );
        assert_eq!(journal.read_wire_since(thread,0).await.unwrap().iter().filter(|wire|
            matches!(&wire.event,Event::ItemCompleted{item:Item::Message{role:MessageRole::User,text,..},..} if text=="Which colors?\nRed, Green, muted")).count(),1);
        gate.release();
        last.shutdown().await;
    }
}

#[tokio::test]
async fn an_older_restart_mark_cannot_authorize_the_threads_full_mode() {
    let stopped = cut_short(HarnessKind::ClaudeCode, true, true).await;
    let mut meta = persisted_meta(&stopped.journal, &stopped.thread_id).await;
    meta.restart.authority = None;
    meta.runtime_mode = RuntimeMode::FullAccess;
    stopped.journal.upsert_thread(&meta).await.unwrap();
    let (fake, settings) = running_fake(HarnessKind::ClaudeCode, true).with_session_settings();
    let manager = reopen(fake, &stopped, true).await;
    let mut events = manager.subscribe();
    manager
        .continue_thread(&stopped.thread_id, &stopped.turn_id)
        .await
        .unwrap();
    wait_for_running_turn(&mut events).await;
    assert!(settings.get().iter().any(|step| matches!(
        step,
        rein_harness::SettingChange::Started {
            runtime_mode: RuntimeMode::ApprovalRequired,
            ..
        }
    )));
    manager.shutdown().await;
}
