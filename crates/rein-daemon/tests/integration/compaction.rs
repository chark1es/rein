//! Compaction records, checkpoints and Compact now end to end (ADR-245).
//!
//! A real daemon on an ephemeral port with three fake harnesses: a Claude
//! Code kind, a Codex kind (which, like every adapter without a native
//! channel, answers `instruction_channel_applied() == false` and gets the
//! instruction block in a user message), and an Antigravity kind that
//! advertises no `/compact`, so Compact now is a rein compaction there.

use std::collections::VecDeque;
use std::path::Path;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use rein_core::LifecycleSettings;
use rein_daemon::auth::TokenStore;
use rein_daemon::config::Config;
use rein_daemon::daemon::DaemonBuilder;
use rein_daemon::threads::ThreadManagerOptions;
use rein_harness::{
    ContextSource, EventInjector, FakeHarness, HarnessEvent, SentPrompts, SessionStarts,
};
use rein_protocol::{
    ClientFrame, ClientRequest, CompactionOwner, CompactionRecord, CompactionStatus,
    CompactionTrigger, DeviceId, DeviceInfo, Event, HarnessKind, HostId, InstructionLayerRef,
    InstructionPutOutcome, InstructionsRequest, MemoryRequest, MemorySettingsUpdate, NativeSummary,
    NativeSummarySource, ProtoError, ResponseBody, ServerFrame, ThreadId,
};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;

const WAIT: Duration = Duration::from_secs(30);
const UPDATE: &str = "<rein_instructions_update fp=";
const FALLBACK: &str = "<rein_instructions>\nFrom rein, not the user";
const CHECKPOINT: &str = "<rein_checkpoint id=\"cp_";

struct TestDaemon {
    addr: std::net::SocketAddr,
    token: String,
    shutdown: Option<oneshot::Sender<()>>,
    task: JoinHandle<anyhow::Result<()>>,
    host: HostId,
    claude_injector: EventInjector,
    claude_starts: SessionStarts,
    codex_prompts: SentPrompts,
    codex_injector: EventInjector,
    agy_prompts: SentPrompts,
}

impl TestDaemon {
    async fn stop(mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        let _ = self.task.await;
    }
}

async fn boot(data_dir: &Path) -> TestDaemon {
    let config = Config {
        data_dir: data_dir.to_path_buf(),
        bind: "127.0.0.1:0".parse().expect("bind"),
        extra_bind: None,
        log_level: "off".to_owned(),
        tailscale: rein_daemon::remote::TailscaleMode::Auto,
        network_access: None,
        network_port: 0,
    };
    let (claude, claude_injector) = FakeHarness::new().with_event_injector();
    let (claude, claude_starts) = claude.with_session_starts();
    let (codex, codex_prompts) = FakeHarness::new()
        .with_kind(HarnessKind::Codex)
        .with_sent_prompts();
    let (codex, codex_injector) = codex.with_event_injector();
    let (agy, agy_prompts) = FakeHarness::new()
        .with_kind(HarnessKind::Antigravity)
        .with_sent_prompts();
    let catalog = rein_daemon::harnesses::StaticHarnessCatalog::with(std::sync::Arc::new(claude))
        .and(std::sync::Arc::new(codex))
        .and(std::sync::Arc::new(agy));
    let daemon = DaemonBuilder::new(config)
        .without_title_agents()
        .with_catalog(std::sync::Arc::new(catalog))
        .with_lifecycle(ThreadManagerOptions {
            settings: LifecycleSettings::default()
                .with_working_exit_grace(chrono::TimeDelta::milliseconds(80)),
            tick_interval: Duration::from_millis(50),
            clock: None,
        })
        .build()
        .await
        .expect("build daemon");
    let token = TokenStore::new(data_dir)
        .load()
        .expect("read token")
        .expect("token exists");
    let bound = daemon.bind().await.expect("bind daemon");
    let addr = bound.local_addr();
    let host = bound.host_inventory().local_id();
    let (shutdown, rx) = oneshot::channel();
    let task = tokio::spawn(async move {
        bound
            .serve(async move {
                let _ = rx.await;
            })
            .await
    });
    TestDaemon {
        addr,
        token,
        shutdown: Some(shutdown),
        task,
        host,
        claude_injector,
        claude_starts,
        codex_prompts,
        codex_injector,
        agy_prompts,
    }
}

