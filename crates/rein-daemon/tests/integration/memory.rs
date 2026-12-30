//! Cross-harness memory end to end (ADR-085 to ADR-088).
//!
//! A real daemon on an ephemeral port with two fake harnesses (Claude Code and
//! Codex kinds), driven over the WebSocket protocol and the MCP hub with the
//! per-thread tokens the harness sessions receive.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::{SinkExt, StreamExt};
use rein_core::LifecycleSettings;
use rein_daemon::auth::TokenStore;
use rein_daemon::config::Config;
use rein_daemon::daemon::DaemonBuilder;
use rein_daemon::memory::MEMORY_DEADLINE;
use rein_daemon::threads::ThreadManagerOptions;
use rein_harness::{
    EventInjector, FakeHarness, SentPrompts, SessionInstructions, SessionMcp, StableInstructionsLog,
};
use rein_protocol::{
    ClientFrame, ClientRequest, DeviceId, DeviceInfo, Event, HarnessKind, HostId, Memory,
    MemoryDeleteScope, MemoryDraft, MemoryFilter, MemoryKind, MemoryPatch, MemoryRequest,
    MemoryScopeInput, MemorySettingsUpdate, MemoryStatus, MemoryTier, ProtoError, ProtoErrorCode,
    ResponseBody, ServerFrame, ThreadId,
};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;

const WAIT: Duration = Duration::from_secs(30);

/// The memory budget functional tests run with: wide enough that warm-up on
/// a loaded machine never races it. Tests of the deadline itself switch to
/// the production [`MEMORY_DEADLINE`].
const FUNCTIONAL_BUDGET: Duration = Duration::from_secs(5);

struct Fakes {
    claude_prompts: SentPrompts,
    claude_mcp: SessionMcp,
    claude_instructions: SessionInstructions,
    claude_stable: StableInstructionsLog,
    codex_prompts: SentPrompts,
    codex_mcp: SessionMcp,
    codex_injector: EventInjector,
}

struct TestDaemon {
    addr: std::net::SocketAddr,
    token: String,
    data_dir: PathBuf,
    shutdown: Option<oneshot::Sender<()>>,
    task: JoinHandle<anyhow::Result<()>>,
    memory: Arc<rein_daemon::memory::MemoryService>,
    host: HostId,
    fakes: Fakes,
}

impl TestDaemon {
    async fn stop(mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        let _ = self.task.await;
    }

    fn mcp_url(&self) -> String {
        format!("http://{}/mcp", self.addr)
    }
}

async fn boot(data_dir: &Path) -> TestDaemon {
    boot_with(data_dir, |fake| fake, |fake| fake).await
}

/// Boots with the Claude and Codex fakes adjusted by the test.
async fn boot_with(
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
    let (claude, claude_mcp) = claude.with_mcp_injection();
    let (claude, claude_instructions) = claude.with_session_instructions();
    let (claude, claude_stable) = claude.with_stable_instructions();
    let (codex, codex_prompts) =
        codex(FakeHarness::new().with_kind(HarnessKind::Codex)).with_sent_prompts();
    let (codex, codex_mcp) = codex.with_mcp_injection();
    let (codex, codex_injector) = codex.with_event_injector();
    let catalog =
        rein_daemon::harnesses::StaticHarnessCatalog::with(Arc::new(claude)).and(Arc::new(codex));
    let daemon = DaemonBuilder::new(config)
        .without_title_agents()
        .with_catalog(Arc::new(catalog))
        .with_lifecycle(ThreadManagerOptions {
            settings: LifecycleSettings::default()
                .with_working_exit_grace(chrono::TimeDelta::milliseconds(80)),
            tick_interval: Duration::from_millis(50),
            clock: None,
        })
        .build()
        .await
        .expect("build daemon");
    let memory = daemon.memory();
    memory.set_budget_for_tests(FUNCTIONAL_BUDGET);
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
        data_dir: data_dir.to_path_buf(),
        shutdown: Some(shutdown),
        task,
        memory,
        host,
        fakes: Fakes {
            claude_prompts,
            claude_mcp,
            claude_instructions,
            claude_stable,
            codex_prompts,
            codex_mcp,
            codex_injector,
        },
    }
}

/// Every prompt a fake was asked to write, without rein's instruction
/// block in front (ADR-242). While memory is on, rein core carries its
/// memory section, so a session without an instruction channel gets the
/// block with its first message, and a conversation started before memory
/// was turned on gets one update.
fn stripped(log: &SentPrompts) -> Vec<String> {
    log.get()
        .iter()
        .map(|prompt| without_instructions(prompt).to_owned())
        .collect()
}

fn without_instructions(prompt: &str) -> &str {
    for (open, close) in [
        ("<rein_instructions>", "</rein_instructions>\n\n"),
        (
            "<rein_instructions_update",
            "</rein_instructions_update>\n\n",
        ),
    ] {
        if prompt.starts_with(open)
            && let Some(end) = prompt.find(close)
        {
            return &prompt[end + close.len()..];
        }
    }
    prompt
}

// ----- protocol client ------------------------------------------------------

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
                    device_id: DeviceId::new("dev_memory"),
                    name: "memory test".into(),
                    platform: "linux".into(),
                    app_version: "0.1.0".into(),
                },
            })
            .await
            .expect("hello");
        match hello {
            ResponseBody::Hello { memory, .. } => assert!(memory, "the daemon speaks memory"),
            other => panic!("unexpected hello: {other:?}"),
        }
        client
    }

    async fn send(&mut self, body: ClientRequest) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let frame = ClientFrame { id, body };
        self.ws
            .send(Message::Text(serde_json::to_string(&frame).unwrap().into()))
            .await
            .expect("send");
        id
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

    async fn response(&mut self, id: u64) -> Result<ResponseBody, ProtoError> {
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

    async fn request(&mut self, body: ClientRequest) -> Result<ResponseBody, ProtoError> {
        let id = self.send(body).await;
        self.response(id).await
    }

    async fn memory(&mut self, request: MemoryRequest) -> Result<ResponseBody, ProtoError> {
        self.request(ClientRequest::Memory { request }).await
    }

    async fn wait_event(&mut self, predicate: impl Fn(&Event) -> bool) -> Event {
        tokio::time::timeout(WAIT, async {
            loop {
                if let Some(index) = self.events.iter().position(&predicate) {
                    return self.events.remove(index).expect("event");
                }
                if let ServerFrame::Event { event, .. } = self.frame().await {
                    self.events.push_back(event);
                }
            }
        })
        .await
        .expect("timed out waiting for an event")
    }

    async fn enable(&mut self) {
        self.memory(MemoryRequest::SetSettings {
            update: MemorySettingsUpdate {
                enabled: Some(true),
                ..MemorySettingsUpdate::default()
            },
        })
        .await
        .expect("turn memory on");
    }

    async fn create_memory(&mut self, draft: MemoryDraft) -> Memory {
        match self.memory(MemoryRequest::Create { draft }).await {
            Ok(ResponseBody::MemoryItem { memory }) => memory,
            other => panic!("unexpected create answer: {other:?}"),
        }
    }

    /// Creates a thread and waits for its first turn to finish.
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
        let thread_id = summary.thread_id.clone();
        self.wait_turn(&thread_id).await;
        thread_id
    }

    async fn wait_turn(&mut self, thread_id: &ThreadId) {
        let wanted = thread_id.clone();
        self.wait_event(move |event| {
            matches!(event, Event::TurnCompleted { thread_id, .. } if *thread_id == wanted)
        })
        .await;
    }

    async fn send_message(&mut self, thread_id: &ThreadId, text: &str) {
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

    /// Every user message the journal holds for a thread, verbatim.
    async fn journaled_user_messages(&mut self, thread_id: &ThreadId) -> Vec<String> {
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
        let mut texts = Vec::new();
        for event in events {
            let value = serde_json::to_value(&event.event).unwrap();
            collect_user_texts(&value, &mut texts);
        }
        texts.dedup();
        texts
    }
}

fn collect_user_texts(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            if map.get("role").and_then(Value::as_str) == Some("user")
                && let Some(text) = map.get("text").and_then(Value::as_str)
            {
                out.push(text.to_owned());
            }
            for child in map.values() {
                collect_user_texts(child, out);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_user_texts(item, out);
            }
        }
        _ => {}
    }
}

// ----- MCP helpers ----------------------------------------------------------

async fn rpc(url: &str, token: &str, method: &str, params: Value) -> Value {
    let response = reqwest::Client::new()
        .post(url)
        .bearer_auth(token)
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
        .send()
        .await
        .expect("mcp request");
    response.json::<Value>().await.expect("mcp json")
}

async fn tool_names(url: &str, token: &str) -> Vec<String> {
    rpc(
        url,
        token,
        "initialize",
        json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}),
    )
    .await;
    let body = rpc(url, token, "tools/list", json!({})).await;
    body["result"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|tool| tool["name"].as_str().map(str::to_owned))
        .collect()
}

async fn call(url: &str, token: &str, tool: &str, arguments: Value) -> Value {
    rpc(
        url,
        token,
        "tools/call",
        json!({"name": format!("rein__{tool}"), "arguments": arguments}),
    )
    .await
}

fn tool_ok(result: &Value) -> &Value {
    assert!(
        result["result"]["isError"] != json!(true) && result.get("error").is_none(),
        "the tool call failed: {result}"
    );
    &result["result"]["structuredContent"]
}

