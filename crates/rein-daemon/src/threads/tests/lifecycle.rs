//! ADR-056 on a real manager: settle rules and side effects, durable pins and
//! order, automatic messages and snooze, the auto-settle sweep, children,
//! imports and forks, and the `lifecycle_v2` journal migration.

use super::*;

/// Records every thread the settle hooks were told about.
#[derive(Default)]
struct RecordingHook(std::sync::Mutex<Vec<ThreadId>>);

#[async_trait::async_trait]
impl SettleHook for RecordingHook {
    async fn settled(&self, thread_id: &ThreadId) {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(thread_id.clone());
    }
}

impl RecordingHook {
    fn seen(&self) -> Vec<ThreadId> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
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

async fn finished_thread(
    manager: &ThreadManager,
    events: &mut broadcast::Receiver<WireEvent>,
    workspace: &std::path::Path,
    host: &HostId,
    prompt: &str,
) -> ThreadId {
    let created = manager
        .create_thread(new_thread(host.clone(), workspace, prompt))
        .await
        .expect("create");
    assert_eq!(next_turn_status(events).await, TurnStatus::Completed);
    created.thread_id
}

#[tokio::test]
async fn settle_is_refused_while_a_turn_runs_then_clears_pin_keys_and_snooze() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let (harness, gate) = FakeHarness::new().with_send_gate();
    let manager = open_test_manager(harness, host.clone()).await;
    let hook = Arc::new(RecordingHook::default());
    manager.set_settle_hook(Arc::clone(&hook) as Arc<dyn SettleHook>);
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host.clone(), workspace.path(), "hold"))
        .await
        .expect("create");
    let thread_id = created.thread_id;

    let refused = manager
        .settle_thread(&thread_id)
        .await
        .expect_err("a running turn cannot settle");
    assert!(
        matches!(&refused, ManagerError::Conflict(message) if message.contains("turn is running")),
        "{refused:?}"
    );
    assert!(hook.seen().is_empty());

    gate.release();
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    manager
        .pin_thread(&thread_id, Some("m".into()))
        .await
        .expect("pin");
    manager
        .snooze(
            &thread_id,
            Some(manager.now() + chrono::TimeDelta::hours(1)),
        )
        .await
        .expect("snooze");

    let summary = manager.settle_thread(&thread_id).await.expect("settle");
    assert_eq!(summary.tab, ThreadTab::Settled);
    assert_eq!(
        summary.lifecycle.section,
        Some(rein_protocol::ThreadSection::Settled)
    );
    assert!(summary.placed_by_user);
    let state = state_of(&manager, &thread_id).await;
    assert!(state.is_settled());
    assert_eq!(state.pinned_at, None);
    assert_eq!(state.pin_order_key, None);
    assert_eq!(state.active_order_key, None);
    assert_eq!(state.snoozed_until, None);
    assert_eq!(
        hook.seen(),
        vec![thread_id.clone()],
        "the guest link and watches end"
    );

    // The next message brings it back to Active.
    manager
        .send_message(&thread_id, "again".into(), Vec::new())
        .await
        .expect("send");
    let state = state_of(&manager, &thread_id).await;
    assert_eq!(state.settled_override, None);
    assert!(state.unsettled_at.is_some());
    manager.shutdown().await;
}

#[tokio::test]
async fn settle_is_refused_while_an_approval_waits() {
    use rein_harness::HarnessEvent;
    use rein_protocol::{ApprovalKind, ApprovalOption};

    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let harness = FakeHarness::with_events(vec![HarnessEvent::ApprovalRequested {
        approval_id: "appr_1".into(),
        kind: ApprovalKind::Command,
        prompt: "Run `ls`?".into(),
        options: vec![ApprovalOption {
            id: "go".into(),
            label: "Go".into(),
            decision: None,
        }],
        native_subagent: None,
        questions: Vec::new(),
    }]);
    let manager = open_test_manager(harness, host.clone()).await;
    let created = manager
        .create_thread(new_thread(host.clone(), workspace.path(), "ask"))
        .await
        .expect("create");
    let handle = manager
        .inner
        .handle(&created.thread_id)
        .await
        .expect("handle");
    assert!(
        wait_until(|| handle
            .try_lock()
            .map(|record| record.state.pending_approval)
            .unwrap_or(false))
        .await,
        "the approval arrives"
    );
    let refused = manager
        .settle_thread(&created.thread_id)
        .await
        .expect_err("an approval holds the thread");
    assert!(
        matches!(&refused, ManagerError::Conflict(message) if message.contains("approval")),
        "{refused:?}"
    );
    // A snooze is refused too: the approval would wake it at once.
    let snooze = manager
        .snooze(
            &created.thread_id,
            Some(manager.now() + chrono::TimeDelta::hours(1)),
        )
        .await;
    assert!(
        matches!(snooze, Err(ManagerError::Conflict(_))),
        "{snooze:?}"
    );
    // The legacy move still settles, as it always could.
    let summary = manager
        .set_thread_tab(&created.thread_id, ThreadTab::Settled, false)
        .await
        .expect("legacy settle");
    assert_eq!(
        summary.lifecycle.settled_override,
        Some(rein_protocol::SettledOverride::Settled)
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn pins_and_order_keys_survive_a_restart() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let journal_path = workspace.path().join("journal.sqlite");
    let journal: Arc<dyn Journal> = Arc::new(
        SqliteJournal::connect(&journal_path)
            .await
            .expect("journal"),
    );
    let manager =
        open_test_manager_with_journal(FakeHarness::new(), host.clone(), Arc::clone(&journal))
            .await;
    let mut events = manager.subscribe();
    let pinned = finished_thread(&manager, &mut events, workspace.path(), &host, "pin me").await;
    let ordered = finished_thread(&manager, &mut events, workspace.path(), &host, "order").await;

    manager
        .pin_thread(&pinned, Some("m".into()))
        .await
        .expect("pin");
    manager
        .reorder_pinned_thread(&pinned, "f".into())
        .await
        .expect("reorder pinned");
    manager
        .reorder_active_thread(&ordered, "q".into())
        .await
        .expect("reorder active");
    assert!(matches!(
        manager.reorder_active_thread(&pinned, "q".into()).await,
        Err(ManagerError::Conflict(_))
    ));
    assert!(matches!(
        manager.reorder_pinned_thread(&ordered, "q".into()).await,
        Err(ManagerError::Conflict(_))
    ));
    assert!(matches!(
        manager.pin_thread(&ordered, Some("Bad".into())).await,
        Err(ManagerError::InvalidRequest(_))
    ));
    assert!(matches!(
        manager.reorder_active_thread(&ordered, "ba".into()).await,
        Err(ManagerError::InvalidRequest(_))
    ));
    // Another turn does not end a durable pin.
    manager
        .send_message(&pinned, "more".into(), Vec::new())
        .await
        .expect("send");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    manager.shutdown().await;
    drop(manager);

    let reopened =
        open_test_manager_with_journal(FakeHarness::new(), host.clone(), Arc::clone(&journal))
            .await;
    let pin = state_of(&reopened, &pinned).await;
    assert!(pin.pinned_at.is_some());
    assert_eq!(pin.pin_order_key.as_deref(), Some("f"));
    let summary = reopened.thread_summary(&pinned).await.expect("summary");
    assert!(summary.pinned);
    assert_eq!(
        summary.lifecycle.section,
        Some(rein_protocol::ThreadSection::Pinned)
    );
    assert_eq!(
        state_of(&reopened, &ordered)
            .await
            .active_order_key
            .as_deref(),
        Some("q")
    );

    let unpinned = reopened.unpin_thread(&pinned).await.expect("unpin");
    assert!(!unpinned.pinned);
    assert_eq!(unpinned.lifecycle.pin_order_key, None);
    reopened.shutdown().await;
}

#[tokio::test]
async fn an_automatic_message_does_not_end_a_snooze_but_a_typed_one_does() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    let mut events = manager.subscribe();
    let thread_id =
        finished_thread(&manager, &mut events, workspace.path(), &host, "snooze me").await;
    let until = manager.now() + chrono::TimeDelta::hours(1);
    manager
        .snooze(&thread_id, Some(until))
        .await
        .expect("snooze");

    manager
        .send_automatic_message(&thread_id, "scheduled".into(), Vec::new(), None, None)
        .await
        .expect("automatic send");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    let state = state_of(&manager, &thread_id).await;
    assert_eq!(state.snoozed_until, Some(until), "the snooze is kept");
    assert!(rein_core::effective_snoozed(&state, manager.now()));
    assert!(state.last_user_message_at.is_some());
    assert_ne!(
        state.last_user_authored_at, state.last_user_message_at,
        "an automatic message is not one the person typed"
    );

    manager
        .send_message(&thread_id, "typed".into(), Vec::new())
        .await
        .expect("send");
    let state = state_of(&manager, &thread_id).await;
    assert_eq!(state.snoozed_until, None, "a typed message ends the snooze");
    assert!(state.last_snooze_wake_at.is_some());
    manager.shutdown().await;
}

#[tokio::test]
async fn the_sweep_settles_after_n_days_and_respects_an_explicit_unsettle() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let clock = Arc::new(ManualClock::new());
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let manager = open_test_manager_with_clock(
        FakeHarness::new(),
        host.clone(),
        journal,
        Some(Arc::clone(&clock) as Arc<dyn Clock>),
    )
    .await;
    let hook = Arc::new(RecordingHook::default());
    manager.set_settle_hook(Arc::clone(&hook) as Arc<dyn SettleHook>);
    let mut events = manager.subscribe();
    let thread_id = finished_thread(&manager, &mut events, workspace.path(), &host, "idle").await;
    let completed_at = state_of(&manager, &thread_id)
        .await
        .last_turn_completed_at
        .expect("completed");

    clock.advance(chrono::TimeDelta::days(7) - chrono::TimeDelta::minutes(1));
    manager.inner.sweep_settlement().await;
    assert!(
        !state_of(&manager, &thread_id).await.is_settled(),
        "not yet"
    );

    clock.advance(chrono::TimeDelta::minutes(2));
    manager.inner.sweep_settlement().await;
    let state = state_of(&manager, &thread_id).await;
    assert!(state.is_settled(), "seven days passed");
    assert_eq!(state.settled_at, Some(completed_at), "backdated");
    assert_eq!(hook.seen(), vec![thread_id.clone()]);

    // An explicit un-settle is an override the sweep never overrides.
    manager
        .unsettle_thread(&thread_id, false, None)
        .await
        .expect("unsettle");
    clock.advance(chrono::TimeDelta::days(30));
    manager.inner.sweep_settlement().await;
    let state = state_of(&manager, &thread_id).await;
    assert_eq!(
        state.settled_override,
        Some(rein_protocol::SettledOverride::Active)
    );

    // Never keeps a thread out even without an override.
    let never = finished_thread(&manager, &mut events, workspace.path(), &host, "keep").await;
    manager
        .set_thread_auto_settle(&never, false)
        .await
        .expect("never");
    clock.advance(chrono::TimeDelta::days(30));
    manager.inner.sweep_settlement().await;
    assert!(!state_of(&manager, &never).await.is_settled());

    // The machine setting Never stops the sweep for every thread.
    let other = finished_thread(&manager, &mut events, workspace.path(), &host, "other").await;
    manager
        .set_thread_lifecycle_settings(rein_protocol::ThreadLifecycleSettings {
            auto_settle_after_days: None,
            ..Default::default()
        })
        .await
        .expect("settings");
    clock.advance(chrono::TimeDelta::days(30));
    manager.inner.sweep_settlement().await;
    assert!(!state_of(&manager, &other).await.is_settled());
    assert!(matches!(
        manager
            .set_thread_lifecycle_settings(rein_protocol::ThreadLifecycleSettings {
                auto_settle_after_days: Some(0),
                ..Default::default()
            })
            .await,
        Err(ManagerError::InvalidRequest(_))
    ));
    manager.shutdown().await;
}

