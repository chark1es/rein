//! Forks, merges and staged files against a real manager, journal and blob
//! store, with a fake harness. Which session may call the tools is the parent
//! module's to test.

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use rein_harness::FakeHarness;
use rein_protocol::{
    Attachment, HarnessKind, HostId, QueueAction, RuntimeMode, ToolCall, ToolCallStatus,
};
use sha2::{Digest as _, Sha256};

use super::*;
use crate::blobs::AttachmentResolver;
use crate::harnesses::StaticHarnessCatalog;
use crate::journal::{Journal, SqliteJournal};
use crate::threads::{NewThread, ThreadManagerOptions};

struct Rig {
    manager: ThreadManager,
    blobs: Arc<BlobStore>,
    state: TransferState,
    redactor: Redactor,
    workspace: tempfile::TempDir,
    _files: tempfile::TempDir,
}

impl Rig {
    async fn new(harness: FakeHarness) -> Self {
        let files = tempfile::tempdir().expect("files");
        let blobs = Arc::new(
            BlobStore::open(
                files.path().join("blobs"),
                files.path().join("attachments"),
                64 * 1024 * 1024,
                Duration::from_secs(3600),
            )
            .await
            .expect("store"),
        );
        let journal: Arc<dyn Journal> =
            Arc::new(SqliteJournal::in_memory().await.expect("journal"));
        let manager = ThreadManager::open(
            journal,
            Arc::new(StaticHarnessCatalog::with(Arc::new(harness))),
            HostId::new("host_test"),
            ThreadManagerOptions {
                tick_interval: Duration::from_secs(3600),
                ..ThreadManagerOptions::default()
            },
            Some(Arc::clone(&blobs) as Arc<dyn AttachmentResolver>),
        )
        .await
        .expect("manager");
        let state = TransferState::default();
        state.uploads.attach(Arc::clone(&blobs));
        Self {
            manager,
            blobs,
            state,
            redactor: Redactor::new(),
            workspace: tempfile::tempdir().expect("workspace"),
            _files: files,
        }
    }