struct Client {
    ws: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    next_id: u64,
    events: VecDeque<Event>,
}

impl Client {
    async fn connect(daemon: &TestDaemon) -> Self {
        let url = format!("ws://{}/ws?token={}", daemon.addr, daemon.token);
        let (ws, _) = tokio_tungstenite::connect_async(url)
            .await
            .expect("connect");
        let mut client = Self {
            ws,
            next_id: 1,
            events: VecDeque::new(),
        };
        client
            .request(ClientRequest::Hello {
                protocol_version: rein_protocol::PROTOCOL_VERSION,
                device: DeviceInfo {
                    device_id: DeviceId::new("dev_compaction"),
                    name: "compaction test".into(),
                    platform: "linux".into(),
                    app_version: "0.1.0".into(),
                },
            })
            .await
            .expect("hello");
        client
    }

    async fn frame(&mut self) -> ServerFrame {
        loop {
            let message = tokio::time::timeout(WAIT, self.ws.next())
                .await
                .expect("timed out waiting for a frame")
                .expect("socket closed")
                .expect("websocket error");
            if let Message::Text(text) = message {
                return serde_json::from_str(&text).expect("parse frame");
            }
        }
    }

    async fn request(&mut self, body: ClientRequest) -> Result<ResponseBody, ProtoError> {
        let id = self.next_id;
        self.next_id += 1;
        self.ws
            .send(Message::Text(
                serde_json::to_string(&ClientFrame { id, body })
                    .unwrap()
                    .into(),
            ))
            .await
            .expect("send");
        loop {
            match self.frame().await {
                ServerFrame::Response {
                    id: answered,
                    result,
                } if answered == id => return result,
                ServerFrame::Event { event, .. } => self.events.push_back(event),
                _ => {}
            }
        }
    }

    /// The first event (buffered or new) `pick` returns something for.
    async fn wait_for<T>(&mut self, mut pick: impl FnMut(&Event) -> Option<T>) -> T {
        tokio::time::timeout(WAIT, async {
            loop {
                if let Some((index, found)) = self
                    .events
                    .iter()
                    .enumerate()
                    .find_map(|(index, event)| pick(event).map(|found| (index, found)))
                {
                    self.events.remove(index);
                    return found;
                }
                if let ServerFrame::Event { event, .. } = self.frame().await {
                    self.events.push_back(event);
                }
            }
        })
        .await
        .expect("timed out waiting for an event")
    }

    async fn wait_turn(&mut self, thread_id: &ThreadId) {
        self.wait_for(|event| {
            matches!(event, Event::TurnCompleted { thread_id: id, .. } if id == thread_id)
                .then_some(())
        })
        .await;
    }

    /// The next record (recorded or updated) of `thread_id` that `want`
    /// accepts.
    async fn record(
        &mut self,
        thread_id: &ThreadId,
        want: impl Fn(&CompactionRecord) -> bool,
    ) -> CompactionRecord {
        self.wait_for(|event| match event {
            Event::CompactionRecorded {
                thread_id: id,
                record,
                ..
            }
            | Event::CompactionUpdated {
                thread_id: id,
                record,
                ..
            } if id == thread_id && want(record) => Some((**record).clone()),
            _ => None,
        })
        .await
    }

    async fn thread(
        &mut self,
        host: &HostId,
        workspace: &Path,
        harness: HarnessKind,
        prompt: &str,
    ) -> ThreadId {
        let created = self
            .request(ClientRequest::CreateThread {
                host: host.clone(),
                harness,
                agent_id: None,
                workspace_path: workspace.display().to_string(),
                model: "fake-model".into(),
                prompt: prompt.into(),
                attachments: Vec::new(),
                runtime_mode: rein_protocol::RuntimeMode::ApprovalRequired,
                reasoning_effort: None,
                fast: false,
                worktree: None,
                start_from_origin: false,
                chat: false,
                start_id: None,
                group: None,
            })
            .await
            .expect("create thread");
        let ResponseBody::ThreadCreated { summary, .. } = created else {
            panic!("unexpected create answer: {created:?}");
        };
        self.wait_turn(&summary.thread_id).await;
        summary.thread_id
    }

