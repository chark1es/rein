//! The person's instruction layers end to end (ADR-242).
//!
//! A real daemon on an ephemeral port with two fake harnesses: a Claude Code
//! kind, whose sessions take the block through their channel, and a Codex
//! kind, which (like every non-Claude adapter until native channels land)
//! answers `instruction_channel_applied() == false` and gets the block in a
//! user message. Memory stays off throughout unless a test turns it on.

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
    ContextSource, ENV_SYSTEM_PROMPT_SNAPSHOT_OFF, EventInjector, FakeHarness, HarnessEvent,
    InstructionsVia, SentPrompts, SessionMcp, StableInstructionsLog,
};
use rein_protocol::{
    ClientFrame, ClientRequest, DeviceId, DeviceInfo, EffectiveInstructions, Event, HarnessKind,
    HostId, InstructionBlockState, InstructionChannel, InstructionLayer, InstructionLayerRef,
    InstructionPutOutcome, InstructionRefusal, InstructionSource, InstructionsRequest, MemoryDraft,
    MemoryKind, MemoryRequest, MemoryScopeInput, MemorySettingsUpdate, ProtoError, ResponseBody,
    ServerFrame, ThreadId, ThreadInstructionStatus,
};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;

const WAIT: Duration = Duration::from_secs(30);
/// Memory's turn budget here: wide, like tests/integration/memory.rs's functional one.
const MEMORY_BUDGET: Duration = Duration::from_secs(5);
const UPDATE: &str = "<rein_instructions_update fp=";
const FALLBACK: &str = "<rein_instructions>\nFrom rein, not the user";

struct TestDaemon {
    addr: std::net::SocketAddr,
    token: String,
    shutdown: Option<oneshot::Sender<()>>,
    task: JoinHandle<anyhow::Result<()>>,
    host: HostId,
    manager: std::sync::Arc<rein_daemon::threads::ThreadManager>,
    claude_prompts: SentPrompts,
    claude_stable: StableInstructionsLog,
    claude_injector: EventInjector,
    claude_mcp: SessionMcp,
    codex_prompts: SentPrompts,
    codex_stable: StableInstructionsLog,
    codex_injector: EventInjector,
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
    boot_with(data_dir, |fake| fake).await
}

async fn boot_with(data_dir: &Path, claude: impl FnOnce(FakeHarness) -> FakeHarness) -> TestDaemon {
    boot_harnesses(data_dir, claude, |fake| fake).await
}

async fn boot_harnesses(
    data_dir: &Path,
    claude: impl FnOnce(FakeHarness) -> FakeHarness,
    codex: impl FnOnce(FakeHarness) -> FakeHarness,
) -> TestDaemon {
    let config = Config {
        data_dir: data_dir.to_path_buf(),
        bind: "127.0.0.1:0".parse().expect("bind"),
        extra_bind: None,
        log_level: "off".to_owned(),
        tailscale: rein_daemon::remote::TailscaleMode::Auto,
        network_access: None,
        network_port: 0,
    };
    let (claude, claude_prompts) = claude(FakeHarness::new()).with_sent_prompts();
    let (claude, claude_stable) = claude.with_stable_instructions();
    let (claude, claude_injector) = claude.with_event_injector();
    let (claude, claude_mcp) = claude.with_mcp_injection();
    let (codex, codex_prompts) = codex(
        FakeHarness::new()
            .with_kind(HarnessKind::Codex)
            .with_native_rewind(),
    )
    .with_sent_prompts();
    let (codex, codex_stable) = codex.with_stable_instructions();
    let (codex, codex_injector) = codex.with_event_injector();
    let catalog = rein_daemon::harnesses::StaticHarnessCatalog::with(std::sync::Arc::new(claude))
        .and(std::sync::Arc::new(codex));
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
    // Functional tests: a loaded machine must not race memory's 150 ms
    // turn budget (tests/integration/memory.rs widens it the same way).
    daemon.memory().set_budget_for_tests(MEMORY_BUDGET);
    let manager = daemon.manager();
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
        manager,
        claude_prompts,
        claude_stable,
        claude_injector,
        claude_mcp,
        codex_prompts,
        codex_stable,
        codex_injector,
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
        let hello = client
            .request(ClientRequest::Hello {
                protocol_version: rein_protocol::PROTOCOL_VERSION,
                device: DeviceInfo {
                    device_id: DeviceId::new("dev_instructions"),
                    name: "instructions test".into(),
                    platform: "linux".into(),
                    app_version: "0.1.0".into(),
                },
            })
            .await
            .expect("hello");
        match hello {
            ResponseBody::Hello { instructions, .. } => {
                assert!(instructions, "the daemon speaks instructions");
            }
            other => panic!("unexpected hello: {other:?}"),
        }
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

    async fn instructions(&mut self, request: InstructionsRequest) -> ResponseBody {
        self.request(ClientRequest::Instructions { request })
            .await
            .expect("instructions request")
    }

    async fn layer(&mut self, layer: InstructionLayerRef) -> InstructionLayer {
        match self.instructions(InstructionsRequest::Get { layer }).await {
            ResponseBody::InstructionLayer { layer } => layer,
            other => panic!("{other:?}"),
        }
    }

    async fn put(
        &mut self,
        layer: InstructionLayerRef,
        body: &str,
        inherit_global: Option<bool>,
    ) -> InstructionPutOutcome {
        let base_revision = self.layer(layer.clone()).await.revision;
        self.put_at(layer, body, inherit_global, base_revision)
            .await
    }

    async fn put_at(
        &mut self,
        layer: InstructionLayerRef,
        body: &str,
        inherit_global: Option<bool>,
        base_revision: u64,
    ) -> InstructionPutOutcome {
        match self
            .instructions(InstructionsRequest::Put {
                layer,
                body: body.into(),
                inherit_global,
                base_revision,
            })
            .await
        {
            ResponseBody::InstructionPut { outcome } => outcome,
            other => panic!("{other:?}"),
        }
    }

    async fn effective(
        &mut self,
        harness: HarnessKind,
        thread_id: Option<&ThreadId>,
    ) -> EffectiveInstructions {
        match self
            .instructions(InstructionsRequest::Effective {
                harness,
                workspace_path: None,
                project_id: None,
                thread_id: thread_id.cloned(),
            })
            .await
        {
            ResponseBody::InstructionsEffective { view } => view,
            other => panic!("{other:?}"),
        }
    }

    async fn wait_turn(&mut self, thread_id: &ThreadId) {
        tokio::time::timeout(WAIT, async {
            loop {
                if let Some(index) = self.events.iter().position(|event| {
                    matches!(event, Event::TurnCompleted { thread_id: id, .. } if id == thread_id)
                }) {
                    self.events.remove(index);
                    return;
                }
                if let ServerFrame::Event { event, .. } = self.frame().await {
                    self.events.push_back(event);
                }
            }
        })
        .await
        .expect("timed out waiting for the turn");
    }

    /// Every user message the journal holds for a thread, verbatim, with
    /// its item id.
    async fn user_items(&mut self, thread_id: &ThreadId) -> Vec<(String, String)> {
        let answer = self
            .request(ClientRequest::GetThread {
                thread_id: thread_id.clone(),
                since_seq: 0,
                skip_summaries: false,
                tail_turns: None,
                before_seq: None,
            })
            .await
            .expect("get thread");
        let ResponseBody::Thread { events, .. } = answer else {
            panic!("unexpected thread answer");
        };
        let mut items: Vec<(String, String)> = Vec::new();
        for event in events {
            let value = serde_json::to_value(&event.event).unwrap();
            collect_user_items(&value, &mut items);
        }
        items.dedup();
        items
    }

    async fn user_texts(&mut self, thread_id: &ThreadId) -> Vec<String> {
        self.user_items(thread_id)
            .await
            .into_iter()
            .map(|(_, text)| text)
            .collect()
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
}

fn collect_user_items(value: &serde_json::Value, out: &mut Vec<(String, String)>) {
    match value {
        serde_json::Value::Object(map) => {
            if map.get("role").and_then(serde_json::Value::as_str) == Some("user")
                && let (Some(id), Some(text)) = (
                    map.get("item_id").and_then(serde_json::Value::as_str),
                    map.get("text").and_then(serde_json::Value::as_str),
                )
            {
                out.push((id.to_owned(), text.to_owned()));
            }
            for child in map.values() {
                collect_user_items(child, out);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_user_items(item, out);
            }
        }
        _ => {}
    }
}

fn workspace_ref(path: &Path) -> InstructionLayerRef {
    InstructionLayerRef::Workspace {
        workspace_path: path.display().to_string(),
    }
}

fn saved(outcome: InstructionPutOutcome) -> InstructionLayer {
    match outcome {
        InstructionPutOutcome::Saved { layer } => layer,
        other => panic!("not saved: {other:?}"),
    }
}

fn last(prompts: &SentPrompts) -> String {
    prompts.get().last().cloned().expect("a prompt")
}

/// Waits until the pump has applied what a test injected.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(200)).await;
}