/// Answers what a test sets about a thread's terminals.
#[derive(Default)]
struct FixedTerminals(std::sync::atomic::AtomicBool);

#[async_trait::async_trait]
impl ThreadTerminals for FixedTerminals {
    async fn runs_command(&self, _thread_id: &ThreadId) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// A command still running in one of its terminals keeps a thread open past
/// its days; the sweep after it ends settles it. The person's own settle is
/// never refused for it (ADR-258).
#[tokio::test]
async fn the_sweep_waits_for_a_command_in_the_threads_terminal() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let clock = Arc::new(ManualClock::new());
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let manager = open_test_manager_with_clock(
        FakeHarness::new(),
        host.clone(),
        journal,
        Some(Arc::clone(&clock) as Arc<dyn Clock>),
    )
    .await;
    let terminals = Arc::new(FixedTerminals::default());
    terminals.0.store(true, Ordering::SeqCst);
    manager.set_thread_terminals(Arc::clone(&terminals) as Arc<dyn ThreadTerminals>);
    let mut events = manager.subscribe();
    let swept = finished_thread(&manager, &mut events, workspace.path(), &host, "one").await;
    let by_hand = finished_thread(&manager, &mut events, workspace.path(), &host, "two").await;

    clock.advance(chrono::TimeDelta::days(8));
    manager.inner.sweep_settlement().await;
    assert!(!state_of(&manager, &swept).await.is_settled());
    manager.settle_thread(&by_hand).await.expect("settle");
    assert!(state_of(&manager, &by_hand).await.is_settled());

    terminals.0.store(false, Ordering::SeqCst);
    manager.inner.sweep_settlement().await;
    assert!(state_of(&manager, &swept).await.is_settled());
    manager.shutdown().await;
}

#[tokio::test]
async fn a_subagent_child_settles_with_its_parent() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    let mut events = manager.subscribe();
    let parent = finished_thread(&manager, &mut events, workspace.path(), &host, "parent").await;
    let mut child_request = new_thread(host.clone(), workspace.path(), "child");
    child_request.parent_thread_id = Some(parent.clone());
    let child = manager
        .create_thread(child_request)
        .await
        .expect("child")
        .thread_id;
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);

    manager.inner.sweep_settlement().await;
    assert!(
        !state_of(&manager, &child).await.is_settled(),
        "a child never settles on its own clock"
    );
    manager.settle_thread(&parent).await.expect("settle parent");
    manager.inner.sweep_settlement().await;
    let child_state = state_of(&manager, &child).await;
    assert!(
        child_state.is_settled(),
        "the child settles with its parent"
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn an_import_lands_settled_and_a_fork_lands_active() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let manager =
        open_test_manager_with_journal(FakeHarness::new(), host.clone(), Arc::clone(&journal))
            .await;
    let newest = DateTime::parse_from_rfc3339("2026-08-24T11:59:00Z")
        .expect("time")
        .with_timezone(&Utc);
    assert!(
        manager
            .import_thread(NewImportedThread {
                host: host.clone(),
                harness: HarnessKind::ClaudeCode,
                workspace_path: workspace.path().display().to_string(),
                project_path: None,
                model: "fake-model".into(),
                title: "Imported".into(),
                created_at: newest - chrono::TimeDelta::hours(1),
                last_active: newest,
                resume_id: Some("saved-session".into()),
                source: rein_protocol::ImportSource::ClaudeCode,
                source_path: workspace.path().join("saved.jsonl").display().to_string(),
                source_key: "claude_code:saved-session".into(),
                messages: vec![ImportedThreadMessage {
                    role: MessageRole::User,
                    text: "an earlier request".into(),
                    at: newest,
                }],
            })
            .await
            .expect("import")
    );
    let imported = manager
        .list_threads(&ThreadFilter::default())
        .await
        .into_iter()
        .find(|summary| summary.title == "Imported")
        .expect("imported thread");
    assert_eq!(imported.tab, ThreadTab::Settled);
    assert_eq!(imported.lifecycle.settled_at, Some(newest));
    assert!(!imported.unread);
    // rein placed it, not the person: a notifier must not read the import
    // as a manual move.
    assert!(!imported.placed_by_user, "an import is rein's placement");

    let mut events = manager.subscribe();
    let source = manager
        .create_thread(new_thread(host.clone(), workspace.path(), "fork me"))
        .await
        .expect("create");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    let forked = manager
        .fork_thread(&source.thread_id, &source.turn_id)
        .await
        .expect("fork");
    let fork = manager
        .thread_summary(&forked.thread_id)
        .await
        .expect("fork");
    assert_eq!(fork.lifecycle.settled_override, None);
    assert_eq!(
        fork.lifecycle.section,
        Some(rein_protocol::ThreadSection::Active)
    );
    assert!(!fork.unread);
    manager.shutdown().await;

    // Both placements are stored: a restart keeps them.
    let reopened =
        open_test_manager_with_journal(FakeHarness::new(), host.clone(), Arc::clone(&journal))
            .await;
    let imported_again = reopened
        .thread_summary(&imported.thread_id)
        .await
        .expect("imported");
    assert_eq!(imported_again.tab, ThreadTab::Settled);
    assert!(!imported_again.placed_by_user);
    let fork_again = reopened
        .thread_summary(&forked.thread_id)
        .await
        .expect("fork");
    assert_eq!(fork_again.lifecycle.settled_override, None);
    assert!(!fork_again.unread);
    reopened.shutdown().await;
}

#[tokio::test]
async fn visiting_clears_unread_and_writes_nothing_twice() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    let mut events = manager.subscribe();
    let thread_id =
        finished_thread(&manager, &mut events, workspace.path(), &host, "read me").await;
    assert!(
        manager
            .thread_summary(&thread_id)
            .await
            .expect("summary")
            .unread
    );
    let visited = manager.visit_thread(&thread_id).await.expect("visit");
    assert!(!visited.unread);
    let before = manager
        .inner
        .journal
        .read_domain(&thread_id)
        .await
        .expect("domain")
        .len();
    manager.visit_thread(&thread_id).await.expect("visit again");
    let after = manager
        .inner
        .journal
        .read_domain(&thread_id)
        .await
        .expect("domain")
        .len();
    assert_eq!(before, after, "a repeat visit writes nothing");
    manager.shutdown().await;
}

/// Settling a woken snooze acknowledges the wake, as T3's settle marks the
/// wake time visited: a run that finished while it slept is no longer unread,
/// while one that finished after the wake still is.
#[tokio::test]
async fn settling_a_woken_snooze_marks_the_wake_seen() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let clock = Arc::new(ManualClock::new());
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let manager = open_test_manager_with_clock(
        FakeHarness::new(),
        host.clone(),
        journal,
        Some(Arc::clone(&clock) as Arc<dyn Clock>),
    )
    .await;
    let mut events = manager.subscribe();

    let slept = finished_thread(&manager, &mut events, workspace.path(), &host, "slept").await;
    let until = manager.now() + chrono::TimeDelta::hours(1);
    manager.snooze(&slept, Some(until)).await.expect("snooze");
    clock.advance(chrono::TimeDelta::hours(2));
    assert!(
        manager
            .thread_summary(&slept)
            .await
            .expect("summary")
            .unread
    );
    let settled = manager.settle_thread(&slept).await.expect("settle");
    assert!(!settled.unread, "the wake was seen with the settle");
    let state = state_of(&manager, &slept).await;
    assert_eq!(
        state.last_visited_at,
        Some(until),
        "visited at the wake time"
    );
    assert_eq!(
        state.last_event_at,
        manager.now(),
        "the settle is still the last event"
    );

    // A run that finishes after the wake stays unread through the settle.
    let later = finished_thread(&manager, &mut events, workspace.path(), &host, "later").await;
    let until = manager.now() + chrono::TimeDelta::hours(1);
    manager.snooze(&later, Some(until)).await.expect("snooze");
    clock.advance(chrono::TimeDelta::hours(2));
    manager
        .send_automatic_message(&later, "scheduled".into(), Vec::new(), None, None)
        .await
        .expect("automatic send");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    let settled = manager.settle_thread(&later).await.expect("settle");
    assert!(settled.unread, "the run after the wake is still unread");
    assert_eq!(
        state_of(&manager, &later).await.last_visited_at,
        Some(until)
    );

    // A thread that was never snoozed records no visit, as before.
    let plain = finished_thread(&manager, &mut events, workspace.path(), &host, "plain").await;
    assert!(manager.settle_thread(&plain).await.expect("settle").unread);
    manager.shutdown().await;
}