    async fn send(&mut self, thread_id: &ThreadId, text: &str) {
        self.request(ClientRequest::SendMessage {
            thread_id: thread_id.clone(),
            text: text.into(),
            attachments: Vec::new(),
            steer: false,
            turn_id: None,
            client_message_id: None,
        })
        .await
        .expect("send message");
        self.wait_turn(thread_id).await;
    }

    async fn checkpoints(&mut self, enabled: bool) {
        match self
            .request(ClientRequest::SetCompactionCheckpoints { enabled })
            .await
            .expect("set compaction checkpoints")
        {
            ResponseBody::CompactionSettings { settings } => {
                assert_eq!(settings.checkpoints, enabled)
            }
            other => panic!("{other:?}"),
        }
    }

    async fn global_layer(&mut self, body: &str) {
        let outcome = self
            .request(ClientRequest::Instructions {
                request: InstructionsRequest::Put {
                    layer: InstructionLayerRef::Global,
                    body: body.into(),
                    inherit_global: None,
                    base_revision: 0,
                },
            })
            .await
            .expect("put layer");
        assert!(
            matches!(
                outcome,
                ResponseBody::InstructionPut {
                    outcome: InstructionPutOutcome::Saved { .. }
                }
            ),
            "{outcome:?}"
        );
    }

    async fn compact(&mut self, thread_id: &ThreadId, focus: Option<&str>) -> CompactionOwner {
        match self
            .request(ClientRequest::CompactThread {
                thread_id: thread_id.clone(),
                focus: focus.map(str::to_owned),
            })
            .await
            .expect("compact thread")
        {
            ResponseBody::CompactStarted { owner, .. } => owner,
            other => panic!("{other:?}"),
        }
    }
}

fn last(prompts: &SentPrompts) -> String {
    prompts.get().last().cloned().expect("a prompt")
}

/// Waits until the pump has applied what a test injected.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(200)).await;
}

fn completed(native_summary: Option<NativeSummary>) -> HarnessEvent {
    HarnessEvent::Compaction {
        trigger: CompactionTrigger::Auto,
        phase: CompactionStatus::Completed,
        pre_tokens: Some(9_000),
        post_tokens: Some(700),
        native_summary,
        error: None,
    }
}

/// Claude's `compact_boundary` and its continuation summary (VT-9): one
/// record, running then completed with its counts and the summary, and then
/// the checkpoint built from the journal.
#[tokio::test]
async fn a_harness_compaction_is_recorded_with_its_counts_summary_and_checkpoint() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    let thread = client
        .thread(
            &daemon.host,
            work.path(),
            HarnessKind::ClaudeCode,
            "Set up the parser. Never push to main.",
        )
        .await;
    daemon.claude_injector.emit(HarnessEvent::Compaction {
        trigger: CompactionTrigger::Auto,
        phase: CompactionStatus::Running,
        pre_tokens: None,
        post_tokens: None,
        native_summary: None,
        error: None,
    });
    let running = client
        .record(&thread, |record| record.status == CompactionStatus::Running)
        .await;
    daemon.claude_injector.emit(HarnessEvent::ContextUsage {
        used_tokens: 1_445,
        window: None,
        source: ContextSource::Compaction,
    });
    daemon.claude_injector.emit(HarnessEvent::Compaction {
        trigger: CompactionTrigger::Manual,
        phase: CompactionStatus::Completed,
        pre_tokens: Some(5_142),
        post_tokens: Some(1_445),
        native_summary: Some(NativeSummary {
            source: NativeSummarySource::ClaudeSynthetic,
            text: "This session is being continued from a previous conversation.".into(),
        }),
        error: None,
    });
    let done = client
        .record(&thread, |record| {
            record.id == running.id && record.status == CompactionStatus::Completed
        })
        .await;
    assert_eq!(done.owner, CompactionOwner::Harness);
    assert_eq!(done.trigger, CompactionTrigger::Manual);
    assert_eq!(
        (done.pre_tokens, done.post_tokens),
        (Some(5_142), Some(1_445))
    );
    assert!(
        done.native_summary
            .as_ref()
            .is_some_and(|summary| summary.text.starts_with("This session is being continued"))
    );
    let built = client
        .record(&thread, |record| {
            record.id == running.id && record.checkpoint.is_some()
        })
        .await;
    let checkpoint = built.checkpoint.unwrap();
    assert!(
        checkpoint
            .constraints
            .iter()
            .any(|item| item.text == "Never push to main." && item.src == 1),
        "{checkpoint:?}"
    );
    assert!(built.covers.is_some_and(|covers| covers.to_entry >= 1));
    assert!(checkpoint.model_fields.is_none());
    daemon.stop().await;
}

