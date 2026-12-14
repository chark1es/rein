//! ADR-143 on a real manager: a suggested next prompt is offered on the
//! summary after a completed turn, and taken down by whatever answers it or
//! makes it stale.

use rein_harness::{EventInjector, PromptSuggestions, SuggestionGates};

use super::*;
use crate::thread_lifecycle::ThreadLifecycleSettingsStore;

/// A gauge the test moves.
#[derive(Default)]
struct Gauge(AtomicBool);

impl AccountLimitGauge for Gauge {
    fn near_limit(&self, _harness: HarnessKind) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

struct Setup {
    manager: ThreadManager,
    injector: EventInjector,
    gates: SuggestionGates,
    gauge: Arc<Gauge>,
    created: CreatedThread,
    events: broadcast::Receiver<WireEvent>,
    _workspace: tempfile::TempDir,
}

/// A thread on `kind` whose first turn has completed.
async fn finished(kind: HarnessKind) -> Setup {
    let workspace = tempfile::tempdir().expect("workspace");
    let (harness, injector) = FakeHarness::new().with_kind(kind).with_event_injector();
    let (harness, gates) = harness.with_suggestion_gates();
    let host = HostId::new("host_suggestions");
    let manager = open_test_manager(harness, host.clone()).await;
    let gauge = Arc::new(Gauge::default());
    manager.set_limit_gauge(Arc::clone(&gauge) as Arc<dyn AccountLimitGauge>);
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(NewThread {
            harness: kind,
            ..new_thread(host, workspace.path(), "fix the test")
        })
        .await
        .expect("create");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    Setup {
        manager,
        injector,
        gates,
        gauge,
        created,
        events,
        _workspace: workspace,
    }
}

impl Setup {
    async fn suggested(&self) -> Option<rein_protocol::SuggestedPrompt> {
        self.manager
            .inner
            .handle(&self.created.thread_id)
            .await
            .expect("handle")
            .lock()
            .await
            .suggested_prompt
            .clone()
    }

    /// Sends `text` as the harness's prediction and waits until the pump has
    /// handled it: the pump applies a session's events in order, so once a
    /// plan sent after it is published, the suggestion was taken or dropped.
    async fn predict(&mut self, text: &str) {
        predict(&self.manager, &self.injector, text).await;
    }

    /// The suggestion the last published summary carried.
    async fn published(&mut self) -> Option<rein_protocol::SuggestedPrompt> {
        let mut last = None;
        while let Ok(Ok(wire)) =
            tokio::time::timeout(Duration::from_millis(200), self.events.recv()).await
        {
            if let Event::ThreadUpserted(summary) = wire.event
                && summary.thread_id == self.created.thread_id
            {
                last = Some(summary.suggested_prompt.map(|suggestion| *suggestion));
            }
        }
        last.flatten()
    }
}

/// Sends a prediction, then a plan as a fence, and waits for the plan.
async fn predict(manager: &ThreadManager, injector: &EventInjector, text: &str) {
    let mut fence = manager.subscribe();
    injector
        .send(HarnessEvent::PromptSuggestion { text: text.into() })
        .await;
    injector
        .send(HarnessEvent::Plan {
            entries: Vec::new(),
        })
        .await;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Event::Plan { .. } = next_event(&mut fence).await.event {
                return;
            }
        }
    })
    .await
    .expect("the fence after the suggestion was applied");
}

#[tokio::test]
async fn a_completed_turns_suggestion_is_offered_and_a_send_clears_it() {
    let mut setup = finished(HarnessKind::ClaudeCode).await;
    setup.predict("  run the tests  ").await;
    let offered = setup.suggested().await.expect("offered");
    assert_eq!(offered.text, "run the tests");
    let turn = setup
        .manager
        .inner
        .handle(&setup.created.thread_id)
        .await
        .expect("handle")
        .lock()
        .await
        .last_turn_id
        .clone()
        .expect("a turn ran");
    assert_eq!(offered.turn_id, turn, "keyed by the turn it followed");
    assert_eq!(
        setup.published().await.map(|suggestion| suggestion.text),
        Some("run the tests".to_string()),
        "clients are told"
    );

    setup
        .manager
        .send_message(&setup.created.thread_id, "run the tests".into(), Vec::new())
        .await
        .expect("send");
    assert!(
        setup.suggested().await.is_none(),
        "the next turn answers it"
    );
    setup.manager.shutdown().await;
}