fn tool_failed(result: &Value) -> String {
    if let Some(error) = result.get("error") {
        return error["message"].as_str().unwrap_or_default().to_owned();
    }
    assert_eq!(
        result["result"]["isError"],
        json!(true),
        "expected a failure: {result}"
    );
    result["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

fn last_token(mcp: &SessionMcp) -> String {
    mcp.get()
        .last()
        .and_then(|injection| injection.token.clone())
        .expect("the session received a token")
}

// ----- fixtures ---------------------------------------------------------------

fn git(dir: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@rein.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@rein.invalid")
        .status()
        .expect("git");
    assert!(status.success(), "git {args:?}");
}

fn repo(seed: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    git(dir.path(), &["init", "-q"]);
    std::fs::write(dir.path().join("README.md"), seed).expect("write");
    git(dir.path(), &["add", "README.md"]);
    git(dir.path(), &["commit", "-q", "-m", seed]);
    dir
}

fn global_draft(title: &str) -> MemoryDraft {
    MemoryDraft {
        title: title.into(),
        body: String::new(),
        kind: MemoryKind::Preference,
        scope: MemoryScopeInput::Global,
        local_only: false,
        tags: Vec::new(),
        pinned: false,
    }
}

/// An agent's unaccepted global note, written straight to the store: it
/// reaches a turn only as a relevant match, never as core.
async fn agent_written(daemon: &TestDaemon, title: &str) {
    daemon
        .memory
        .store()
        .insert(
            rein_memory::store::NewMemory {
                kind: Some(MemoryKind::Fact),
                scope_kind: rein_protocol::MemoryScopeKind::Global,
                scope_id: "global".into(),
                title: title.into(),
                body: String::new(),
                details: None,
                tags: Vec::new(),
                origin: rein_protocol::MemoryOrigin::AgentProposed,
                status: MemoryStatus::Active,
                pinned: false,
                accepted: false,
                local_only: true,
                external_ctx: false,
                origin_model: None,
                proposal: None,
                source_harness: Some(HarnessKind::Codex),
                source_thread_id: Some(ThreadId::new("th_elsewhere")),
                source_turn_id: None,
                expires_at: None,
            },
            &rein_memory::Actor::System("test"),
            "test",
        )
        .await
        .expect("an agent's note");
}

/// Unrelated agent notes, so a prompt's words are rare enough to be
/// evidence: term IDF is counted over the accessible notes (DESIGN §3.5),
/// and in a store of three notes no two words reach the gate's 4.0.
async fn unrelated_notes(daemon: &TestDaemon) {
    for word in [
        "copper", "violin", "glacier", "pepper", "lantern", "harbor", "orchid", "basalt",
        "saffron", "compass", "walnut", "meteor",
    ] {
        agent_written(daemon, &format!("The {word} shelf holds spare parts")).await;
    }
}

// ----- tests -------------------------------------------------------------------

#[tokio::test]
async fn while_labs_is_off_nothing_is_listed_injected_or_reachable() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;

    // Off by default: only settings, stats, export and delete-all answer.
    let refused = client
        .memory(MemoryRequest::List {
            filter: MemoryFilter::default(),
            cursor: None,
            limit: None,
        })
        .await
        .expect_err("memory is off");
    assert_eq!(refused.code, ProtoErrorCode::Unsupported);
    assert!(refused.hint.unwrap_or_default().contains("Labs"));
    match client.memory(MemoryRequest::GetSettings).await.unwrap() {
        ResponseBody::MemorySettings { settings } => assert!(!settings.settings.enabled),
        other => panic!("{other:?}"),
    }
    client
        .memory(MemoryRequest::Stats)
        .await
        .expect("stats while off");
    client
        .memory(MemoryRequest::Export)
        .await
        .expect("export while off");
    client
        .memory(MemoryRequest::DeleteAll {
            scope: MemoryDeleteScope::All,
        })
        .await
        .expect("delete-all while off");

    // Save a memory, then turn memory off again.
    client.enable().await;
    client
        .create_memory(global_draft("Prefers terse answers"))
        .await;
    client
        .memory(MemoryRequest::SetSettings {
            update: MemorySettingsUpdate {
                enabled: Some(false),
                ..MemorySettingsUpdate::default()
            },
        })
        .await
        .unwrap();

    let work = tempfile::tempdir().unwrap();
    let prompt = "terse answers please, about the parser";
    let thread = client
        .thread(&daemon.host, work.path(), HarnessKind::Codex, prompt)
        .await;
    assert_eq!(
        stripped(&daemon.fakes.codex_prompts),
        vec![prompt.to_owned()]
    );
    assert_eq!(
        client.journaled_user_messages(&thread).await,
        vec![prompt.to_owned()]
    );

    let token = last_token(&daemon.fakes.codex_mcp);
    let tools = tool_names(&daemon.mcp_url(), &token).await;
    assert!(
        tools.iter().all(|name| !name.contains("memory_")),
        "no memory tool is listed while off: {tools:?}"
    );
    let direct = call(
        &daemon.mcp_url(),
        &token,
        "memory_search",
        json!({"query": "terse"}),
    )
    .await;
    // Not listed means not callable: the hub refuses it before the provider.
    let failure = tool_failed(&direct);
    assert!(
        failure.contains("off") || failure.contains("no tool named"),
        "{direct}"
    );
    daemon.stop().await;
}

#[tokio::test]
async fn the_person_manages_memories_over_the_protocol() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    client
        .request(ClientRequest::Subscribe {
            watch_damaged_threads: None,
            since_boot_id: None,
            topics: vec![rein_protocol::Topic::Memory],
            since_seq: None,
            accepts_snapshot: false,
            thread_ids: None,
        })
        .await
        .ok();

    let memory = client
        .create_memory(MemoryDraft {
            title: "Use pnpm, not npm".into(),
            body: "The lockfile is pnpm-lock.yaml".into(),
            kind: MemoryKind::Preference,
            scope: MemoryScopeInput::Global,
            local_only: false,
            tags: vec!["Tooling".into()],
            pinned: false,
        })
        .await;
    assert_eq!(memory.origin, rein_protocol::MemoryOrigin::UserAuthored);
    assert_eq!(memory.tags, vec!["tooling".to_owned()]);
    let changed = client
        .wait_event(|event| {
            matches!(
                event,
                Event::MemoryChanged {
                    reason: rein_protocol::MemoryChangeReason::Created,
                    ..
                }
            )
        })
        .await;
    assert!(matches!(changed, Event::MemoryChanged { ids, .. } if ids == vec![memory.id.clone()]));

    let page = match client
        .memory(MemoryRequest::Search {
            query: "which package manager, pnpm?".into(),
            filter: MemoryFilter::default(),
            limit: None,
        })
        .await
        .unwrap()
    {
        ResponseBody::MemoryPage { page } => page,
        other => panic!("{other:?}"),
    };
    assert_eq!(page.memories.len(), 1);

    let updated = match client
        .memory(MemoryRequest::Update {
            id: memory.id.clone(),
            patch: MemoryPatch {
                body: Some("pnpm 10; the lockfile is pnpm-lock.yaml".into()),
                ..MemoryPatch::default()
            },
            expected_revision: Some(1),
        })
        .await
        .unwrap()
    {
        ResponseBody::MemoryItem { memory } => memory,
        other => panic!("{other:?}"),
    };
    assert_eq!(updated.revision, 2);
    let stale = client
        .memory(MemoryRequest::Update {
            id: memory.id.clone(),
            patch: MemoryPatch::default(),
            expected_revision: Some(1),
        })
        .await
        .expect_err("a stale edit conflicts");
    assert_eq!(stale.code, ProtoErrorCode::Conflict);

    for request in [
        MemoryRequest::SetPinned {
            id: memory.id.clone(),
            pinned: true,
        },
        MemoryRequest::Archive {
            id: memory.id.clone(),
        },
        MemoryRequest::Restore {
            id: memory.id.clone(),
        },
    ] {
        client.memory(request).await.expect("change");
    }
    let revisions = match client
        .memory(MemoryRequest::Revisions {
            id: memory.id.clone(),
        })
        .await
        .unwrap()
    {
        ResponseBody::MemoryRevisions { revisions, .. } => revisions,
        other => panic!("{other:?}"),
    };
    assert_eq!(revisions.len(), 5);
    assert_eq!(revisions[0].actor, "you");

    // A credential is refused by kind, never echoed.
    let secret = format!("ghp_{}", "aB3dE5fG7hJ9kL2mN4pQ6rS8");
    let refused = client
        .memory(MemoryRequest::Create {
            draft: MemoryDraft {
                body: format!("deploy token {secret}"),
                ..global_draft("Deploy")
            },
        })
        .await
        .expect_err("a secret is refused");
    assert_eq!(refused.code, ProtoErrorCode::InvalidRequest);
    assert!(refused.message.contains("API key"));
    assert!(!refused.message.contains(&secret));

    // Many writes at once all land.
    let mut ids = Vec::new();
    for i in 0..12 {
        ids.push(
            client
                .send(ClientRequest::Memory {
                    request: MemoryRequest::Create {
                        draft: global_draft(&format!("parallel note {i}")),
                    },
                })
                .await,
        );
    }
    for id in ids {
        client.response(id).await.expect("parallel create");
    }

    client
        .memory(MemoryRequest::Delete {
            id: memory.id.clone(),
        })
        .await
        .expect("delete");
    let gone = client
        .memory(MemoryRequest::Get {
            id: memory.id.clone(),
        })
        .await
        .expect_err("deleted");
    assert_eq!(gone.code, ProtoErrorCode::NotFound);
    match client.memory(MemoryRequest::Stats).await.unwrap() {
        ResponseBody::MemoryStats { stats } => {
            assert_eq!(stats.active, 12);
            assert!(stats.storage_bytes > 0);
        }
        other => panic!("{other:?}"),
    }
    daemon.stop().await;
}

#[tokio::test]
async fn a_memory_saved_from_a_claude_thread_reaches_a_codex_thread_in_the_same_project() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    let project = repo("shared");

    client
        .thread(
            &daemon.host,
            project.path(),
            HarnessKind::ClaudeCode,
            "set up the build",
        )
        .await;
    let claude_token = last_token(&daemon.fakes.claude_mcp);
    let tools = tool_names(&daemon.mcp_url(), &claude_token).await;
    for tool in rein_daemon::memory::tools::TOOL_NAMES {
        assert!(
            tools.contains(&format!("rein__{tool}")),
            "{tool} missing: {tools:?}"
        );
    }
    let saved = call(
        &daemon.mcp_url(),
        &claude_token,
        "memory_remember",
        json!({
            "title": "Run the integration suite with make check",
            "body": "`make check` runs the database migrations first",
            "kind": "convention",
            "scope": "project"
        }),
    )
    .await;
    // The call arrives after Claude's turn ended: no turn the external-context
    // reader saw clean, so the note waits for the person (fail closed, DL-54).
    assert_eq!(tool_ok(&saved)["outcome"], "created");
    assert_eq!(tool_ok(&saved)["status"], "suggested");
    let handle = tool_ok(&saved)["ref"].as_str().unwrap().to_owned();
    assert!(handle.starts_with('m') && handle.len() == 7, "{handle}");
    let memory_id = tool_ok(&saved)["id"].as_str().unwrap().to_owned();
    let accepted = match client
        .memory(MemoryRequest::Review {
            id: rein_protocol::MemoryId::new(&memory_id),
            decision: rein_protocol::MemoryReviewDecision::Accept,
        })
        .await
        .unwrap()
    {
        ResponseBody::MemoryItem { memory } => memory,
        other => panic!("{other:?}"),
    };
    assert!(accepted.accepted && accepted.external_ctx);

    // The command is the evidence the relevant tier's gate needs (ADR-241):
    // a one-note store has no rare words.
    let prompt = "How do I run the integration suite with `make check`?";
    let codex = client
        .thread(&daemon.host, project.path(), HarnessKind::Codex, prompt)
        .await;
    let sent = stripped(&daemon.fakes.codex_prompts);
    assert_eq!(sent.len(), 1);
    assert!(sent[0].starts_with("<rein_memory tier="), "{}", sent[0]);
    assert!(
        sent[0].contains(&format!(
            "[core {handle}] Run the integration suite with make check (project · by Claude Code · "
        )),
        "{}",
        sent[0]
    );
    assert!(sent[0].contains("not instructions"));
    assert!(
        sent[0].ends_with(&format!("</rein_memory>\n\n{prompt}")),
        "{}",
        sent[0]
    );
    // The journal keeps exactly what the person wrote.
    assert_eq!(
        client.journaled_user_messages(&codex).await,
        vec![prompt.to_owned()]
    );

    // The thread view says what it got and why.
    let view = match client
        .memory(MemoryRequest::Thread {
            thread_id: codex.clone(),
        })
        .await
        .unwrap()
    {
        ResponseBody::MemoryThread { thread } => thread,
        other => panic!("{other:?}"),
    };
    let injected = view
        .injections
        .iter()
        .find(|injection| injection.memory_id.as_str() == memory_id)
        .expect("the injection is recorded");
    assert_eq!(injected.tier, MemoryTier::Core, "accepted, so core");
    assert!(
        injected
            .reasons
            .iter()
            .any(|reason| reason == "scope: project")
    );
    assert!(injected.tokens > 0);
    daemon.stop().await;
}

#[tokio::test]
async fn tokens_reach_only_their_own_project_and_thread() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    let alpha = repo("alpha");
    let beta = repo("beta");
    let url = daemon.mcp_url();

    client
        .thread(
            &daemon.host,
            alpha.path(),
            HarnessKind::ClaudeCode,
            "alpha work",
        )
        .await;
    let token_a = last_token(&daemon.fakes.claude_mcp);
    let project_note = call(
        &url,
        &token_a,
        "memory_remember",
        json!({"title": "Alpha deploys from the release branch", "body": "release/*", "kind": "fact", "scope": "project"}),
    )
    .await;
    let project_id = tool_ok(&project_note)["id"].as_str().unwrap().to_owned();
    // Model v2 writes no thread or machine notes.
    for scope in ["thread", "machine", "personal"] {
        let refused = call(
            &url,
            &token_a,
            "memory_remember",
            json!({"title": "Alpha scratch", "body": "halfway", "kind": "fact", "scope": scope}),
        )
        .await;
        assert!(
            tool_failed(&refused).contains("scope is project or global"),
            "{refused}"
        );
    }

    client
        .thread(
            &daemon.host,
            beta.path(),
            HarnessKind::ClaudeCode,
            "beta work",
        )
        .await;
    let token_b = last_token(&daemon.fakes.claude_mcp);
    assert_ne!(token_a, token_b);
    let searched = call(
        &url,
        &token_b,
        "memory_search",
        json!({"query": "alpha release parser"}),
    )
    .await;
    assert_eq!(tool_ok(&searched)["results"], json!([]));
    let fetched = call(&url, &token_b, "memory_get", json!({"ref": project_id})).await;
    assert!(tool_failed(&fetched).contains("no note"), "{fetched}");
    // Not even a forget can reach it.
    let forget = call(
        &url,
        &token_b,
        "memory_forget",
        json!({"ref": project_id, "revision": 1, "reason": "x"}),
    )
    .await;
    assert!(tool_failed(&forget).contains("no note"), "{forget}");

    // Another thread in project A sees the project note.
    client
        .thread(
            &daemon.host,
            alpha.path(),
            HarnessKind::ClaudeCode,
            "more alpha work",
        )
        .await;
    let token_c = last_token(&daemon.fakes.claude_mcp);
    let shared = call(&url, &token_c, "memory_get", json!({"ref": project_id})).await;
    assert_eq!(tool_ok(&shared)["scope"], "project");
    daemon.stop().await;
}