/// Codex shows no summary (VT-7): with checkpoints on, the next plain
/// prompt carries the full checkpoint, after the in-band block the
/// compaction may have dropped (DL-61). Once, then nothing.
#[tokio::test]
async fn a_codex_compaction_sends_the_block_again_and_the_full_checkpoint_once() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.global_layer("Be brief.").await;
    client.checkpoints(true).await;
    let thread = client
        .thread(
            &daemon.host,
            work.path(),
            HarnessKind::Codex,
            "Add the parser. Always run the linter.",
        )
        .await;
    let first = last(&daemon.codex_prompts);
    assert!(first.starts_with(FALLBACK), "{first}");
    assert!(
        first.contains("## Earlier context"),
        "core carries the recall section: {first}"
    );
    client.send(&thread, "second").await;
    assert_eq!(last(&daemon.codex_prompts), "second");
    daemon.codex_injector.emit(completed(None));
    client
        .record(&thread, |record| record.checkpoint.is_some())
        .await;
    client.send(&thread, "third").await;
    let third = last(&daemon.codex_prompts);
    assert!(third.starts_with(UPDATE), "{third}");
    let at = third.find(CHECKPOINT).expect("the checkpoint");
    assert!(
        third.find("</rein_instructions_update>").unwrap() < at,
        "{third}"
    );
    assert!(third.contains("kind=\"full\""), "{third}");
    assert!(third.contains("Always run the linter."), "{third}");
    assert!(third.contains("rein__thread_read"), "{third}");
    assert!(third.ends_with("third"), "{third}");
    client.send(&thread, "fourth").await;
    assert_eq!(last(&daemon.codex_prompts), "fourth");
    daemon.stop().await;
}

/// Every compaction marks the in-band block stale (DL-61), whatever reported
/// it: Claude's boundary (a synthetic summary), Codex's item (none),
/// OpenCode's end (its text), and a rein fresh session. With checkpoints
/// off, a record and its row still appear and nothing else is added.
#[tokio::test]
async fn every_compaction_sends_the_block_again_and_with_checkpoints_off_adds_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.global_layer("Be brief.").await;
    let thread = client
        .thread(&daemon.host, work.path(), HarnessKind::Codex, "first")
        .await;
    assert!(last(&daemon.codex_prompts).starts_with(FALLBACK));
    let sources = [
        Some(NativeSummary {
            source: NativeSummarySource::ClaudeSynthetic,
            text: "This session is being continued from a previous conversation.".into(),
        }),
        None,
        Some(NativeSummary {
            source: NativeSummarySource::OpencodeDelta,
            text: "## Objective\n- first".into(),
        }),
    ];
    let mut seen: Vec<String> = Vec::new();
    for (index, summary) in sources.into_iter().enumerate() {
        daemon.codex_injector.emit(completed(summary));
        let record = client
            .record(&thread, |record| {
                record.status == CompactionStatus::Completed && !seen.contains(&record.id)
            })
            .await;
        seen.push(record.id);
        settle().await;
        client.send(&thread, &format!("after {index}")).await;
        let after = last(&daemon.codex_prompts);
        assert!(after.starts_with(UPDATE), "{index}: {after}");
        assert!(after.contains("Be brief."), "{index}: {after}");
        assert!(!after.contains(CHECKPOINT), "checkpoints are off: {after}");
        client.send(&thread, &format!("then {index}")).await;
        assert_eq!(last(&daemon.codex_prompts), format!("then {index}"));
    }
    // A rein fresh session (Start them fresh takes the ADR-177 path): the
    // new conversation gets the full block once, and the compaction is
    // recorded as rein's.
    match client
        .request(ClientRequest::Memory {
            request: MemoryRequest::StartFresh {
                thread_ids: vec![thread.clone()],
            },
        })
        .await
        .expect("start fresh")
    {
        ResponseBody::MemoryStartedFresh { result } => {
            assert_eq!(result.started, std::slice::from_ref(&thread))
        }
        other => panic!("{other:?}"),
    }
    client.send(&thread, "fresh").await;
    let fresh = last(&daemon.codex_prompts);
    assert!(fresh.starts_with(FALLBACK), "{fresh}");
    assert!(!fresh.contains(CHECKPOINT), "{fresh}");
    let rein = client
        .record(&thread, |record| record.owner == CompactionOwner::Rein)
        .await;
    assert_eq!(rein.status, CompactionStatus::Completed);
    assert!(rein.checkpoint.is_some());
    client.send(&thread, "again").await;
    assert_eq!(last(&daemon.codex_prompts), "again");
    daemon.stop().await;
}