#[tokio::test]
async fn a_suggestion_is_dropped_while_a_turn_runs() {
    let workspace = tempfile::tempdir().expect("workspace");
    let (harness, injector) = FakeHarness::with_events(Vec::new()).with_event_injector();
    let (harness, sends) = harness.with_send_count();
    let host = HostId::new("host_suggestions");
    let manager = open_test_manager(harness, host.clone()).await;
    let created = manager
        .create_thread(new_thread(host, workspace.path(), "talk"))
        .await
        .expect("create");
    tokio::time::timeout(Duration::from_secs(10), sends.wait_for(1))
        .await
        .expect("the prompt reached the fake");
    let handle = manager
        .inner
        .handle(&created.thread_id)
        .await
        .expect("handle");
    let dispatch = {
        let record = handle.lock().await;
        Arc::clone(&record.active.as_ref().expect("a running turn").dispatch)
    };
    assert!(wait_until(|| dispatch.write_durable()).await);

    predict(&manager, &injector, "stale").await;
    let record = handle.lock().await;
    assert!(record.active.is_some(), "the turn still runs");
    assert!(record.suggested_prompt.is_none());
    drop(record);
    manager.shutdown().await;
}

#[tokio::test]
async fn a_rewind_takes_the_suggestion_down() {
    let mut setup = finished(HarnessKind::ClaudeCode).await;
    setup.predict("run the tests").await;
    assert!(setup.suggested().await.is_some());
    let snapshot = setup
        .manager
        .get_thread(&setup.created.thread_id, 0)
        .await
        .expect("thread");
    let item = snapshot
        .events
        .iter()
        .find_map(|wire| match &wire.event {
            Event::ItemCompleted {
                item:
                    Item::Message {
                        item_id,
                        role: MessageRole::User,
                        ..
                    },
                ..
            } => Some(item_id.clone()),
            _ => None,
        })
        .expect("the prompt's item");
    setup
        .manager
        .rewind_thread(&setup.created.thread_id, &item, false)
        .await
        .expect("rewind");
    assert!(setup.suggested().await.is_none());
    setup.manager.shutdown().await;
}

#[tokio::test]
async fn near_an_account_limit_nothing_is_suggested() {
    let mut setup = finished(HarnessKind::Codex).await;
    let gate = setup.gates.get()[0].clone().expect("Codex gets a gate");
    assert!(gate.allow());

    setup.gauge.0.store(true, Ordering::SeqCst);
    assert!(!gate.allow(), "the adapter is told not to spend a request");
    // One the harness made before it knew is not offered either.
    setup.predict("run the tests").await;
    assert!(setup.suggested().await.is_none());

    setup.gauge.0.store(false, Ordering::SeqCst);
    assert!(gate.allow());
    setup.predict("run the tests").await;
    assert!(setup.suggested().await.is_some());
    setup.manager.shutdown().await;
}

#[tokio::test]
async fn turning_the_setting_off_stops_and_takes_down_suggestions() {
    let mut setup = finished(HarnessKind::Codex).await;
    setup.predict("run the tests").await;
    assert!(setup.suggested().await.is_some());
    let gate = setup.gates.get()[0].clone().expect("gate");

    let settings = setup.manager.thread_lifecycle_settings().await;
    setup
        .manager
        .set_thread_lifecycle_settings(rein_protocol::ThreadLifecycleSettings {
            suggest_next_prompt: false,
            ..settings
        })
        .await
        .expect("save");
    assert!(setup.suggested().await.is_none(), "taken down at once");
    assert!(!gate.allow(), "a live Codex session stops sampling");
    setup.predict("run the tests").await;
    assert!(setup.suggested().await.is_none());
    setup.manager.shutdown().await;
}

#[tokio::test]
async fn claude_starts_without_suggestions_while_the_setting_is_off() {
    let workspace = tempfile::tempdir().expect("workspace");
    let (harness, gates) = FakeHarness::new()
        .with_kind(HarnessKind::ClaudeCode)
        .with_suggestion_gates();
    let host = HostId::new("host_suggestions");
    let manager = open_test_manager(harness, host.clone()).await;
    manager.set_lifecycle_settings_store(Arc::new(ThreadLifecycleSettingsStore::in_memory(
        rein_protocol::ThreadLifecycleSettings {
            suggest_next_prompt: false,
            ..Default::default()
        },
    )));
    let mut events = manager.subscribe();
    manager
        .create_thread(new_thread(host, workspace.path(), "hello"))
        .await
        .expect("create");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    assert_eq!(gates.get(), vec![None::<PromptSuggestions>]);
    manager.shutdown().await;
}

#[tokio::test]
async fn harnesses_without_suggestions_get_no_gate() {
    for kind in [HarnessKind::Opencode, HarnessKind::Antigravity] {
        let workspace = tempfile::tempdir().expect("workspace");
        let (harness, gates) = FakeHarness::new().with_kind(kind).with_suggestion_gates();
        let host = HostId::new("host_suggestions");
        let manager = open_test_manager(harness, host.clone()).await;
        let mut events = manager.subscribe();
        manager
            .create_thread(NewThread {
                harness: kind,
                ..new_thread(host, workspace.path(), "hello")
            })
            .await
            .expect("create");
        assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
        assert_eq!(gates.get(), vec![None::<PromptSuggestions>], "{kind:?}");
        manager.shutdown().await;
    }
}