/// An old client's move to Settled marks the thread seen even when the
/// thread is already settled: a settle by hand or by the sweep records no
/// visit, so the settled thread can still be unread.
#[tokio::test]
async fn an_old_clients_settled_move_visits_an_already_settled_thread() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    let mut events = manager.subscribe();
    let thread_id = finished_thread(&manager, &mut events, workspace.path(), &host, "unread").await;
    let settled = manager.settle_thread(&thread_id).await.expect("settle");
    assert_eq!(
        settled.lifecycle.settled_override,
        Some(rein_protocol::SettledOverride::Settled)
    );
    assert!(settled.unread, "settling by hand records no visit");

    let moved = manager
        .set_thread_tab(&thread_id, ThreadTab::Settled, false)
        .await
        .expect("legacy settle");
    assert!(!moved.unread, "the old move marks the thread seen");
    assert_eq!(moved.tab, ThreadTab::Settled);

    let domain_len = |manager: &ThreadManager| {
        let thread_id = thread_id.clone();
        let journal = Arc::clone(&manager.inner.journal);
        async move { journal.read_domain(&thread_id).await.expect("domain").len() }
    };
    let before = domain_len(&manager).await;
    manager
        .set_thread_tab(&thread_id, ThreadTab::Settled, false)
        .await
        .expect("legacy settle again");
    assert_eq!(
        domain_len(&manager).await,
        before,
        "a repeat move on a seen settled thread writes nothing"
    );
    manager.shutdown().await;
}

/// Archiving ends what settling ends and keeps the thread; restoring puts it
/// back in Active, where the sweep leaves it alone.
#[tokio::test]
async fn an_archived_thread_keeps_its_history_and_is_restored() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let (harness, gate) = FakeHarness::new().with_send_gate();
    let manager = open_test_manager(harness, host.clone()).await;
    let hook = Arc::new(RecordingHook::default());
    manager.set_settle_hook(Arc::clone(&hook) as Arc<dyn SettleHook>);
    let mut events = manager.subscribe();
    let thread_id = manager
        .create_thread(new_thread(host.clone(), workspace.path(), "keep me"))
        .await
        .expect("create")
        .thread_id;
    let refused = manager
        .archive_thread(&thread_id)
        .await
        .expect_err("a running turn cannot be archived");
    assert!(
        matches!(&refused, ManagerError::Conflict(message) if message.contains("be archived")),
        "{refused:?}"
    );
    assert!(!state_of(&manager, &thread_id).await.is_settled());
    gate.release();
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    manager.pin_thread(&thread_id, None).await.expect("pin");
    let read = |manager: &ThreadManager| {
        let journal = Arc::clone(&manager.inner.journal);
        let thread_id = thread_id.clone();
        async move {
            let turns = journal.read_journaled_turns(&thread_id).await;
            format!("{:?}", turns.expect("turns"))
        }
    };
    let before = read(&manager).await;

    let archived = manager.archive_thread(&thread_id).await.expect("archive");
    assert!(archived.lifecycle.archived_at.is_some());
    assert_eq!(
        archived.lifecycle.section,
        Some(rein_protocol::ThreadSection::Settled),
        "an older client lists it in Settled"
    );
    assert!(!archived.pinned && !archived.needs_attention);
    assert_eq!(hook.seen(), vec![thread_id.clone()]);
    assert_eq!(read(&manager).await, before);
    let again = manager.archive_thread(&thread_id).await.expect("again");
    assert_eq!(
        again.lifecycle.archived_at, archived.lifecycle.archived_at,
        "a repeat keeps the first time"
    );
    assert_eq!(hook.seen().len(), 1);
    // Lists still carry it: the client leaves it out, and worktree clean-up
    // has to know it owns its folder.
    let listed = manager.list_threads(&ThreadFilter::default()).await;
    assert!(listed.iter().any(|thread| thread.thread_id == thread_id));
    let until = Some(manager.now() + chrono::TimeDelta::hours(1));
    assert!(manager.snooze(&thread_id, until).await.is_err());

    let restored = manager.unarchive_thread(&thread_id).await.expect("restore");
    assert_eq!(restored.lifecycle.archived_at, None);
    assert_eq!(
        restored.lifecycle.settled_override,
        Some(rein_protocol::SettledOverride::Active)
    );
    assert_eq!(read(&manager).await, before);
    manager.shutdown().await;
}

/// Settling is not archiving, a settled thread returns to Settled, and a
/// message brings an archived one back.
#[tokio::test]
async fn a_settled_thread_is_archived_only_when_asked() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    let mut events = manager.subscribe();
    let thread_id = finished_thread(&manager, &mut events, workspace.path(), &host, "old").await;
    let settled = manager.settle_thread(&thread_id).await.expect("settle");
    assert_eq!(settled.lifecycle.archived_at, None);
    let untouched = manager.unarchive_thread(&thread_id).await.expect("no-op");
    assert_eq!(untouched.lifecycle, settled.lifecycle);

    manager.archive_thread(&thread_id).await.expect("archive");
    let restored = manager.unarchive_thread(&thread_id).await.expect("restore");
    assert_eq!(restored.lifecycle.archived_at, None);
    assert_eq!(restored.tab, ThreadTab::Settled);
    assert_eq!(restored.lifecycle.settled_at, settled.lifecycle.settled_at);

    manager.archive_thread(&thread_id).await.expect("archive");
    manager
        .send_message(&thread_id, "again".into(), Vec::new())
        .await
        .expect("send");
    let state = state_of(&manager, &thread_id).await;
    assert!(!state.is_archived() && !state.is_settled());
    manager.shutdown().await;
}

#[tokio::test]
async fn a_child_is_archived_with_its_thread_only() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    let mut events = manager.subscribe();
    let parent = finished_thread(&manager, &mut events, workspace.path(), &host, "parent").await;
    let mut request = new_thread(host.clone(), workspace.path(), "child");
    request.parent_thread_id = Some(parent.clone());
    let child = manager.create_thread(request).await.expect("child");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    let refused = manager
        .archive_thread(&child.thread_id)
        .await
        .expect_err("a child has no row to restore");
    assert!(matches!(refused, ManagerError::Conflict(_)), "{refused:?}");
    assert!(!state_of(&manager, &child.thread_id).await.is_archived());
    manager.shutdown().await;
}

/// The archive and an unread mark are in the journal, so a restart keeps
/// both, and where the thread came from.
#[tokio::test]
async fn the_archive_and_unread_marks_survive_a_restart() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let journal: Arc<dyn Journal> = Arc::new(
        SqliteJournal::connect(&workspace.path().join("journal.sqlite"))
            .await
            .expect("journal"),
    );
    let first =
        open_test_manager_with_journal(FakeHarness::new(), host.clone(), Arc::clone(&journal))
            .await;
    let mut events = first.subscribe();
    let active = finished_thread(&first, &mut events, workspace.path(), &host, "active").await;
    let settled = finished_thread(&first, &mut events, workspace.path(), &host, "settled").await;
    let only_settled = finished_thread(&first, &mut events, workspace.path(), &host, "done").await;
    let unread = finished_thread(&first, &mut events, workspace.path(), &host, "unread").await;
    first.settle_thread(&settled).await.expect("settle");
    first.settle_thread(&only_settled).await.expect("settle");
    let at = first.archive_thread(&active).await.expect("archive");
    first.archive_thread(&settled).await.expect("archive");
    first.visit_thread(&unread).await.expect("visit");
    let marked = first.mark_thread_unread(&unread).await.expect("mark");
    assert!(marked.unread);
    first.shutdown().await;

    let second = open_test_manager_with_journal(FakeHarness::new(), host, journal).await;
    let summary = |id: &ThreadId| {
        let (second, id) = (&second, id.clone());
        async move { second.thread_summary(&id).await.expect("summary") }
    };
    assert_eq!(
        summary(&active).await.lifecycle.archived_at,
        at.lifecycle.archived_at
    );
    assert_eq!(summary(&only_settled).await.lifecycle.archived_at, None);
    assert!(summary(&unread).await.unread);
    let restored = second.unarchive_thread(&active).await.expect("restore");
    assert_eq!(restored.tab, ThreadTab::Done);
    let restored = second.unarchive_thread(&settled).await.expect("restore");
    assert_eq!(restored.tab, ThreadTab::Settled);
    second.shutdown().await;
}

#[tokio::test]
async fn a_seen_thread_is_marked_unread_once_and_read_again() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let (harness, gate) = FakeHarness::new().with_send_gate();
    let manager = open_test_manager(harness, host.clone()).await;
    let mut events = manager.subscribe();
    let thread_id = manager
        .create_thread(new_thread(host.clone(), workspace.path(), "read me"))
        .await
        .expect("create")
        .thread_id;
    let refused = manager.mark_thread_unread(&thread_id).await;
    assert!(matches!(refused, Err(ManagerError::Conflict(_))));
    gate.release();
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);

    let seen = manager.visit_thread(&thread_id).await.expect("visit");
    let marked = manager.mark_thread_unread(&thread_id).await.expect("mark");
    assert!(marked.unread);
    assert_eq!(marked.last_activity, seen.last_activity);
    let events_stored = || async {
        let journal = &manager.inner.journal;
        journal.read_domain(&thread_id).await.expect("domain").len()
    };
    let before = events_stored().await;
    manager.mark_thread_unread(&thread_id).await.expect("again");
    assert_eq!(events_stored().await, before, "a repeat writes nothing");
    assert!(
        !manager
            .visit_thread(&thread_id)
            .await
            .expect("visit")
            .unread
    );
    manager.shutdown().await;
}