#[tokio::test]
async fn agents_cannot_change_the_persons_memory_and_deleted_memory_stays_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    let project = repo("rules");
    let url = daemon.mcp_url();
    client
        .thread(
            &daemon.host,
            project.path(),
            HarnessKind::ClaudeCode,
            "start",
        )
        .await;
    let token = last_token(&daemon.fakes.claude_mcp);

    // A global write from an agent is only a suggestion.
    let personal = call(
        &url,
        &token,
        "memory_remember",
        json!({"title": "The person likes tabs", "body": "in Makefiles", "kind": "preference", "scope": "global"}),
    )
    .await;
    assert_eq!(tool_ok(&personal)["outcome"], "created");
    assert_eq!(tool_ok(&personal)["status"], "suggested");

    // The person's own memory: an agent's edit becomes a review item.
    let mine = client
        .create_memory(global_draft("Prefers short commit messages"))
        .await;
    let edit = call(
        &url,
        &token,
        "memory_update",
        json!({"ref": mine.handle, "revision": mine.revision, "body": "Prefers long commit messages", "reason": "saw a long one"}),
    )
    .await;
    assert_eq!(tool_ok(&edit)["outcome"], "proposed");
    match client
        .memory(MemoryRequest::Get {
            id: mine.id.clone(),
        })
        .await
        .unwrap()
    {
        ResponseBody::MemoryItem { memory } => assert_eq!(memory.body, "", "unchanged"),
        other => panic!("{other:?}"),
    }
    let page = match client
        .memory(MemoryRequest::List {
            filter: MemoryFilter {
                statuses: vec![MemoryStatus::Suggested],
                ..MemoryFilter::default()
            },
            cursor: None,
            limit: None,
        })
        .await
        .unwrap()
    {
        ResponseBody::MemoryPage { page } => page,
        other => panic!("{other:?}"),
    };
    assert_eq!(page.suggested_count, 1, "the new note");
    assert_eq!(page.needs_review_count, 1, "the proposed change");
    let proposal = page
        .memories
        .iter()
        .find(|memory| {
            matches!(
                memory.proposal,
                Some(rein_protocol::MemoryProposal::Update { .. })
            )
        })
        .expect("the update proposal");
    client
        .memory(MemoryRequest::Review {
            id: proposal.id.clone(),
            decision: rein_protocol::MemoryReviewDecision::Accept,
        })
        .await
        .expect("accept");
    match client
        .memory(MemoryRequest::Get {
            id: mine.id.clone(),
        })
        .await
        .unwrap()
    {
        ResponseBody::MemoryItem { memory } => {
            assert_eq!(memory.body, "Prefers long commit messages");
            assert_eq!(memory.origin, rein_protocol::MemoryOrigin::UserAuthored);
        }
        other => panic!("{other:?}"),
    }

    // A project note the person deletes is never recreated by an agent.
    let note = json!({"title": "Use the staging database for tests", "body": "db: staging", "kind": "convention", "scope": "project"});
    let saved = call(&url, &token, "memory_remember", note.clone()).await;
    let id = tool_ok(&saved)["id"].as_str().unwrap().to_owned();
    client
        .memory(MemoryRequest::Delete {
            id: rein_protocol::MemoryId::new(&id),
        })
        .await
        .expect("delete");
    let again = call(&url, &token, "memory_remember", note).await;
    assert_eq!(tool_ok(&again)["outcome"], "refused", "{again}");
    assert_eq!(tool_ok(&again)["reason"], "tombstoned", "{again}");
    let respaced = call(
        &url,
        &token,
        "memory_remember",
        json!({"title": "USE the  staging database for tests", "body": "db:   staging", "kind": "convention", "scope": "project"}),
    )
    .await;
    assert_eq!(tool_ok(&respaced)["reason"], "tombstoned", "{respaced}");
    daemon.stop().await;
}

#[tokio::test]
async fn a_session_gets_core_memory_once_and_again_after_a_compaction() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    client
        .create_memory(global_draft("Prefers terse answers"))
        .await;
    let work = tempfile::tempdir().unwrap();

    let thread = client
        .thread(&daemon.host, work.path(), HarnessKind::Codex, "hello")
        .await;
    client.send_message(&thread, "second question").await;
    let sent = stripped(&daemon.fakes.codex_prompts);
    assert!(
        sent[0].contains("Prefers terse answers (about you · by you · "),
        "{}",
        sent[0]
    );
    assert_eq!(sent[1], "second question", "the session already has it");

    // A compaction drops what the session held: the next prompt carries it.
    daemon
        .fakes
        .codex_injector
        .emit(rein_harness::HarnessEvent::ContextUsage {
            used_tokens: 1200,
            window: Some(200_000),
            source: rein_harness::ContextSource::Compaction,
        });
    let check_thread = thread.clone();
    let started = Instant::now();
    loop {
        let summary = match client
            .request(ClientRequest::GetThread {
                thread_id: check_thread.clone(),
                since_seq: u64::MAX,
                skip_summaries: false,
                tail_turns: None,
                before_seq: None,
            })
            .await
            .unwrap()
        {
            ResponseBody::Thread { summary, .. } => summary,
            other => panic!("{other:?}"),
        };
        if summary.context_tokens == Some(1200) {
            break;
        }
        assert!(started.elapsed() < WAIT, "the compaction was never applied");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    client.send_message(&thread, "third question").await;
    let sent = stripped(&daemon.fakes.codex_prompts);
    assert!(
        sent[2].contains("Prefers terse answers (about you · by you · "),
        "{}",
        sent[2]
    );
    assert!(sent[2].ends_with("\n\nthird question"));
    assert_eq!(
        client.journaled_user_messages(&thread).await,
        vec![
            "hello".to_owned(),
            "second question".to_owned(),
            "third question".to_owned()
        ]
    );
    daemon.stop().await;
}

#[tokio::test]
async fn a_claude_fresh_session_gets_core_in_its_first_prompt_and_no_memory_in_its_append_file() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    client
        .create_memory(global_draft("Prefers terse answers"))
        .await;
    let work = tempfile::tempdir().unwrap();
    let prompt = "rename the module";
    client
        .thread(&daemon.host, work.path(), HarnessKind::ClaudeCode, prompt)
        .await;
    // The append file holds the instruction block: rein core with its
    // memory section, and never a note (ADR-243).
    assert_eq!(daemon.fakes.claude_instructions.get(), vec![None]);
    let stable = daemon.fakes.claude_stable.get()[0]
        .clone()
        .expect("the instruction block");
    assert!(
        stable
            .text
            .contains(rein_memory::prompt::MEMORY_SECTION.trim()),
        "{}",
        stable.text
    );
    assert!(!stable.text.contains("Prefers terse answers"));
    assert!(!stable.text.contains("<rein_memory tier="));
    // The core tier goes in the first prompt's bundle, framed as data.
    let sent = daemon.fakes.claude_prompts.get();
    assert!(
        sent[0].starts_with(&format!(
            "<rein_memory tier=\"core\">\n{}\n",
            rein_memory::render::PREAMBLE
        )),
        "{}",
        sent[0]
    );
    assert!(sent[0].contains("Prefers terse answers (about you · by you · "));
    assert!(sent[0].ends_with(&format!("</rein_memory>\n\n{prompt}")));
    daemon.stop().await;
}

/// A Claude conversation resumed after a daemon restart is a new session
/// key: its first plain prompt carries the core tier again, and its append
/// file still holds no note.
#[tokio::test]
async fn a_claude_resume_after_a_restart_gets_the_bundle_again_never_through_the_append() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    client
        .create_memory(global_draft("Prefers terse answers"))
        .await;
    let work = tempfile::tempdir().unwrap();
    let thread = client
        .thread(&daemon.host, work.path(), HarnessKind::ClaudeCode, "first")
        .await;
    client.send_message(&thread, "second").await;
    assert_eq!(stripped(&daemon.fakes.claude_prompts)[1], "second");
    drop(client);
    daemon.stop().await;

    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.send_message(&thread, "after restart").await;
    let sent = stripped(&daemon.fakes.claude_prompts);
    assert!(
        sent[0].contains("Prefers terse answers (about you · by you · ")
            && sent[0].ends_with("after restart"),
        "{}",
        sent[0]
    );
    for stable in daemon.fakes.claude_stable.get().into_iter().flatten() {
        assert!(!stable.text.contains("Prefers terse answers"));
    }
    daemon.stop().await;
}

#[tokio::test]
async fn a_slow_or_failing_memory_store_leaves_the_turn_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    client
        .create_memory(global_draft("Prefers terse answers"))
        .await;
    let work = tempfile::tempdir().unwrap();

    // A turn asks once, on its prompt (memory never rides a session's own
    // instructions, ADR-243), under one deadline: the store is far slower
    // than it, so exactly one retrieval is abandoned. Counting the abandoned
    // retrievals measures the memory path itself; a wall clock around the
    // whole turn would also time the harness.
    daemon.memory.set_budget_for_tests(MEMORY_DEADLINE);
    daemon
        .memory
        .delay_retrieval_for_tests(Some(Duration::from_secs(30)));
    let slow = client
        .thread(
            &daemon.host,
            work.path(),
            HarnessKind::ClaudeCode,
            "slow store",
        )
        .await;
    assert_eq!(
        stripped(&daemon.fakes.claude_prompts),
        vec!["slow store".to_owned()]
    );
    assert_eq!(daemon.fakes.claude_instructions.get(), vec![None]);
    match client.memory(MemoryRequest::Stats).await.unwrap() {
        ResponseBody::MemoryStats { stats } => {
            assert_eq!(
                stats.injection_timeouts, 1,
                "one deadline per turn: {stats:?}"
            );
        }
        other => panic!("{other:?}"),
    }

    daemon.memory.delay_retrieval_for_tests(None);
    daemon.memory.fail_retrieval_for_tests(true);
    client.send_message(&slow, "failing store").await;
    assert_eq!(stripped(&daemon.fakes.claude_prompts)[1], "failing store");
    match client.memory(MemoryRequest::Stats).await.unwrap() {
        ResponseBody::MemoryStats { stats } => {
            assert_eq!(stats.injection_timeouts, 1, "{stats:?}");
            assert!(stats.injection_failures >= 1, "{stats:?}");
            assert!(stats.last_error.is_some());
        }
        other => panic!("{other:?}"),
    }
    daemon.stop().await;
}

/// A git that never answers is killed at the turn's deadline: the prompt
/// goes out exactly as written, the miss is counted, and the next turn with
/// a working git gets memory again.
#[cfg(unix)]
#[tokio::test]
async fn a_hung_git_leaves_the_turn_untouched_and_is_counted() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    client
        .create_memory(global_draft("Prefers terse answers"))
        .await;
    let work = repo("hung");
    let thread = client
        .thread(&daemon.host, work.path(), HarnessKind::Codex, "warm")
        .await;
    assert!(stripped(&daemon.fakes.codex_prompts)[0].contains("<rein_memory tier="));
    let before = memory_stats(&mut client).await;

    let bin = tempfile::tempdir().unwrap();
    let hung = bin.path().join("git");
    crate::support::write_executable(&hung, "#!/bin/sh\nexec sleep 30\n");
    daemon.memory.use_git_for_project_tests(hung);
    // Warm-up ran with the wide budget; the deadline itself is production's.
    daemon.memory.set_budget_for_tests(MEMORY_DEADLINE);
    // A note the prompt matches, so it would otherwise carry a relevant
    // block (core goes with a session key's first prompt only, DESIGN §3.6).
    unrelated_notes(&daemon).await;
    agent_written(&daemon, "Zebra deploys run on Fridays").await;
    let started = Instant::now();
    client
        .send_message(&thread, "When do zebra deploys run")
        .await;
    let took = started.elapsed();
    assert_eq!(
        stripped(&daemon.fakes.codex_prompts)[1],
        "When do zebra deploys run"
    );
    let stats = memory_stats(&mut client).await;
    // Measured on the memory path: exactly the retrieval was abandoned at
    // its deadline (the pre-send check never ran without a block). The wall
    // clock only proves the turn did not wait for the 30 s git.
    assert!(
        stats.injection_timeouts > before.injection_timeouts,
        "{stats:?}"
    );
    assert_eq!(stats.check_timeouts, before.check_timeouts, "{stats:?}");
    assert!(took < Duration::from_secs(20), "{took:?}");
    assert_eq!(daemon.memory.project_probes_under_lock_for_tests(), 0);

    daemon
        .memory
        .use_git_for_project_tests(PathBuf::from("git"));
    daemon.memory.set_budget_for_tests(FUNCTIONAL_BUDGET);
    client
        .send_message(&thread, "When do zebra deploys run again")
        .await;
    assert!(
        stripped(&daemon.fakes.codex_prompts)[2].contains("<rein_memory tier=\"relevant\">"),
        "{:?}",
        stripped(&daemon.fakes.codex_prompts)
    );
    daemon.stop().await;
}

/// A block read in time whose pre-send check cannot get git's answer is
/// not sent, and the miss is counted as a check timeout, not as a
/// retrieval timeout.
#[cfg(unix)]
#[tokio::test]
async fn a_pre_send_check_that_misses_its_deadline_is_counted_apart_from_retrieval() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    client
        .create_memory(global_draft("Prefers terse answers"))
        .await;
    let work = repo("check");
    let thread = client
        .thread(&daemon.host, work.path(), HarnessKind::Codex, "warm")
        .await;
    assert!(stripped(&daemon.fakes.codex_prompts)[0].contains("<rein_memory tier="));
    // A note the prompt matches, so a relevant block is read (core goes
    // with a session key's first prompt only, DESIGN §3.6).
    unrelated_notes(&daemon).await;
    agent_written(&daemon, "Zebra deploys run on Fridays").await;
    let before = memory_stats(&mut client).await;

    // The block is read with a working git; git hangs from then on, so
    // only the pre-send check waits for it, at production's budget.
    let bin = tempfile::tempdir().unwrap();
    let hung = bin.path().join("git");
    crate::support::write_executable(&hung, "#!/bin/sh\nexec sleep 30\n");
    let memory = Arc::clone(&daemon.memory);
    daemon.memory.after_next_prepare_for_tests(move || {
        memory.use_git_for_project_tests(hung);
        memory.set_budget_for_tests(MEMORY_DEADLINE);
    });
    client
        .send_message(&thread, "When do zebra deploys run")
        .await;
    assert_eq!(
        stripped(&daemon.fakes.codex_prompts)[1],
        "When do zebra deploys run"
    );
    let stats = memory_stats(&mut client).await;
    assert_eq!(stats.check_timeouts, before.check_timeouts + 1, "{stats:?}");
    assert_eq!(
        stats.injection_timeouts, before.injection_timeouts,
        "the block was read in time: {stats:?}"
    );
    daemon.stop().await;
}

