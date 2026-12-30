//! The thread controls over a real manager, and the rule that no approval is
//! ever answered by an agent.

use rein_harness::{EventInjector, FakeHarness, HarnessEvent};
use rein_protocol::{ApprovalDecision, ApprovalOption, ApprovalQuestionOption, RuntimeMode};

use super::*;
use crate::harnesses::StaticHarnessCatalog;
use crate::journal::{Journal, SqliteJournal};
use crate::mcp_server::OAuthStore;
use crate::pr_links::{ForgePrSource, ThreadWakeSink};
use crate::threads::{NewThread, ThreadManagerOptions};

struct Setup {
    provider: AgentToolsProvider,
    scope: McpScope,
    caller: ThreadId,
    target: ThreadId,
    _dir: tempfile::TempDir,
}

/// Polls `check` until it answers, for up to five seconds.
async fn eventually<T, F, Fut>(what: &str, mut check: F) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<T>>,
{
    for _ in 0..1_000 {
        if let Some(found) = check().await {
            return found;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("{what} never happened");
}

impl Setup {
    /// A calling thread and then a second one, so an injected event reaches
    /// the second's session.
    async fn new(harness: FakeHarness) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let host = HostId::new("host_controls");
        let journal: Arc<dyn Journal> =
            Arc::new(SqliteJournal::in_memory().await.expect("journal"));
        let manager = Arc::new(
            ThreadManager::open(
                Arc::clone(&journal),
                Arc::new(StaticHarnessCatalog::with(Arc::new(harness))),
                host.clone(),
                ThreadManagerOptions {
                    tick_interval: std::time::Duration::from_secs(3600),
                    ..ThreadManagerOptions::default()
                },
                None,
            )
            .await
            .expect("manager"),
        );
        let forge = ForgeService::open(dir.path()).expect("forge");
        let grants = Arc::new(OAuthStore::open(dir.path()).expect("grants"));
        let pr_links = PrLinkService::new(
            journal,
            Arc::new(ForgePrSource::new(Arc::clone(&forge))),
            Arc::new(ThreadWakeSink::new(Arc::clone(&manager), grants)),
        );
        let provider = AgentToolsProvider::new(
            manager,
            pr_links,
            forge,
            Arc::new(AgentToolSettingsStore::open(dir.path(), host.clone())),
            Arc::new(Redactor::new()),
            host.clone(),
        );
        let mut ids = Vec::new();
        for prompt in ["Coordinate the release", "Fix the login form"] {
            let created = provider
                .manager
                .create_thread(NewThread {
                    thread_id: None,
                    parent_thread_id: None,
                    subagent_id: None,
                    host: host.clone(),
                    harness: HarnessKind::ClaudeCode,
                    agent_id: None,
                    workspace_path: dir.path().display().to_string(),
                    model: "fake-model".into(),
                    prompt: prompt.into(),
                    attachments: Vec::new(),
                    runtime_mode: RuntimeMode::FullAccess,
                    reasoning_effort: None,
                    fast: false,
                    worktree: None,
                    start_from_origin: false,
                    chat: false,
                    start_id: None,
                })
                .await
                .expect("create");
            eventually("the session starts", || async {
                provider
                    .manager
                    .session_is_live(&created.thread_id)
                    .await
                    .then_some(())
            })
            .await;
            ids.push(created.thread_id);
        }
        let target = ids.pop().expect("target");
        let caller = ids.pop().expect("caller");
        Self {
            scope: McpScope::harness(HarnessKind::ClaudeCode, host, Some(caller.clone())),
            provider,
            caller,
            target,
            _dir: dir,
        }
    }

    /// Two threads whose first turn has ended.
    async fn idle() -> Self {
        let setup = Self::new(FakeHarness::new()).await;
        for thread_id in [&setup.caller, &setup.target] {
            eventually("the turn ends", || async {
                (!setup.provider.manager.turn_in_flight(thread_id).await).then_some(())
            })
            .await;
        }
        setup
    }

    /// Two threads whose turns run until the test ends.
    async fn running() -> (Self, EventInjector) {
        // A fake Claude session takes a steer only while its steers are counted.
        let (harness, _steers) = FakeHarness::with_events(Vec::new()).with_steer_count();
        let (harness, injector) = harness.with_event_injector();
        (Self::new(harness).await, injector)
    }

    async fn call(&self, name: &str, args: Value) -> Result<Value, ToolError> {
        self.provider
            .call_controls(&self.scope, name, &args)
            .await
            .map(|result| result.structured_content.expect("structured"))
    }

    async fn ok(&self, name: &str, args: Value) -> Value {
        self.call(name, args)
            .await
            .unwrap_or_else(|error| panic!("{name}: {}", error.message))
    }

    async fn refused(&self, name: &str, args: Value) -> String {
        match self.call(name, args).await {
            Ok(value) => panic!("{name} was not refused: {value}"),
            Err(error) => error.message,
        }
    }

    async fn cues(&self, count: usize) -> Vec<RemoteApprovalCue> {
        eventually("the card is raised", || async {
            let cues = self
                .provider
                .manager
                .pending_approval_cues(&self.target)
                .await
                .expect("cues");
            (cues.len() == count).then_some(cues)
        })
        .await
    }

    async fn stop(self) {
        self.provider.manager.shutdown().await;
    }
}

fn token() -> String {
    format!("ghp_{}", "a".repeat(40))
}

fn question(id: &str, multi_select: bool) -> ApprovalQuestion {
    ApprovalQuestion {
        id: id.into(),
        header: Some("Color".into()),
        question: format!("Which color for {}?", token()),
        options: vec![ApprovalQuestionOption {
            id: Some(format!("{id}.o1")),
            label: "Red".into(),
            description: None,
        }],
        multi_select,
    }
}

fn option(decision: Option<ApprovalDecision>) -> ApprovalOption {
    ApprovalOption {
        id: "q1.o1".into(),
        label: "Red".into(),
        decision,
    }
}

fn raise(
    id: &str,
    kind: ApprovalKind,
    options: Vec<ApprovalOption>,
    questions: Vec<ApprovalQuestion>,
) -> HarnessEvent {
    HarnessEvent::ApprovalRequested {
        approval_id: id.into(),
        kind,
        prompt: "Which color?".into(),
        options,
        native_subagent: None,
        questions,
    }
}

fn answers(value: Value) -> serde_json::Map<String, Value> {
    value.as_object().expect("object").clone()
}

#[test]
fn every_name_has_one_definition() {
    let defined: Vec<String> = definitions().into_iter().map(|tool| tool.name).collect();
    assert_eq!(defined, NAMES);
}

#[test]
fn a_card_needs_an_answer_to_every_question() {
    let questions = [question("q1", false), question("q2", true)];
    let encode = |value: Value| encode_answers(&questions, &answers(value), "[by an agent]");
    let encoded = encode(json!({"q1": " q1.o1 ", "q2": ["q2.o1", "dark green"]})).expect("encoded");
    // A picked option stays its id; only the agent's own words are marked.
    assert_eq!(
        serde_json::from_str::<Value>(&encoded).expect("json"),
        json!({"q1": "q1.o1", "q2": ["q2.o1", "[by an agent] dark green"]})
    );
    // An option named by its label is still that option.
    let encoded = encode(json!({"q1": "Red", "q2": ["Red", "red"]})).expect("encoded");
    assert_eq!(
        serde_json::from_str::<Value>(&encoded).expect("json"),
        json!({"q1": "q1.o1", "q2": ["q2.o1", "[by an agent] red"]})
    );
    for bad in [
        json!({"q1": "red"}),
        json!({"q1": "red", "q2": []}),
        json!({"q1": ["red"], "q2": "red"}),
        json!({"q1": " ", "q2": "red"}),
        json!({"q1": 1, "q2": "red"}),
        json!({"q1": "red", "q2": "red", "q3": "red"}),
        json!({"q1": "x".repeat(ANSWER_CHARS + 1), "q2": "red"}),
    ] {
        assert!(encode(bad.clone()).is_err(), "{bad}");
    }
}

#[test]
fn group_changes_take_only_their_own_arguments() {
    let check = |value: Value| parse::<GroupArgs>(&value).and_then(GroupArgs::check);
    assert_eq!(
        check(json!({"action": "create", "name": " Beta ", "thread_ids": ["t1", " t1", "t2"]}))
            .expect("create"),
        GroupChange::Create {
            name: "Beta".into(),
            threads: vec![ThreadId::from("t1"), ThreadId::from("t2")],
        }
    );
    for bad in [
        json!({"action": "create", "thread_ids": ["t1"]}),
        json!({"action": "create", "name": "two\nlines", "thread_ids": ["t1"]}),
        json!({"action": "add", "group_id": "g1", "name": "Beta", "thread_ids": ["t1"]}),
        json!({"action": "remove", "thread_ids": []}),
        json!({"action": "rename", "group_id": "g1"}),
        json!({"action": "ungroup", "group_id": "g1", "thread_ids": ["t1"]}),
    ] {
        assert!(check(bad.clone()).is_err(), "{bad}");
    }
}

#[test]
fn only_a_snooze_takes_a_time_and_it_lies_ahead() {
    let now = Utc::now();
    let until = |value: Value| {
        parse::<OrganizeArgs>(&value).and_then(|args: OrganizeArgs| snooze_until(&args, now))
    };
    assert_eq!(
        until(json!({"action": "snooze", "minutes": 30})).expect("minutes"),
        Some(now + Duration::minutes(30))
    );
    assert_eq!(until(json!({"action": "pin"})).expect("pin"), None);
    assert_eq!(until(json!({"action": "archive"})).expect("archive"), None);
    for bad in [
        json!({"action": "snooze"}),
        json!({"action": "snooze", "minutes": 0}),
        json!({"action": "snooze", "until": "tomorrow"}),
        json!({"action": "snooze", "until": "2020-01-01T00:00:00Z"}),
        json!({"action": "snooze", "until": "2999-01-01T00:00:00Z", "minutes": 5}),
        json!({"action": "pin", "minutes": 5}),
        json!({"action": "archive", "minutes": 5}),
    ] {
        assert!(until(bad.clone()).is_err(), "{bad}");
    }
}

/// Every approval kind is refused, and so is a request that only calls itself
/// a question. Each one is still waiting for the person afterwards.
#[tokio::test]
async fn an_approval_is_never_answered() {
    let (setup, injector) = Setup::running().await;
    let structured = || vec![question("q1", false)];
    let cards = [
        raise("command", ApprovalKind::Command, Vec::new(), structured()),
        raise("file", ApprovalKind::FileChange, Vec::new(), structured()),
        raise(
            "permission",
            ApprovalKind::Permission,
            Vec::new(),
            structured(),
        ),
        raise("plan", ApprovalKind::Plan, Vec::new(), structured()),
        // Codex's `requestUserInput`: no structured questions.
        raise(
            "codex",
            ApprovalKind::Question,
            vec![option(None)],
            Vec::new(),
        ),
        // An ACP permission request: its options decide.
        raise(
            "acp",
            ApprovalKind::Question,
            vec![option(Some(ApprovalDecision::Approve))],
            structured(),
        ),
    ];
    let count = cards.len();
    for card in cards {
        injector.emit(card);
    }
    let cues = setup.cues(count).await;

    let listed = setup
        .ok("thread_questions", json!({"thread_id": setup.target}))
        .await;
    let thread = &listed["threads"][0];
    assert_eq!(thread["approvals_waiting_for_person"], 4);
    let questions = thread["questions"].as_array().expect("questions");
    assert_eq!(questions.len(), 2);
    assert!(questions.iter().all(|card| card["answerable"] == false));

    for cue in &cues {
        let message = setup
            .refused(
                "thread_question_answer",
                json!({
                    "thread_id": setup.target,
                    "request_id": cue.approval_id,
                    "answers": {"q1": "q1.o1"},
                }),
            )
            .await;
        assert!(message.contains("only the person"), "{message}");
    }
    assert_eq!(setup.cues(count).await.len(), count);
    setup.stop().await;
}

#[tokio::test]
async fn a_structured_question_is_listed_masked_and_answered_once() {
    let (setup, injector) = Setup::running().await;
    injector.emit(raise(
        "ask",
        ApprovalKind::Question,
        vec![option(None)],
        vec![question("q1", false)],
    ));
    let request_id = setup.cues(1).await.remove(0).approval_id;

    let listed = setup.ok("thread_questions", json!({})).await;
    assert!(!listed.to_string().contains(&token()), "{listed}");
    let card = &listed["threads"][0]["questions"][0];
    assert_eq!(card["request_id"], request_id);
    assert_eq!(card["answerable"], true);
    assert_eq!(card["questions"][0]["options"][0]["id"], "q1.o1");

    let answer = json!({
        "thread_id": setup.target,
        "request_id": request_id,
        "answers": {"q1": "q1.o1"},
    });
    setup.ok("thread_question_answer", answer).await;
    setup.cues(0).await;
    setup.stop().await;
}

/// The harness gets the same structured answer a card sends, and an answer in
/// the agent's own words says whose it is. It does not end a snooze, as the
/// person's answer does.
#[tokio::test]
async fn an_agents_own_words_reach_the_harness_marked_as_its_own() {
    let (harness, _steers) = FakeHarness::with_events(Vec::new()).with_steer_count();
    let (harness, sent) = harness.with_approval_answers();
    let (harness, injector) = harness.with_event_injector();
    let setup = Setup::new(harness).await;
    injector.emit(raise(
        "ask",
        ApprovalKind::Question,
        vec![option(None)],
        vec![question("q1", false), question("q2", true)],
    ));
    let request_id = setup.cues(1).await.remove(0).approval_id;
    setup
        .ok(
            "thread_question_answer",
            json!({
                "thread_id": setup.target,
                "request_id": request_id,
                "answers": {"q1": "dark green", "q2": ["q2.o1"]},
            }),
        )
        .await;
    let sent = sent.get();
    let (_, decision, answer) = sent.first().expect("the answer");
    assert_eq!(*decision, ApprovalDecision::Approve);
    let answer: Value =
        serde_json::from_str(answer.as_deref().expect("an answer")).expect("structured");
    assert_eq!(answer["q2"], json!(["q2.o1"]));
    let words = answer["q1"].as_str().expect("words");
    assert!(words.starts_with("[Answer from the agent in rein thread"));
    assert!(words.contains(setup.caller.as_str()), "{words}");
    assert!(
        words.ends_with("not from the person] dark green"),
        "{words}"
    );
    setup.stop().await;
}

#[tokio::test]
async fn a_thread_the_person_stopped_takes_no_steer_from_its_queue() {
    let (setup, _injector) = Setup::running().await;
    let manager = &setup.provider.manager;
    let row = manager
        .send_message(&setup.target, "later".into(), Vec::new())
        .await
        .expect("queue")
        .queued_message_id
        .expect("queued");
    let turn_id = setup
        .ok("thread_queue", json!({"thread_id": setup.target}))
        .await["turn_id"]
        .clone();
    manager.interrupt(&setup.target).await.expect("Stop");
    let refused = setup
        .refused(
            "thread_queue_update",
            json!({
                "thread_id": setup.target,
                "message_id": row,
                "action": "steer",
                "turn_id": turn_id,
            }),
        )
        .await;
    assert!(refused.contains("the person stopped"), "{refused}");
    // This tool has no such argument.
    assert!(!refused.contains("after_stop"), "{refused}");
    assert!(manager.stopped_by_person(&setup.target).await);
    let left = setup
        .ok("thread_queue", json!({"thread_id": setup.target}))
        .await;
    assert_eq!(left["total"], 1);
    setup.stop().await;
}

#[tokio::test]
async fn a_thread_cannot_answer_its_own_question() {
    let (setup, _injector) = Setup::running().await;
    let message = setup
        .refused(
            "thread_question_answer",
            json!({"thread_id": setup.caller, "request_id": "r", "answers": {"q1": "red"}}),
        )
        .await;
    assert!(message.contains("for the person"), "{message}");
    setup.stop().await;
}

#[tokio::test]
async fn another_thread_is_renamed_and_placed() {
    let setup = Setup::idle().await;
    let target = &setup.target;
    let renamed = setup
        .ok(
            "thread_rename",
            json!({"thread_id": target, "title": format!("Key {}", token())}),
        )
        .await;
    assert_eq!(renamed["thread"]["thread_id"], json!(target));
    assert!(!renamed.to_string().contains(&token()), "{renamed}");
    let both = json!({"thread_id": target, "title": "Login", "regenerate": true});
    setup.refused("thread_rename", both).await;

    let place = |action: &str| json!({"thread_id": target, "action": action});
    let pinned = setup.ok("thread_organize", place("pin")).await;
    assert_eq!(pinned["thread"]["pinned"], true);
    let settled = setup.ok("thread_organize", place("settle")).await;
    assert_eq!(settled["thread"]["section"], "settled");
    setup.ok("thread_organize", place("reopen")).await;
    // A second reopen stores nothing.
    let before = setup.provider.manager.thread_summary(target).await;
    setup.ok("thread_organize", place("reopen")).await;
    let after = setup.provider.manager.thread_summary(target).await;
    assert_eq!(
        before.map(|thread| thread.lifecycle.unsettled_at),
        after.map(|thread| thread.lifecycle.unsettled_at)
    );
    let snoozed = setup
        .ok(
            "thread_organize",
            json!({"thread_id": target, "action": "snooze", "minutes": 60}),
        )
        .await;
    assert!(snoozed["thread"]["snoozed_until"].is_string());
    let woken = setup.ok("thread_organize", place("wake")).await;
    assert!(woken["thread"]["snoozed_until"].is_null());
    setup.stop().await;
}

#[tokio::test]
async fn another_thread_is_archived_restored_and_marked_unread() {
    let setup = Setup::idle().await;
    let target = &setup.target;
    let place = |action: &str| json!({"thread_id": target, "action": action});
    let settled = setup.ok("thread_organize", place("settle")).await;
    assert!(settled["thread"]["archived_at"].is_null());
    setup.ok("thread_organize", place("reopen")).await;

    let archived = setup.ok("thread_organize", place("archive")).await;
    assert!(archived["thread"]["archived_at"].is_string(), "{archived}");
    let caller = setup.provider.manager.thread_summary(&setup.caller).await;
    assert_eq!(caller.expect("caller").lifecycle.archived_at, None);
    let restored = setup.ok("thread_organize", place("unarchive")).await;
    assert!(restored["thread"]["archived_at"].is_null());
    assert_ne!(restored["thread"]["section"], "settled");
    // A pin brings one back too.
    setup.ok("thread_organize", place("archive")).await;
    let pinned = setup.ok("thread_organize", place("pin")).await;
    assert!(pinned["thread"]["archived_at"].is_null());

    let manager = &setup.provider.manager;
    assert!(!manager.visit_thread(target).await.expect("visit").unread);
    let unread = setup.ok("thread_organize", place("mark_unread")).await;
    assert_eq!(unread["thread"]["unread"], true);
    setup.stop().await;
}

#[tokio::test]
async fn a_running_thread_is_not_archived() {
    let (setup, _injector) = Setup::running().await;
    for args in [
        json!({"action": "archive"}),
        json!({"thread_id": setup.target, "action": "archive"}),
    ] {
        let refused = setup.refused("thread_organize", args).await;
        assert!(refused.contains("cannot be archived"), "{refused}");
    }
    setup.stop().await;
}

/// A call without `thread_id` stays on the caller, and one that names a
/// thread the gate refuses changes nothing.
#[tokio::test]
async fn a_thread_the_gate_refuses_is_not_touched() {
    let setup = Setup::idle().await;
    setup.ok("thread_rename", json!({"title": "Mine"})).await;
    let own = setup.ok("thread_settings", json!({})).await;
    assert_eq!(own["title"], "Mine");
    for (name, args) in [
        (
            "thread_rename",
            json!({"thread_id": "th_gone", "title": "x"}),
        ),
        (
            "thread_organize",
            json!({"thread_id": "th_gone", "action": "pin"}),
        ),
        (
            "thread_organize",
            json!({"thread_id": "th_gone", "action": "archive"}),
        ),
        ("thread_queue", json!({"thread_id": "th_gone"})),
        ("thread_questions", json!({"thread_id": "th_gone"})),
        ("thread_settings", json!({"thread_id": "th_gone"})),
        (
            "thread_configure",
            json!({"thread_id": "th_gone", "model": "m"}),
        ),
    ] {
        setup.refused(name, args).await;
    }
    let mut elsewhere = setup.scope.clone();
    elsewhere.machine = HostId::new("host_other");
    assert!(
        setup
            .provider
            .call_controls(&elsewhere, "thread_settings", &json!({}))
            .await
            .is_err()
    );
    setup.stop().await;
}

#[tokio::test]
async fn groups_are_made_renamed_and_emptied() {
    let setup = Setup::idle().await;
    let both = json!([setup.caller, setup.target]);
    let create = json!({"action": "create", "name": "Beta", "thread_ids": both});
    let off = setup.refused("thread_group_update", create.clone()).await;
    assert!(off.contains("Thread groups is off"), "{off}");
    setup
        .provider
        .manager
        .set_thread_groups_enabled(true)
        .await
        .expect("switch on");

    // One thread out of reach stops the whole change.
    let mixed = json!({
        "action": "create",
        "name": "Beta",
        "thread_ids": [setup.target, "th_gone"],
    });
    setup.refused("thread_group_update", mixed).await;
    let none = setup.ok("thread_groups", json!({})).await;
    assert_eq!(none["groups"], json!([]));

    let made = setup.ok("thread_group_update", create).await;
    assert_eq!(made["changed"].as_array().map(Vec::len), Some(2));
    let group_id = made["group_id"].clone();
    setup
        .ok(
            "thread_group_update",
            json!({"action": "rename", "group_id": group_id, "name": "Launch"}),
        )
        .await;
    setup
        .ok(
            "thread_group_update",
            json!({"action": "remove", "thread_ids": [setup.caller]}),
        )
        .await;
    let listed = setup.ok("thread_groups", json!({})).await;
    assert_eq!(listed["groups"][0]["name"], "Launch");
    assert_eq!(
        listed["groups"][0]["threads"][0]["thread_id"],
        json!(setup.target)
    );
    let emptied = setup
        .ok(
            "thread_group_update",
            json!({"action": "ungroup", "group_id": group_id}),
        )
        .await;
    assert_eq!(emptied["changed_threads"], 1);
    let gone = json!({"action": "add", "group_id": group_id, "thread_ids": [setup.target]});
    setup.refused("thread_group_update", gone).await;
    setup.stop().await;
}

#[tokio::test]
async fn queued_messages_are_read_masked_edited_moved_and_cancelled() {
    let (setup, _injector) = Setup::running().await;
    let mut ids = Vec::new();
    for text in ["first".to_owned(), format!("use {}", token())] {
        let accepted = setup
            .provider
            .manager
            .send_message(&setup.target, text, Vec::new())
            .await
            .expect("queue");
        ids.push(accepted.queued_message_id.expect("queued"));
    }
    let queue = json!({"thread_id": setup.target});
    let listed = setup.ok("thread_queue", queue.clone()).await;
    assert_eq!(listed["total"], 2);
    assert!(listed["turn_id"].is_string());
    assert!(!listed.to_string().contains(&token()), "{listed}");

    let update = |id: &QueuedMessageId, action: &str| json!({"thread_id": setup.target, "message_id": id, "action": action});
    // Writing the masked text back would lose the person's secret.
    let mut masked = update(&ids[1], "edit");
    masked["text"] = json!(format!("please use {MASK}"));
    let message = setup.refused("thread_queue_update", masked).await;
    assert!(message.contains("secret"), "{message}");

    let mut edit = update(&ids[0], "edit");
    edit["text"] = json!("changed");
    setup.ok("thread_queue_update", edit).await;
    let moved = setup
        .ok("thread_queue_update", update(&ids[1], "move_up"))
        .await;
    assert_eq!(moved["order"], json!([ids[1], ids[0]]));
    let mut stale = update(&ids[0], "steer");
    stale["turn_id"] = json!("turn_over");
    setup.refused("thread_queue_update", stale).await;
    setup
        .ok("thread_queue_update", update(&ids[1], "cancel"))
        .await;
    let one = setup
        .ok(
            "thread_queue",
            json!({"thread_id": setup.target, "message_id": ids[0]}),
        )
        .await;
    let text = one["message"]["text"].as_str().expect("text").to_owned();
    assert!(
        text.starts_with("[Queued message as edited by the agent in rein thread"),
        "{text}"
    );
    assert!(text.contains(setup.caller.as_str()), "{text}");
    assert!(text.ends_with("not from the person]\n\nchanged"), "{text}");
    // Sending back what it read does not stack a second line on the first.
    let mut again = update(&ids[0], "edit");
    again["text"] = json!(format!("{text} again"));
    setup.ok("thread_queue_update", again).await;
    let page = setup.ok("thread_queue", queue.clone()).await;
    let text = page["messages"][0]["text"].as_str().expect("text");
    assert_eq!(text.matches("not from the person").count(), 1, "{text}");
    assert!(text.ends_with("changed again"), "{text}");

    // The prompt has to be accepted before the turn takes a steer.
    eventually("the turn takes messages", || async {
        let page = setup.ok("thread_queue", queue.clone()).await;
        (page["messages"][0]["steerable"] == true).then_some(())
    })
    .await;
    let steered = setup
        .ok("thread_queue_update", update(&ids[0], "steer"))
        .await;
    assert_eq!(steered["steer_declined"], false);
    setup.stop().await;
}

#[tokio::test]
async fn settings_change_without_the_permission_mode() {
    let setup = Setup::idle().await;
    let configure = |mut args: Value| {
        args["thread_id"] = json!(setup.target);
        args
    };
    let changed = setup
        .ok(
            "thread_configure",
            configure(json!({"model": "other-model", "reasoning_effort": "high"})),
        )
        .await;
    assert_eq!(changed["settings"]["model"], "other-model");
    assert_eq!(changed["settings"]["reasoning_effort"], "high");
    let reset = setup
        .ok(
            "thread_configure",
            configure(json!({"reasoning_effort": "default"})),
        )
        .await;
    assert!(reset["settings"]["reasoning_effort"].is_null());

    // Claude Code has no fast tier: the model change stands, and the error
    // says so.
    let partial = setup
        .refused(
            "thread_configure",
            configure(json!({"model": "third-model", "fast": true})),
        )
        .await;
    assert!(partial.contains("Changed model, but not fast"), "{partial}");

    for bad in [
        json!({}),
        json!({"runtime_mode": "full_access"}),
        json!({"harness": "codex"}),
        json!({"harness": "acp", "model": "m"}),
        json!({"model": "m", "agent_id": "a"}),
    ] {
        setup
            .refused("thread_configure", configure(bad.clone()))
            .await;
    }
    let after = setup
        .ok("thread_settings", json!({"thread_id": setup.target}))
        .await;
    assert_eq!(after["model"], "third-model");
    assert_eq!(after["runtime_mode"], "full_access");
    setup.stop().await;
}

#[tokio::test]
async fn withdrawing_native_input_closes_the_pending_card() {
    use rein_harness::PrivateQuestions;
    use rein_protocol::{Event, SecretRequestStatus};

    let (setup, _injector) = Setup::running().await;
    let service = SecretRequests::open(setup._dir.path()).unwrap();
    let provider = Arc::new(setup.provider.with_secret_requests(service.clone()));
    let thread = setup.target;
    let turn = provider
        .manager
        .active_turn_admission(&thread)
        .await
        .unwrap()
        .0;
    let card = NativeCard {
        provider: Arc::downgrade(&provider),
        thread: thread.clone(),
        turn,
    };
    let mut events = provider.manager.subscribe();
    let (withdraw, cancelled) = tokio::sync::watch::channel(());
    let fields = vec![
        rein_protocol::SecretRequestField {
            name: "q0".into(),
            label: "Login?".into(),
            placeholder: Some("Work, Home".into()),
            secret: false,
        },
        rein_protocol::SecretRequestField {
            name: "q1".into(),
            label: "PIN?".into(),
            placeholder: None,
            secret: true,
        },
    ];
    let expected = fields.clone();
    let ask = tokio::spawn(async move { card.ask(fields, cancelled).await });
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let id = loop {
            if let Event::SecretRequested { request, .. } = events.recv().await.unwrap().event {
                assert_eq!(request.fields, expected);
                break request.request_id;
            }
        };
        assert!(service.is_waiting(&thread, &id));
        drop(withdraw);
        assert!(ask.await.unwrap().is_none());
        assert!(!service.is_waiting(&thread, &id));
        loop {
            if let Event::SecretRequestResolved {
                request_id, status, ..
            } = events.recv().await.unwrap().event
            {
                assert_eq!(request_id, id);
                assert_eq!(status, SecretRequestStatus::Cancelled);
                break;
            }
        }
    })
    .await
    .unwrap();
    provider.manager.shutdown().await;
}