/// A journal written before ADR-056 replays and migrates once.
#[tokio::test]
async fn a_legacy_journal_migrates_to_stored_settlement_once() {
    use crate::journal::ThreadMeta;

    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let journal_path = workspace.path().join("journal.sqlite");
    let journal: Arc<dyn Journal> = Arc::new(
        SqliteJournal::connect(&journal_path)
            .await
            .expect("journal"),
    );
    let now = Utc::now();
    let long_ago = now - chrono::TimeDelta::days(3);
    let recent = now - chrono::TimeDelta::minutes(5);
    let finished = |at: DateTime<Utc>| {
        vec![
            ThreadEvent::MessageReceived {
                source: rein_core::MessageSource::User,
                at,
            },
            ThreadEvent::TurnQueued { at },
            ThreadEvent::TurnStarted { at },
            ThreadEvent::TurnCompleted {
                status: TurnStatus::Completed,
                at,
            },
        ]
    };
    let mut threads: Vec<(&str, Vec<ThreadEvent>)> = Vec::new();
    // The 24-hour rule had settled this one.
    threads.push(("th_idle", finished(long_ago)));
    // Acknowledged: settled and read.
    let mut acknowledged = finished(recent);
    acknowledged.push(ThreadEvent::Acknowledge { at: recent });
    threads.push(("th_ack", acknowledged));
    // Moved to Settled by hand.
    let mut moved = finished(recent);
    moved.push(ThreadEvent::ManualMove {
        tab: ThreadTab::Settled,
        pinned: false,
        at: recent,
    });
    threads.push(("th_moved", moved));
    // Done and never acknowledged: Active and unread.
    threads.push(("th_done", finished(recent)));
    // Reopened after an acknowledgement: Active.
    let mut reopened = finished(recent);
    reopened.push(ThreadEvent::Acknowledge { at: recent });
    reopened.push(ThreadEvent::Reopen { at: recent });
    threads.push(("th_reopened", reopened));
    // Pinned in Working long ago: the pin becomes durable.
    let mut pinned = finished(long_ago);
    pinned.push(ThreadEvent::ManualMove {
        tab: ThreadTab::Working,
        pinned: true,
        at: long_ago,
    });
    threads.push(("th_pinned", pinned));
    for (id, events) in &threads {
        let meta = ThreadMeta::for_tests(
            ThreadId::new(*id),
            host.clone(),
            HarnessKind::ClaudeCode,
            long_ago - chrono::TimeDelta::minutes(1),
        );
        journal.upsert_thread(&meta).await.expect("meta");
        journal.append(&meta, events, &[]).await.expect("events");
    }

    let manager =
        open_test_manager_with_journal(FakeHarness::new(), host.clone(), Arc::clone(&journal))
            .await;
    let summary = |id: &'static str| {
        let manager = &manager;
        async move {
            manager
                .thread_summary(&ThreadId::new(id))
                .await
                .expect("migrated thread")
        }
    };
    let idle = summary("th_idle").await;
    assert_eq!(idle.tab, ThreadTab::Settled);
    assert_eq!(idle.lifecycle.settled_at, Some(long_ago));
    let ack = summary("th_ack").await;
    assert_eq!(ack.tab, ThreadTab::Settled);
    assert!(!ack.unread);
    assert_eq!(summary("th_moved").await.tab, ThreadTab::Settled);
    let done = summary("th_done").await;
    assert_eq!(done.tab, ThreadTab::Done);
    assert_eq!(
        done.lifecycle.section,
        Some(rein_protocol::ThreadSection::Active)
    );
    assert!(done.unread);
    let reopened_summary = summary("th_reopened").await;
    assert_eq!(reopened_summary.tab, ThreadTab::Done);
    let pin = summary("th_pinned").await;
    assert!(pin.pinned);
    assert!(
        !state_of(&manager, &ThreadId::new("th_pinned"))
            .await
            .legacy_pin
    );
    assert!(
        journal
            .migration_applied(crate::thread_lifecycle::LIFECYCLE_V2)
            .await
            .expect("migration row")
    );
    let counts: Vec<usize> = {
        let mut counts = Vec::new();
        for (id, _) in &threads {
            counts.push(
                journal
                    .read_domain(&ThreadId::new(*id))
                    .await
                    .expect("domain")
                    .len(),
            );
        }
        counts
    };
    manager.shutdown().await;
    drop(manager);

    // A second start does not migrate again.
    let again =
        open_test_manager_with_journal(FakeHarness::new(), host.clone(), Arc::clone(&journal))
            .await;
    for ((id, _), count) in threads.iter().zip(counts) {
        assert_eq!(
            journal
                .read_domain(&ThreadId::new(*id))
                .await
                .expect("domain")
                .len(),
            count,
            "{id} was migrated twice"
        );
    }
    assert!(
        again
            .thread_summary(&ThreadId::new("th_pinned"))
            .await
            .expect("pin")
            .pinned
    );
    again.shutdown().await;
}

/// Link facts a test can change while the manager runs.
#[derive(Default)]
pub(super) struct TestLinks {
    watched: std::sync::Mutex<HashSet<String>>,
}

impl TestLinks {
    pub(super) fn watch(&self, thread_id: &ThreadId) {
        self.watched
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(thread_id.as_str().to_owned());
    }

    pub(super) fn unwatch(&self, thread_id: &ThreadId) {
        self.watched
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(thread_id.as_str());
    }
}

#[async_trait::async_trait]
impl LinkFactsSource for TestLinks {
    async fn link_facts(&self, thread_id: &ThreadId) -> rein_core::LinkFacts {
        let watched = self.is_watched(thread_id);
        rein_core::LinkFacts {
            has_link: watched,
            watched,
            ..rein_core::LinkFacts::default()
        }
    }

    fn is_watched(&self, thread_id: &ThreadId) -> bool {
        self.watched
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains(thread_id.as_str())
    }

    fn end_watches(&self, thread_id: &ThreadId) {
        self.unwatch(thread_id);
    }
}

async fn clocked_manager(host: &HostId) -> (ThreadManager, Arc<ManualClock>) {
    let clock = Arc::new(ManualClock::new());
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let manager = open_test_manager_with_clock(
        FakeHarness::new(),
        host.clone(),
        journal,
        Some(Arc::clone(&clock) as Arc<dyn Clock>),
    )
    .await;
    (manager, clock)
}

fn queued_row(text: &str, automatic: bool) -> crate::journal::StoredQueuedMessage {
    crate::journal::StoredQueuedMessage {
        pr_news: Vec::new(),
        message: QueuedMessage {
            client_message_id: None,
            revision: 0,
            message_id: QueuedMessageId::new_uuid_v7(),
            text: text.into(),
            attachments: Vec::new(),
            queued_at: Utc::now(),
            steerable: false,
            delivery_unknown: false,
        },
        ceiling: None,
        grant: None,
        item_id: None,
        automatic,
        replaces_binding: false,
        scheduled: None,
    }
}

#[tokio::test]
async fn a_watched_pull_request_keeps_a_thread_working_and_its_end_sweeps_at_once() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let (manager, clock) = clocked_manager(&host).await;
    let links = Arc::new(TestLinks::default());
    manager.set_link_facts_source(Arc::clone(&links) as Arc<dyn LinkFactsSource>);
    let mut events = manager.subscribe();
    let thread_id = finished_thread(&manager, &mut events, workspace.path(), &host, "pr").await;
    // Past the exit grace.
    clock.advance(chrono::TimeDelta::seconds(3));
    manager.inner.tick().await;
    let summary = manager.thread_summary(&thread_id).await.expect("summary");
    assert!(!summary.lifecycle.working);

    // A watch is background work: the finished thread stays Working.
    links.watch(&thread_id);
    manager.inner.tick().await;
    let summary = manager.thread_summary(&thread_id).await.expect("summary");
    assert!(summary.lifecycle.working, "the watch holds the thread");
    assert_eq!(
        summary.lifecycle.section,
        Some(rein_protocol::ThreadSection::Working)
    );
    assert_eq!(summary.tab, ThreadTab::Working);

    // Days pass; the watch keeps it out of the sweep.
    clock.advance(chrono::TimeDelta::days(8));
    manager.inner.tick().await;
    assert!(!state_of(&manager, &thread_id).await.is_settled());

    // The watch ends. The very next tick sweeps (no minute's wait), so the
    // thread its last watch held settles at once.
    links.unwatch(&thread_id);
    manager.inner.tick().await;
    let state = state_of(&manager, &thread_id).await;
    assert!(!state.background_work);
    assert!(state.is_settled(), "released by its last watch, it settles");
    manager.shutdown().await;
}

#[tokio::test]
async fn a_working_subagent_child_keeps_its_parents_working_at_any_depth() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let (manager, clock) = clocked_manager(&host).await;
    let mut events = manager.subscribe();
    let parent = finished_thread(&manager, &mut events, workspace.path(), &host, "parent").await;
    let mut child_request = new_thread(host.clone(), workspace.path(), "child");
    child_request.parent_thread_id = Some(parent.clone());
    let child = manager
        .create_thread(child_request)
        .await
        .expect("child")
        .thread_id;
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    let mut grandchild_request = new_thread(host.clone(), workspace.path(), "grandchild");
    grandchild_request.parent_thread_id = Some(child.clone());
    let grandchild = manager
        .create_thread(grandchild_request)
        .await
        .expect("grandchild")
        .thread_id;
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);

    // The grandchild is running again (its turn is what the subagent
    // roster in T3 would list).
    let handle = manager.inner.handle(&grandchild).await.expect("handle");
    {
        let mut record = handle.lock().await;
        let at = manager.now();
        record.state = record.state.clone().apply(&ThreadEvent::TurnStarted { at });
    }
    manager.inner.tick().await;
    for (name, id) in [("child", &child), ("parent", &parent)] {
        let summary = manager.thread_summary(id).await.expect("summary");
        assert!(
            summary.lifecycle.working,
            "the {name} waits on the grandchild"
        );
    }
    // Held, the top-level thread never settles however long it waits.
    clock.advance(chrono::TimeDelta::days(8));
    manager.inner.sweep_settlement().await;
    assert!(!state_of(&manager, &parent).await.is_settled());

    {
        let mut record = handle.lock().await;
        let at = manager.now();
        record.state = record.state.clone().apply(&ThreadEvent::TurnCompleted {
            status: TurnStatus::Completed,
            at,
        });
    }
    manager.inner.tick().await;
    for id in [&child, &parent] {
        let state = state_of(&manager, id).await;
        assert!(!state.background_work);
        assert!(!rein_core::is_working(&state));
    }
    manager.shutdown().await;
}

#[tokio::test]
async fn a_grandchild_settles_in_the_same_sweep_as_its_grandparent() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let manager = open_test_manager(FakeHarness::new(), host.clone()).await;
    let mut events = manager.subscribe();
    let root = finished_thread(&manager, &mut events, workspace.path(), &host, "root").await;
    let mut parent_id = root.clone();
    let mut lineage = Vec::new();
    // Several generations, so a visit order that ignored depth would leave
    // at least one descendant for the next sweep.
    for depth in 0..4 {
        let mut request = new_thread(host.clone(), workspace.path(), &format!("depth {depth}"));
        request.parent_thread_id = Some(parent_id.clone());
        let id = manager
            .create_thread(request)
            .await
            .expect("child")
            .thread_id;
        assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
        lineage.push(id.clone());
        parent_id = id;
    }
    manager.settle_thread(&root).await.expect("settle root");
    manager.inner.sweep_settlement().await;
    for (depth, id) in lineage.iter().enumerate() {
        assert!(
            state_of(&manager, id).await.is_settled(),
            "the descendant at depth {depth} settles in the same sweep"
        );
    }
    manager.shutdown().await;
}

/// Installs the sweep's decision gate and runs one sweep in the background.
async fn sweep_paused_at_decision(
    manager: &ThreadManager,
) -> (Arc<ForkPublishPause>, tokio::task::JoinHandle<()>) {
    let pause = Arc::new(ForkPublishPause::default());
    *manager
        .inner
        .sweep_pause
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::clone(&pause));
    let inner = Arc::clone(&manager.inner);
    let sweep = tokio::spawn(async move { inner.sweep_settlement().await });
    tokio::time::timeout(Duration::from_secs(10), pause.appended.notified())
        .await
        .expect("the sweep reached its decision");
    (pause, sweep)
}