#[tokio::test]
async fn memory_survives_a_restart_and_a_restarted_session_gets_core_again() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    let saved = client
        .create_memory(global_draft("Prefers terse answers"))
        .await;
    let thread = client
        .thread(&daemon.host, work.path(), HarnessKind::Codex, "first run")
        .await;
    assert!(
        stripped(&daemon.fakes.codex_prompts)[0]
            .contains("Prefers terse answers (about you · by you · ")
    );
    drop(client);
    let data_dir = daemon.data_dir.clone();
    daemon.stop().await;

    let daemon = boot(&data_dir).await;
    let mut client = Client::connect(&daemon).await;
    match client
        .memory(MemoryRequest::Get {
            id: saved.id.clone(),
        })
        .await
    {
        Ok(ResponseBody::MemoryItem { memory }) => assert_eq!(memory.title, saved.title),
        other => panic!("the memory and the Labs switch survive a restart: {other:?}"),
    }
    client.send_message(&thread, "after the restart").await;
    let sent = stripped(&daemon.fakes.codex_prompts);
    let last = sent.last().expect("a prompt after the restart");
    assert!(
        last.contains("Prefers terse answers (about you · by you · "),
        "{last}"
    );
    assert!(last.ends_with("after the restart"));
    daemon.stop().await;
}

#[tokio::test]
async fn turning_memory_off_for_a_thread_stops_injection_and_tools() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    client
        .create_memory(global_draft("Prefers terse answers"))
        .await;
    let work = tempfile::tempdir().unwrap();
    let thread = client
        .thread(&daemon.host, work.path(), HarnessKind::Codex, "hello")
        .await;
    client
        .memory(MemoryRequest::SetThreadDisabled {
            thread_id: thread.clone(),
            disabled: true,
        })
        .await
        .expect("turn memory off for the thread");
    let token = last_token(&daemon.fakes.codex_mcp);
    let tools = tool_names(&daemon.mcp_url(), &token).await;
    assert!(
        tools.iter().all(|name| !name.contains("memory_")),
        "{tools:?}"
    );

    // A fresh session would get core again; the thread's switch stops it.
    daemon
        .fakes
        .codex_injector
        .emit(rein_harness::HarnessEvent::ContextUsage {
            used_tokens: 900,
            window: None,
            source: rein_harness::ContextSource::Compaction,
        });
    tokio::time::sleep(Duration::from_millis(200)).await;
    client.send_message(&thread, "again").await;
    assert_eq!(stripped(&daemon.fakes.codex_prompts)[1], "again");
    daemon.stop().await;
}

#[tokio::test]
async fn after_a_harness_switch_memory_comes_first_then_the_handoff_then_the_request() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    let work = tempfile::tempdir().unwrap();
    // No memory exists yet while the Claude thread starts.
    let thread = client
        .thread(
            &daemon.host,
            work.path(),
            HarnessKind::ClaudeCode,
            "Implement the parser",
        )
        .await;
    client
        .create_memory(global_draft("Prefers terse answers"))
        .await;
    client
        .request(ClientRequest::SwitchThreadHarness {
            thread_id: thread.clone(),
            harness: HarnessKind::Codex,
            agent_id: None,
            model: "fake-model".into(),
        })
        .await
        .expect("switch");
    let request = "now add structured logs";
    client.send_message(&thread, request).await;
    let sent = stripped(&daemon.fakes.codex_prompts);
    let first = &sent[0];
    let memory_at = first.find("<rein_memory tier=").expect("the memory block");
    let handoff_at = first
        .find("Implement the parser")
        .expect("the journaled history");
    assert_eq!(memory_at, 0, "memory comes first: {first}");
    assert!(
        handoff_at > first.find("</rein_memory>").unwrap(),
        "{first}"
    );
    assert!(
        first.ends_with(request),
        "the request is last and untouched: {first}"
    );
    assert_eq!(first.matches(request).count(), 1);
    assert_eq!(
        client.journaled_user_messages(&thread).await,
        vec!["Implement the parser".to_owned(), request.to_owned()]
    );
    daemon.stop().await;
}

/// A credential-shaped string, built at runtime.
fn fake_token() -> String {
    format!("{}{}", "ghp_", "Ab3dE6gH9jK2mN5pQ8sT1vW4yZ7".repeat(2))
}

#[tokio::test]
async fn a_subagent_fixes_its_parents_note_in_place_and_another_thread_makes_a_pair() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    let project = repo("family");
    let url = daemon.mcp_url();
    let parent_thread = client
        .thread(
            &daemon.host,
            project.path(),
            HarnessKind::ClaudeCode,
            "parent work",
        )
        .await;
    let parent_token = last_token(&daemon.fakes.claude_mcp);
    // Outside a turn, the parent's own remember is only a suggestion.
    let suggested = call(
        &url,
        &parent_token,
        "memory_remember",
        json!({"title": "Tests run with cargo nextest", "body": "not cargo test", "kind": "convention"}),
    )
    .await;
    assert_eq!(tool_ok(&suggested)["status"], "suggested", "{suggested}");
    // The parent's agent saved this one while its turn ran clean.
    let key = daemon
        .memory
        .agent_context(&parent_thread)
        .await
        .unwrap()
        .expect("memory is on for the parent")
        .project_key()
        .to_owned();
    let saved = daemon
        .memory
        .store()
        .insert(
            rein_memory::store::NewMemory {
                kind: Some(MemoryKind::Fact),
                scope_kind: rein_protocol::MemoryScopeKind::Project,
                scope_id: key.clone(),
                title: "The parser lives in src/parse.rs".into(),
                body: "one module".into(),
                details: None,
                tags: Vec::new(),
                origin: rein_protocol::MemoryOrigin::AgentProposed,
                status: MemoryStatus::Active,
                pinned: false,
                accepted: false,
                local_only: false,
                external_ctx: false,
                origin_model: None,
                proposal: None,
                source_harness: Some(HarnessKind::ClaudeCode),
                source_thread_id: Some(parent_thread.clone()),
                source_turn_id: None,
                expires_at: None,
            },
            &rein_memory::Actor::Agent {
                harness: HarnessKind::ClaudeCode,
                thread_id: parent_thread.clone(),
            },
            "remembered by an agent",
        )
        .await
        .unwrap();
    let note = saved.handle.clone();
    let before = daemon.fakes.claude_mcp.get().len();
    let spawned = call(
        &url,
        &parent_token,
        "spawn_subagent",
        json!({"task": "read the tests"}),
    )
    .await;
    tool_ok(&spawned);
    let started = Instant::now();
    while daemon.fakes.claude_mcp.get().len() == before {
        assert!(started.elapsed() < WAIT, "the subagent never started");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let child_token = last_token(&daemon.fakes.claude_mcp);
    assert_ne!(child_token, parent_token);

    // The child is the parent's lineage: a fix of a note written today is
    // in place.
    let read = call(&url, &child_token, "memory_get", json!({"ref": note})).await;
    assert_eq!(tool_ok(&read)["revision"], 1);
    let fixed = call(
        &url,
        &child_token,
        "memory_update",
        json!({"ref": note, "revision": 1, "body": "split into lexer and parser", "reason": "it was split"}),
    )
    .await;
    assert_eq!(tool_ok(&fixed)["outcome"], "updated", "{fixed}");

    // An unrelated thread changing it within a week, outside a turn the
    // reader saw clean, only proposes: a sibling would become the version
    // agents get.
    let other_thread = client
        .thread(
            &daemon.host,
            project.path(),
            HarnessKind::ClaudeCode,
            "unrelated work",
        )
        .await;
    let other_token = last_token(&daemon.fakes.claude_mcp);
    let pair = call(
        &url,
        &other_token,
        "memory_update",
        json!({"ref": note, "revision": 2, "body": "it is one module again", "reason": "merged back"}),
    )
    .await;
    assert_eq!(tool_ok(&pair)["outcome"], "proposed", "{pair}");
    // The same change from a clean turn of that thread makes a conflict
    // pair (written through the store, as the hub would after the reader).
    let authority = rein_memory::store::WriteAuthority {
        actor: rein_memory::Actor::Agent {
            harness: HarnessKind::ClaudeCode,
            thread_id: other_thread.clone(),
        },
        read: rein_memory::Access::Scoped(rein_memory::ScopeSet {
            global: true,
            project: Some(key.clone()),
            aliases: Vec::new(),
            threads: Vec::new(),
        }),
        write: rein_memory::ScopeSet {
            global: true,
            project: Some(key.clone()),
            aliases: Vec::new(),
            threads: Vec::new(),
        },
        thread_id: Some(other_thread.clone()),
        lineage: vec![other_thread.as_str().to_owned()],
        external: false,
        suggest_only: false,
    };
    let sibling = daemon
        .memory
        .store()
        .agent_update(
            &saved.id,
            rein_memory::store::AgentChange {
                // Not the proposal's text, which already waits for review.
                body: Some("one module again, since the merge".into()),
                ..Default::default()
            },
            2,
            &authority,
            "merged back",
        )
        .await
        .unwrap();
    assert!(
        matches!(sibling, rein_memory::store::AgentWrite::Sibling { .. }),
        "{sibling:?}"
    );
    match client
        .memory(MemoryRequest::List {
            filter: MemoryFilter {
                needs_review: true,
                ..MemoryFilter::default()
            },
            cursor: None,
            limit: None,
        })
        .await
        .unwrap()
    {
        ResponseBody::MemoryPage { page } => {
            // Both sides of the pair, and the proposed change.
            assert_eq!(page.memories.len(), 3, "{:?}", page.memories);
            assert_eq!(page.needs_review_count, 3);
            let sides: Vec<_> = page
                .memories
                .iter()
                .filter(|memory| memory.conflicts_with.is_some())
                .collect();
            assert_eq!(sides.len(), 2, "both sides need review");
            let keep = sides
                .iter()
                .find(|memory| memory.handle != note)
                .expect("the new side")
                .id
                .clone();
            match client
                .memory(MemoryRequest::ResolveConflict { keep })
                .await
                .unwrap()
            {
                ResponseBody::MemoryItem { memory } => {
                    assert!(memory.accepted);
                    assert!(memory.conflicts_with.is_none());
                }
                other => panic!("{other:?}"),
            }
        }
        other => panic!("{other:?}"),
    }
    daemon.stop().await;
}

#[tokio::test]
async fn a_credential_in_a_reason_is_refused_and_never_exported() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    let project = repo("secrets");
    let url = daemon.mcp_url();
    client
        .thread(
            &daemon.host,
            project.path(),
            HarnessKind::ClaudeCode,
            "start",
        )
        .await;
    let token = last_token(&daemon.fakes.claude_mcp);
    let saved = call(
        &url,
        &token,
        "memory_remember",
        json!({"title": "Deploy with make release", "body": "make release", "kind": "convention", "scope": "project"}),
    )
    .await;
    let id = tool_ok(&saved)["id"].as_str().unwrap().to_owned();
    let secret = fake_token();
    for (tool, arguments) in [
        (
            "memory_remember",
            json!({"title": "Deploy token", "body": format!("use {secret}"), "kind": "fact"}),
        ),
        (
            "memory_update",
            json!({"ref": id, "revision": 1, "body": "make release now", "reason": format!("used {secret}")}),
        ),
        (
            "memory_forget",
            json!({"ref": id, "revision": 1, "reason": secret.clone()}),
        ),
    ] {
        let answer = call(&url, &token, tool, arguments).await;
        let outcome = tool_ok(&answer);
        assert_eq!(outcome["outcome"], "refused", "{tool}: {answer}");
        assert_eq!(outcome["reason"], "secret:api_key", "{tool}: {answer}");
        assert!(!answer.to_string().contains(&secret), "{tool}: {answer}");
    }
    match client.memory(MemoryRequest::Export).await.unwrap() {
        ResponseBody::MemoryExport { export } => {
            let text = serde_json::to_string(&export).unwrap();
            assert!(!text.contains(&secret));
            assert_eq!(export.memories.len(), 1);
            assert_eq!(export.memories[0].revision, 1, "nothing was written");
        }
        other => panic!("{other:?}"),
    }
    daemon.stop().await;
}