/// Compact now per harness: Codex compacts in place (the adapter turns the
/// `/compact` prompt into `thread/compact/start`); an agent that advertises
/// no `/compact` gets a rein compaction, recorded at once, and its next
/// message starts a fresh session with the full checkpoint ahead of the
/// recent history.
#[tokio::test]
async fn compact_now_compacts_in_place_or_starts_fresh_with_the_checkpoint() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.checkpoints(true).await;

    let codex = client
        .thread(&daemon.host, work.path(), HarnessKind::Codex, "first")
        .await;
    assert_eq!(
        client.compact(&codex, Some("keep the parser")).await,
        CompactionOwner::Harness
    );
    client.wait_turn(&codex).await;
    assert_eq!(last(&daemon.codex_prompts), "/compact keep the parser");

    let agy = client
        .thread(
            &daemon.host,
            work.path(),
            HarnessKind::Antigravity,
            "Write the docs. Never touch the changelog.",
        )
        .await;
    assert_eq!(client.compact(&agy, None).await, CompactionOwner::Rein);
    let rein = client
        .record(&agy, |record| record.owner == CompactionOwner::Rein)
        .await;
    assert_eq!(rein.trigger, CompactionTrigger::Manual);
    assert_eq!(rein.turn_id, None);
    client.send(&agy, "next").await;
    let next = last(&daemon.agy_prompts);
    // The new conversation gets rein core first (checkpoints on make it carry
    // the recall section), then the checkpoint, then the recent history.
    assert!(next.starts_with(FALLBACK), "{next}");
    let checkpoint = next.find(CHECKPOINT).expect("the checkpoint");
    assert!(
        next.find("</rein_instructions>").unwrap() < checkpoint,
        "{next}"
    );
    assert!(next.contains("Never touch the changelog."), "{next}");
    let history = next.find("My next message:").expect("the handoff");
    assert!(next.find("</rein_checkpoint>").unwrap() < history, "{next}");
    assert!(next.ends_with("next"), "{next}");
    // The record was journaled once, when Compact now made it.
    client.send(&agy, "after").await;
    assert_eq!(last(&daemon.agy_prompts), "after");
    daemon.stop().await;
}

/// DL-45: a switch clears the stored resume id, so switching A→B→A starts
/// a fresh conversation on A instead of resuming the one B moved past.
#[tokio::test]
async fn switching_a_to_b_and_back_to_a_starts_a_fresh_session() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    let thread = client
        .thread(&daemon.host, work.path(), HarnessKind::ClaudeCode, "first")
        .await;
    for harness in [HarnessKind::Codex, HarnessKind::ClaudeCode] {
        client
            .request(ClientRequest::SwitchThreadHarness {
                thread_id: thread.clone(),
                harness,
                agent_id: None,
                model: "fake-model".into(),
            })
            .await
            .expect("switch");
        client.send(&thread, "on the other harness").await;
    }
    let starts = daemon.claude_starts.get();
    assert!(starts.len() >= 2, "{starts:?}");
    assert_eq!(
        starts.last().unwrap().resume_id,
        None,
        "back on A, the old conversation is not resumed"
    );
    daemon.stop().await;
}