#[tokio::test]
async fn a_setting_changed_to_never_mid_sweep_keeps_the_thread() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let (manager, clock) = clocked_manager(&host).await;
    let hook = Arc::new(RecordingHook::default());
    manager.set_settle_hook(Arc::clone(&hook) as Arc<dyn SettleHook>);
    let mut events = manager.subscribe();
    let thread_id = finished_thread(&manager, &mut events, workspace.path(), &host, "idle").await;
    clock.advance(chrono::TimeDelta::days(8));

    let (pause, sweep) = sweep_paused_at_decision(&manager).await;
    manager
        .set_thread_lifecycle_settings(rein_protocol::ThreadLifecycleSettings {
            auto_settle_after_days: None,
            ..Default::default()
        })
        .await
        .expect("never");
    pause.resume.notify_one();
    sweep.await.expect("sweep");
    assert!(
        !state_of(&manager, &thread_id).await.is_settled(),
        "the decision reads the setting as it is now"
    );
    assert!(hook.seen().is_empty());
    manager.shutdown().await;
}

#[tokio::test]
async fn a_watch_started_mid_sweep_keeps_the_thread_and_its_watch() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let (manager, clock) = clocked_manager(&host).await;
    let links = Arc::new(TestLinks::default());
    manager.set_link_facts_source(Arc::clone(&links) as Arc<dyn LinkFactsSource>);
    let hook = Arc::new(RecordingHook::default());
    manager.set_settle_hook(Arc::clone(&hook) as Arc<dyn SettleHook>);
    let mut events = manager.subscribe();
    let thread_id = finished_thread(&manager, &mut events, workspace.path(), &host, "idle").await;
    clock.advance(chrono::TimeDelta::days(8));

    let (pause, sweep) = sweep_paused_at_decision(&manager).await;
    links.watch(&thread_id);
    pause.resume.notify_one();
    sweep.await.expect("sweep");
    assert!(!state_of(&manager, &thread_id).await.is_settled());
    assert!(
        hook.seen().is_empty(),
        "no settle hook ran, so the new watch was not cancelled"
    );
    assert!(links.is_watched(&thread_id));
    manager.shutdown().await;
}

#[tokio::test]
async fn an_old_clients_done_move_keeps_the_sweep_away() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let (manager, clock) = clocked_manager(&host).await;
    let mut events = manager.subscribe();
    let thread_id = finished_thread(&manager, &mut events, workspace.path(), &host, "old").await;

    // An old client moves a thread that is not settled to Done.
    let summary = manager
        .set_thread_tab(&thread_id, ThreadTab::Done, false)
        .await
        .expect("done");
    assert_eq!(
        summary.lifecycle.settled_override,
        Some(rein_protocol::SettledOverride::Active)
    );
    let unsettled_at = state_of(&manager, &thread_id).await.unsettled_at;
    assert!(unsettled_at.is_some());
    clock.advance(chrono::TimeDelta::days(30));
    manager.inner.sweep_settlement().await;
    assert!(
        !state_of(&manager, &thread_id).await.is_settled(),
        "the explicit Active override keeps the sweep away"
    );

    // Moving it to Done again adds nothing.
    clock.advance(chrono::TimeDelta::minutes(1));
    manager
        .set_thread_tab(&thread_id, ThreadTab::Done, false)
        .await
        .expect("done again");
    assert_eq!(
        state_of(&manager, &thread_id).await.unsettled_at,
        unsettled_at
    );

    // From Settled it comes back to Active, as before.
    manager.settle_thread(&thread_id).await.expect("settle");
    manager
        .set_thread_tab(&thread_id, ThreadTab::Done, false)
        .await
        .expect("done from settled");
    let state = state_of(&manager, &thread_id).await;
    assert_eq!(
        state.settled_override,
        Some(rein_protocol::SettledOverride::Active)
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn settle_refuses_a_typed_queued_message_and_cancels_automatic_ones() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let (harness, gate) = FakeHarness::new().with_send_gate();
    let manager = open_test_manager(harness, host.clone()).await;
    let hook = Arc::new(RecordingHook::default());
    manager.set_settle_hook(Arc::clone(&hook) as Arc<dyn SettleHook>);
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host.clone(), workspace.path(), "hold"))
        .await
        .expect("create");
    let thread_id = created.thread_id;

    // A message typed while the turn runs waits in the queue; settling is
    // refused and changes nothing.
    manager
        .send_message(&thread_id, "typed while running".into(), Vec::new())
        .await
        .expect("queue");
    let before = manager.thread_summary(&thread_id).await.expect("summary");
    let refused = manager
        .settle_thread(&thread_id)
        .await
        .expect_err("refused while running with a typed message queued");
    assert!(matches!(refused, ManagerError::Conflict(_)), "{refused:?}");
    assert_eq!(
        manager.thread_summary(&thread_id).await.expect("summary"),
        before,
        "a refused settle changes nothing"
    );
    gate.release();
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);

    // Idle, with a typed row the person still has to send: refused, and the
    // reason names the message.
    let handle = manager.inner.handle(&thread_id).await.expect("handle");
    handle
        .lock()
        .await
        .meta
        .queued
        .push(queued_row("typed", false));
    let before = manager.thread_summary(&thread_id).await.expect("summary");
    let refused = manager
        .settle_thread(&thread_id)
        .await
        .expect_err("a typed message is queued");
    assert!(
        matches!(&refused, ManagerError::Conflict(message) if message.contains("a message is waiting to be sent")),
        "{refused:?}"
    );
    assert_eq!(
        manager.thread_summary(&thread_id).await.expect("summary"),
        before
    );
    assert_eq!(handle.lock().await.meta.queued.len(), 1);
    assert!(hook.seen().is_empty());

    // Only automatic rows: they are cancelled and the thread settles.
    handle.lock().await.meta.queued = vec![queued_row("watch wake", true)];
    manager.settle_thread(&thread_id).await.expect("settle");
    assert!(handle.lock().await.meta.queued.is_empty(), "cancelled");
    assert!(state_of(&manager, &thread_id).await.is_settled());
    let restored = manager
        .inner
        .journal
        .list_threads()
        .await
        .expect("threads")
        .into_iter()
        .find(|meta| meta.thread_id == thread_id)
        .expect("row");
    assert!(restored.queued.is_empty(), "the cancel is stored");
    manager.shutdown().await;
}

#[tokio::test]
async fn steering_an_automatic_queued_row_keeps_the_snooze() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let (harness, steers) = FakeHarness::with_events(running_script())
        .with_kind(HarnessKind::Codex)
        .with_steer_count();
    let host = HostId::new("host_test");
    let manager = open_test_manager(harness, host.clone()).await;
    let mut events = manager.subscribe();
    let mut request = new_thread(host, workspace.path(), "first");
    request.harness = HarnessKind::Codex;
    let created = manager.create_thread(request).await.expect("create");
    wait_for_running_turn(&mut events).await;
    let until = manager.now() + chrono::TimeDelta::hours(1);
    manager
        .snooze(&created.thread_id, Some(until))
        .await
        .expect("snooze");

    // A scheduled fire lands while the turn runs: its row is automatic.
    let queued = manager
        .send_automatic_message(
            &created.thread_id,
            "scheduled fire".into(),
            Vec::new(),
            None,
            None,
        )
        .await
        .expect("queue");
    let message_id = queued.queued_message_id.expect("queued id");
    let handle = manager
        .inner
        .handle(&created.thread_id)
        .await
        .expect("handle");
    assert!(
        handle
            .lock()
            .await
            .meta
            .queued
            .iter()
            .all(|row| row.automatic),
        "the row remembers it was automatic"
    );

    // The person steers it into the running turn. It is still automatic, so
    // the snooze stays.
    manager
        .queue_message(
            &created.thread_id,
            &message_id,
            QueueAction::Steer {
                turn_id: Some(created.turn_id.clone()),
            },
        )
        .await
        .expect("steer");
    assert_eq!(steers.get(), 1);
    let state = state_of(&manager, &created.thread_id).await;
    assert_eq!(
        state.snoozed_until,
        Some(until),
        "an automatic row never ends a snooze"
    );
    assert_eq!(state.last_snooze_wake_at, None);
    manager.shutdown().await;
}

#[tokio::test]
async fn settle_turns_off_an_armed_limit_resume() {
    use rein_harness::HarnessEvent;

    let workspace = tempfile::tempdir().expect("tempdir");
    let reset_at = chrono::Utc::now() + chrono::Duration::minutes(5);
    let (harness, harness_events) = FakeHarness::new().with_event_injector();
    let (harness, completion) = harness.with_later_completion_gate();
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
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    manager
        .send_message(&created.thread_id, "second".into(), Vec::new())
        .await
        .expect("send");
    // A message queued behind the turn keeps the limit with the turn that
    // hit it (the person removes it again before settling).
    let third = manager
        .send_message(&created.thread_id, "third".into(), Vec::new())
        .await
        .expect("queue third")
        .queued_message_id
        .expect("queued");
    // The second prompt is on the session before its transport dies: the
    // prompt is written after `send_message` returns.
    tokio::time::timeout(Duration::from_secs(5), sends.wait_for(2))
        .await
        .expect("the second prompt reached the session");

    // The turn ends on a usage limit with a known reset: auto-resume arms.
    let handle = manager
        .inner
        .handle(&created.thread_id)
        .await
        .expect("thread handle");
    let (session, pump) = {
        let mut record = handle.lock().await;
        (
            record.live_session().cloned().expect("a live session"),
            record.pump.take().expect("this session's pump"),
        )
    };
    session
        .lock()
        .await
        .shutdown()
        .await
        .expect("close the fake session");
    drop(session);
    harness_events.emit(HarnessEvent::TurnCompleted {
        status: TurnStatus::Completed,
        usage: Usage::default(),
    });
    harness_events.emit(HarnessEvent::LimitHit {
        reset_at: Some(reset_at),
        auto_resume: true,
    });
    tokio::time::timeout(Duration::from_secs(5), pump)
        .await
        .expect("the pump ends with the completion")
        .expect("the pump task did not panic");
    let _ = next_turn_completion(&mut events).await;
    let schedules = meter.schedules().await.expect("schedules");
    assert_eq!(schedules.len(), 1, "the limit armed a resume");
    assert_eq!(
        manager
            .thread_summary(&created.thread_id)
            .await
            .expect("summary")
            .agent_state,
        AgentState::Scheduled
    );

    manager
        .queue_message(&created.thread_id, &third, QueueAction::Remove)
        .await
        .expect("remove the typed message");
    manager
        .settle_thread(&created.thread_id)
        .await
        .expect("a limit pause can settle");
    let schedules = meter.schedules().await.expect("schedules");
    assert!(
        schedules
            .iter()
            .all(|schedule| schedule.state != rein_protocol::ResumeState::Scheduled),
        "the resume is cancelled: {schedules:?}"
    );
    {
        let record = handle.lock().await;
        assert!(record.scheduled_limit.is_none());
        assert!(
            record
                .state
                .usage_limit
                .as_ref()
                .is_none_or(|limit| !limit.auto_resume),
            "auto-resume is off"
        );
        assert!(record.state.is_settled());
    }
    completion.release();
    manager.shutdown().await;
}