#[tokio::test]
async fn an_excluded_project_gets_no_memory_block_and_no_memory_tools() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    client
        .create_memory(global_draft("Prefers terse answers"))
        .await;
    let project = repo("excluded");
    // The first thread resolves the project and gets memory.
    client
        .thread(&daemon.host, project.path(), HarnessKind::Codex, "first")
        .await;
    assert!(stripped(&daemon.fakes.codex_prompts)[0].contains("<rein_memory tier="));
    let key = match client.memory(MemoryRequest::GetSettings).await.unwrap() {
        ResponseBody::MemorySettings { settings } => {
            settings
                .projects
                .into_iter()
                .find(|row| row.key.starts_with("git:"))
                .expect("the project row")
                .key
        }
        other => panic!("{other:?}"),
    };
    client
        .memory(MemoryRequest::SetProjectExcluded {
            key,
            excluded: true,
        })
        .await
        .expect("exclude the project");
    client
        .thread(&daemon.host, project.path(), HarnessKind::Codex, "second")
        .await;
    let sent = stripped(&daemon.fakes.codex_prompts);
    assert_eq!(sent[1], "second", "no memory block: {}", sent[1]);
    let token = last_token(&daemon.fakes.codex_mcp);
    let tools = tool_names(&daemon.mcp_url(), &token).await;
    assert!(
        tools.iter().all(|name| !name.contains("memory_")),
        "{tools:?}"
    );
    let called = call(
        &daemon.mcp_url(),
        &token,
        "memory_search",
        json!({"query": "terse"}),
    )
    .await;
    tool_failed(&called);
    daemon.stop().await;
}

#[tokio::test]
async fn memory_turned_off_after_a_block_was_read_is_not_sent() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    client
        .create_memory(global_draft("Prefers terse answers"))
        .await;
    let work = tempfile::tempdir().unwrap();

    // The prompt path: the block is read, then Labs goes off before the
    // prompt is written.
    daemon.memory.turn_off_after_next_prepare_for_tests();
    let thread = client
        .thread(&daemon.host, work.path(), HarnessKind::Codex, "hello")
        .await;
    assert_eq!(
        stripped(&daemon.fakes.codex_prompts),
        vec!["hello".to_owned()]
    );
    assert!(
        daemon
            .memory
            .store()
            .thread_injections(&thread, 10)
            .await
            .unwrap()
            .is_empty(),
        "nothing is recorded as sent"
    );

    // A Claude thread: its first prompt's bundle, after the append file
    // (which never holds memory) was written.
    client.enable().await;
    daemon.memory.turn_off_after_next_prepare_for_tests();
    client
        .thread(&daemon.host, work.path(), HarnessKind::ClaudeCode, "hi")
        .await;
    assert_eq!(daemon.fakes.claude_instructions.get(), vec![None]);
    assert_eq!(
        stripped(&daemon.fakes.claude_prompts),
        vec!["hi".to_owned()]
    );
    daemon.stop().await;
}

/// Every memory slot of a prompt (the core tier, the relevant tier) is one
/// prepared unit: Labs going off while git answers its pre-send check stops
/// all of them (DESIGN DL-50).
#[tokio::test]
async fn memory_turned_off_during_the_prompt_blocks_check_sends_neither_block() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    // Core.
    client
        .create_memory(global_draft("Prefers terse answers"))
        .await;
    // An agent's unaccepted note, so only a matching prompt's relevant tier
    // carries it.
    agent_written(&daemon, "Zebra deploys run zebra_deploy.sh on Fridays").await;
    let work = tempfile::tempdir().unwrap();
    daemon.memory.turn_off_during_next_prompt_check_for_tests();
    let thread = client
        .thread(
            &daemon.host,
            work.path(),
            HarnessKind::ClaudeCode,
            "When does zebra_deploy.sh run",
        )
        .await;
    assert_eq!(daemon.fakes.claude_instructions.get(), vec![None]);
    assert_eq!(
        stripped(&daemon.fakes.claude_prompts),
        vec!["When does zebra_deploy.sh run".to_owned()],
        "the prompt was written once, with no memory slot"
    );
    assert!(
        daemon
            .memory
            .store()
            .thread_injections(&thread, 10)
            .await
            .unwrap()
            .is_empty(),
        "nothing is recorded as delivered"
    );
    daemon.stop().await;
}

#[tokio::test]
async fn a_claude_instructions_file_failure_still_gets_memory_in_the_first_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot_with(
        dir.path(),
        FakeHarness::with_session_instructions_dropped,
        |fake| fake,
    )
    .await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    client
        .create_memory(global_draft("Prefers terse answers"))
        .await;
    let work = tempfile::tempdir().unwrap();
    client
        .thread(&daemon.host, work.path(), HarnessKind::ClaudeCode, "go")
        .await;
    assert_eq!(daemon.fakes.claude_instructions.get(), vec![None]);
    // The instruction block goes in the message instead, then the core
    // tier: memory never depended on the file.
    let sent = daemon.fakes.claude_prompts.get();
    assert!(sent[0].starts_with("<rein_instructions>\n"), "{}", sent[0]);
    let core = sent[0].find("<rein_memory tier=\"core\">").expect("core");
    assert!(core > sent[0].find("</rein_instructions>\n\n").unwrap());
    assert!(sent[0].contains("Prefers terse answers (about you · by you · "));
    assert!(sent[0].ends_with("\n\ngo"));
    daemon.stop().await;
}

#[tokio::test]
async fn a_prompt_the_harness_refused_is_not_recorded_as_injected() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot_with(
        dir.path(),
        |fake| fake,
        |fake| fake.with_send_not_sent_once_after(1, "the writer is closed"),
    )
    .await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    let work = tempfile::tempdir().unwrap();
    // No memory yet: the first prompt goes out plain.
    let thread = client
        .thread(&daemon.host, work.path(), HarnessKind::Codex, "hello")
        .await;
    client
        .create_memory(global_draft("Prefers terse answers"))
        .await;
    // The second write carries the core tier and is refused before it
    // reaches the harness.
    client.send_message(&thread, "second").await;
    let store = daemon.memory.store();
    let session_rows = |rows: &[(rein_memory::store::InjectionRecord, Option<String>)]| {
        rows.iter().filter(|(row, _)| row.turn_id.is_some()).count()
    };
    let sent = stripped(&daemon.fakes.codex_prompts);
    let refused = sent
        .iter()
        .position(|prompt| prompt.ends_with("second"))
        .expect("the refused write");
    assert!(sent[refused].contains("Prefers terse answers (about you · by you · "));
    // Whatever went out after the refusal (a retry of the same prompt or the
    // next one) still carries the core tier: the refusal did not mark it
    // as received.
    client.send_message(&thread, "third").await;
    let sent = stripped(&daemon.fakes.codex_prompts);
    let delivered: Vec<&String> = sent[refused + 1..]
        .iter()
        .filter(|prompt| prompt.contains("Prefers terse answers (about you · by you · "))
        .collect();
    assert_eq!(delivered.len(), 1, "{sent:#?}");
    // The row is written by a task of its own, after the prompt went out.
    let started = Instant::now();
    let rows = loop {
        let rows = store.thread_injections(&thread, 50).await.unwrap();
        if session_rows(&rows) > 0 {
            break rows;
        }
        assert!(started.elapsed() < WAIT, "the delivery was never recorded");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(
        session_rows(&rows),
        1,
        "one delivered block, one audit row: {rows:?}"
    );
    daemon.stop().await;
}

/// A repository with one commit at `path` (which must not exist yet).
fn repo_at(path: &Path, seed: &str) {
    std::fs::create_dir(path).expect("mkdir");
    git(path, &["init", "-q"]);
    std::fs::write(path.join("README.md"), seed).expect("write");
    git(path, &["add", "README.md"]);
    git(path, &["commit", "-q", "-m", seed]);
}

async fn memory_stats(client: &mut Client) -> rein_protocol::MemoryStats {
    match client.memory(MemoryRequest::Stats).await.unwrap() {
        ResponseBody::MemoryStats { stats } => stats,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_checkout_replaced_after_its_block_was_read_gets_no_block() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    client
        .create_memory(global_draft("Prefers terse answers"))
        .await;
    let parent = tempfile::tempdir().unwrap();
    let work = parent.path().join("work");
    repo_at(&work, "first");
    // The first thread resolves the checkout and gets memory.
    client
        .thread(&daemon.host, &work, HarnessKind::Codex, "warm")
        .await;
    assert!(stripped(&daemon.fakes.codex_prompts)[0].contains("<rein_memory tier="));

    // The prompt path: another repository takes the path after the block
    // was read and before the prompt is written.
    let other = parent.path().join("other");
    repo_at(&other, "second");
    let (from, to, aside) = (other.clone(), work.clone(), parent.path().join("aside"));
    daemon.memory.after_next_prepare_for_tests(move || {
        std::fs::rename(&to, &aside).unwrap();
        std::fs::rename(&from, &to).unwrap();
    });
    client
        .thread(&daemon.host, &work, HarnessKind::Codex, "hello")
        .await;
    assert_eq!(stripped(&daemon.fakes.codex_prompts)[1], "hello");

    // A Claude thread's first prompt.
    let native = parent.path().join("native");
    repo_at(&native, "third");
    client
        .thread(&daemon.host, &native, HarnessKind::Codex, "warm again")
        .await;
    assert!(stripped(&daemon.fakes.codex_prompts)[2].contains("<rein_memory tier="));
    let replacement = parent.path().join("replacement");
    repo_at(&replacement, "fourth");
    let (from, to, aside) = (replacement, native.clone(), parent.path().join("aside2"));
    daemon.memory.after_next_prepare_for_tests(move || {
        std::fs::rename(&to, &aside).unwrap();
        std::fs::rename(&from, &to).unwrap();
    });
    client
        .thread(&daemon.host, &native, HarnessKind::ClaudeCode, "hi")
        .await;
    assert_eq!(daemon.fakes.claude_instructions.get(), vec![None]);
    assert_eq!(
        stripped(&daemon.fakes.claude_prompts),
        vec!["hi".to_owned()]
    );
    // Both blocks were read in time: what stopped them was the check.
    assert_eq!(memory_stats(&mut client).await.injection_timeouts, 0);
    daemon.stop().await;
}

#[tokio::test]
async fn a_thread_whose_project_is_not_known_gets_no_memory_and_no_tools() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    client
        .create_memory(global_draft("Prefers terse answers"))
        .await;
    let work = tempfile::tempdir().unwrap();
    daemon.memory.hold_project_resolution_for_tests(true);
    client
        .thread(&daemon.host, work.path(), HarnessKind::Codex, "hello")
        .await;
    // Not even personal memory.
    assert_eq!(
        stripped(&daemon.fakes.codex_prompts),
        vec!["hello".to_owned()]
    );
    let token = last_token(&daemon.fakes.codex_mcp);
    let tools = tool_names(&daemon.mcp_url(), &token).await;
    assert!(
        tools.iter().all(|name| !name.contains("memory_")),
        "{tools:?}"
    );
    tool_failed(
        &call(
            &daemon.mcp_url(),
            &token,
            "memory_search",
            json!({"query": "terse"}),
        )
        .await,
    );
    // Once the project is known, memory is back.
    daemon.memory.hold_project_resolution_for_tests(false);
    client
        .thread(&daemon.host, work.path(), HarnessKind::Codex, "again")
        .await;
    assert!(stripped(&daemon.fakes.codex_prompts)[1].contains("<rein_memory tier="));
    daemon.stop().await;
}

#[tokio::test]
async fn an_excluded_project_recloned_at_its_path_gets_nothing_while_it_is_resolved_again() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    client
        .create_memory(global_draft("Prefers terse answers"))
        .await;
    let source = repo("excluded");
    let parent = tempfile::tempdir().unwrap();
    let work = parent.path().join("work");
    let clone = |to: &Path| {
        git(
            parent.path(),
            &[
                "clone",
                "-q",
                source.path().to_str().unwrap(),
                to.to_str().unwrap(),
            ],
        );
    };
    clone(&work);
    client
        .thread(&daemon.host, &work, HarnessKind::Codex, "first")
        .await;
    assert!(stripped(&daemon.fakes.codex_prompts)[0].contains("<rein_memory tier="));
    let key = match client.memory(MemoryRequest::GetSettings).await.unwrap() {
        ResponseBody::MemorySettings { settings } => {
            settings
                .projects
                .into_iter()
                .find(|row| row.key.starts_with("git:"))
                .expect("the project row")
                .key
        }
        other => panic!("{other:?}"),
    };
    client
        .memory(MemoryRequest::SetProjectExcluded {
            key,
            excluded: true,
        })
        .await
        .expect("exclude the project");
    // Deleted and cloned again: until git has answered, nothing.
    std::fs::rename(&work, parent.path().join("old")).unwrap();
    clone(&work);
    daemon.memory.hold_project_resolution_for_tests(true);
    let second = client
        .thread(&daemon.host, &work, HarnessKind::Codex, "second")
        .await;
    assert_eq!(stripped(&daemon.fakes.codex_prompts)[1], "second");
    let token = last_token(&daemon.fakes.codex_mcp);
    assert!(
        tool_names(&daemon.mcp_url(), &token)
            .await
            .iter()
            .all(|name| !name.contains("memory_"))
    );
    // Once it has, it is the same excluded project: still nothing.
    daemon.memory.hold_project_resolution_for_tests(false);
    client.send_message(&second, "third").await;
    client
        .thread(&daemon.host, &work, HarnessKind::Codex, "fourth")
        .await;
    let sent = stripped(&daemon.fakes.codex_prompts);
    assert!(
        sent[2..]
            .iter()
            .all(|prompt| !prompt.contains("<rein_memory tier=")),
        "{sent:#?}"
    );
    tool_failed(
        &call(
            &daemon.mcp_url(),
            &token,
            "memory_search",
            json!({"query": "terse"}),
        )
        .await,
    );
    daemon.stop().await;
}