#[tokio::test]
async fn with_memory_off_layers_save_and_a_fresh_claude_session_gets_them_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    let work = tempfile::tempdir().unwrap();
    saved(
        client
            .put(
                InstructionLayerRef::Global,
                "Answer in one paragraph.",
                None,
            )
            .await,
    );
    let project = saved(
        client
            .put(workspace_ref(work.path()), "Run tests with nextest.", None)
            .await,
    );
    assert!(
        project
            .project
            .as_ref()
            .is_some_and(|project| project.project_id.starts_with("path:"))
    );
    assert_eq!(
        client.layer(InstructionLayerRef::Global).await.body,
        "Answer in one paragraph."
    );

    client
        .thread(&daemon.host, work.path(), HarnessKind::ClaudeCode, "hello")
        .await;
    let stable = daemon.claude_stable.get()[0].clone().expect("the block");
    let global = stable.text.find("Answer in one paragraph.").unwrap();
    let project = stable.text.find("Run tests with nextest.").unwrap();
    let core = stable.text.find("<rein_core>").unwrap();
    assert!(global < project && project < core, "{}", stable.text);
    assert!(stable.text.contains("Precedence:"));
    // The channel took it, so the prompt is exactly the person's.
    assert_eq!(daemon.claude_prompts.get(), ["hello"]);

    let view = client.effective(HarnessKind::ClaudeCode, None).await;
    assert_eq!(view.channel, InstructionChannel::SystemPrompt);
    assert_eq!(view.blocks.last().unwrap().source, InstructionSource::Core);
    daemon.stop().await;
}

#[tokio::test]
async fn saves_are_refused_by_size_secret_and_stale_revision() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    let too_big = client
        .put(InstructionLayerRef::Global, &"word ".repeat(2_000), None)
        .await;
    assert!(matches!(
        too_big,
        InstructionPutOutcome::Refused {
            refusal: InstructionRefusal::LayerTooLarge { .. }
        }
    ));
    let token = format!("xoxb-{}{}", "9f8e7d6c5b4a3f2e", "1d0c9b8a7f6e5d4c");
    let secret = client
        .put(
            InstructionLayerRef::Global,
            &format!("Post with {token}"),
            None,
        )
        .await;
    assert!(matches!(
        secret,
        InstructionPutOutcome::Refused {
            refusal: InstructionRefusal::Secret { .. }
        }
    ));
    assert!(!serde_json::to_string(&secret).unwrap().contains(&token));
    saved(client.put(InstructionLayerRef::Global, "One.", None).await);
    let stale = client
        .put_at(InstructionLayerRef::Global, "Two.", None, 0)
        .await;
    match stale {
        InstructionPutOutcome::Stale { current } => assert_eq!(current.body, "One."),
        other => panic!("{other:?}"),
    }
    daemon.stop().await;
}