/// Installs the gate between the sweep's locked decision and its append, and
/// runs one sweep in the background until it waits there.
async fn sweep_paused_before_append(
    manager: &ThreadManager,
) -> (Arc<ForkPublishPause>, tokio::task::JoinHandle<()>) {
    let pause = Arc::new(ForkPublishPause::default());
    *manager
        .inner
        .sweep_decided_pause
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::clone(&pause));
    let inner = Arc::clone(&manager.inner);
    let sweep = tokio::spawn(async move { inner.sweep_settlement().await });
    tokio::time::timeout(Duration::from_secs(10), pause.appended.notified())
        .await
        .expect("the sweep decided to settle");
    (pause, sweep)
}

/// Whether `task` finishes within a short wait (it should not while the
/// sweep holds what it waits for).
async fn finishes_soon<T>(task: &mut tokio::task::JoinHandle<T>) -> bool {
    tokio::time::timeout(Duration::from_millis(300), task)
        .await
        .is_ok()
}

#[tokio::test]
async fn a_never_saved_while_the_sweep_appends_waits_for_the_settle() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let (manager, clock) = clocked_manager(&host).await;
    let mut events = manager.subscribe();
    let thread_id = finished_thread(&manager, &mut events, workspace.path(), &host, "idle").await;
    let other = finished_thread(&manager, &mut events, workspace.path(), &host, "other").await;
    manager
        .set_thread_auto_settle(&other, false)
        .await
        .expect("only one thread is a candidate");
    clock.advance(chrono::TimeDelta::days(8));

    // The sweep read the 7-day setting under the record lock and decided.
    let (pause, sweep) = sweep_paused_before_append(&manager).await;
    let saver = manager.clone();
    let mut save = tokio::spawn(async move {
        saver
            .set_thread_lifecycle_settings(rein_protocol::ThreadLifecycleSettings {
                auto_settle_after_days: None,
                ..Default::default()
            })
            .await
    });
    assert!(
        !finishes_soon(&mut save).await,
        "Never must not be saved (and returned) while a settle decided on 7 days is still being written"
    );
    pause.resume.notify_one();
    sweep.await.expect("sweep");
    save.await.expect("save task").expect("never");
    // The settle came first, then the save: the order the caller saw.
    assert!(state_of(&manager, &thread_id).await.is_settled());
    assert_eq!(
        manager
            .thread_lifecycle_settings()
            .await
            .auto_settle_after_days,
        None
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn a_per_thread_never_during_the_settle_append_is_ordered_after_it() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let (manager, clock) = clocked_manager(&host).await;
    let mut events = manager.subscribe();
    let thread_id = finished_thread(&manager, &mut events, workspace.path(), &host, "idle").await;
    clock.advance(chrono::TimeDelta::days(8));

    let (pause, sweep) = sweep_paused_before_append(&manager).await;
    let setter = manager.clone();
    let id = thread_id.clone();
    let mut set = tokio::spawn(async move { setter.set_thread_auto_settle(&id, false).await });
    assert!(
        !finishes_soon(&mut set).await,
        "the per-thread setting waits on the record lock the settle holds"
    );
    pause.resume.notify_one();
    sweep.await.expect("sweep");
    set.await.expect("set task").expect("never");
    let state = state_of(&manager, &thread_id).await;
    assert!(state.is_settled());
    assert!(
        state.auto_settle_disabled_at.is_some(),
        "stored after the settle"
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn a_watch_start_during_the_settle_append_sees_the_settle() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let (manager, clock) = clocked_manager(&host).await;
    let links = Arc::new(TestLinks::default());
    manager.set_link_facts_source(Arc::clone(&links) as Arc<dyn LinkFactsSource>);
    let mut events = manager.subscribe();
    let thread_id = finished_thread(&manager, &mut events, workspace.path(), &host, "idle").await;
    clock.advance(chrono::TimeDelta::days(8));

    let (pause, sweep) = sweep_paused_before_append(&manager).await;
    // A watch start holds the thread's record before it registers.
    let holder = manager.clone();
    let id = thread_id.clone();
    let mut hold = tokio::spawn(async move {
        let hold = holder.hold_thread_record(&id).await.expect("thread");
        hold.is_settled()
    });
    assert!(
        !finishes_soon(&mut hold).await,
        "the watch start waits for the settle under way"
    );
    pause.resume.notify_one();
    sweep.await.expect("sweep");
    assert!(
        hold.await.expect("hold task"),
        "it then sees the thread settled, so it refuses instead of being ended later"
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn settling_ends_watches_under_the_lock_and_a_settled_watch_holds_nothing() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let (manager, clock) = clocked_manager(&host).await;
    let links = Arc::new(TestLinks::default());
    manager.set_link_facts_source(Arc::clone(&links) as Arc<dyn LinkFactsSource>);
    let mut events = manager.subscribe();
    let thread_id = finished_thread(&manager, &mut events, workspace.path(), &host, "pr").await;
    links.watch(&thread_id);
    manager.settle_thread(&thread_id).await.expect("settle");
    assert!(
        !links.is_watched(&thread_id),
        "the manual settle ended the watch before letting go of the record"
    );

    // A watch the registry still has for a settled thread (as a restart
    // restores it before the first tick's hook) holds nothing.
    links.watch(&thread_id);
    clock.advance(chrono::TimeDelta::seconds(3));
    manager.inner.tick().await;
    let summary = manager.thread_summary(&thread_id).await.expect("summary");
    assert!(!summary.lifecycle.working);
    assert!(!state_of(&manager, &thread_id).await.background_work);
    manager.shutdown().await;
}

#[tokio::test]
async fn a_limit_failure_shows_even_while_a_subagent_child_works() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let (manager, _clock) = clocked_manager(&host).await;
    let mut events = manager.subscribe();
    let parent = finished_thread(&manager, &mut events, workspace.path(), &host, "parent").await;
    let mut child_request = new_thread(host.clone(), workspace.path(), "child");
    child_request.parent_thread_id = Some(parent.clone());
    let child = manager
        .create_thread(child_request)
        .await
        .expect("child")
        .thread_id;
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    for status in [TurnStatus::TokenLimit, TurnStatus::TurnLimit] {
        // The parent's own run ended on a limit; its child is still running.
        let parent_handle = manager.inner.handle(&parent).await.expect("parent");
        {
            let mut record = parent_handle.lock().await;
            let at = manager.now();
            record.state = record
                .state
                .clone()
                .apply(&ThreadEvent::TurnStarted { at })
                .apply(&ThreadEvent::TurnCompleted { status, at });
        }
        let child_handle = manager.inner.handle(&child).await.expect("child");
        {
            let mut record = child_handle.lock().await;
            let at = manager.now();
            record.state = record.state.clone().apply(&ThreadEvent::TurnStarted { at });
        }
        manager.inner.tick().await;
        let state = state_of(&manager, &parent).await;
        assert!(
            state.background_work,
            "the child holds the parent ({status:?})"
        );
        assert!(
            !rein_core::is_working(&state),
            "the {status:?} failure is not hidden in Working"
        );
        let summary = manager.thread_summary(&parent).await.expect("summary");
        assert_ne!(
            summary.lifecycle.section,
            Some(rein_protocol::ThreadSection::Working),
            "{status:?}"
        );
        {
            let mut record = child_handle.lock().await;
            let at = manager.now();
            record.state = record.state.clone().apply(&ThreadEvent::TurnCompleted {
                status: TurnStatus::Completed,
                at,
            });
        }
        manager.inner.tick().await;
    }
    manager.shutdown().await;
}

#[tokio::test]
async fn working_without_grace_counts_background_work_but_not_the_grace() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let (manager, clock) = clocked_manager(&host).await;
    let links = Arc::new(TestLinks::default());
    manager.set_link_facts_source(Arc::clone(&links) as Arc<dyn LinkFactsSource>);
    let mut events = manager.subscribe();
    let thread_id = finished_thread(&manager, &mut events, workspace.path(), &host, "pr").await;
    // Inside the exit grace the row still reads Working, but nothing holds
    // the thread.
    let summary = manager.thread_summary(&thread_id).await.expect("summary");
    assert!(summary.lifecycle.working, "the grace shows Working");
    assert!(!manager.working_without_grace(&thread_id).await);

    clock.advance(chrono::TimeDelta::seconds(3));
    links.watch(&thread_id);
    manager.inner.tick().await;
    assert!(
        manager.working_without_grace(&thread_id).await,
        "a watched pull request will wake it"
    );
    manager.shutdown().await;
}

fn order(thread_id: &ThreadId, key: &str) -> ThreadOrderKey {
    ThreadOrderKey {
        thread_id: thread_id.clone(),
        order_key: key.into(),
    }
}

