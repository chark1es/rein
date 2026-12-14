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
    predict_after(manager, injector, text, None).await;
}

/// [`predict`] for a prediction sampled after the provider's `turn_id`.
async fn predict_after(
    manager: &ThreadManager,
    injector: &EventInjector,
    text: &str,
    turn_id: Option<&str>,
) {
    let mut fence = manager.subscribe();
    injector
        .send(HarnessEvent::PromptSuggestion {
            text: text.into(),
            turn_id: turn_id.map(str::to_owned),
        })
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
            suggest_next_prompt: Some(false),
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
            suggest_next_prompt: Some(false),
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

/// A Codex sample that arrives after a newer turn ended belongs to the turn
/// it was asked after, not to that newer one (T3 Code checks its run id).
#[tokio::test]
async fn a_late_sample_for_an_older_turn_is_dropped() {
    let mut setup = finished(HarnessKind::Codex).await;
    // The fake Codex numbers its provider turns by send.
    setup
        .manager
        .send_message(&setup.created.thread_id, "and now B".into(), Vec::new())
        .await
        .expect("send B");
    assert_eq!(
        next_turn_status(&mut setup.events).await,
        TurnStatus::Completed
    );

    // A's sample, delayed past B's end.
    predict_after(
        &setup.manager,
        &setup.injector,
        "A's next step",
        Some("provider-turn-1"),
    )
    .await;
    assert!(setup.suggested().await.is_none(), "not offered on turn B");

    // B's own sample is offered.
    predict_after(
        &setup.manager,
        &setup.injector,
        "B's next step",
        Some("provider-turn-2"),
    )
    .await;
    assert_eq!(
        setup.suggested().await.map(|suggestion| suggestion.text),
        Some("B's next step".to_string())
    );
    setup.manager.shutdown().await;
}

/// The Codex gate is closed while a message waits in the queue: that
/// message is the next prompt, so a sample would be spent for nothing.
#[tokio::test]
async fn a_queued_message_closes_the_gate() {
    let workspace = tempfile::tempdir().expect("workspace");
    let (harness, sends) = FakeHarness::with_events(Vec::new())
        .with_kind(HarnessKind::Codex)
        .with_send_count();
    let (harness, gates) = harness.with_suggestion_gates();
    let host = HostId::new("host_suggestions");
    let manager = open_test_manager(harness, host.clone()).await;
    let created = manager
        .create_thread(NewThread {
            harness: HarnessKind::Codex,
            ..new_thread(host, workspace.path(), "talk")
        })
        .await
        .expect("create");
    tokio::time::timeout(Duration::from_secs(10), sends.wait_for(1))
        .await
        .expect("the prompt reached the fake");
    let gate = gates.get()[0].clone().expect("Codex gets a gate");
    assert!(gate.allow(), "nothing waits yet");

    manager
        .send_message(&created.thread_id, "later".into(), Vec::new())
        .await
        .expect("queue");
    let handle = manager
        .inner
        .handle(&created.thread_id)
        .await
        .expect("handle");
    assert_eq!(handle.lock().await.meta.queued.len(), 1, "it queued");
    assert!(!gate.allow(), "no sample while a message waits");
    manager.shutdown().await;
}

#[tokio::test]
async fn a_harness_switch_takes_the_suggestion_down() {
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_suggestions");
    let (claude, injector) = FakeHarness::new()
        .with_kind(HarnessKind::ClaudeCode)
        .with_event_injector();
    let codex = FakeHarness::new().with_kind(HarnessKind::Codex);
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let manager = ThreadManager::open(
        journal,
        Arc::new(StaticHarnessCatalog::with(Arc::new(claude)).and(Arc::new(codex))),
        host.clone(),
        ThreadManagerOptions {
            tick_interval: Duration::from_secs(3600),
            ..ThreadManagerOptions::default()
        },
        None,
    )
    .await
    .expect("manager");
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(NewThread {
            harness: HarnessKind::ClaudeCode,
            ..new_thread(host, workspace.path(), "first")
        })
        .await
        .expect("create");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    predict(&manager, &injector, "run the tests").await;
    let handle = manager
        .inner
        .handle(&created.thread_id)
        .await
        .expect("handle");
    assert!(handle.lock().await.suggested_prompt.is_some());

    manager
        .switch_thread_harness(
            &created.thread_id,
            crate::provider_switch::SwitchRequest {
                harness: HarnessKind::Codex,
                agent_id: None,
                model: "next-model".into(),
            },
        )
        .await
        .expect("switch to Codex");
    assert!(
        handle.lock().await.suggested_prompt.is_none(),
        "Claude's prediction is not Codex's"
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn a_subagent_thread_gets_no_gate() {
    let workspace = tempfile::tempdir().expect("workspace");
    let (harness, gates) = FakeHarness::new()
        .with_kind(HarnessKind::Codex)
        .with_suggestion_gates();
    let host = HostId::new("host_suggestions");
    let manager = open_test_manager(harness, host.clone()).await;
    let mut events = manager.subscribe();
    let parent = manager
        .create_thread(NewThread {
            harness: HarnessKind::Codex,
            ..new_thread(host.clone(), workspace.path(), "parent")
        })
        .await
        .expect("parent")
        .thread_id;
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    let mut child = NewThread {
        harness: HarnessKind::Codex,
        ..new_thread(host, workspace.path(), "child")
    };
    child.parent_thread_id = Some(parent);
    manager.create_thread(child).await.expect("child");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    let gates = gates.get();
    assert_eq!(gates.len(), 2);
    assert!(gates[0].is_some(), "the parent's composer is someone's");
    assert!(gates[1].is_none(), "nobody types in a subagent's thread");
    manager.shutdown().await;
}

/// The suggestion is published live but never written to the journal, so
/// it is not on disk and a restart cannot replay it.
#[tokio::test]
async fn a_suggestion_is_never_journalled() {
    let workspace = tempfile::tempdir().expect("workspace");
    let host = HostId::new("host_suggestions");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let (harness, injector) = FakeHarness::new()
        .with_kind(HarnessKind::ClaudeCode)
        .with_event_injector();
    let manager = open_test_manager_with_journal(harness, host.clone(), Arc::clone(&journal)).await;
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(new_thread(host.clone(), workspace.path(), "first"))
        .await
        .expect("create");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    let mut live = manager.subscribe();
    predict(&manager, &injector, "run the tests").await;
    let mut published = false;
    while let Ok(Ok(wire)) = tokio::time::timeout(Duration::from_millis(200), live.recv()).await {
        if let Event::ThreadUpserted(summary) = wire.event
            && summary.suggested_prompt.is_some()
        {
            published = true;
        }
    }
    assert!(published, "clients are told live");

    let stored = journal
        .read_wire_since(&created.thread_id, 0)
        .await
        .expect("read");
    let summaries: Vec<&ThreadSummary> = stored
        .iter()
        .filter_map(|wire| match &wire.event {
            Event::ThreadUpserted(summary) => Some(summary),
            _ => None,
        })
        .collect();
    assert!(!summaries.is_empty());
    for summary in summaries {
        assert!(summary.suggested_prompt.is_none(), "{summary:?}");
    }
    manager.shutdown().await;

    // A daemon that restarts on the same journal offers nothing.
    let reopened = open_test_manager_with_journal(FakeHarness::new(), host, journal).await;
    let summary = reopened
        .list_threads(&ThreadFilter::default())
        .await
        .into_iter()
        .find(|summary| summary.thread_id == created.thread_id)
        .expect("the thread");
    assert!(summary.suggested_prompt.is_none());
    reopened.shutdown().await;
}

/// A manager over `catalog` with a real attachment store, and one attachment
/// already uploaded to it (a text file: an image upload must decode).
async fn manager_with_upload(
    catalog: StaticHarnessCatalog,
    host: HostId,
    dir: &std::path::Path,
) -> (ThreadManager, AttachmentId) {
    let store = Arc::new(
        crate::blobs::BlobStore::open(
            dir.join("blobs"),
            dir.join("attachments"),
            1024 * 1024,
            Duration::from_secs(60),
        )
        .await
        .expect("store"),
    );
    let bytes = b"the header overlaps the menu";
    let upload = store
        .begin_upload(
            crate::blobs::UploadOwner::Local,
            "layout-notes.txt",
            bytes.len() as u64,
            None,
        )
        .expect("upload");
    store
        .append_chunk(crate::blobs::UploadOwner::Local, upload.stream_id, 0, bytes)
        .expect("chunk");
    let blob = store
        .commit_upload(
            crate::blobs::UploadOwner::Local,
            &upload.upload_id,
            blake3::hash(bytes).to_hex().as_str(),
        )
        .await
        .expect("commit");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let manager = ThreadManager::open(
        journal,
        Arc::new(catalog),
        host,
        ThreadManagerOptions {
            tick_interval: Duration::from_secs(3600),
            ..ThreadManagerOptions::default()
        },
        Some(store as Arc<dyn AttachmentResolver>),
    )
    .await
    .expect("manager");
    (manager, blob.id)
}

/// The last message the harness took is what a repeat is measured against,
/// a steer included: a steer with a file followed by a prediction of
/// the same words would send them without the file.
#[tokio::test]
async fn a_repeat_of_a_steer_with_attachments_is_dropped() {
    let workspace = tempfile::tempdir().expect("workspace");
    let dir = tempfile::tempdir().expect("store dir");
    // The turn keeps running until the test completes it.
    let (codex, injector) = FakeHarness::with_events(vec![HarnessEvent::TextDelta {
        text: "working".into(),
    }])
    .with_kind(HarnessKind::Codex)
    .with_event_injector();
    let host = HostId::new("host_suggestions");
    let (manager, image) = manager_with_upload(
        StaticHarnessCatalog::with(Arc::new(codex)),
        host.clone(),
        dir.path(),
    )
    .await;
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(NewThread {
            harness: HarnessKind::Codex,
            ..new_thread(host, workspace.path(), "tidy the page")
        })
        .await
        .expect("create");
    tokio::time::timeout(Duration::from_secs(10), async {
        while !matches!(
            next_event(&mut events).await.event,
            Event::MessageDelta { .. }
        ) {}
    })
    .await
    .expect("the turn is running");
    manager
        .send_message_with(
            &created.thread_id,
            "Fix this layout".into(),
            vec![image],
            SendMode::Steer,
            Some(created.turn_id.clone()),
        )
        .await
        .expect("steer");
    injector
        .send(HarnessEvent::TurnCompleted {
            status: TurnStatus::Completed,
            usage: Usage::default(),
        })
        .await;
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);

    predict(&manager, &injector, "fix this layout").await;
    let handle = manager
        .inner
        .handle(&created.thread_id)
        .await
        .expect("handle");
    assert!(
        handle.lock().await.suggested_prompt.is_none(),
        "the steer's words without its file are not offered"
    );
    predict(&manager, &injector, "now run the tests").await;
    assert_eq!(
        handle
            .lock()
            .await
            .suggested_prompt
            .as_ref()
            .map(|suggestion| suggestion.text.as_str()),
        Some("now run the tests")
    );
    manager.shutdown().await;
}

/// A repeat is measured against the person's own words, not the prompt
/// rein wrote: after a harness switch the first prompt carries the earlier
/// conversation in front of it.
#[tokio::test]
async fn a_repeat_of_a_prefixed_prompt_with_attachments_is_dropped() {
    let workspace = tempfile::tempdir().expect("workspace");
    let dir = tempfile::tempdir().expect("store dir");
    let host = HostId::new("host_suggestions");
    let claude = FakeHarness::new().with_kind(HarnessKind::ClaudeCode);
    let (codex, injector) = FakeHarness::new()
        .with_kind(HarnessKind::Codex)
        .with_event_injector();
    let (codex, prompts) = codex.with_sent_prompts();
    let (manager, image) = manager_with_upload(
        StaticHarnessCatalog::with(Arc::new(claude)).and(Arc::new(codex)),
        host.clone(),
        dir.path(),
    )
    .await;
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(NewThread {
            harness: HarnessKind::ClaudeCode,
            ..new_thread(host, workspace.path(), "first")
        })
        .await
        .expect("create");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    manager
        .switch_thread_harness(
            &created.thread_id,
            crate::provider_switch::SwitchRequest {
                harness: HarnessKind::Codex,
                agent_id: None,
                model: "next-model".into(),
            },
        )
        .await
        .expect("switch to Codex");
    manager
        .send_message(&created.thread_id, "Look at this".into(), vec![image])
        .await
        .expect("send");
    assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
    let sent = prompts.get();
    let written = sent.last().expect("Codex got the prompt");
    assert!(
        written.ends_with("Look at this") && written != "Look at this",
        "the prompt went out behind the handoff: {written:?}"
    );

    predict(&manager, &injector, "look at this").await;
    let handle = manager
        .inner
        .handle(&created.thread_id)
        .await
        .expect("handle");
    assert!(
        handle.lock().await.suggested_prompt.is_none(),
        "the person's words without the file are not offered"
    );
    predict(&manager, &injector, "now run the tests").await;
    assert!(handle.lock().await.suggested_prompt.is_some());
    manager.shutdown().await;
}