#[tokio::test]
async fn a_claude_session_gets_one_full_update_after_an_edit_and_none_on_slash_commands() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    let work = tempfile::tempdir().unwrap();
    saved(
        client
            .put(workspace_ref(work.path()), "Use pnpm.", None)
            .await,
    );
    let thread = client
        .thread(&daemon.host, work.path(), HarnessKind::ClaudeCode, "first")
        .await;
    assert_eq!(
        client
            .effective(HarnessKind::ClaudeCode, Some(&thread))
            .await
            .thread
            .unwrap()
            .status,
        ThreadInstructionStatus::Current
    );
    saved(
        client
            .put(InstructionLayerRef::Global, "Be brief.", None)
            .await,
    );
    let pending = client
        .effective(HarnessKind::ClaudeCode, Some(&thread))
        .await;
    assert_eq!(
        pending.thread.unwrap().status,
        ThreadInstructionStatus::UpdatePending
    );

    // A `/` command never carries it; the next plain prompt does.
    client.send(&thread, "/compact").await;
    assert_eq!(last(&daemon.claude_prompts), "/compact");
    client.send(&thread, "second").await;
    let update = last(&daemon.claude_prompts);
    assert!(update.starts_with(UPDATE), "{update}");
    assert!(update.contains("Be brief."));
    assert!(update.contains("Use pnpm."));
    assert!(update.contains("<rein_core>"));
    assert!(
        update.ends_with("</rein_instructions_update>\n\nsecond"),
        "{update}"
    );
    // Once per session key.
    client.send(&thread, "third").await;
    assert_eq!(last(&daemon.claude_prompts), "third");
    // The journal keeps exactly what the person wrote.
    assert_eq!(
        client.user_texts(&thread).await,
        ["first", "/compact", "second", "third"]
    );
    assert_eq!(
        client
            .effective(HarnessKind::ClaudeCode, Some(&thread))
            .await
            .thread
            .unwrap()
            .status,
        ThreadInstructionStatus::Current
    );

    // Every layer deleted: the update says so explicitly.
    saved(client.put(InstructionLayerRef::Global, "", None).await);
    saved(client.put(workspace_ref(work.path()), "", None).await);
    client.send(&thread, "fourth").await;
    let withdrawal = last(&daemon.claude_prompts);
    assert!(withdrawal.starts_with(UPDATE), "{withdrawal}");
    assert!(withdrawal.contains("<rein_instructions scope=\"global\"/>"));
    assert!(withdrawal.contains("scope=\"project\""));
    assert!(withdrawal.contains("inherit_global=\"true\"/>"));
    assert!(!withdrawal.contains("Use pnpm."));
    daemon.stop().await;
}

#[tokio::test]
async fn a_resumed_claude_conversation_is_updated_and_a_compaction_records_the_launch_text() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    saved(
        client
            .put(InstructionLayerRef::Global, "Old rule.", None)
            .await,
    );
    let thread = client
        .thread(&daemon.host, work.path(), HarnessKind::ClaudeCode, "first")
        .await;
    saved(
        client
            .put(InstructionLayerRef::Global, "New rule.", None)
            .await,
    );
    daemon.stop().await;

    // The resumed conversation's own record still holds the old block, so
    // the first plain prompt after the restart carries the new one.
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.send(&thread, "after restart").await;
    let update = last(&daemon.claude_prompts);
    assert!(update.starts_with(UPDATE), "{update}");
    assert!(update.contains("New rule."));
    let stable = daemon.claude_stable.get()[0].clone().unwrap();
    assert!(
        stable.text.contains("New rule."),
        "the launch has the current block"
    );

    // After a compaction Claude re-records from the launch text, which is
    // current: the next session key needs no update.
    daemon.claude_injector.emit(HarnessEvent::ContextUsage {
        used_tokens: 1_000,
        window: Some(200_000),
        source: ContextSource::Compaction,
    });
    settle().await;
    client.send(&thread, "after compaction").await;
    assert_eq!(last(&daemon.claude_prompts), "after compaction");
    daemon.stop().await;
}

/// Rewrites a thread row as an older daemon left it: no delivery record.
async fn forget_delivery(data_dir: &Path) {
    let url = format!("sqlite://{}", data_dir.join("events.db").display());
    let pool = sqlx::SqlitePool::connect(&url).await.unwrap();
    sqlx::query("UPDATE daemon_threads SET instructions_json = NULL")
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
}

#[tokio::test]
async fn a_thread_from_before_layers_gets_an_update_only_when_there_is_something_to_say() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    let thread = client
        .thread(&daemon.host, work.path(), HarnessKind::ClaudeCode, "first")
        .await;
    daemon.stop().await;
    forget_delivery(dir.path()).await;

    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.send(&thread, "empty layers").await;
    assert_eq!(last(&daemon.claude_prompts), "empty layers");
    daemon.stop().await;
    forget_delivery(dir.path()).await;

    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    saved(
        client
            .put(InstructionLayerRef::Global, "Be brief.", None)
            .await,
    );
    client.send(&thread, "with a layer").await;
    let update = last(&daemon.claude_prompts);
    assert!(
        update.starts_with(UPDATE) && update.contains("Be brief."),
        "{update}"
    );
    daemon.stop().await;
}