#[tokio::test]
async fn a_drag_into_active_is_one_request_and_a_refusal_changes_nothing() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let (manager, _clock) = clocked_manager(&host).await;
    let mut events = manager.subscribe();
    let dragged = finished_thread(&manager, &mut events, workspace.path(), &host, "drag").await;
    let neighbour = finished_thread(&manager, &mut events, workspace.path(), &host, "next").await;
    let other_pin = finished_thread(&manager, &mut events, workspace.path(), &host, "pin").await;
    manager
        .pin_thread(&dragged, Some("m".into()))
        .await
        .expect("pin");
    manager
        .pin_thread(&other_pin, Some("t".into()))
        .await
        .expect("pin");
    let until = manager.now() + chrono::TimeDelta::hours(1);
    manager.snooze(&dragged, Some(until)).await.expect("snooze");
    let into_active = |key: &str| ThreadArrangement::IntoActive {
        order_key: Some(key.into()),
        restore: false,
        restore_unsettled_at: None,
    };

    // A neighbour that is not in Active refuses the whole drop: nothing moved.
    let refused = manager
        .arrange_thread(
            &dragged,
            into_active("c"),
            vec![order(&neighbour, "f"), order(&other_pin, "k")],
        )
        .await;
    assert!(
        matches!(refused, Err(ManagerError::Conflict(_))),
        "{refused:?}"
    );
    let still = state_of(&manager, &dragged).await;
    assert_eq!(still.pin_order_key.as_deref(), Some("m"));
    assert_eq!(still.snoozed_until, Some(until));
    assert_eq!(state_of(&manager, &neighbour).await.active_order_key, None);

    // So does a bad key, the moved thread among its neighbours, or a repeat.
    for keys in [
        vec![order(&neighbour, "Bad")],
        vec![order(&dragged, "f")],
        vec![order(&neighbour, "f"), order(&neighbour, "g")],
    ] {
        let refused = manager
            .arrange_thread(&dragged, into_active("c"), keys)
            .await;
        assert!(
            matches!(refused, Err(ManagerError::InvalidRequest(_))),
            "{refused:?}"
        );
    }
    assert!(state_of(&manager, &dragged).await.pinned());
    assert_eq!(state_of(&manager, &neighbour).await.active_order_key, None);

    // Accepted: unpinned, woken and keyed in the same write, then the neighbour.
    let moved = manager
        .arrange_thread(&dragged, into_active("c"), vec![order(&neighbour, "f")])
        .await
        .expect("arrange");
    assert!(!moved.pinned);
    assert_eq!(moved.snoozed_until, None);
    let state = state_of(&manager, &dragged).await;
    assert_eq!(state.active_order_key.as_deref(), Some("c"));
    assert_eq!(state.pin_order_key, None);
    assert_eq!(
        state_of(&manager, &neighbour)
            .await
            .active_order_key
            .as_deref(),
        Some("f")
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn a_drag_out_of_settled_and_into_pinned_writes_its_keys() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let (manager, _clock) = clocked_manager(&host).await;
    let mut events = manager.subscribe();
    let settled = finished_thread(&manager, &mut events, workspace.path(), &host, "done").await;
    let pinned = finished_thread(&manager, &mut events, workspace.path(), &host, "pin").await;
    let neighbour = finished_thread(&manager, &mut events, workspace.path(), &host, "pin2").await;
    manager.settle_thread(&settled).await.expect("settle");
    manager
        .pin_thread(&pinned, Some("m".into()))
        .await
        .expect("pin");
    manager
        .pin_thread(&neighbour, Some("t".into()))
        .await
        .expect("pin");

    let back = manager
        .arrange_thread(
            &settled,
            ThreadArrangement::IntoActive {
                order_key: Some("h".into()),
                restore: false,
                restore_unsettled_at: None,
            },
            Vec::new(),
        )
        .await
        .expect("un-settle");
    assert_eq!(
        back.lifecycle.section,
        Some(rein_protocol::ThreadSection::Active)
    );
    assert_eq!(
        state_of(&manager, &settled)
            .await
            .active_order_key
            .as_deref(),
        Some("h")
    );

    // A pinned thread dragged to another place in Pinned moves, with the
    // neighbours the drop re-spread.
    manager
        .arrange_thread(
            &pinned,
            ThreadArrangement::Pin {
                order_key: Some("w".into()),
            },
            vec![order(&neighbour, "j")],
        )
        .await
        .expect("pin drop");
    assert_eq!(
        state_of(&manager, &pinned).await.pin_order_key.as_deref(),
        Some("w")
    );
    assert_eq!(
        state_of(&manager, &neighbour)
            .await
            .pin_order_key
            .as_deref(),
        Some("j")
    );
    // A reorder of a thread that is not pinned is refused before any key.
    let refused = manager
        .arrange_thread(
            &settled,
            ThreadArrangement::ReorderPinned {
                order_key: "b".into(),
            },
            vec![order(&neighbour, "p")],
        )
        .await;
    assert!(
        matches!(refused, Err(ManagerError::Conflict(_))),
        "{refused:?}"
    );
    assert_eq!(
        state_of(&manager, &neighbour)
            .await
            .pin_order_key
            .as_deref(),
        Some("j")
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn a_neighbour_key_that_fails_to_save_does_not_undo_the_answer_for_a_moved_thread() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let (manager, _clock) = clocked_manager(&host).await;
    let mut events = manager.subscribe();
    let dragged = finished_thread(&manager, &mut events, workspace.path(), &host, "drag").await;
    let first = finished_thread(&manager, &mut events, workspace.path(), &host, "first").await;
    let second = finished_thread(&manager, &mut events, workspace.path(), &host, "second").await;

    // The moved thread's write goes through; the first neighbour's fails.
    manager.fail_append_after(1, "the journal is unavailable");
    let moved = manager
        .arrange_thread(
            &dragged,
            ThreadArrangement::ReorderActive {
                order_key: "c".into(),
            },
            vec![order(&first, "f"), order(&second, "k")],
        )
        .await
        .expect("the move happened, so the drop is not refused");
    assert_eq!(moved.thread_id, dragged);

    let saved_key = |events: Vec<ThreadEvent>| {
        events.into_iter().rev().find_map(|event| match event {
            ThreadEvent::ActiveReordered { order_key, .. } => Some(order_key),
            _ => None,
        })
    };
    let journal = &manager.inner.journal;
    assert_eq!(
        saved_key(journal.read_domain(&dragged).await.expect("domain")).as_deref(),
        Some("c")
    );
    assert_eq!(
        saved_key(journal.read_domain(&first).await.expect("domain")),
        None,
        "the failed neighbour's key never reached the journal"
    );
    assert_eq!(
        saved_key(journal.read_domain(&second).await.expect("domain")).as_deref(),
        Some("k"),
        "the neighbours after a failed one are still written"
    );
    manager.shutdown().await;
}

// ---- Settling from pull requests ------------------------------------------

/// Pull-request link facts a test sets per thread, standing in for the
/// journal and the forge. A refresh records who asked and, when the test
/// queued one, moves the thread's facts to what the "read" found.
#[derive(Default)]
struct PullRequestLinks {
    facts: std::sync::Mutex<HashMap<String, rein_core::LinkFacts>>,
    after_read: std::sync::Mutex<HashMap<String, rein_core::LinkFacts>>,
    reads: std::sync::Mutex<Vec<(String, bool)>>,
}

impl PullRequestLinks {
    fn set(&self, thread_id: &ThreadId, outcome: rein_core::PullRequestOutcome) {
        self.facts.lock().unwrap().insert(
            thread_id.as_str().to_owned(),
            rein_core::LinkFacts {
                has_link: true,
                watched: false,
                pull_request: outcome,
            },
        );
    }

    fn after_read(&self, thread_id: &ThreadId, outcome: rein_core::PullRequestOutcome) {
        self.after_read.lock().unwrap().insert(
            thread_id.as_str().to_owned(),
            rein_core::LinkFacts {
                has_link: true,
                watched: false,
                pull_request: outcome,
            },
        );
    }

    fn reads(&self) -> Vec<(String, bool)> {
        self.reads.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl LinkFactsSource for PullRequestLinks {
    async fn link_facts(&self, thread_id: &ThreadId) -> rein_core::LinkFacts {
        self.facts
            .lock()
            .unwrap()
            .get(thread_id.as_str())
            .copied()
            .unwrap_or_default()
    }

    async fn refresh_pull_requests(
        &self,
        thread_id: &ThreadId,
        _now: DateTime<Utc>,
        confirm_closed: bool,
    ) -> bool {
        self.reads
            .lock()
            .unwrap()
            .push((thread_id.as_str().to_owned(), confirm_closed));
        let next = self.after_read.lock().unwrap().remove(thread_id.as_str());
        match next {
            Some(facts) => {
                self.facts
                    .lock()
                    .unwrap()
                    .insert(thread_id.as_str().to_owned(), facts);
                true
            }
            None => false,
        }
    }

    fn is_watched(&self, _thread_id: &ThreadId) -> bool {
        false
    }
}

fn merged_at(at: DateTime<Utc>) -> rein_core::PullRequestOutcome {
    rein_core::PullRequestOutcome::Ended(rein_core::PullRequestLinkState::Merged { at: Some(at) })
}

fn closed_at(at: DateTime<Utc>, checked_at: DateTime<Utc>) -> rein_core::PullRequestOutcome {
    rein_core::PullRequestOutcome::Ended(rein_core::PullRequestLinkState::Closed {
        at: Some(at),
        checked_at,
    })
}

async fn sweep_and_read(manager: &ThreadManager) {
    manager.sweep_settlement_and_read_for_test().await;
}

#[tokio::test]
async fn the_sweep_reads_pull_requests_only_for_threads_ready_to_settle() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let (manager, _clock) = clocked_manager(&host).await;
    let links = Arc::new(PullRequestLinks::default());
    manager.set_link_facts_source(Arc::clone(&links) as Arc<dyn LinkFactsSource>);
    let mut events = manager.subscribe();
    let ready = finished_thread(&manager, &mut events, workspace.path(), &host, "ready").await;
    let pinned = finished_thread(&manager, &mut events, workspace.path(), &host, "pinned").await;
    manager.pin_thread(&pinned, None).await.expect("pin");
    let never = finished_thread(&manager, &mut events, workspace.path(), &host, "never").await;
    manager
        .set_thread_auto_settle(&never, false)
        .await
        .expect("never");
    let settled = finished_thread(&manager, &mut events, workspace.path(), &host, "done").await;
    manager.settle_thread(&settled).await.expect("settle");
    let unlinked = finished_thread(&manager, &mut events, workspace.path(), &host, "none").await;
    for thread in [&ready, &pinned, &never, &settled] {
        links.set(thread, rein_core::PullRequestOutcome::NotEnded);
    }

    sweep_and_read(&manager).await;
    assert_eq!(links.reads(), vec![(ready.as_str().to_owned(), false)]);
    for thread in [&ready, &pinned, &never, &unlinked] {
        assert!(!state_of(&manager, thread).await.is_settled());
    }

    // With inactivity at Never and settle-on-merge off nothing settles on its
    // own, so nothing is read.
    manager
        .set_thread_lifecycle_settings(rein_protocol::ThreadLifecycleSettings {
            auto_settle_after_days: None,
            settle_on_merge: false,
            ..Default::default()
        })
        .await
        .expect("settings");
    sweep_and_read(&manager).await;
    assert_eq!(links.reads().len(), 1, "no new read");
    manager.shutdown().await;
}

#[tokio::test]
async fn a_merge_found_in_the_background_settles_the_thread_at_its_last_activity() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let (manager, clock) = clocked_manager(&host).await;
    let links = Arc::new(PullRequestLinks::default());
    manager.set_link_facts_source(Arc::clone(&links) as Arc<dyn LinkFactsSource>);
    let hook = Arc::new(RecordingHook::default());
    manager.set_settle_hook(Arc::clone(&hook) as Arc<dyn SettleHook>);
    let mut events = manager.subscribe();
    let thread_id = finished_thread(&manager, &mut events, workspace.path(), &host, "pr").await;
    let early = finished_thread(&manager, &mut events, workspace.path(), &host, "early").await;
    let state = state_of(&manager, &thread_id).await;
    let completed_at = state.last_turn_completed_at.expect("completed");
    let authored_at = state.last_user_authored_at.expect("typed");
    clock.advance(chrono::TimeDelta::minutes(5));

    links.set(&thread_id, rein_core::PullRequestOutcome::NotEnded);
    links.after_read(&thread_id, merged_at(clock.now()));
    // This one merged before the person last wrote in the thread.
    let early_authored = state_of(&manager, &early)
        .await
        .last_user_authored_at
        .expect("typed");
    links.set(
        &early,
        merged_at(early_authored - chrono::TimeDelta::seconds(1)),
    );

    sweep_and_read(&manager).await;
    let state = state_of(&manager, &thread_id).await;
    assert!(state.is_settled(), "the merge settled it");
    assert_eq!(
        state.settled_at,
        Some(completed_at.max(authored_at)),
        "settled_at is the last activity, as in T3"
    );
    assert_eq!(hook.seen(), vec![thread_id.clone()]);
    assert!(!state_of(&manager, &early).await.is_settled());

    // Settle-on-merge off leaves a merged thread to inactivity.
    manager
        .set_thread_lifecycle_settings(rein_protocol::ThreadLifecycleSettings {
            settle_on_merge: false,
            ..Default::default()
        })
        .await
        .expect("settings");
    let later = finished_thread(&manager, &mut events, workspace.path(), &host, "later").await;
    clock.advance(chrono::TimeDelta::minutes(5));
    links.set(&later, merged_at(clock.now()));
    sweep_and_read(&manager).await;
    assert!(!state_of(&manager, &later).await.is_settled());
    manager.shutdown().await;
}

#[tokio::test]
async fn a_stale_close_is_read_again_before_it_settles_and_a_reopen_keeps_the_thread() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let (manager, clock) = clocked_manager(&host).await;
    let links = Arc::new(PullRequestLinks::default());
    manager.set_link_facts_source(Arc::clone(&links) as Arc<dyn LinkFactsSource>);
    let mut events = manager.subscribe();
    let closed = finished_thread(&manager, &mut events, workspace.path(), &host, "closed").await;
    let reopened = finished_thread(&manager, &mut events, workspace.path(), &host, "again").await;
    clock.advance(chrono::TimeDelta::minutes(30));
    let ended = clock.now() - chrono::TimeDelta::minutes(20);
    let read = clock.now() - chrono::TimeDelta::minutes(10);
    links.set(&closed, closed_at(ended, read));
    links.set(&reopened, closed_at(ended, read));
    // The confirming reads: one still closed, one open again.
    links.after_read(&closed, closed_at(ended, clock.now()));
    links.after_read(&reopened, rein_core::PullRequestOutcome::NotEnded);

    sweep_and_read(&manager).await;
    // The reopened one is then read like any open pull request (the link
    // source's cadence decides when); only the confirmations count here.
    let mut reads: Vec<_> = links
        .reads()
        .into_iter()
        .filter(|(_, confirm)| *confirm)
        .collect();
    reads.sort();
    let mut expected = vec![
        (closed.as_str().to_owned(), true),
        (reopened.as_str().to_owned(), true),
    ];
    expected.sort();
    assert_eq!(reads, expected, "both closes were confirmed first");
    assert!(state_of(&manager, &closed).await.is_settled());
    assert!(
        !state_of(&manager, &reopened).await.is_settled(),
        "a reopened pull request does not settle its thread"
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn a_close_from_before_the_last_message_is_still_read_so_a_later_merge_settles() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let (manager, clock) = clocked_manager(&host).await;
    let links = Arc::new(PullRequestLinks::default());
    manager.set_link_facts_source(Arc::clone(&links) as Arc<dyn LinkFactsSource>);
    let mut events = manager.subscribe();
    let thread_id = finished_thread(&manager, &mut events, workspace.path(), &host, "pr").await;
    let authored = state_of(&manager, &thread_id)
        .await
        .last_user_authored_at
        .expect("typed");
    clock.advance(chrono::TimeDelta::minutes(5));
    // Closed before the person last wrote, read just now: it settles nothing
    // and needs no confirmation, but it can still be reopened and merged.
    links.set(
        &thread_id,
        closed_at(authored - chrono::TimeDelta::seconds(1), clock.now()),
    );
    links.after_read(&thread_id, merged_at(clock.now()));

    sweep_and_read(&manager).await;
    let reads = links.reads();
    assert!(
        !reads.is_empty()
            && reads
                .iter()
                .all(|read| *read == (thread_id.as_str().to_owned(), false)),
        "a plain read, not a confirmation: {reads:?}"
    );
    assert!(
        state_of(&manager, &thread_id).await.is_settled(),
        "the later merge settled it"
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn a_close_from_before_the_link_is_still_read_so_a_later_merge_settles() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let (manager, clock) = clocked_manager(&host).await;
    let links = Arc::new(PullRequestLinks::default());
    manager.set_link_facts_source(Arc::clone(&links) as Arc<dyn LinkFactsSource>);
    let mut events = manager.subscribe();
    let thread_id = finished_thread(&manager, &mut events, workspace.path(), &host, "pr").await;
    clock.advance(chrono::TimeDelta::minutes(5));
    // The only link was made after its PR closed, so the rules ignore it.
    links.set(&thread_id, rein_core::PullRequestOutcome::None);
    links.after_read(&thread_id, merged_at(clock.now()));

    sweep_and_read(&manager).await;
    let reads = links.reads();
    assert!(
        !reads.is_empty()
            && reads
                .iter()
                .all(|read| *read == (thread_id.as_str().to_owned(), false)),
        "the ignored close is read at the normal cadence: {reads:?}"
    );
    assert!(
        state_of(&manager, &thread_id).await.is_settled(),
        "the merge after a reopen settled it"
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn a_pull_request_decision_is_made_again_under_the_lock() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let (manager, clock) = clocked_manager(&host).await;
    let links = Arc::new(PullRequestLinks::default());
    manager.set_link_facts_source(Arc::clone(&links) as Arc<dyn LinkFactsSource>);
    let hook = Arc::new(RecordingHook::default());
    manager.set_settle_hook(Arc::clone(&hook) as Arc<dyn SettleHook>);
    let mut events = manager.subscribe();
    let thread_id = finished_thread(&manager, &mut events, workspace.path(), &host, "pr").await;
    clock.advance(chrono::TimeDelta::minutes(5));
    links.set(&thread_id, merged_at(clock.now()));

    let (pause, sweep) = sweep_paused_at_decision(&manager).await;
    // Another link appeared meanwhile and its pull request is still open.
    links.set(&thread_id, rein_core::PullRequestOutcome::NotEnded);
    pause.resume.notify_one();
    sweep.await.expect("sweep");
    assert!(
        !state_of(&manager, &thread_id).await.is_settled(),
        "the locked decision reads the links as they are now"
    );
    assert!(hook.seen().is_empty());
    manager.shutdown().await;
}

#[tokio::test]
async fn a_kept_thread_past_the_inactivity_horizon_still_settles_from_a_later_merge() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let (manager, clock) = clocked_manager(&host).await;
    manager
        .set_thread_lifecycle_settings(rein_protocol::ThreadLifecycleSettings {
            auto_settle_after_days: Some(1),
            keep_pull_requests: true,
            ..Default::default()
        })
        .await
        .expect("settings");
    let links = Arc::new(PullRequestLinks::default());
    manager.set_link_facts_source(Arc::clone(&links) as Arc<dyn LinkFactsSource>);
    let mut events = manager.subscribe();
    let merged = finished_thread(&manager, &mut events, workspace.path(), &host, "merge").await;
    let closed = finished_thread(&manager, &mut events, workspace.path(), &host, "close").await;
    links.set(&merged, rein_core::PullRequestOutcome::NotEnded);
    // Idle well past the horizon: "keep threads with a pull request" is all
    // that holds them, and a sweep in between found nothing new.
    clock.advance(chrono::TimeDelta::days(3));
    let ended = clock.now() - chrono::TimeDelta::hours(1);
    let stale_read = clock.now() - chrono::TimeDelta::minutes(30);
    links.set(&closed, closed_at(ended, stale_read));
    sweep_and_read(&manager).await;
    assert!(
        !state_of(&manager, &merged).await.is_settled(),
        "still open"
    );

    // A later read finds the merge, and the cached close is read again.
    clock.advance(chrono::TimeDelta::minutes(15));
    links.after_read(&merged, merged_at(clock.now()));
    links.after_read(&closed, closed_at(ended, clock.now()));
    sweep_and_read(&manager).await;
    assert!(
        links.reads().contains(&(closed.as_str().to_owned(), true)),
        "the stale close was confirmed"
    );
    assert!(
        state_of(&manager, &merged).await.is_settled(),
        "the merge settled the kept thread"
    );
    assert!(
        state_of(&manager, &closed).await.is_settled(),
        "the confirmed close settled the kept thread"
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn the_sweep_does_not_read_a_watched_thread() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let host = HostId::new("host_test");
    let (manager, clock) = clocked_manager(&host).await;
    let links = Arc::new(PullRequestLinks::default());
    manager.set_link_facts_source(Arc::clone(&links) as Arc<dyn LinkFactsSource>);
    let mut events = manager.subscribe();
    let watched = finished_thread(&manager, &mut events, workspace.path(), &host, "watch").await;
    links.facts.lock().unwrap().insert(
        watched.as_str().to_owned(),
        rein_core::LinkFacts {
            has_link: true,
            watched: true,
            pull_request: rein_core::PullRequestOutcome::NotEnded,
        },
    );
    clock.advance(chrono::TimeDelta::minutes(5));

    sweep_and_read(&manager).await;
    assert!(
        links.reads().is_empty(),
        "a watch already polls the pull request"
    );
    assert!(!state_of(&manager, &watched).await.is_settled());
    manager.shutdown().await;
}