    /// A thread whose first turn is over.
    async fn thread(&self, prompt: &str) -> (ThreadId, TurnId) {
        let created = self
            .manager
            .create_thread(NewThread {
                thread_id: None,
                parent_thread_id: None,
                subagent_id: None,
                host: HostId::new("host_test"),
                harness: HarnessKind::ClaudeCode,
                agent_id: None,
                workspace_path: self.workspace.path().display().to_string(),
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
        self.settled(&created.thread_id, &created.turn_id).await;
        (created.thread_id, created.turn_id)
    }

    async fn say(&self, thread: &ThreadId, text: &str) -> TurnId {
        let sent = self
            .manager
            .send_message(thread, text.into(), Vec::new())
            .await
            .expect("send");
        self.settled(thread, &sent.turn_id).await;
        sent.turn_id
    }

    async fn conversation(&self, thread: &ThreadId) -> Conversation {
        read(&self.manager, &self.redactor, thread)
            .await
            .expect("read")
            .1
    }

    async fn settled(&self, thread: &ThreadId, turn: &TurnId) {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let over = self
                    .conversation(thread)
                    .await
                    .turns
                    .iter()
                    .any(|known| &known.id == turn && known.status.is_some());
                if over && !self.manager.turn_in_flight(thread).await {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the turn ends");
    }

    async fn fork(&self, thread: &ThreadId, turn: Option<&TurnId>) -> ThreadId {
        let result = fork(&self.manager, &self.redactor, thread, turn.cloned(), None)
            .await
            .expect("fork");
        ThreadId::new(value(&result)["thread_id"].as_str().expect("id"))
    }

    /// The fork's own agent merges it back.
    async fn merge(&self, fork: &ThreadId, resend: bool) -> Result<Value, ToolError> {
        self.merge_with(fork, resend, false).await
    }

    async fn merge_with(
        &self,
        fork: &ThreadId,
        resend: bool,
        after_stop: bool,
    ) -> Result<Value, ToolError> {
        let request = MergeRequest {
            caller: fork,
            fork,
            through: None,
            note: "",
            resend,
            after_stop,
        };
        self.state
            .merge_back(&self.manager, &self.redactor, request)
            .await
            .map(|result| value(&result))
    }

    /// The person presses Stop on a thread whose turn has just ended; an idle
    /// thread takes a Stop for only two seconds.
    async fn person_stops(&self, thread: &ThreadId) {
        self.manager.interrupt(thread).await.expect("Stop");
        assert!(self.manager.stopped_by_person(thread).await);
    }

    /// Nothing reached a stopped thread, and nothing runs or waits in it.
    async fn assert_untouched(&self, thread: &ThreadId, turns: usize) {
        assert_eq!(self.conversation(thread).await.turns.len(), turns);
        assert!(!self.manager.turn_in_flight(thread).await);
        let queue = self.manager.thread_queue(thread, 0).await.expect("queue");
        assert_eq!(queue.total, 0);
        assert!(self.manager.stopped_by_person(thread).await);
    }

    /// The merge rows of `thread`'s status, seen with every fork readable.
    async fn merges(&self, thread: &ThreadId) -> Vec<Value> {
        let summary = self.manager.thread_summary(thread).await.expect("summary");
        let lineage = Lineage {
            origin: summary.forked_from,
            origin_readable: true,
            forks: forks_of(&self.manager, thread).await,
            not_shown: 0,
        };
        let status = status(&self.manager, &self.redactor, thread, lineage)
            .await
            .expect("status");
        value(&status)["transfers"]
            .as_array()
            .expect("transfers")
            .iter()
            .filter(|row| row["kind"] == "merge_back")
            .cloned()
            .collect()
    }

    fn begin(&self, owner: &ThreadId, args: Value) -> Result<String, ToolError> {
        self.state
            .uploads
            .begin(owner, parse(&args)?)
            .map(|result| value(&result)["upload_id"].as_str().expect("id").to_owned())
    }

    fn chunk(
        &self,
        owner: &ThreadId,
        id: &str,
        seq: u64,
        bytes: &[u8],
    ) -> Result<Value, ToolError> {
        let args = json!({"upload_id": id, "seq": seq, "data": BASE64.encode(bytes)});
        self.state
            .uploads
            .chunk(owner, parse(&args)?)
            .map(|result| value(&result))
    }

    fn upload(&self, owner: &ThreadId, name: &str, bytes: &[u8]) -> String {
        let id = self
            .begin(owner, json!({"name": name, "size": bytes.len()}))
            .expect("begin");
        self.chunk(owner, &id, 0, bytes).expect("chunk");
        id
    }

    async fn send(
        &self,
        owner: &ThreadId,
        target: &ThreadId,
        ids: &[&str],
    ) -> Result<Value, ToolError> {
        self.send_with(owner, target, ids, false).await
    }

    async fn send_with(
        &self,
        owner: &ThreadId,
        target: &ThreadId,
        ids: &[&str],
        after_stop: bool,
    ) -> Result<Value, ToolError> {
        let args = json!({
            "thread_id": target,
            "text": "look at this",
            "upload_ids": ids,
            "after_stop": after_stop,
        });
        self.state
            .uploads
            .send(&self.manager, &self.redactor, owner, target, parse(&args)?)
            .await
            .map(|result| value(&result))
    }

    /// The files on the messages of `thread`.
    async fn attachments(&self, thread: &ThreadId) -> Vec<Attachment> {
        self.manager
            .get_thread_transcript(thread, 0)
            .await
            .expect("transcript")
            .events
            .into_iter()
            .filter_map(|wire| match wire.event {
                Event::ItemCompleted {
                    item: Item::Message { attachments, .. },
                    ..
                } => Some(attachments),
                _ => None,
            })
            .flatten()
            .collect()
    }
}

fn value(result: &CallToolResult) -> Value {
    result.structured_content.clone().expect("structured")
}

fn wire(events: Vec<Event>) -> Vec<WireEvent> {
    events
        .into_iter()
        .zip(1..)
        .map(|(event, seq)| WireEvent {
            seq,
            thread_id: ThreadId::new("th_1"),
            event,
        })
        .collect()
}

fn message(turn: &str, id: &str, role: MessageRole, text: &str) -> Event {
    Event::ItemCompleted {
        thread_id: ThreadId::new("th_1"),
        turn_id: TurnId::new(turn),
        item: Item::Message {
            item_id: id.into(),
            role,
            text: text.into(),
            attachments: Vec::new(),
        },
        at: None,
    }
}

fn started(turn: &str) -> Event {
    Event::TurnStarted {
        thread_id: ThreadId::new("th_1"),
        turn_id: TurnId::new(turn),
        started_at: Utc::now(),
        harness: None,
    }
}

fn completed(turn: &str) -> Event {
    Event::TurnCompleted {
        thread_id: ThreadId::new("th_1"),
        turn_id: TurnId::new(turn),
        usage: Default::default(),
        status: TurnStatus::Completed,
        changes: None,
        goal_continues: false,
    }
}

fn delta(turn: &str, id: &str, text: &str) -> Event {
    Event::MessageDelta {
        thread_id: ThreadId::new("th_1"),
        turn_id: TurnId::new(turn),
        item_id: id.into(),
        text: text.into(),
    }
}

fn turn(entries: Vec<(MessageRole, String)>) -> Turn {
    Turn {
        id: TurnId::new("turn_1"),
        started: true,
        saved: false,
        status: Some(TurnStatus::Completed),
        at: None,
        entries: entries
            .into_iter()
            .enumerate()
            .map(|(index, (role, text))| Entry {
                id: index.to_string(),
                role,
                text,
            })
            .collect(),
    }
}

fn merge_id() -> MergeId {
    MergeId {
        fork: ThreadId::new("th_fork"),
        turn: TurnId::new("turn_1"),
        attempt: 0,
    }
}

const FACTS: MergeFacts<'static> = MergeFacts {
    title: "Try it",
    same_folder: true,
    folder: "/work",
    note: "",
};

#[test]
fn every_name_has_one_closed_schema() {
    let defined: Vec<ToolDefinition> = definitions();
    let names: Vec<&str> = defined.iter().map(|tool| tool.name.as_str()).collect();
    assert_eq!(names, NAMES);
    for tool in &defined {
        assert!(
            tool.description.is_some(),
            "{} says what it does",
            tool.name
        );
        assert_eq!(tool.input_schema["additionalProperties"], json!(false));
        let properties = tool.input_schema["properties"].as_object().expect("object");
        assert!(
            !properties.keys().any(|key| key.contains("path")),
            "{} takes no path on this computer",
            tool.name
        );
    }
}

#[test]
fn a_conversation_reads_as_it_stands_after_a_rewind() {
    let tool_call = ToolCall {
        tool_call_id: "call_1".into(),
        name: "Bash".into(),
        status: ToolCallStatus::Completed,
        summary: "cargo test".into(),
        input: Some(json!({"command": "cargo test --secret-argument"})),
        is_command: Some(true),
        output: Some("ok".into()),
        started_at: Utc::now(),
        completed_at: None,
        stats: None,
        mcp_app: None,
    };
    let events = wire(vec![
        message("turn_1", "u1", MessageRole::User, "first"),
        started("turn_1"),
        delta("turn_1", "a1", "par"),
        delta("turn_1", "a1", "tial"),
        Event::ToolCall {
            thread_id: ThreadId::new("th_1"),
            turn_id: TurnId::new("turn_1"),
            tool_call,
        },
        completed("turn_1"),
        message("turn_2", "u2", MessageRole::User, "removed secret"),
        started("turn_2"),
        Event::ThreadRewound {
            thread_id: ThreadId::new("th_1"),
            before_item_id: "u2".into(),
            files_restored: false,
            restore_id: None,
            at: Utc::now(),
        },
        // A late row of the removed turn does not bring it back.
        completed("turn_2"),
        message("turn_3", "u3", MessageRole::User, "third"),
        started("turn_3"),
    ]);
    let conversation = Conversation::fold(events, &Redactor::new());
    let ids: Vec<&str> = conversation
        .turns
        .iter()
        .map(|turn| turn.id.as_str())
        .collect();
    assert_eq!(ids, ["turn_1", "turn_3"]);
    assert!(conversation.seen.contains_key(&TurnId::new("turn_2")));
    let first = &conversation.turns[0];
    assert!(first.finished());
    assert_eq!(first.prompt(), "first");
    assert_eq!(first.entries[1].text, "partial");
    assert!(first.entries[2].text.contains("cargo test"));
    assert!(!first.entries[2].text.contains("secret-argument"));
    assert!(!conversation.turns[1].finished(), "it still runs");
}

#[test]
fn a_saved_turn_is_a_fork_point_and_a_waiting_prompt_is_not() {
    let mut saved = message("turn_1", "u1", MessageRole::User, "from elsewhere");
    if let Event::ItemCompleted { at, .. } = &mut saved {
        *at = Some(Utc::now());
    }
    let events = wire(vec![
        saved,
        message("turn_2", "u2", MessageRole::User, "waiting"),
    ]);
    let turns = Conversation::fold(events, &Redactor::new()).turns;
    assert!(turns[0].finished());
    assert!(!turns[1].finished());
}

#[test]
fn a_merge_id_survives_the_trip_through_its_message() {
    let id = MergeId {
        fork: ThreadId::new("th_fork"),
        // An imported turn id can hold the separator.
        turn: TurnId::new("import:turn:7"),
        attempt: 2,
    };
    assert_eq!(MergeId::parse(&id.to_string()), Some(id.clone()));
    assert_eq!(
        MergeId::from_text(&format!("{}\nhello", id.mark())),
        Some(id)
    );
    for other in ["merge:th_fork:turn", "attach:up_1", "merge:a:b:x", ""] {
        assert_eq!(MergeId::parse(other), None, "{other}");
    }
}

#[test]
fn a_merge_is_bounded_redacted_and_keeps_the_last_reply() {
    let token = format!("ghp_{}", "a".repeat(40));
    let mut entries = vec![(MessageRole::User, format!("use {token}"))];
    entries.extend((0..60).map(|step| {
        (
            MessageRole::System,
            format!("Bash completed: step {step} {}", "x".repeat(100)),
        )
    }));
    entries.push((
        MessageRole::Assistant,
        format!("CONCLUSION {}", "界".repeat(4_000)),
    ));
    let turn = turn(entries);
    let text = merge_text(
        &merge_id(),
        &[&turn],
        &FACTS,
        &Redactor::new(),
        handoff::MIN_HANDOFF_BYTES * 3,
    )
    .expect("text");
    assert!(text.starts_with("An agent merged this back from \"Try it\""));
    assert!(text.contains("CONCLUSION"), "a long reply is cut, not lost");
    assert!(text.contains("[cut]"));
    assert!(text.contains("left out to keep this short"));
    assert!(!text.contains(&token));
    assert!(
        !text.contains("rein__thread_read"),
        "the source cannot read the fork's entries by number"
    );
    assert!(text.len() < handoff::MIN_HANDOFF_BYTES * 3 + 1_024);

    let empty = Turn {
        entries: Vec::new(),
        ..turn
    };
    assert!(merge_text(&merge_id(), &[&empty], &FACTS, &Redactor::new(), 16_000).is_none());
}

#[tokio::test]
async fn a_thread_forks_at_a_chosen_turn_or_its_latest_one() {
    let rig = Rig::new(FakeHarness::new()).await;
    let (source, first) = rig.thread("first prompt").await;
    let second = rig.say(&source, "second prompt").await;

    let points = value(
        &fork_points(&rig.manager, &rig.redactor, &source, 1)
            .await
            .expect("points"),
    );
    assert_eq!(points["total"], 2);
    assert_eq!(points["points"].as_array().expect("points").len(), 1);
    assert_eq!(points["points"][0]["turn_id"], second.as_str());
    assert_eq!(points["points"][0]["prompt"], "second prompt");

    let early = rig.fork(&source, Some(&first)).await;
    let summary = rig
        .manager
        .thread_summary(&early)
        .await
        .expect("fork summary");
    assert!(
        summary
            .start_id
            .as_deref()
            .is_some_and(|id| id.starts_with(crate::threads::AGENT_LAUNCH_PREFIX))
    );
    let ids: Vec<TurnId> = rig
        .conversation(&early)
        .await
        .turns
        .into_iter()
        .map(|turn| turn.id)
        .collect();
    assert_eq!(ids, std::slice::from_ref(&first));

    let named = value(
        &fork(
            &rig.manager,
            &rig.redactor,
            &source,
            None,
            Some("Other way".into()),
        )
        .await
        .expect("fork"),
    );
    assert_eq!(named["source_turn_id"], second.as_str());
    assert_eq!(named["title"], "Other way");
    assert_eq!(named["warning"], Value::Null);

    let missing = fork(
        &rig.manager,
        &rig.redactor,
        &source,
        Some(TurnId::new("turn_none")),
        None,
    )
    .await;
    assert!(missing.is_err());
    assert_eq!(forks_of(&rig.manager, &source).await.len(), 2);
    rig.manager.shutdown().await;
}

#[tokio::test]
async fn a_merge_sends_only_the_forks_new_turns_and_never_twice() {
    let rig = Rig::new(FakeHarness::new()).await;
    let (source, _) = rig.thread("SHARED").await;
    let fork = rig.fork(&source, None).await;

    let error = rig.merge(&source, false).await.expect_err("not a fork");
    assert!(error.message.contains("not a fork"), "{}", error.message);
    let error = rig.merge(&fork, false).await.expect_err("nothing new");
    assert!(
        error.message.contains("no finished turn"),
        "{}",
        error.message
    );

    let one = rig.say(&fork, "ONE").await;
    let sent = rig.merge(&fork, false).await.expect("merge");
    assert_eq!(sent["sent"], true);
    assert_eq!(sent["turns"], 1);
    assert_eq!(sent["transfer"]["from_turn_id"], one.as_str());
    let into = TurnId::new(sent["transfer"]["to_turn_id"].as_str().expect("turn"));
    rig.settled(&source, &into).await;

    let again = rig.merge(&fork, false).await.expect("again");
    assert_eq!(again["sent"], false);
    assert_eq!(again["transfer"]["status"], "delivered");

    rig.say(&fork, "TWO").await;
    let sent = rig.merge(&fork, false).await.expect("second merge");
    assert_eq!(sent["turns"], 1, "the first turn is not sent again");
    let into = TurnId::new(sent["transfer"]["to_turn_id"].as_str().expect("turn"));
    rig.settled(&source, &into).await;
    let conversation = rig.conversation(&source).await;
    let prompt = conversation.turns.last().expect("turn").prompt();
    assert!(prompt.contains("User:\nTWO"), "{prompt}");
    assert!(!prompt.contains("User:\nONE"), "{prompt}");

    // Both ends report the same two merges.
    let seen = rig.merges(&source).await;
    assert_eq!(seen.len(), 2);
    assert!(seen.iter().all(|row| row["status"] == "delivered"
        && row["turn_status"] == "completed"
        && row["from_thread_id"] == fork.as_str()));
    assert_eq!(rig.merges(&fork).await, seen);
    rig.manager.shutdown().await;
}

#[tokio::test]
async fn a_merge_the_person_takes_off_the_queue_stays_off_until_asked_again() {
    let (harness, gate) = FakeHarness::new().with_later_completion_gate();
    let rig = Rig::new(harness).await;
    let (source, _) = rig.thread("start").await;
    let fork = rig.fork(&source, None).await;
    rig.say(&fork, "work").await;
    // The source's second turn is held open, so the merge waits behind it.
    rig.manager
        .send_message(&source, "busy".into(), Vec::new())
        .await
        .expect("send");

    let sent = rig.merge(&fork, false).await.expect("merge");
    assert_eq!(sent["transfer"]["status"], "pending");
    assert_eq!(rig.merge(&fork, false).await.expect("again")["sent"], false);
    assert_eq!(rig.merges(&source).await[0]["status"], "pending");

    let queue = rig.manager.thread_queue(&source, 0).await.expect("queue");
    assert_eq!(queue.total, 1);
    rig.manager
        .queue_message(
            &source,
            &queue.queued[0].message_id,
            QueueAction::Edit {
                text: "edited without a marker".into(),
                attachments: Vec::new(),
            },
        )
        .await
        .expect("edit");
    assert_eq!(rig.merges(&source).await[0]["status"], "pending");
    assert_eq!(
        rig.merge(&fork, false).await.expect("still pending")["sent"],
        false
    );
    rig.manager
        .queue_message(&source, &queue.queued[0].message_id, QueueAction::Remove)
        .await
        .expect("remove");
    assert!(rig.merges(&source).await.is_empty());
    let refused = rig.merge(&fork, false).await.expect_err("removed");
    assert!(refused.message.contains("removed"), "{}", refused.message);

    let resent = rig.merge(&fork, true).await.expect("resend");
    assert_eq!(resent["sent"], true);
    assert_eq!(rig.merges(&source).await.len(), 1);
    gate.release();
    rig.manager.shutdown().await;
}

#[tokio::test]
async fn a_merge_does_not_restart_a_source_the_person_stopped() {
    let rig = Rig::new(FakeHarness::new()).await;
    let (source, _) = rig.thread("start").await;
    rig.person_stops(&source).await;
    let fork = rig.fork(&source, None).await;
    rig.say(&fork, "work").await;

    let refused = rig.merge(&fork, false).await.expect_err("stopped");
    assert!(
        refused.message.contains("the person stopped"),
        "{}",
        refused.message
    );
    assert!(
        refused.message.contains("after_stop"),
        "{}",
        refused.message
    );
    rig.assert_untouched(&source, 1).await;
    assert!(rig.merges(&source).await.is_empty());

    // The refused merge left no receipt, so it needs no `resend` later.
    let sent = rig.merge_with(&fork, false, true).await.expect("asked for");
    assert_eq!(sent["sent"], true);
    let into = TurnId::new(sent["transfer"]["to_turn_id"].as_str().expect("turn"));
    rig.settled(&source, &into).await;
    assert!(!rig.manager.stopped_by_person(&source).await);

    // It is still recognised as a merge, and says an agent sent it.
    let conversation = rig.conversation(&source).await;
    let prompt = conversation.turns.last().expect("turn").prompt();
    assert!(MergeId::from_text(prompt).is_some(), "{prompt}");
    assert!(prompt.contains("not from the person"), "{prompt}");
    assert!(prompt.contains(fork.as_str()), "{prompt}");
    assert_eq!(rig.merge(&fork, false).await.expect("again")["sent"], false);
    rig.manager.shutdown().await;
}

#[tokio::test]
async fn a_file_does_not_restart_a_thread_the_person_stopped() {
    let rig = Rig::new(FakeHarness::new()).await;
    let (caller, _) = rig.thread("caller").await;
    let (target, _) = rig.thread("target").await;
    rig.person_stops(&target).await;
    let id = rig.upload(&caller, "a.txt", b"a file");

    for _ in 0..2 {
        let refused = rig
            .send(&caller, &target, &[&id])
            .await
            .expect_err("stopped");
        assert!(
            refused.message.contains("the person stopped"),
            "{}",
            refused.message
        );
    }
    rig.assert_untouched(&target, 1).await;
    assert!(rig.attachments(&target).await.is_empty());

    // The upload is still there for a send the person asks for.
    let sent = rig
        .send_with(&caller, &target, &[&id], true)
        .await
        .expect("asked for");
    assert_eq!(sent["attachments"][0]["name"], "a.txt");
    assert!(sent["already_sent"].is_null());
    let turn = TurnId::new(sent["turn_id"].as_str().expect("turn"));
    rig.settled(&target, &turn).await;
    assert!(!rig.manager.stopped_by_person(&target).await);
    assert_eq!(rig.attachments(&target).await.len(), 1);

    // A retry of a message that did arrive says so, also after a new Stop.
    rig.person_stops(&target).await;
    let again = rig.send(&caller, &target, &[&id]).await.expect("retry");
    assert_eq!(again["already_sent"], true);
    rig.assert_untouched(&target, 2).await;
    rig.manager.shutdown().await;
}

#[tokio::test]
async fn a_message_with_a_file_says_which_thread_sent_it() {
    let rig = Rig::new(FakeHarness::new()).await;
    let (caller, _) = rig.thread("caller").await;
    let (target, _) = rig.thread("target").await;
    let id = rig.upload(&caller, "a.txt", b"a file");
    let sent = rig.send(&caller, &target, &[&id]).await.expect("send");
    let turn = TurnId::new(sent["turn_id"].as_str().expect("turn"));
    rig.settled(&target, &turn).await;
    let conversation = rig.conversation(&target).await;
    let prompt = conversation.turns.last().expect("turn").prompt();
    assert!(
        prompt.starts_with("[Message from the agent in rein thread"),
        "{prompt}"
    );
    assert!(prompt.contains(caller.as_str()), "{prompt}");
    assert!(prompt.contains("not from the person"), "{prompt}");
    assert!(prompt.ends_with("look at this"), "{prompt}");
    rig.manager.shutdown().await;
}

#[tokio::test]
async fn a_file_reaches_another_thread_once() {
    let rig = Rig::new(FakeHarness::new()).await;
    let (caller, _) = rig.thread("caller").await;
    let (target, _) = rig.thread("target").await;
    let bytes = b"hello from another thread";
    let sha256 = hex::encode(Sha256::digest(bytes));
    let id = rig
        .begin(
            &caller,
            json!({"name": "../../notes.txt", "size": bytes.len(), "sha256": sha256}),
        )
        .expect("begin");

    let early = rig.chunk(&caller, &id, 1, &bytes[10..]).expect_err("a gap");
    assert!(early.message.contains("send seq 0"), "{}", early.message);
    let part = rig.chunk(&caller, &id, 0, &bytes[..10]).expect("part");
    assert_eq!(part["complete"], false);
    let error = rig
        .send(&caller, &target, &[&id])
        .await
        .expect_err("incomplete");
    assert!(error.message.contains("10 of 25"), "{}", error.message);
    let repeated = rig.chunk(&caller, &id, 0, &bytes[..10]).expect("retry");
    assert_eq!(repeated["duplicate"], true);
    assert_eq!(repeated["received_bytes"], 10);
    let last = rig.chunk(&caller, &id, 1, &bytes[10..]).expect("rest");
    assert_eq!(last["complete"], true);

    let sent = rig.send(&caller, &target, &[&id]).await.expect("send");
    assert_eq!(sent["attachments"][0]["name"], "notes.txt");
    rig.settled(
        &target,
        &TurnId::new(sent["turn_id"].as_str().expect("turn")),
    )
    .await;
    let again = rig.send(&caller, &target, &[&id]).await.expect("retry");
    assert_eq!(again["already_sent"], true);
    let different = json!({"thread_id": target, "text": "different", "upload_ids": [&id]});
    assert!(
        rig.state
            .uploads
            .send(
                &rig.manager,
                &rig.redactor,
                &caller,
                &target,
                parse(&different).unwrap()
            )
            .await
            .is_err()
    );
    let extra = rig.upload(&caller, "extra.txt", b"one more");
    assert!(rig.send(&caller, &target, &[&id, &extra]).await.is_err());

    let files = rig.attachments(&target).await;
    assert_eq!(files.len(), 1, "one message holds the file");
    assert_eq!(std::fs::read(&files[0].local_path).expect("file"), bytes);
    assert!(rig.attachments(&caller).await.is_empty());
    assert!(
        rig.send(&caller, &caller, &[&id]).await.is_err(),
        "a sent upload does not go to a second thread"
    );
    rig.manager.shutdown().await;
}

#[tokio::test]
async fn a_moving_thread_refuses_the_file_and_frees_it_for_another_destination() {
    let rig = Rig::new(FakeHarness::new()).await;
    let (caller, _) = rig.thread("caller").await;
    let (target, _) = rig.thread("moving").await;
    rig.manager.set_thread_moves_enabled(true).await.unwrap();
    let moved = rig
        .manager
        .begin_move(
            &target,
            rein_protocol::ComputerMove {
                id: "attempt".into(),
                computer: HostId::new("other"),
                name: "Studio".into(),
                project_id: "project".into(),
                phase: rein_protocol::MovePhase::Pending,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        moved.computer_move.unwrap().phase,
        rein_protocol::MovePhase::Departing
    );
    let id = rig.upload(&caller, "a.txt", b"transfer");
    assert!(rig.send(&caller, &target, &[&id]).await.is_err());
    assert!(rig.attachments(&target).await.is_empty());
    let sent = rig.send(&caller, &caller, &[&id]).await.unwrap();
    assert_eq!(sent["attachments"][0]["name"], "a.txt");
    rig.manager.shutdown().await;
}

#[tokio::test]
async fn a_failed_send_keeps_the_upload() {
    let rig = Rig::new(FakeHarness::new()).await;
    let (caller, _) = rig.thread("caller").await;
    let id = rig.upload(&caller, "a.txt", b"a file");
    let gone = ThreadId::new("th_gone");
    assert!(rig.send(&caller, &gone, &[&id]).await.is_err());
    let sent = rig.send(&caller, &caller, &[&id]).await.expect("send");
    assert_eq!(sent["attachments"][0]["name"], "a.txt");
    rig.manager.shutdown().await;
}

#[tokio::test]
async fn a_wrong_byte_is_refused_before_it_is_sent() {
    let rig = Rig::new(FakeHarness::new()).await;
    let (caller, _) = rig.thread("caller").await;
    let id = rig
        .begin(
            &caller,
            json!({"name": "a.txt", "size": 5, "sha256": hex::encode(Sha256::digest(b"right"))}),
        )
        .expect("begin");
    rig.chunk(&caller, &id, 0, b"wrong").expect("chunk");
    let error = rig
        .send(&caller, &caller, &[&id])
        .await
        .expect_err("mismatch");
    assert!(error.message.contains("sha256"), "{}", error.message);
    assert!(rig.attachments(&caller).await.is_empty());
    rig.manager.shutdown().await;
}

#[tokio::test]
async fn an_upload_belongs_to_the_thread_that_began_it() {
    let rig = Rig::new(FakeHarness::new()).await;
    let owner = ThreadId::new("th_owner");
    let other = ThreadId::new("th_other");
    let id = rig.upload(&owner, "a.txt", b"mine");
    let discard = |thread: &ThreadId| {
        let args = parse(&json!({"upload_id": id})).expect("args");
        rig.state.uploads.discard(thread, args)
    };

    let unknown = rig.chunk(&other, "up_none", 0, b"x").expect_err("unknown");
    let foreign = rig.chunk(&other, &id, 0, b"x").expect_err("foreign");
    assert_eq!(
        unknown.message.replace("up_none", &id),
        foreign.message,
        "another thread's upload looks like none"
    );
    assert!(rig.send(&other, &other, &[&id]).await.is_err());
    assert!(discard(&other).is_err());

    discard(&owner).expect("discard");
    assert!(
        rig.blobs
            .query_upload(crate::blobs::UploadOwner::Local, &id)
            .is_err(),
        "its bytes are gone"
    );
    assert!(discard(&owner).is_err());
    rig.manager.shutdown().await;
}

#[tokio::test]
async fn uploads_are_bounded_and_expire() {
    let rig = Rig::new(FakeHarness::new()).await;
    let owner = ThreadId::new("th_owner");
    let size = |bytes: u64| json!({"name": "a.bin", "size": bytes});
    assert!(rig.begin(&owner, size(0)).is_err());
    assert!(
        rig.begin(&owner, size(uploads::MAX_UPLOAD_BYTES + 1))
            .is_err()
    );

    // Four of the largest files fill the thread's bytes.
    let first = rig
        .begin(&owner, size(uploads::MAX_UPLOAD_BYTES))
        .expect("begin");
    for _ in 0..3 {
        rig.begin(&owner, size(uploads::MAX_UPLOAD_BYTES))
            .expect("begin");
    }
    assert!(rig.begin(&owner, size(1)).is_err());
    rig.begin(&ThreadId::new("th_other"), size(1))
        .expect("another thread has its own share");

    let big = vec![0; uploads::MAX_CHUNK_BYTES + 1];
    assert!(rig.chunk(&owner, &first, 0, &big).is_err());
    assert!(rig.chunk(&owner, &first, 0, b"").is_err());
    let args = json!({"upload_id": first, "seq": 0, "data": "not base64!"});
    let args = parse(&args).expect("args");
    assert!(rig.state.uploads.chunk(&owner, args).is_err());
    rig.chunk(&owner, &first, 0, &big[1..])
        .expect("a full part fits");

    rig.state.uploads.expire_all();
    assert!(rig.chunk(&owner, &first, 1, b"x").is_err());
    rig.begin(&owner, size(1)).expect("the share is free again");
    rig.manager.shutdown().await;
}