#[tokio::test]
async fn a_channel_less_session_gets_the_block_once_then_every_change() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;

    // Nothing configured and nothing ever delivered: no prefix, no channel.
    let quiet = client
        .thread(&daemon.host, work.path(), HarnessKind::Codex, "plain")
        .await;
    assert_eq!(daemon.codex_prompts.get(), ["plain"]);
    assert_eq!(daemon.codex_stable.get(), [None]);
    let _ = quiet;

    let other = tempfile::tempdir().unwrap();
    saved(
        client
            .put(InstructionLayerRef::Global, "Be brief.", None)
            .await,
    );
    let thread = client
        .thread(&daemon.host, other.path(), HarnessKind::Codex, "first")
        .await;
    let first = last(&daemon.codex_prompts);
    assert!(first.starts_with(FALLBACK), "{first}");
    assert!(first.contains("Be brief.") && first.contains("<rein_core>"));
    assert!(first.ends_with("</rein_instructions>\n\nfirst"));
    client.send(&thread, "second").await;
    assert_eq!(last(&daemon.codex_prompts), "second");

    // Edited mid-session: the next plain prompt replaces it.
    saved(
        client
            .put(InstructionLayerRef::Global, "Be thorough.", None)
            .await,
    );
    client.send(&thread, "third").await;
    let update = last(&daemon.codex_prompts);
    assert!(
        update.starts_with(UPDATE) && update.contains("Be thorough."),
        "{update}"
    );
    daemon.stop().await;

    // A restart resumes the conversation, which already holds this block.
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.send(&thread, "resumed").await;
    assert_eq!(last(&daemon.codex_prompts), "resumed");
    // Deleted to empty: an explicit withdrawal, remembered across restarts.
    saved(client.put(InstructionLayerRef::Global, "", None).await);
    client.send(&thread, "withdrawn").await;
    let withdrawal = last(&daemon.codex_prompts);
    assert!(withdrawal.starts_with(UPDATE), "{withdrawal}");
    assert!(withdrawal.contains("<rein_instructions scope=\"global\"/>"));
    assert!(!withdrawal.contains("Be thorough."));
    client.send(&thread, "after").await;
    assert_eq!(last(&daemon.codex_prompts), "after");
    daemon.stop().await;
}

#[tokio::test]
async fn a_layer_deleted_while_the_daemon_was_down_is_withdrawn_from_the_resumed_conversation() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    saved(
        client
            .put(InstructionLayerRef::Global, "Be brief.", None)
            .await,
    );
    let thread = client
        .thread(&daemon.host, work.path(), HarnessKind::Codex, "first")
        .await;
    assert!(last(&daemon.codex_prompts).starts_with(FALLBACK));
    saved(client.put(InstructionLayerRef::Global, "", None).await);
    daemon.stop().await;

    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.send(&thread, "resumed").await;
    let withdrawal = last(&daemon.codex_prompts);
    assert!(withdrawal.starts_with(UPDATE), "{withdrawal}");
    assert!(withdrawal.contains("<rein_instructions scope=\"global\"/>"));
    daemon.stop().await;
}

#[tokio::test]
async fn a_provider_switch_starts_the_delivery_record_over() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let daemon = boot_native(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    saved(
        client
            .put(InstructionLayerRef::Global, "Be brief.", None)
            .await,
    );
    let thread = client
        .thread(&daemon.host, work.path(), HarnessKind::ClaudeCode, "first")
        .await;
    let before = client
        .effective(HarnessKind::ClaudeCode, Some(&thread))
        .await;
    assert!(before.thread.unwrap().sent_fp.is_some());
    client
        .request(ClientRequest::SwitchThreadHarness {
            thread_id: thread.clone(),
            harness: HarnessKind::Codex,
            agent_id: None,
            model: "fake-model".into(),
        })
        .await
        .expect("switch");
    let after = client.effective(HarnessKind::Codex, Some(&thread)).await;
    let after = after.thread.unwrap();
    assert_eq!(after.sent_fp, None);
    // Codex takes the block through its channel on the next start, as the
    // real adapter does (ADR-244), so nothing waits on a message.
    assert_eq!(after.status, ThreadInstructionStatus::Current);
    client.send(&thread, "on codex").await;
    // The message carries the history handoff and the person's words, and
    // no in-band block.
    let first = last(&daemon.codex_prompts);
    assert!(first.ends_with("on codex"), "{first}");
    assert!(!first.contains("<rein_instructions"), "{first}");
    let block = daemon
        .codex_stable
        .get()
        .last()
        .cloned()
        .flatten()
        .expect("the new provider gets the block");
    assert!(block.text.contains("Be brief."));
    daemon.stop().await;
}

#[tokio::test]
async fn a_native_channel_is_handed_the_block_only_for_content_or_after_one_was_delivered() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    let thread = client
        .thread(&daemon.host, work.path(), HarnessKind::Codex, "first")
        .await;
    assert_eq!(daemon.codex_stable.get(), [None]);
    // An adapter reports a delivery through its own channel (WP05's
    // adapters will); the conversation now holds a block.
    let fp = client.effective(HarnessKind::Codex, None).await.fp;
    daemon
        .codex_injector
        .emit(HarnessEvent::InstructionsDelivered {
            fp,
            via: InstructionsVia::Channel,
        });
    settle().await;
    // No prompt in between: the report itself is durable.
    daemon.stop().await;

    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.send(&thread, "resumed").await;
    let stable = daemon.codex_stable.get();
    assert!(
        stable[0].is_some(),
        "an empty block still goes to a conversation that holds one"
    );
    daemon.stop().await;
}

#[tokio::test]
async fn a_claude_session_whose_instructions_file_failed_gets_the_block_in_its_first_message() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let daemon = boot_with(dir.path(), FakeHarness::with_session_instructions_dropped).await;
    let mut client = Client::connect(&daemon).await;
    saved(
        client
            .put(InstructionLayerRef::Global, "Be brief.", None)
            .await,
    );
    client
        .thread(&daemon.host, work.path(), HarnessKind::ClaudeCode, "go")
        .await;
    let first = last(&daemon.claude_prompts);
    assert!(first.starts_with(FALLBACK), "{first}");
    assert!(first.ends_with("\n\ngo"));
    daemon.stop().await;
}