const NOTE: &str = "<rein_note>A note from rein, not from the user.";

/// The memory nudge (ADR-246): with memory on, the first reading past 65% of
/// the window in a compaction epoch puts the note in front of the next plain
/// prompt, once; a compaction starts a new epoch. With memory off nothing is
/// sent.
#[tokio::test]
async fn the_memory_nudge_goes_once_per_epoch_and_only_with_memory_on() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    let thread = client
        .thread(&daemon.host, work.path(), HarnessKind::Codex, "first")
        .await;
    let past = || HarnessEvent::ContextUsage {
        used_tokens: 140_000,
        window: Some(200_000),
        source: ContextSource::Request,
    };

    // Memory off: a crossing arms nothing.
    daemon.codex_injector.emit(past());
    settle().await;
    client.send(&thread, "second").await;
    assert!(!last(&daemon.codex_prompts).contains(NOTE));

    match client
        .request(ClientRequest::Memory {
            request: MemoryRequest::SetSettings {
                update: MemorySettingsUpdate {
                    enabled: Some(true),
                    ..MemorySettingsUpdate::default()
                },
            },
        })
        .await
    {
        Ok(_) => {}
        Err(error) => panic!("turn memory on: {error:?}"),
    }

    // Memory on: the next crossing (the last reading was the small one of
    // "second") puts the note in front of the next plain prompt.
    daemon.codex_injector.emit(past());
    settle().await;
    client.send(&thread, "third").await;
    let third = last(&daemon.codex_prompts);
    assert!(third.contains(NOTE), "{third}");
    assert!(third.contains("at 70% of its context"), "{third}");
    assert!(third.ends_with("third"), "{third}");

    // Once per epoch.
    daemon.codex_injector.emit(past());
    settle().await;
    client.send(&thread, "fourth").await;
    assert!(!last(&daemon.codex_prompts).contains(NOTE));

    // A compaction starts the next epoch: the next crossing nudges again.
    daemon.codex_injector.emit(completed(None));
    client
        .record(&thread, |record| {
            record.status == CompactionStatus::Completed
        })
        .await;
    daemon.codex_injector.emit(past());
    settle().await;
    client.send(&thread, "fifth").await;
    let fifth = last(&daemon.codex_prompts);
    assert!(fifth.contains(NOTE), "{fifth}");

    // Another epoch, and a crossing in it.
    daemon.codex_injector.emit(HarnessEvent::Compaction {
        trigger: CompactionTrigger::Auto,
        phase: CompactionStatus::Completed,
        pre_tokens: Some(12_345),
        post_tokens: Some(700),
        native_summary: None,
        error: None,
    });
    client
        .record(&thread, |record| {
            record.status == CompactionStatus::Completed && record.pre_tokens == Some(12_345)
        })
        .await;
    daemon.codex_injector.emit(past());
    settle().await;
    // A failed compaction cut nothing (ADR-245): the note owed before it is
    // still owed after it.
    daemon.codex_injector.emit(HarnessEvent::Compaction {
        trigger: CompactionTrigger::Auto,
        phase: CompactionStatus::Failed,
        pre_tokens: None,
        post_tokens: None,
        native_summary: None,
        error: Some("remote compaction failed".into()),
    });
    client
        .record(&thread, |record| record.status == CompactionStatus::Failed)
        .await;
    // A `/` command never carries the note, and does not use it up.
    client.send(&thread, "/status").await;
    assert_eq!(last(&daemon.codex_prompts), "/status");
    client.send(&thread, "sixth").await;
    let sixth = last(&daemon.codex_prompts);
    assert!(sixth.contains(NOTE), "{sixth}");
    assert!(sixth.ends_with("sixth"), "{sixth}");
    daemon.stop().await;
}