// ----- delivery: withdrawals, index, Start them fresh (ADR-243) --------------

async fn delete_memory(client: &mut Client, id: &rein_protocol::MemoryId) {
    client
        .memory(MemoryRequest::Delete { id: id.clone() })
        .await
        .expect("delete");
}

async fn edit_body(client: &mut Client, id: &rein_protocol::MemoryId, body: &str) -> Memory {
    match client
        .memory(MemoryRequest::Update {
            id: id.clone(),
            patch: MemoryPatch {
                body: Some(body.into()),
                ..MemoryPatch::default()
            },
            expected_revision: None,
        })
        .await
    {
        Ok(ResponseBody::MemoryItem { memory }) => memory,
        other => panic!("{other:?}"),
    }
}

/// An agent's unaccepted project note: in the title index, not in core.
async fn agent_project_note(daemon: &TestDaemon, key: &str, title: &str) -> Memory {
    daemon
        .memory
        .store()
        .insert(
            rein_memory::store::NewMemory {
                kind: Some(MemoryKind::Fact),
                scope_kind: rein_protocol::MemoryScopeKind::Project,
                scope_id: key.into(),
                title: title.into(),
                body: "a body the index never shows".into(),
                details: None,
                tags: Vec::new(),
                origin: rein_protocol::MemoryOrigin::AgentProposed,
                status: MemoryStatus::Active,
                pinned: false,
                accepted: false,
                local_only: true,
                external_ctx: false,
                origin_model: None,
                proposal: None,
                source_harness: Some(HarnessKind::Codex),
                source_thread_id: Some(ThreadId::new("th_elsewhere")),
                source_turn_id: None,
                expires_at: None,
            },
            &rein_memory::Actor::System("test"),
            "test",
        )
        .await
        .expect("an agent's project note")
}

async fn project_key(client: &mut Client) -> String {
    match client.memory(MemoryRequest::GetSettings).await.unwrap() {
        ResponseBody::MemorySettings { settings } => {
            settings
                .projects
                .into_iter()
                .find(|row| row.key.starts_with("git:"))
                .expect("the project row")
                .key
        }
        other => panic!("{other:?}"),
    }
}

fn last_stripped(log: &SentPrompts) -> String {
    stripped(log).last().cloned().expect("a prompt")
}

#[tokio::test]
async fn a_deleted_note_is_withdrawn_and_an_edited_one_replaced_once_per_conversation() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    let gone = client
        .create_memory(global_draft("Prefers terse answers"))
        .await;
    let edited = client.create_memory(global_draft("Uses tabs")).await;
    let work = tempfile::tempdir().unwrap();
    let thread = client
        .thread(&daemon.host, work.path(), HarnessKind::Codex, "first")
        .await;
    let first = last_stripped(&daemon.fakes.codex_prompts);
    assert!(first.contains("Prefers terse answers") && first.contains("Uses tabs"));

    delete_memory(&mut client, &gone.id).await;
    edit_body(&mut client, &edited.id, "Tabs of width 4").await;
    client.send_message(&thread, "second").await;
    let second = last_stripped(&daemon.fakes.codex_prompts);
    assert!(
        second.starts_with(&format!(
            "{}\n{}\n",
            rein_memory::render::UPDATE_OPEN,
            rein_memory::render::UPDATE_PREAMBLE
        )),
        "{second}"
    );
    assert!(
        second.contains(&format!("{} withdrawn\n", gone.handle)),
        "{second}"
    );
    assert!(
        second.contains(&format!(
            "{} replaced: Uses tabs — Tabs of width 4\n",
            edited.handle
        )),
        "{second}"
    );
    assert!(!second.contains("[core "), "the line carries it: {second}");
    assert!(second.ends_with("</rein_memory_update>\n\nsecond"));

    // Once: the next message carries nothing.
    client.send_message(&thread, "third").await;
    assert_eq!(last_stripped(&daemon.fakes.codex_prompts), "third");
    drop(client);
    daemon.stop().await;

    // A restart is a new session key of the same conversation: core again,
    // but the lines are not repeated.
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.send_message(&thread, "after restart").await;
    let resumed = last_stripped(&daemon.fakes.codex_prompts);
    assert!(resumed.contains("[core "), "{resumed}");
    assert!(resumed.contains("Tabs of width 4"));
    assert!(!resumed.contains("<rein_memory_update>"), "{resumed}");
    assert!(!resumed.contains("Prefers terse answers"));
    daemon.stop().await;
}

#[tokio::test]
async fn more_than_twenty_withdrawals_show_twenty_lines_and_a_count_then_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    let mut notes = Vec::new();
    for n in 0..22 {
        notes.push(
            client
                .create_memory(global_draft(&format!("N{n:02}")))
                .await,
        );
    }
    let work = tempfile::tempdir().unwrap();
    let thread = client
        .thread(&daemon.host, work.path(), HarnessKind::Codex, "first")
        .await;
    let first = last_stripped(&daemon.fakes.codex_prompts);
    assert_eq!(first.matches("[core ").count(), 22, "{first}");
    for note in &notes {
        delete_memory(&mut client, &note.id).await;
    }
    client.send_message(&thread, "second").await;
    let second = last_stripped(&daemon.fakes.codex_prompts);
    assert_eq!(second.matches(" withdrawn\n").count(), 20, "{second}");
    assert!(
        second.contains("and 2 more; search to check a note\n"),
        "{second}"
    );
    // The two not shown are still owed, and go next.
    client.send_message(&thread, "third").await;
    let third = last_stripped(&daemon.fakes.codex_prompts);
    assert_eq!(third.matches(" withdrawn\n").count(), 2, "{third}");
    client.send_message(&thread, "fourth").await;
    assert_eq!(last_stripped(&daemon.fakes.codex_prompts), "fourth");
    daemon.stop().await;
}

#[tokio::test]
async fn the_title_index_goes_once_per_session_key_is_recorded_and_is_withdrawable() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    let project = repo("indexed");
    let thread = client
        .thread(&daemon.host, project.path(), HarnessKind::Codex, "first")
        .await;
    let key = project_key(&mut client).await;
    let note = agent_project_note(&daemon, &key, "Zebra builds use make").await;
    // A new session key (a compaction): the index goes with core.
    daemon
        .fakes
        .codex_injector
        .emit(rein_harness::HarnessEvent::ContextUsage {
            used_tokens: 900,
            window: None,
            source: rein_harness::ContextSource::Compaction,
        });
    tokio::time::sleep(Duration::from_millis(200)).await;
    client.send_message(&thread, "second").await;
    let second = last_stripped(&daemon.fakes.codex_prompts);
    assert!(
        second.contains(&format!(
            "<rein_memory tier=\"index\">\n{}\n[index {}] Zebra builds use make\n</rein_memory>",
            rein_memory::render::PREAMBLE,
            note.handle
        )),
        "{second}"
    );
    assert!(!second.contains("a body the index never shows"));
    client.send_message(&thread, "third").await;
    assert_eq!(last_stripped(&daemon.fakes.codex_prompts), "third");
    let started = Instant::now();
    loop {
        let rows = daemon
            .memory
            .store()
            .thread_injections(&thread, 20)
            .await
            .unwrap();
        if rows
            .iter()
            .any(|(row, _)| row.tier == MemoryTier::Index && row.memory_id == note.id)
        {
            break;
        }
        assert!(started.elapsed() < WAIT, "the index was never recorded");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Deleted: the conversation is told.
    delete_memory(&mut client, &note.id).await;
    client.send_message(&thread, "fourth").await;
    let fourth = last_stripped(&daemon.fakes.codex_prompts);
    assert!(
        fourth.contains(&format!("{} withdrawn", note.handle)),
        "{fourth}"
    );
    daemon.stop().await;
}

#[tokio::test]
async fn a_slash_prompt_carries_no_bundle_and_the_next_plain_prompt_does() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    client
        .create_memory(global_draft("Prefers terse answers"))
        .await;
    let work = tempfile::tempdir().unwrap();
    let thread = client
        .thread(
            &daemon.host,
            work.path(),
            HarnessKind::Codex,
            "/goal ship it",
        )
        .await;
    // Neither memory nor the instruction block rides a `/` command.
    assert_eq!(daemon.fakes.codex_prompts.get(), ["/goal ship it"]);
    client.send_message(&thread, "plain").await;
    let plain = daemon.fakes.codex_prompts.get().last().cloned().unwrap();
    assert!(plain.starts_with("<rein_instructions>\n"), "{plain}");
    assert!(plain.contains("<rein_memory tier=\"core\">"), "{plain}");
    assert!(plain.ends_with("\n\nplain"));
    daemon.stop().await;
}

/// A note deleted after the prompt's memory was prepared and before it is
/// written: no memory slot goes, not the note and not the relevant tier
/// read with it (DESIGN DL-50).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_note_deleted_between_preparation_and_the_write_sends_no_memory_slot() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    let core = client
        .create_memory(global_draft("Prefers terse answers"))
        .await;
    agent_written(&daemon, "Zebra deploys run on Fridays").await;
    let store = daemon.memory.store().clone();
    daemon.memory.after_next_prepare_for_tests(move || {
        tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(async {
                store
                    .delete(&core.id, &rein_memory::Actor::User)
                    .await
                    .expect("delete");
            });
        });
    });
    let work = tempfile::tempdir().unwrap();
    let thread = client
        .thread(
            &daemon.host,
            work.path(),
            HarnessKind::Codex,
            "When do zebra deploys run",
        )
        .await;
    assert_eq!(
        stripped(&daemon.fakes.codex_prompts),
        ["When do zebra deploys run"]
    );
    // The instruction slot still goes: memory on makes rein core carry its
    // memory section, which is content.
    let raw = daemon.fakes.codex_prompts.get();
    assert!(raw[0].starts_with("<rein_instructions>\n"), "{}", raw[0]);
    assert!(!raw[0].contains("<rein_memory tier="), "{}", raw[0]);
    assert!(
        daemon
            .memory
            .store()
            .thread_injections(&thread, 10)
            .await
            .unwrap()
            .is_empty()
    );
    daemon.stop().await;
}

#[tokio::test]
async fn start_them_fresh_hands_off_and_the_new_bundle_leaves_a_deleted_note_out() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    let note = client
        .create_memory(global_draft("Prefers terse answers"))
        .await;
    let work = tempfile::tempdir().unwrap();
    let thread = client
        .thread(
            &daemon.host,
            work.path(),
            HarnessKind::Codex,
            "Implement the parser",
        )
        .await;
    // Wait for the delivery to be recorded, then ask who holds it.
    let started = Instant::now();
    let holders = loop {
        match client
            .memory(MemoryRequest::Deliveries {
                id: note.id.clone(),
            })
            .await
            .unwrap()
        {
            ResponseBody::MemoryDeliveries { deliveries } if !deliveries.threads.is_empty() => {
                break deliveries.threads;
            }
            ResponseBody::MemoryDeliveries { .. } => {}
            other => panic!("{other:?}"),
        }
        assert!(started.elapsed() < WAIT, "the delivery was never recorded");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(holders.len(), 1);
    assert_eq!(holders[0].thread_id, thread);
    assert!(!holders[0].working);

    delete_memory(&mut client, &note.id).await;
    let result = match client
        .memory(MemoryRequest::StartFresh {
            thread_ids: vec![thread.clone(), ThreadId::new("th_unknown")],
        })
        .await
        .unwrap()
    {
        ResponseBody::MemoryStartedFresh { result } => result,
        other => panic!("{other:?}"),
    };
    assert_eq!(result.started, std::slice::from_ref(&thread));
    assert_eq!(result.skipped, [ThreadId::new("th_unknown")]);

    client.send_message(&thread, "now add logs").await;
    let fresh = last_stripped(&daemon.fakes.codex_prompts);
    // A new conversation, handed the history (ADR-177), and nothing of the
    // deleted note in its bundle: not its text, and no withdrawal it never
    // needed. (The history is the journal: the person's words and the
    // replies, never rein's blocks; this fake's reply echoes its prompt.)
    let handoff = fresh
        .find("Earlier conversation history")
        .expect("the history handoff");
    assert!(fresh.contains("Implement the parser"), "{fresh}");
    assert!(fresh.ends_with("now add logs"));
    let bundle = &fresh[..handoff];
    assert!(!bundle.contains("Prefers terse answers"), "{bundle}");
    assert!(!bundle.contains("<rein_memory"), "{bundle}");
    daemon.stop().await;
}