#[tokio::test]
async fn a_project_that_does_not_inherit_drops_the_global_layer_and_memory_edits_change_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    saved(
        client
            .put(InstructionLayerRef::Global, "Global rule.", None)
            .await,
    );
    saved(
        client
            .put(workspace_ref(work.path()), "Project rule.", Some(false))
            .await,
    );
    let view = match client
        .instructions(InstructionsRequest::Effective {
            harness: HarnessKind::ClaudeCode,
            workspace_path: Some(work.path().display().to_string()),
            project_id: None,
            thread_id: None,
        })
        .await
    {
        ResponseBody::InstructionsEffective { view } => view,
        other => panic!("{other:?}"),
    };
    assert_eq!(view.blocks[0].state, InstructionBlockState::NotInherited);
    assert!(!view.text.contains("Global rule."));
    assert!(view.text.contains("inherit_global=\"false\""));

    // Memory never rides the block (ADR-243): a note edit changes nothing
    // in it.
    client
        .request(ClientRequest::Memory {
            request: MemoryRequest::SetSettings {
                update: MemorySettingsUpdate {
                    enabled: Some(true),
                    ..MemorySettingsUpdate::default()
                },
            },
        })
        .await
        .expect("memory on");
    let thread = client
        .thread(&daemon.host, work.path(), HarnessKind::ClaudeCode, "first")
        .await;
    client
        .request(ClientRequest::Memory {
            request: MemoryRequest::Create {
                draft: MemoryDraft {
                    title: "Prefers tabs".into(),
                    body: String::new(),
                    kind: MemoryKind::Preference,
                    scope: MemoryScopeInput::Global,
                    local_only: false,
                    tags: Vec::new(),
                    pinned: false,
                },
            },
        })
        .await
        .expect("create memory");
    client.send(&thread, "second").await;
    assert!(!last(&daemon.claude_prompts).contains(UPDATE));
    daemon.stop().await;
}

#[tokio::test]
async fn a_layer_deleted_after_an_update_reaches_a_thread_from_before_layers() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    let thread = client
        .thread(&daemon.host, work.path(), HarnessKind::ClaudeCode, "first")
        .await;
    daemon.stop().await;
    forget_delivery(dir.path()).await;

    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    saved(
        client
            .put(InstructionLayerRef::Global, "Be brief.", None)
            .await,
    );
    client.send(&thread, "with a layer").await;
    assert!(last(&daemon.claude_prompts).starts_with(UPDATE));
    saved(client.put(InstructionLayerRef::Global, "", None).await);
    client.send(&thread, "deleted").await;
    let withdrawal = last(&daemon.claude_prompts);
    assert!(withdrawal.starts_with(UPDATE), "{withdrawal}");
    assert!(withdrawal.contains("<rein_instructions scope=\"global\"/>"));
    assert!(withdrawal.contains("<rein_core>"));
    assert!(!withdrawal.contains("Be brief."));
    client.send(&thread, "after").await;
    assert_eq!(last(&daemon.claude_prompts), "after");
    daemon.stop().await;
}

#[tokio::test]
async fn a_native_rewind_of_the_message_that_carried_the_block_sends_it_again() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    saved(
        client
            .put(InstructionLayerRef::Global, "Be brief.", None)
            .await,
    );
    let thread = client
        .thread(&daemon.host, work.path(), HarnessKind::Codex, "first")
        .await;
    assert!(last(&daemon.codex_prompts).starts_with(FALLBACK));
    client.send(&thread, "second").await;
    assert_eq!(last(&daemon.codex_prompts), "second");
    let first = client.user_items(&thread).await[0].0.clone();
    let rewound = client
        .request(ClientRequest::RewindThread {
            thread_id: thread.clone(),
            before_item_id: first,
            restore_files: false,
        })
        .await
        .expect("rewind");
    match rewound {
        ResponseBody::Rewound { prompt } => {
            assert_eq!(prompt.method, rein_protocol::RewindMethod::Native);
        }
        other => panic!("{other:?}"),
    }
    client.send(&thread, "first again").await;
    let resent = last(&daemon.codex_prompts);
    assert!(resent.starts_with(UPDATE), "{resent}");
    assert!(resent.contains("Be brief.") && resent.contains("<rein_core>"));
    assert!(resent.ends_with("\n\nfirst again"));
    daemon.stop().await;
}

#[tokio::test]
async fn start_them_fresh_starts_the_delivery_record_over() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    saved(
        client
            .put(InstructionLayerRef::Global, "Be brief.", None)
            .await,
    );
    let thread = client
        .thread(&daemon.host, work.path(), HarnessKind::Codex, "first")
        .await;
    assert!(last(&daemon.codex_prompts).starts_with(FALLBACK));
    client.send(&thread, "second").await;
    assert_eq!(last(&daemon.codex_prompts), "second");
    daemon
        .manager
        .send_message_fresh(&thread, "fresh run".into(), None)
        .await
        .expect("fresh");
    client.wait_turn(&thread).await;
    let fresh = last(&daemon.codex_prompts);
    assert!(fresh.starts_with(FALLBACK), "{fresh}");
    assert!(fresh.ends_with("\n\nfresh run"));
    daemon.stop().await;
}

/// A Codex kind whose sessions take the block through a native channel
/// (ADR-244), like the real Codex, OpenCode and Antigravity adapters.
async fn boot_native(data_dir: &Path) -> TestDaemon {
    boot_harnesses(
        data_dir,
        |fake| fake,
        FakeHarness::with_native_instruction_channel,
    )
    .await
}

#[tokio::test]
async fn a_native_channel_carries_the_block_and_a_resume_needs_no_update_in_the_message() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let daemon = boot_native(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    saved(
        client
            .put(InstructionLayerRef::Global, "Be brief.", None)
            .await,
    );
    let thread = client
        .thread(&daemon.host, work.path(), HarnessKind::Codex, "first")
        .await;
    // The channel took it: the message is exactly the person's.
    assert_eq!(daemon.codex_prompts.get(), ["first"]);
    let first = daemon.codex_stable.get()[0].clone().expect("the block");
    assert!(first.text.contains("Be brief."));

    // Edited while the session runs: its channel cannot change mid-process,
    // so the next message carries one update.
    saved(
        client
            .put(InstructionLayerRef::Global, "Be thorough.", None)
            .await,
    );
    client.send(&thread, "second").await;
    let update = last(&daemon.codex_prompts);
    assert!(
        update.starts_with(UPDATE) && update.contains("Be thorough."),
        "{update}"
    );
    daemon.stop().await;

    // Resumed: the channel replaces the conversation's block, so nothing
    // goes in the message again.
    let daemon = boot_native(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.send(&thread, "resumed").await;
    assert_eq!(last(&daemon.codex_prompts), "resumed");
    let resumed = daemon.codex_stable.get()[0].clone().expect("the block");
    assert!(resumed.text.contains("Be thorough."));

    // Edited while the daemon was down: the resumed channel carries it.
    daemon.stop().await;
    let daemon = boot_native(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    saved(
        client
            .put(InstructionLayerRef::Global, "Be exact.", None)
            .await,
    );
    client.send(&thread, "again").await;
    assert_eq!(last(&daemon.codex_prompts), "again");
    assert!(
        daemon.codex_stable.get()[0]
            .as_ref()
            .is_some_and(|block| block.text.contains("Be exact."))
    );
    let view = client.effective(HarnessKind::Codex, Some(&thread)).await;
    assert_eq!(view.channel, InstructionChannel::DeveloperContext);
    assert_eq!(
        view.thread.unwrap().status,
        ThreadInstructionStatus::Current
    );
    daemon.stop().await;
}

/// Council A P1-1: an update sent in a message is later in the
/// conversation than the resumed channel's block, and Codex records an
/// identical set once (VT-2). A revert before a restart is therefore still
/// said in the next message, once.
#[tokio::test]
async fn a_revert_before_a_restart_is_still_said_in_the_message() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let daemon = boot_native(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    saved(
        client
            .put(InstructionLayerRef::Global, "Be brief.", None)
            .await,
    );
    let thread = client
        .thread(&daemon.host, work.path(), HarnessKind::Codex, "first")
        .await;
    saved(
        client
            .put(InstructionLayerRef::Global, "Be thorough.", None)
            .await,
    );
    client.send(&thread, "second").await;
    let update = last(&daemon.codex_prompts);
    assert!(
        update.starts_with(UPDATE) && update.contains("Be thorough."),
        "{update}"
    );
    // Back to the launch text, then a restart before any other turn.
    saved(
        client
            .put(InstructionLayerRef::Global, "Be brief.", None)
            .await,
    );
    daemon.stop().await;

    let daemon = boot_native(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.send(&thread, "resumed").await;
    let update = last(&daemon.codex_prompts);
    assert!(
        update.starts_with(UPDATE) && update.contains("Be brief."),
        "the revert reaches the conversation: {update}"
    );
    assert!(!update.contains("Be thorough."), "{update}");
    client.send(&thread, "again").await;
    assert_eq!(last(&daemon.codex_prompts), "again");
    daemon.stop().await;
}

/// Council A P2: once a session's channel was refused (its adapter re-sent
/// the block in the message), the effective view says the message carries
/// it, and a later edit is pending for the next message.
#[tokio::test]
async fn a_refused_channel_reads_as_the_first_message_in_the_effective_view() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let daemon = boot_native(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    saved(
        client
            .put(InstructionLayerRef::Global, "Be brief.", None)
            .await,
    );
    let thread = client
        .thread(&daemon.host, work.path(), HarnessKind::Codex, "first")
        .await;
    let fp = client.effective(HarnessKind::Codex, None).await.fp;
    daemon
        .codex_injector
        .emit(HarnessEvent::InstructionsDelivered {
            fp,
            via: InstructionsVia::Inband,
        });
    settle().await;
    let view = client.effective(HarnessKind::Codex, Some(&thread)).await;
    assert_eq!(view.channel, InstructionChannel::FirstMessage);
    assert_eq!(
        view.thread.unwrap().status,
        ThreadInstructionStatus::Current
    );
    saved(
        client
            .put(InstructionLayerRef::Global, "Be thorough.", None)
            .await,
    );
    let view = client.effective(HarnessKind::Codex, Some(&thread)).await;
    assert_eq!(
        view.thread.unwrap().status,
        ThreadInstructionStatus::UpdatePending
    );
    daemon.stop().await;
}

/// A Codex kind whose channel carries the launch set only with the first
/// turn, as the real Codex adapter does (council A5).
async fn boot_staged(data_dir: &Path) -> TestDaemon {
    boot_harnesses(
        data_dir,
        |fake| fake,
        FakeHarness::with_staged_instruction_channel,
    )
    .await
}

/// Council A5 round 3: a resumed Codex carries its launch set only with the
/// first turn Codex accepts. Deliver X, clear the layer, resume and send
/// `/compact` first (no set rides it), then restart on a Codex without the
/// channel: the next plain message still withdraws X.
#[tokio::test]
async fn a_resumed_codex_whose_first_turn_compacts_still_withdraws_the_old_block() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let daemon = boot_staged(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    saved(
        client
            .put(InstructionLayerRef::Global, "Be brief.", None)
            .await,
    );
    let thread = client
        .thread(&daemon.host, work.path(), HarnessKind::Codex, "first")
        .await;
    // The first turn carried the set: the message is the person's alone.
    assert_eq!(daemon.codex_prompts.get(), ["first"]);
    settle().await;
    saved(client.put(InstructionLayerRef::Global, "", None).await);
    daemon.stop().await;

    // Resumed with the channel: the emptied block is staged, and the first
    // turn is a compaction, which carries no set.
    let daemon = boot_staged(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.send(&thread, "/compact").await;
    assert_eq!(last(&daemon.codex_prompts), "/compact");
    settle().await;
    daemon.stop().await;

    // A Codex without the channel: X never left the conversation.
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.send(&thread, "next").await;
    let withdrawal = last(&daemon.codex_prompts);
    assert!(withdrawal.starts_with(UPDATE), "{withdrawal}");
    assert!(
        withdrawal.contains("<rein_instructions scope=\"global\"/>"),
        "{withdrawal}"
    );
    daemon.stop().await;
}

// ----- ADR-243: memory section, snapshot-off, compaction ---------------------

async fn memory_on(client: &mut Client) {
    client
        .request(ClientRequest::Memory {
            request: MemoryRequest::SetSettings {
                update: MemorySettingsUpdate {
                    enabled: Some(true),
                    ..MemorySettingsUpdate::default()
                },
            },
        })
        .await
        .expect("memory on");
}

/// Whether each Claude start so far asked for `--system-prompt-snapshot off`.
fn snapshot_asks(daemon: &TestDaemon) -> Vec<bool> {
    daemon
        .claude_mcp
        .get()
        .iter()
        .map(|start| start.env.contains_key(ENV_SYSTEM_PROMPT_SNAPSHOT_OFF))
        .collect()
}

#[tokio::test]
async fn turning_memory_on_sends_one_update_carrying_the_memory_section() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    let thread = client
        .thread(&daemon.host, work.path(), HarnessKind::ClaudeCode, "first")
        .await;
    let launched = daemon.claude_stable.get()[0].clone().unwrap();
    assert!(!launched.text.contains("## rein memory"));
    memory_on(&mut client).await;
    client.send(&thread, "second").await;
    let update = last(&daemon.claude_prompts);
    assert!(update.starts_with(UPDATE), "{update}");
    assert!(
        update.contains(rein_memory::prompt::MEMORY_SECTION.trim()),
        "{update}"
    );
    assert!(update.contains("</rein_core>\n</rein_instructions_update>"));
    client.send(&thread, "third").await;
    assert!(!last(&daemon.claude_prompts).contains(UPDATE));
    daemon.stop().await;
}

#[tokio::test]
async fn a_new_cli_resumes_on_the_current_block_and_asks_for_it_on_every_later_spawn() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let new_cli = |fake: FakeHarness| fake.with_snapshot_off_support(true);
    let daemon = boot_with(dir.path(), new_cli).await;
    let mut client = Client::connect(&daemon).await;
    saved(
        client
            .put(InstructionLayerRef::Global, "X rule.", None)
            .await,
    );
    let thread = client
        .thread(&daemon.host, work.path(), HarnessKind::ClaudeCode, "first")
        .await;
    assert_eq!(snapshot_asks(&daemon), [false], "a fresh start never asks");
    saved(
        client
            .put(InstructionLayerRef::Global, "Y rule.", None)
            .await,
    );
    daemon.stop().await;

    // Resumed with a changed block: the flag, and no update text.
    let daemon = boot_with(dir.path(), new_cli).await;
    let mut client = Client::connect(&daemon).await;
    client.send(&thread, "resumed").await;
    assert_eq!(snapshot_asks(&daemon), [true]);
    assert_eq!(last(&daemon.claude_prompts), "resumed");
    // The file is read once at launch: an edit now goes in-band.
    saved(
        client
            .put(InstructionLayerRef::Global, "Z rule.", None)
            .await,
    );
    client.send(&thread, "mid-process").await;
    let update = last(&daemon.claude_prompts);
    assert!(
        update.starts_with(UPDATE) && update.contains("Z rule."),
        "{update}"
    );
    daemon.stop().await;

    // Every later spawn of this conversation asks again, even with the
    // block unchanged since the last launch.
    let daemon = boot_with(dir.path(), new_cli).await;
    let mut client = Client::connect(&daemon).await;
    client.send(&thread, "again").await;
    assert_eq!(snapshot_asks(&daemon), [true]);
    assert_eq!(last(&daemon.claude_prompts), "again");
    daemon.stop().await;
}

/// DESIGN DL-62: a conversation started at X and resumed on a CLI too old
/// for snapshot-off with Y current runs on X, so it gets the update; after a
/// compaction its record is the launch block, Y, and the next spawn without
/// the flag needs nothing.
#[tokio::test]
async fn an_old_cli_runs_on_the_recorded_block_until_a_compaction_records_the_launch_block() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    saved(
        client
            .put(InstructionLayerRef::Global, "X rule.", None)
            .await,
    );
    let thread = client
        .thread(&daemon.host, work.path(), HarnessKind::ClaudeCode, "first")
        .await;
    saved(
        client
            .put(InstructionLayerRef::Global, "Y rule.", None)
            .await,
    );
    daemon.stop().await;

    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.send(&thread, "resumed").await;
    let update = last(&daemon.claude_prompts);
    assert!(
        update.starts_with(UPDATE) && update.contains("Y rule."),
        "{update}"
    );
    assert_eq!(snapshot_asks(&daemon), [true], "asked, but this CLI cannot");
    daemon.claude_injector.emit(HarnessEvent::ContextUsage {
        used_tokens: 1_000,
        window: Some(200_000),
        source: ContextSource::Compaction,
    });
    settle().await;
    client.send(&thread, "after compaction").await;
    assert_eq!(last(&daemon.claude_prompts), "after compaction");
    daemon.stop().await;

    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.send(&thread, "next spawn").await;
    assert_eq!(last(&daemon.claude_prompts), "next spawn");
    daemon.stop().await;
}

/// DESIGN DL-61: a compaction may drop the in-band block of a session
/// without a channel, so the next plain prompt carries the full block
/// again. A `/` command right after it carries nothing.
#[tokio::test]
async fn a_compaction_re_sends_the_in_band_block_on_the_next_plain_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    saved(
        client
            .put(InstructionLayerRef::Global, "Be brief.", None)
            .await,
    );
    let thread = client
        .thread(&daemon.host, work.path(), HarnessKind::Codex, "first")
        .await;
    assert!(last(&daemon.codex_prompts).starts_with(FALLBACK));
    client.send(&thread, "second").await;
    assert_eq!(last(&daemon.codex_prompts), "second");
    daemon.codex_injector.emit(HarnessEvent::ContextUsage {
        used_tokens: 1_000,
        window: Some(200_000),
        source: ContextSource::Compaction,
    });
    settle().await;
    client.send(&thread, "/status").await;
    assert_eq!(last(&daemon.codex_prompts), "/status");
    client.send(&thread, "third").await;
    let again = last(&daemon.codex_prompts);
    assert!(again.starts_with(UPDATE), "{again}");
    assert!(again.contains("Be brief.") && again.contains("<rein_core>"));
    client.send(&thread, "fourth").await;
    assert_eq!(last(&daemon.codex_prompts), "fourth");

    // rein's own fresh session (Start them fresh, the same path a full
    // context takes): a new conversation gets the block again too. Start
    // them fresh is answered while memory is off.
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
    assert!(fresh.contains("Be brief."));
    daemon.stop().await;
}