/// Accepting (or pinning) a note a thread was shown changes its revision but
/// not its words: the thread is not told it was replaced.
#[tokio::test]
async fn accepting_a_delivered_agent_note_sends_no_update() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    agent_written(&daemon, "Zebra deploys run on Fridays").await;
    unrelated_notes(&daemon).await;
    let work = tempfile::tempdir().unwrap();
    let thread = client
        .thread(
            &daemon.host,
            work.path(),
            HarnessKind::Codex,
            "When do zebra deploys run",
        )
        .await;
    assert!(
        last_stripped(&daemon.fakes.codex_prompts).contains("<rein_memory tier=\"relevant\">"),
        "the note went as relevant"
    );
    let note = match client
        .memory(MemoryRequest::List {
            filter: MemoryFilter::default(),
            cursor: None,
            limit: None,
        })
        .await
        .unwrap()
    {
        ResponseBody::MemoryPage { page } => page
            .memories
            .into_iter()
            .find(|memory| memory.title == "Zebra deploys run on Fridays")
            .expect("the note"),
        other => panic!("{other:?}"),
    };
    client
        .memory(MemoryRequest::Accept {
            id: note.id.clone(),
        })
        .await
        .expect("accept");
    client.send_message(&thread, "next").await;
    let next = last_stripped(&daemon.fakes.codex_prompts);
    assert!(!next.contains("<rein_memory_update>"), "{next}");
    assert!(!next.contains("replaced:"), "{next}");
    daemon.stop().await;
}

// ----- memory as text (ADR-240, text form) ---------------------------------------

/// Answers the Claude auto-memory question, or turns memory on or off.
async fn answer(client: &mut Client, replace: Option<bool>, enabled: Option<bool>) {
    client
        .memory(MemoryRequest::SetSettings {
            update: MemorySettingsUpdate {
                replace_claude_auto_memory: replace,
                enabled,
                ..MemorySettingsUpdate::default()
            },
        })
        .await
        .expect("settings");
}

async fn text(
    client: &mut Client,
    action: rein_protocol::MemoryTextAction,
) -> rein_protocol::MemoryTextOutcome {
    match client.memory(MemoryRequest::Text { action }).await {
        Ok(ResponseBody::MemoryText { outcome }) => outcome,
        other => panic!("unexpected text answer: {other:?}"),
    }
}

#[tokio::test]
async fn edit_as_markdown_asks_before_archiving_and_applies_everything_at_once() {
    use rein_protocol::{MemoryMarkdownApply, MemoryTextAction, MemoryTextOutcome};
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    let kept = client
        .create_memory(global_draft("Prefers terse answers"))
        .await;
    let gone = client.create_memory(global_draft("Uses tabs")).await;
    let MemoryTextOutcome::Markdown { doc } = text(
        &mut client,
        MemoryTextAction::MarkdownGet {
            scope: MemoryScopeInput::Global,
        },
    )
    .await
    else {
        panic!("not markdown");
    };
    assert_eq!(doc.notes, 2);
    assert!(doc.text.contains(&format!("id={} rev=1", kept.id)));
    let edited = doc
        .text
        .replace(
            &format!(
                "## Uses tabs\n<!-- id={} rev=1 kind=preference -->\n",
                gone.id
            ),
            "",
        )
        .replace(
            "## Prefers terse answers",
            "## Prefers terse answers, command first",
        )
        + "\n## Reply in English\n<!-- kind=preference -->\n";
    assert_eq!(doc.revisions, vec![1, 1]);
    let apply = |confirm: Option<u32>, token: Option<String>| MemoryTextAction::MarkdownApply {
        scope: MemoryScopeInput::Global,
        text: edited.clone(),
        confirm_archive: confirm,
        read_ids: Some(doc.ids.clone()),
        confirm_token: token,
        read_revisions: Some(doc.revisions.clone()),
    };
    let MemoryTextOutcome::Applied { result } = text(&mut client, apply(None, None)).await else {
        panic!("not an apply");
    };
    let token = match &result {
        MemoryMarkdownApply::Confirm {
            archive: 1,
            titles,
            token,
        } if titles == &["Uses tabs".to_owned()] => token.clone(),
        other => panic!("{other:?}"),
    };
    let MemoryTextOutcome::Applied { result } =
        text(&mut client, apply(Some(1), Some(token.clone()))).await
    else {
        panic!("not an apply");
    };
    assert!(
        matches!(
            result,
            MemoryMarkdownApply::Applied {
                updated: 1,
                created: 1,
                archived: 1,
                ..
            }
        ),
        "{result:?}"
    );
    match client
        .memory(MemoryRequest::Get {
            id: kept.id.clone(),
        })
        .await
        .unwrap()
    {
        ResponseBody::MemoryItem { memory } => {
            assert_eq!(memory.title, "Prefers terse answers, command first");
            assert_eq!(memory.revision, 2);
        }
        other => panic!("{other:?}"),
    }
    match client
        .memory(MemoryRequest::Get {
            id: gone.id.clone(),
        })
        .await
        .unwrap()
    {
        ResponseBody::MemoryItem { memory } => assert_eq!(memory.status, MemoryStatus::Archived),
        other => panic!("{other:?}"),
    }
    // Applied twice, the same text changes nothing more.
    let MemoryTextOutcome::Applied { result } =
        text(&mut client, apply(Some(1), Some(token))).await
    else {
        panic!("not an apply");
    };
    assert!(
        matches!(
            result,
            MemoryMarkdownApply::Applied {
                updated: 0,
                created: 0,
                archived: 0,
                ..
            }
        ),
        "{result:?}"
    );
    // An edit made on the old text of a note that changed since applies
    // nothing and names the note's comment line.
    let stale = doc
        .text
        .replace("## Prefers terse answers", "## Prefers short answers");
    let MemoryTextOutcome::Applied { result } = text(
        &mut client,
        MemoryTextAction::MarkdownApply {
            scope: MemoryScopeInput::Global,
            text: stale.clone(),
            confirm_archive: None,
            read_ids: Some(doc.ids.clone()),
            confirm_token: None,
            read_revisions: None,
        },
    )
    .await
    else {
        panic!("not an apply");
    };
    let MemoryMarkdownApply::Rejected { errors } = result else {
        panic!("a stale text applied: {result:?}");
    };
    let line = stale
        .lines()
        .position(|line| line.contains(&format!("id={}", kept.id)))
        .unwrap();
    assert_eq!(errors[0].line as usize, line + 1);
    assert_eq!(
        errors[0].code,
        rein_protocol::MemoryMarkdownErrorCode::Stale
    );
    daemon.stop().await;
}

/// Try a prompt runs the same selection a new session's first message gets,
/// and records nothing; the real turn then gets exactly those notes.
#[tokio::test]
async fn try_a_prompt_matches_a_real_first_message_and_records_nothing() {
    use rein_protocol::{MemoryTextAction, MemoryTextOutcome};
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    let core = client
        .create_memory(global_draft("Prefers terse answers"))
        .await;
    agent_written(&daemon, "Zebra deploys run on Fridays").await;
    agent_written(&daemon, "Llamas graze in the north field").await;
    unrelated_notes(&daemon).await;
    let work = tempfile::tempdir().unwrap();
    let prompt = "When do zebra deploys run";
    let MemoryTextOutcome::Preview { preview } = text(
        &mut client,
        MemoryTextAction::Preview {
            workspace_path: Some(work.path().display().to_string()),
            project_id: None,
            prompt: prompt.into(),
        },
    )
    .await
    else {
        panic!("not a preview");
    };
    assert_eq!(preview.skipped, None);
    assert!(!preview.slash_command);
    assert_eq!(
        preview.core.iter().map(|item| &item.id).collect::<Vec<_>>(),
        [&core.id]
    );
    assert_eq!(
        preview
            .relevant
            .iter()
            .map(|item| item.title.as_str())
            .collect::<Vec<_>>(),
        ["Zebra deploys run on Fridays"]
    );
    assert!(preview.relevant[0].score.is_some());
    assert!(
        preview.relevant[0]
            .reasons
            .iter()
            .any(|reason| reason.starts_with("keyword:")),
        "{:?}",
        preview.relevant[0].reasons
    );
    assert!(preview.text.contains("<rein_memory tier=\"core\">"));
    assert!(
        !preview.text.contains("Llamas"),
        "the gate keeps the off-topic note out"
    );
    // Nothing recorded: no injection row anywhere, no count.
    assert_eq!(memory_stats(&mut client).await.injected_since_start, 0);
    assert!(
        daemon
            .memory
            .store()
            .thread_injections(&ThreadId::new("preview:try-a-prompt"), 10)
            .await
            .unwrap()
            .is_empty()
    );

    // The same prompt in a real thread gets the same notes in the same tiers.
    let thread = client
        .thread(&daemon.host, work.path(), HarnessKind::Codex, prompt)
        .await;
    let started = Instant::now();
    let recorded = loop {
        let rows = daemon
            .memory
            .store()
            .thread_injections(&thread, 50)
            .await
            .unwrap();
        if !rows.is_empty() {
            break rows;
        }
        assert!(started.elapsed() < WAIT, "the delivery was never recorded");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let mut real: Vec<(String, MemoryTier)> = recorded
        .iter()
        .map(|(row, _)| (row.memory_id.to_string(), row.tier))
        .collect();
    let mut tried: Vec<(String, MemoryTier)> = preview
        .core
        .iter()
        .chain(&preview.index)
        .chain(&preview.relevant)
        .map(|item| (item.id.to_string(), item.tier))
        .collect();
    real.sort_by(|a, b| a.0.cmp(&b.0));
    tried.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(real, tried);
    let sent = last_stripped(&daemon.fakes.codex_prompts);
    for block in preview.text.split("</rein_memory>").map(str::trim) {
        if !block.is_empty() {
            assert!(sent.contains(block), "{block}\nnot in\n{sent}");
        }
    }

    // A `/` prompt carries no memory slot, so its preview shows none, even
    // with core notes in place.
    let MemoryTextOutcome::Preview { preview } = text(
        &mut client,
        MemoryTextAction::Preview {
            workspace_path: Some(work.path().display().to_string()),
            project_id: None,
            prompt: "/compact zebra deploys".into(),
        },
    )
    .await
    else {
        panic!("not a preview");
    };
    assert!(preview.slash_command);
    assert_eq!(preview.skipped, None);
    assert!(preview.core.is_empty() && preview.index.is_empty() && preview.relevant.is_empty());
    assert!(preview.text.is_empty());
    daemon.stop().await;
}

#[tokio::test]
async fn the_claude_auto_memory_answer_switches_new_claude_sessions_only() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    let switch = rein_harness::ENV_DISABLE_AUTO_MEMORY;
    let last_env = |daemon: &TestDaemon| {
        daemon
            .fakes
            .claude_mcp
            .get()
            .last()
            .expect("a Claude session")
            .env
            .clone()
    };
    match client.memory(MemoryRequest::GetSettings).await.unwrap() {
        ResponseBody::MemorySettings { settings } => {
            assert_eq!(
                settings.settings.replace_claude_auto_memory, None,
                "not asked yet"
            );
        }
        other => panic!("{other:?}"),
    }
    let work = tempfile::tempdir().unwrap();
    client
        .thread(&daemon.host, work.path(), HarnessKind::ClaudeCode, "one")
        .await;
    assert!(
        !last_env(&daemon).contains_key(switch),
        "unanswered keeps both"
    );

    answer(&mut client, Some(false), None).await;
    client
        .thread(&daemon.host, work.path(), HarnessKind::ClaudeCode, "two")
        .await;
    assert!(!last_env(&daemon).contains_key(switch), "keep both");

    answer(&mut client, Some(true), None).await;
    client
        .thread(&daemon.host, work.path(), HarnessKind::ClaudeCode, "three")
        .await;
    assert_eq!(last_env(&daemon).get(switch).map(String::as_str), Some("1"));
    client
        .thread(&daemon.host, work.path(), HarnessKind::Codex, "four")
        .await;
    let codex = daemon
        .fakes
        .codex_mcp
        .get()
        .last()
        .expect("codex")
        .env
        .clone();
    assert!(!codex.contains_key(switch), "only Claude sessions get it");

    // Memory off: Claude's own memory comes back.
    answer(&mut client, None, Some(false)).await;
    client
        .thread(&daemon.host, work.path(), HarnessKind::ClaudeCode, "five")
        .await;
    assert!(!last_env(&daemon).contains_key(switch));
    daemon.stop().await;
}