/// A steer goes into the running turn as the person wrote it: no bundle,
/// even right after a compaction left the in-band block stale and moved
/// the session key on. The next plain prompt carries both (DL-61).
#[tokio::test]
async fn a_steer_after_a_compaction_carries_nothing_and_the_next_plain_prompt_does() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let mut held = None;
    let mut steered = None;
    let daemon = boot_harnesses(
        dir.path(),
        |fake| fake,
        |fake| {
            let (fake, gate) = fake.with_later_completion_gate();
            let (fake, steers) = fake.with_steer_count();
            held = Some(gate);
            steered = Some(steers);
            fake
        },
    )
    .await;
    let (held, steered) = (held.unwrap(), steered.unwrap());
    let mut client = Client::connect(&daemon).await;
    saved(
        client
            .put(InstructionLayerRef::Global, "Be brief.", None)
            .await,
    );
    memory_on(&mut client).await;
    client
        .request(ClientRequest::Memory {
            request: MemoryRequest::Create {
                draft: MemoryDraft {
                    title: "Prefers tabs".into(),
                    body: String::new(),
                    kind: MemoryKind::Preference,
                    scope: MemoryScopeInput::Global,
                    local_only: false,
                    tags: Vec::new(),
                    pinned: false,
                },
            },
        })
        .await
        .expect("create memory");
    let thread = client
        .thread(&daemon.host, work.path(), HarnessKind::Codex, "first")
        .await;
    let first = last(&daemon.codex_prompts);
    assert!(
        first.starts_with(FALLBACK) && first.contains("Prefers tabs"),
        "{first}"
    );

    // A second turn runs (its completion is held).
    let second = client
        .request(ClientRequest::SendMessage {
            thread_id: thread.clone(),
            text: "second".into(),
            attachments: Vec::new(),
            steer: false,
            turn_id: None,
            client_message_id: None,
        })
        .await
        .expect("send");
    // A steer names the turn the person saw running; one without waits in
    // the queue instead.
    let ResponseBody::MessageAccepted {
        turn_id: running, ..
    } = second
    else {
        panic!("{second:?}");
    };
    let started = std::time::Instant::now();
    while daemon.codex_prompts.get().len() < 2 {
        assert!(started.elapsed() < WAIT, "the second prompt never went");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    daemon.codex_injector.emit(HarnessEvent::ContextUsage {
        used_tokens: 1_000,
        window: Some(200_000),
        source: ContextSource::Compaction,
    });
    settle().await;
    client
        .request(ClientRequest::SendMessage {
            thread_id: thread.clone(),
            text: "steered words".into(),
            attachments: Vec::new(),
            steer: true,
            turn_id: Some(running),
            client_message_id: None,
        })
        .await
        .expect("steer");
    tokio::time::timeout(WAIT, steered.wait_for(1))
        .await
        .expect("the steer reached the harness");
    assert_eq!(steered.texts(), ["steered words"]);
    held.release();
    client.wait_turn(&thread).await;

    client.send(&thread, "plain").await;
    let plain = last(&daemon.codex_prompts);
    assert!(
        plain.starts_with(UPDATE) && plain.contains("Be brief."),
        "{plain}"
    );
    assert!(plain.contains("<rein_memory tier=\"core\">"), "{plain}");
    assert!(plain.contains("Prefers tabs"));
    assert!(plain.ends_with("\n\nplain"));
    daemon.stop().await;
}

/// A native fork continues its source's Claude conversation, so it starts
/// with the source's record: it asks for snapshot-off, and on a CLI without
/// it the fork is told the layer it inherited is gone.
#[tokio::test]
async fn a_native_fork_inherits_the_conversations_record() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    saved(
        client
            .put(InstructionLayerRef::Global, "X rule.", None)
            .await,
    );
    let created = client
        .request(ClientRequest::CreateThread {
            host: daemon.host.clone(),
            harness: HarnessKind::ClaudeCode,
            agent_id: None,
            workspace_path: work.path().display().to_string(),
            model: "fake-model".into(),
            prompt: "first".into(),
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
    let ResponseBody::ThreadCreated {
        thread_id, turn_id, ..
    } = created
    else {
        panic!("{created:?}");
    };
    client.wait_turn(&thread_id).await;
    // Every layer cleared, memory off: nothing meaningful now.
    saved(client.put(InstructionLayerRef::Global, "", None).await);
    let fork = match client
        .request(ClientRequest::ForkThread {
            thread_id: thread_id.clone(),
            turn_id,
        })
        .await
        .expect("fork")
    {
        ResponseBody::ThreadForked { thread_id, .. } => thread_id,
        other => panic!("{other:?}"),
    };
    client.send(&fork, "carry on").await;
    assert_eq!(snapshot_asks(&daemon), [false, true], "the fork asks");
    let update = last(&daemon.claude_prompts);
    assert!(update.starts_with(UPDATE), "{update}");
    assert!(
        update.contains("<rein_instructions scope=\"global\"/>"),
        "{update}"
    );
    assert!(!update.contains("X rule."));
    daemon.stop().await;
}