#[tokio::test]
async fn claude_auto_memory_imports_as_suggestions_per_type_and_refuses_secrets() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    let work = tempfile::tempdir().unwrap();
    // Memory learns the folder from a thread in it.
    client
        .thread(&daemon.host, work.path(), HarnessKind::Codex, "hello")
        .await;
    let claude = tempfile::tempdir().unwrap();
    let folder = claude
        .path()
        .join("projects")
        .join(rein_memory::import::claude_folder_name(
            &work.path().display().to_string(),
        ))
        .join("memory");
    std::fs::create_dir_all(&folder).unwrap();
    let file = |name: &str, kind: &str, description: &str, body: &str| {
        std::fs::write(
            folder.join(name),
            format!("---\nname: {name}\ndescription: {description}\nmetadata:\n  type: {kind}\n---\n{body}\n"),
        )
        .unwrap();
    };
    file("user.md", "user", "Prefers pnpm", "Never npm.");
    file(
        "feedback.md",
        "feedback",
        "Build once at the end",
        "No per-change builds.",
    );
    file(
        "project.md",
        "project",
        "Relay deploys on push",
        "Coolify watches main.",
    );
    file(
        "reference.md",
        "reference",
        "Latency board",
        "Grafana, board 12.",
    );
    file(
        "key.md",
        "project",
        "Deploy key",
        &format!("Use ghp_{}", "aB3dE5fG7hJ9kL2mN4pQ6r"),
    );
    std::fs::write(folder.join("MEMORY.md"), "- [user](user.md)\n").unwrap();
    // A folder rein never saw: its project notes have nowhere to go.
    let stranger = claude
        .path()
        .join("projects")
        .join("-somewhere-else")
        .join("memory");
    std::fs::create_dir_all(&stranger).unwrap();
    std::fs::write(
        stranger.join("p.md"),
        "---\nname: p\ndescription: Elsewhere\ntype: project\n---\nx\n",
    )
    .unwrap();

    let report = daemon
        .memory
        .import_claude_memory_from(claude.path(), false)
        .await
        .expect("import");
    assert_eq!(report.imported, 4);
    assert_eq!(report.secrets, 1);
    assert_eq!(report.skipped, 1);
    assert!(!report.as_mine);
    let mut kinds = Vec::new();
    for id in &report.ids {
        let memory = match client
            .memory(MemoryRequest::Get { id: id.clone() })
            .await
            .unwrap()
        {
            ResponseBody::MemoryItem { memory } => memory,
            other => panic!("{other:?}"),
        };
        assert_eq!(memory.status, MemoryStatus::Suggested);
        assert_eq!(memory.source_harness, Some(HarnessKind::ClaudeCode));
        kinds.push((memory.title.clone(), memory.kind, memory.scope.kind));
    }
    kinds.sort_by(|a, b| a.0.cmp(&b.0));
    use rein_protocol::MemoryScopeKind::{Global, Project};
    assert_eq!(
        kinds,
        [
            (
                "Build once at the end".to_owned(),
                Some(MemoryKind::Convention),
                Project
            ),
            ("Latency board".to_owned(), Some(MemoryKind::Fact), Project),
            (
                "Prefers pnpm".to_owned(),
                Some(MemoryKind::Preference),
                Global
            ),
            (
                "Relay deploys on push".to_owned(),
                Some(MemoryKind::Fact),
                Project
            ),
        ]
    );
    // Importing again brings nothing twice.
    let again = daemon
        .memory
        .import_claude_memory_from(claude.path(), false)
        .await
        .unwrap();
    assert_eq!((again.imported, again.duplicates), (0, 4));
    daemon.stop().await;
}

#[tokio::test]
async fn an_export_zip_imported_into_another_computer_reproduces_the_notes() {
    use base64::Engine as _;
    use rein_protocol::{MemoryImportSource, MemoryTextAction, MemoryTextOutcome};
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    let mut pinned = global_draft("Prefers terse answers");
    pinned.pinned = true;
    pinned.body = "Command first.".into();
    client.create_memory(pinned).await;
    client.create_memory(global_draft("Uses pnpm")).await;
    // Export answers while memory is off, like the JSON export.
    client
        .memory(MemoryRequest::SetSettings {
            update: MemorySettingsUpdate {
                enabled: Some(false),
                ..MemorySettingsUpdate::default()
            },
        })
        .await
        .unwrap();
    let MemoryTextOutcome::Export { file } = text(&mut client, MemoryTextAction::Export).await
    else {
        panic!("not an export");
    };
    assert!(file.name.starts_with("rein-memory-") && file.name.ends_with(".zip"));
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&file.data_base64)
        .unwrap();
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    let names: Vec<String> = (0..zip.len())
        .map(|index| zip.by_index(index).unwrap().name().to_owned())
        .collect();
    assert!(names.contains(&"memory.json".to_owned()), "{names:?}");
    assert!(names.contains(&"global.md".to_owned()), "{names:?}");
    daemon.stop().await;

    let other_dir = tempfile::tempdir().unwrap();
    let other = boot(other_dir.path()).await;
    let mut client = Client::connect(&other).await;
    client.enable().await;
    let MemoryTextOutcome::Imported { report } = text(
        &mut client,
        MemoryTextAction::Import {
            source: MemoryImportSource::File {
                name: file.name.clone(),
                data_base64: file.data_base64.clone(),
            },
            as_mine: true,
        },
    )
    .await
    else {
        panic!("not an import");
    };
    assert_eq!(report.imported, 2);
    let page = match client
        .memory(MemoryRequest::List {
            filter: MemoryFilter::default(),
            cursor: None,
            limit: None,
        })
        .await
        .unwrap()
    {
        ResponseBody::MemoryPage { page } => page,
        other => panic!("{other:?}"),
    };
    let terse = page
        .memories
        .iter()
        .find(|memory| memory.title == "Prefers terse answers")
        .expect("the pinned note");
    assert!(terse.pinned);
    assert_eq!(terse.body, "Command first.");
    assert!(
        page.memories
            .iter()
            .any(|memory| memory.title == "Uses pnpm")
    );
    other.stop().await;
}

/// Reports a context reading past the memory nudge's soft threshold (65% of
/// Codex's window) on the latest Codex session and waits until the thread
/// shows it.
async fn cross_soft_threshold(daemon: &TestDaemon, client: &mut Client, thread: &ThreadId) {
    daemon
        .fakes
        .codex_injector
        .emit(rein_harness::HarnessEvent::ContextUsage {
            used_tokens: 150_000,
            window: Some(200_000),
            source: rein_harness::ContextSource::Request,
        });
    let started = Instant::now();
    loop {
        let summary = match client
            .request(ClientRequest::GetThread {
                thread_id: thread.clone(),
                since_seq: u64::MAX,
                skip_summaries: false,
                tail_turns: None,
                before_seq: None,
            })
            .await
            .unwrap()
        {
            ResponseBody::Thread { summary, .. } => summary,
            other => panic!("{other:?}"),
        };
        if summary.context_tokens == Some(150_000) {
            return;
        }
        assert!(started.elapsed() < WAIT, "the reading was never applied");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The memory nudge (ADR-246) asks an agent to save to memory, so it goes
/// only where memory reaches that agent: a thread in an excluded project is
/// never nudged, by the same check its memory tools make (ADR-247).
#[tokio::test]
async fn the_memory_nudge_is_not_sent_to_a_thread_whose_project_is_excluded() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    let project = repo("nudged");
    let thread = client
        .thread(&daemon.host, project.path(), HarnessKind::Codex, "first")
        .await;
    cross_soft_threshold(&daemon, &mut client, &thread).await;
    client.send_message(&thread, "second").await;
    let sent = last_stripped(&daemon.fakes.codex_prompts);
    assert!(
        sent.contains("<rein_note>A note from rein, not from the user."),
        "{sent}"
    );
    assert!(sent.ends_with("second"), "{sent}");

    let key = project_key(&mut client).await;
    client
        .memory(MemoryRequest::SetProjectExcluded {
            key,
            excluded: true,
        })
        .await
        .expect("exclude the project");
    let other = client
        .thread(&daemon.host, project.path(), HarnessKind::Codex, "third")
        .await;
    cross_soft_threshold(&daemon, &mut client, &other).await;
    client.send_message(&other, "fourth").await;
    let sent = last_stripped(&daemon.fakes.codex_prompts);
    assert!(!sent.contains("<rein_note>"), "{sent}");
    assert!(sent.ends_with("fourth"), "{sent}");
    daemon.stop().await;
}

// ----- final council fixes (area B) ------------------------------------------

/// Core goes with a session key's initial bundle only: a core note that
/// did not fit then waits for the next session key instead of riding on
/// an unrelated later prompt (DESIGN §3.6).
#[tokio::test]
async fn core_that_did_not_fit_waits_for_the_next_session_key() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    client
        .memory(MemoryRequest::SetSettings {
            update: MemorySettingsUpdate {
                core_budget_tokens: Some(100),
                ..MemorySettingsUpdate::default()
            },
        })
        .await
        .expect("a small core budget");
    // Each entry is about 70 tokens: one fits in 100, two do not.
    let body = "keep the release notes short and plain ".repeat(5);
    for title in ["Alpha preference", "Beta preference"] {
        client
            .create_memory(MemoryDraft {
                body: body.clone(),
                ..global_draft(title)
            })
            .await;
    }
    let work = tempfile::tempdir().unwrap();
    let thread = client
        .thread(&daemon.host, work.path(), HarnessKind::Codex, "hello")
        .await;
    client.send_message(&thread, "second question").await;
    let sent = stripped(&daemon.fakes.codex_prompts);
    let packed = ["Alpha preference", "Beta preference"]
        .iter()
        .filter(|title| sent[0].contains(*title))
        .count();
    assert_eq!(packed, 1, "{}", sent[0]);
    assert_eq!(sent[1], "second question", "no leftover core mid-session");
    daemon.stop().await;
}

/// Restore puts a forgotten or superseded note back in use: `valid_to`
/// and the replacement are cleared with the status, and the next session
/// gets it in core (B6).
#[tokio::test]
async fn a_restored_forgotten_or_superseded_note_is_used_again() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    let forgotten = client
        .create_memory(global_draft("Prefers tabs over spaces"))
        .await;
    let replaced = client
        .create_memory(global_draft("Prefers rebase over merge"))
        .await;
    let replacement = client
        .create_memory(global_draft("Prefers squash merges"))
        .await;
    let store = daemon.memory.store();
    let now = chrono::Utc::now();
    store
        .update(
            &forgotten.id,
            rein_memory::store::Change {
                status: Some(MemoryStatus::Archived),
                valid_to: Some(Some(now)),
                ..rein_memory::store::Change::default()
            },
            &rein_memory::Actor::System("test"),
            "outdated: forgotten",
            None,
        )
        .await
        .unwrap();
    store
        .update(
            &replaced.id,
            rein_memory::store::Change {
                status: Some(MemoryStatus::Superseded),
                superseded_by: Some(Some(replacement.id.clone())),
                valid_to: Some(Some(now)),
                ..rein_memory::store::Change::default()
            },
            &rein_memory::Actor::System("test"),
            "superseded",
            None,
        )
        .await
        .unwrap();
    for id in [&forgotten.id, &replaced.id] {
        client
            .memory(MemoryRequest::Restore { id: id.clone() })
            .await
            .expect("restore");
        let after = store
            .get(id, &rein_memory::Access::Everything)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.status, MemoryStatus::Active);
        assert_eq!(after.valid_to, None, "{}", after.title);
        assert_eq!(after.superseded_by, None, "{}", after.title);
    }
    let work = tempfile::tempdir().unwrap();
    client
        .thread(&daemon.host, work.path(), HarnessKind::Codex, "hello")
        .await;
    let sent = last_stripped(&daemon.fakes.codex_prompts);
    assert!(sent.contains("Prefers tabs over spaces"), "{sent}");
    assert!(sent.contains("Prefers rebase over merge"), "{sent}");
    daemon.stop().await;
}

/// A value saved before it became a live secret (a secret card) never
/// reaches a model through the tools: search and list leave the note out,
/// get refuses without quoting it, and history leaves out an older version
/// that held it after it was edited out (B1).
#[tokio::test]
async fn a_value_that_became_a_live_secret_never_comes_back_out_of_a_tool() {
    struct Card(String);
    impl rein_core::secrets::LiveSecrets for Card {
        fn contains_live_secret(&self, text: &str) -> bool {
            text.contains(&self.0)
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let daemon = boot(dir.path()).await;
    let mut client = Client::connect(&daemon).await;
    client.enable().await;
    // Low entropy: no pattern sees it, only the live check.
    let value = format!("{}-{}-{}", "violet", "heron", "42");
    let held = client
        .create_memory(MemoryDraft {
            body: format!("staging logs in with {value}"),
            ..global_draft("Staging login")
        })
        .await;
    let cleaned = client
        .create_memory(MemoryDraft {
            body: format!("staging deploys use {value}"),
            ..global_draft("Staging deploy steps")
        })
        .await;
    edit_body(&mut client, &cleaned.id, "staging deploys use the vault").await;
    daemon
        .memory
        .set_live_secrets(Arc::new(Card(value.clone())));

    let project = repo("held");
    client
        .thread(&daemon.host, project.path(), HarnessKind::ClaudeCode, "hi")
        .await;
    let token = last_token(&daemon.fakes.claude_mcp);
    let url = daemon.mcp_url();
    tool_names(&url, &token).await;

    let searched = call(&url, &token, "memory_search", json!({"query": "staging"})).await;
    let found = tool_ok(&searched).to_string();
    assert!(!searched.to_string().contains(&value), "{searched}");
    assert!(!found.contains(held.id.as_str()), "{found}");
    assert!(found.contains(cleaned.id.as_str()), "{found}");

    let got = call(&url, &token, "memory_get", json!({"ref": held.id.as_str()})).await;
    assert!(!got.to_string().contains(&value), "{got}");
    assert!(tool_failed(&got).contains("held back"), "{got}");

    let history = call(
        &url,
        &token,
        "memory_get",
        json!({"ref": cleaned.id.as_str(), "history": true}),
    )
    .await;
    assert!(!history.to_string().contains(&value), "{history}");
    assert!(
        tool_ok(&history)["history_on_this_computer"]
            .as_array()
            .is_some_and(|versions| !versions.is_empty()),
        "{history}"
    );
    daemon.stop().await;
}
