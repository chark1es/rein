//! Subagents on another computer, end to end (ADR-157).
//!
//! Two real daemons boot in-process with their own host ids, data folders and
//! Noise keys, and know each other as peers the way rein-connect would make
//! them. The parent's daemon (B) delegates to the other (A) over the real
//! `/secure-mcp` route: the child runs as a thread on A, B follows it, answers
//! its approvals from the parent's card, stops it, and resyncs after either
//! daemon restarts.

use std::sync::Arc;
use std::time::Duration;

use rein_core::LifecycleSettings;
use rein_daemon::auth::TokenStore;
use rein_daemon::config::Config;
use rein_daemon::daemon::DaemonBuilder;
use rein_daemon::harnesses::StaticHarnessCatalog;
use rein_daemon::mcp_peers::Peer;
use rein_daemon::subagents::SubagentManager;
use rein_daemon::threads::{NewThread, ThreadManager, ThreadManagerOptions};
use rein_harness::{FakeHarness, HarnessEvent};
use rein_mcp::session::McpScope;
use rein_protocol::{
    ApprovalDecision, ApprovalKind, ApprovalOption, ApprovalQuestion, ApprovalQuestionOption,
    Event, HarnessKind, HostId, Item, NativeSubagent, NativeSubagentStatus, RuntimeMode,
    SpawnSubagentRequest, SubagentId, SubagentIsolation, SubagentState, SubagentView, ThreadFilter,
    ThreadId,
};
use rein_transport::keys::DeviceIdentity;
use rein_transport::server::{SecureOptions, SecureService};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

struct TestDaemon {
    addr: std::net::SocketAddr,
    host: HostId,
    name: String,
    identity: DeviceIdentity,
    manager: Arc<ThreadManager>,
    subagents: Arc<SubagentManager>,
    mcp: Arc<rein_daemon::mcp::McpService>,
    /// Outside agents' sign-ins on this computer (ADR-157's grants).
    outside: Arc<rein_daemon::mcp_server::OutsideAgents>,
    /// The secure transport this computer serves its peers on.
    secure: Arc<SecureService>,
    /// A project on this computer, so a child never makes a folder in the
    /// real home's chats folder.
    project: tempfile::TempDir,
    shutdown: Option<oneshot::Sender<()>>,
    task: JoinHandle<anyhow::Result<()>>,
}

impl TestDaemon {
    async fn stop(mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        let _ = self.task.await;
    }

    fn as_peer(&self) -> Peer {
        Peer {
            host: self.host.clone(),
            name: self.name.clone(),
            noise_public: self.identity.public().noise_public,
            endpoints: vec![self.addr.to_string()],
            // No relay in tests: the daemons reach each other directly.
            machine_id: None,
            relay: None,
            device_id: None,
            online: true,
        }
    }
}

/// The question a Claude child on Studio asks first (ADR-156).
fn color_question() -> ApprovalQuestion {
    ApprovalQuestion {
        id: "Which color?".into(),
        header: Some("Color".into()),
        question: "Which color?".into(),
        options: vec![
            ApprovalQuestionOption {
                id: None,
                label: "Red".into(),
                description: None,
            },
            ApprovalQuestionOption {
                id: None,
                label: "Blue".into(),
                description: None,
            },
        ],
        multi_select: false,
    }
}

/// The harness subagent a Claude child on Studio starts.
fn explorer() -> NativeSubagent {
    NativeSubagent {
        task_id: "agent_1".into(),
        tool_call_id: Some("toolu_1".into()),
        title: "Explore the palette".into(),
        prompt: None,
        agent_type: Some("Explore".into()),
        model: None,
        status: NativeSubagentStatus::AwaitingApproval,
        background: false,
        depth: 1,
        parent_task_id: None,
        started_at: chrono::Utc::now(),
        finished_at: None,
        activity: None,
        tool_uses: 0,
        tokens: 0,
        summary: None,
        harness: Some(HarnessKind::ClaudeCode),
        session_id: None,
    }
}

fn catalog(name: &str, extra: Vec<FakeHarness>) -> Arc<StaticHarnessCatalog> {
    let mut catalog = catalog_without(name);
    // Registered last, so an extra replaces the usual fake of its kind.
    for harness in extra {
        catalog.register(Arc::new(harness));
    }
    Arc::new(catalog)
}

fn catalog_without(name: &str) -> StaticHarnessCatalog {
    let mut catalog = StaticHarnessCatalog::new();
    if name == "Studio" {
        // Studio never runs a parent: its Claude child starts a harness
        // subagent of its own, which asks a structured question.
        catalog.register(Arc::new(FakeHarness::with_events(vec![
            HarnessEvent::NativeSubagent {
                subagent: Box::new(explorer()),
            },
            HarnessEvent::ApprovalRequested {
                approval_id: "q1".into(),
                kind: ApprovalKind::Question,
                prompt: "Color: Which color?".into(),
                options: Vec::<ApprovalOption>::new(),
                native_subagent: Some("agent_1".into()),
                questions: vec![color_question()],
            },
        ])));
    } else {
        catalog.register(Arc::new(FakeHarness::new()));
    }
    catalog.register(Arc::new(FakeHarness::new().with_kind(HarnessKind::Codex)));
    // A child that asks once and then waits: it never finishes by itself.
    catalog.register(Arc::new(
        FakeHarness::with_events(vec![HarnessEvent::ApprovalRequested {
            approval_id: "a1".into(),
            kind: ApprovalKind::Command,
            prompt: "run the remote command".into(),
            options: Vec::<ApprovalOption>::new(),
            native_subagent: None,
            questions: Vec::new(),
        }])
        .with_kind(HarnessKind::Opencode),
    ));
    catalog
}

async fn boot(name: &str, dir: std::path::PathBuf, identity: DeviceIdentity) -> TestDaemon {
    boot_with(name, dir, identity, Vec::new()).await
}

/// [`boot`] with `extra` harnesses besides the usual ones.
async fn boot_with(
    name: &str,
    dir: std::path::PathBuf,
    identity: DeviceIdentity,
    extra: Vec<FakeHarness>,
) -> TestDaemon {
    let secure = Arc::new(SecureService::new(SecureOptions::new(identity.clone())));
    let config = Config {
        data_dir: dir.clone(),
        bind: "127.0.0.1:0".parse().expect("bind"),
        extra_bind: None,
        log_level: "off".to_owned(),
        tailscale: rein_daemon::remote::TailscaleMode::Off,
        network_access: None,
        network_port: 0,
    };
    let options = ThreadManagerOptions {
        settings: LifecycleSettings::default()
            .with_working_exit_grace(chrono::TimeDelta::milliseconds(200)),
        tick_interval: Duration::from_millis(20),
        clock: None,
    };
    let host = HostId::new(format!("host_{}", name.to_lowercase()));
    let daemon = DaemonBuilder::new(config)
        .without_title_agents()
        .with_catalog(catalog(name, extra))
        .with_lifecycle(options)
        .with_secure(Arc::clone(&secure))
        .with_local_host(host.clone(), name)
        .build()
        .await
        .expect("build daemon");
    let _ = TokenStore::new(&dir).load();
    let manager = daemon.manager();
    let subagents = daemon.subagents();
    let mcp = daemon.mcp();
    let project = tempfile::tempdir().expect("project");
    daemon
        .projects()
        .add(
            rein_protocol::ProjectSource::Existing {
                path: project.path().display().to_string(),
            },
            Some("api".into()),
        )
        .await
        .expect("register the project");
    let bound = daemon.bind().await.expect("bind daemon");
    let outside = bound.outside_agents();
    let addr = bound.local_addr();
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
        host,
        name: name.to_owned(),
        identity,
        manager,
        subagents,
        mcp,
        outside,
        secure,
        project,
        shutdown: Some(shutdown),
        task,
    }
}

/// A live sign-in of an outside agent on `daemon`, approved at full access,
/// as the grant a turn it started runs under; with its client, to revoke.
fn live_grant(daemon: &TestDaemon) -> (String, rein_protocol::WorkGrant) {
    let store = daemon.outside.store();
    store.set_enabled(true).expect("enable outside agents");
    let redirect = "http://localhost:1455/callback".to_owned();
    let client = store
        .register_client(Some("Claude Code"), std::slice::from_ref(&redirect))
        .expect("register");
    let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    let challenge = rein_daemon::mcp_server::url::s256(verifier);
    let pending = store
        .begin_authorization(&client.client_id, &redirect, Some("s"), &challenge, None)
        .expect("authorize");
    let approved = store
        .approve(&pending.id, rein_protocol::OutsideAgentLevel::FullAccess)
        .expect("approve");
    let code = approved
        .location
        .split(['?', '&'])
        .find_map(|part| part.strip_prefix("code="))
        .expect("a code")
        .to_owned();
    let tokens = store
        .exchange_code(&code, verifier, &client.client_id, Some(&redirect), None)
        .expect("exchange");
    let family = store
        .token_family(&tokens.access_token)
        .expect("a token family");
    assert!(store.grant_is_live(&family));
    (
        client.client_id.clone(),
        rein_protocol::WorkGrant {
            client_id: client.client_id,
            family,
            ceiling: None,
        },
    )
}

/// What a tool call from a turn under `grant` is admitted with.
fn under(grant: &rein_protocol::WorkGrant) -> rein_mcp::provider::ToolAdmission {
    rein_mcp::provider::ToolAdmission {
        turn_id: None,
        grant: Some(grant.clone()),
        ceiling: None,
    }
}

/// An MCP client authenticated as `thread`'s harness session on `daemon`.
fn thread_rpc(
    daemon: &TestDaemon,
    thread: &ThreadId,
) -> impl Fn(&str, Value) -> std::pin::Pin<Box<dyn std::future::Future<Output = Value> + Send>> {
    let token = daemon
        .mcp
        .hub()
        .issue_session(McpScope::harness(
            HarnessKind::ClaudeCode,
            daemon.host.clone(),
            Some(thread.clone()),
        ))
        .token;
    let url = format!("http://{}/mcp", daemon.addr);
    let http = reqwest::Client::new();
    move |method: &str, params: Value| {
        let request = http
            .post(&url)
            .bearer_auth(&token)
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}));
        Box::pin(async move {
            request
                .send()
                .await
                .expect("MCP request")
                .json::<Value>()
                .await
                .expect("MCP body")
        })
    }
}

/// Two computers of one account: each knows the other as a peer.
async fn pair() -> (TestDaemon, TestDaemon, tempfile::TempDir, tempfile::TempDir) {
    pair_with(Vec::new()).await
}

/// [`pair`] with `extra` harnesses on Studio.
async fn pair_with(
    extra: Vec<FakeHarness>,
) -> (TestDaemon, TestDaemon, tempfile::TempDir, tempfile::TempDir) {
    let a_dir = tempfile::tempdir().expect("a dir");
    let b_dir = tempfile::tempdir().expect("b dir");
    let a = boot_with(
        "Studio",
        a_dir.path().to_path_buf(),
        DeviceIdentity::generate().expect("identity"),
        extra,
    )
    .await;
    let b = boot(
        "Laptop",
        b_dir.path().to_path_buf(),
        DeviceIdentity::generate().expect("identity"),
    )
    .await;
    link(&a, &b);
    (a, b, a_dir, b_dir)
}

fn link(a: &TestDaemon, b: &TestDaemon) {
    a.mcp.peers().replace_source("static", vec![b.as_peer()]);
    b.mcp.peers().replace_source("static", vec![a.as_peer()]);
}

async fn create_parent(daemon: &TestDaemon, workspace: &std::path::Path) -> ThreadId {
    daemon
        .manager
        .create_thread(NewThread {
            thread_id: None,
            parent_thread_id: None,
            subagent_id: None,
            host: daemon.host.clone(),
            harness: HarnessKind::ClaudeCode,
            agent_id: None,
            workspace_path: workspace.display().to_string(),
            model: "default".into(),
            prompt: "parent thread".into(),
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
        .expect("create parent")
        .thread_id
}

fn spawn_on(
    parent: &ThreadId,
    host: &str,
    harness: HarnessKind,
    task: &str,
) -> SpawnSubagentRequest {
    SpawnSubagentRequest {
        parent_thread: parent.clone(),
        task: task.into(),
        harness: Some(harness),
        host: Some(HostId::new(host)),
        // Every test computer has a project named "api".
        workspace: Some("api".into()),
        model: None,
        reasoning_effort: None,
        fast: None,
        isolation: SubagentIsolation::Shared,
        context: Default::default(),
        budget: Default::default(),
        launch: Default::default(),
    }
}

/// Polls `check` on `daemon`'s record of `id` until it holds.
async fn wait_for(
    subagents: &SubagentManager,
    id: &SubagentId,
    what: &str,
    check: impl Fn(&SubagentView) -> bool,
) -> SubagentView {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(view) = subagents.get(id).await
            && check(&view)
        {
            return view;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}: {:?}",
            subagents.get(id).await
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// The first parent card a subagent raised, by its id on the parent.
async fn wait_for_parent_card(
    manager: &ThreadManager,
    parent: &ThreadId,
    id: &SubagentId,
) -> String {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let snapshot = manager.get_thread(parent, 0).await.expect("parent");
        for wire in snapshot.events {
            if let Event::ApprovalRequested {
                approval_id,
                subagent_id: Some(owner),
                prompt,
                ..
            } = wire.event
                && &owner == id
            {
                assert_eq!(prompt, "[Subagent] run the remote command");
                return approval_id;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the remote approval never reached the parent's card"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn resolved(manager: &ThreadManager, thread: &ThreadId, approval_id: Option<&str>) -> usize {
    manager
        .get_thread(thread, 0)
        .await
        .expect("thread")
        .events
        .iter()
        .filter(|wire| {
            matches!(&wire.event, Event::ApprovalResolved { approval_id: id, .. }
                if approval_id.is_none_or(|wanted| wanted == id))
        })
        .count()
}

async fn wait_resolved(manager: &ThreadManager, thread: &ThreadId, approval_id: Option<&str>) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while resolved(manager, thread, approval_id).await == 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "approval {approval_id:?} was never resolved on {thread}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn a_child_runs_on_another_computer_and_reports_back() {
    let (a, b, _a_dir, _b_dir) = pair().await;
    let workspace = tempfile::tempdir().expect("workspace");
    let parent = create_parent(&b, workspace.path()).await;

    // Through the parent's own MCP tool, naming the computer as it is listed.
    let token = b
        .mcp
        .hub()
        .issue_session(McpScope::harness(
            HarnessKind::ClaudeCode,
            b.host.clone(),
            Some(parent.clone()),
        ))
        .token;
    let http = reqwest::Client::new();
    let rpc = |method: &str, params: Value| {
        let request = http
            .post(format!("http://{}/mcp", b.addr))
            .bearer_auth(&token)
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}));
        async move {
            let body: Value = request
                .send()
                .await
                .expect("MCP request")
                .json()
                .await
                .expect("MCP body");
            body
        }
    };
    let tools = rpc("tools/list", json!({})).await;
    let spawn_tool = tools["result"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .find(|tool| tool["name"] == "rein__spawn_subagent")
        .expect("spawn tool")
        .clone();
    let host_help = spawn_tool["inputSchema"]["properties"]["host"]["description"]
        .as_str()
        .expect("host argument")
        .to_owned();
    assert!(
        host_help.contains("Studio (host_studio, online)"),
        "the tool lists the account's computers: {host_help}"
    );
    // The capabilities list this computer and Studio, from the harnesses'
    // own model lists, and the mode every child runs in.
    let capabilities = rpc(
        "tools/call",
        json!({"name": "rein__subagent_capabilities", "arguments": {}}),
    )
    .await;
    let listed = &capabilities["result"]["structuredContent"];
    assert_eq!(listed["runtime_mode"], "full_access", "{listed}");
    let computers = listed["computers"].as_array().expect("computers");
    let studio = computers
        .iter()
        .find(|computer| computer["name"] == "Studio")
        .expect("Studio is listed");
    assert_eq!(studio["reachable"], true, "{studio}");
    assert_eq!(studio["here"], false, "{studio}");
    let studio_codex = studio["harnesses"]
        .as_array()
        .expect("Studio's harnesses")
        .iter()
        .find(|harness| harness["harness"] == "codex")
        .expect("codex on Studio");
    assert_eq!(
        studio_codex["models"][0]["id"], "fake-model",
        "{studio_codex}"
    );
    assert_eq!(studio_codex["models"][0]["efforts"], json!(["low", "high"]));
    assert!(
        computers.iter().any(|computer| computer["here"] == true),
        "{listed}"
    );

    // A model Studio does not list is refused there, naming its models.
    let wrong = rpc(
        "tools/call",
        json!({"name": "rein__spawn_subagent", "arguments": {
            "task": "x", "harness": "codex", "host": "studio", "workspace": "api",
            "model": "no-such-model"
        }}),
    )
    .await;
    assert!(
        wrong.to_string().contains("fake-model"),
        "the refusal lists Studio's models: {wrong}"
    );

    let spawned = rpc(
        "tools/call",
        json!({"name": "rein__spawn_subagent", "arguments": {
            "task": "reply with pong",
            "harness": "codex",
            "host": "studio",
            "workspace": "api",
            "model": "fake-model",
            "effort": "high"
        }}),
    )
    .await;
    assert_eq!(spawned["result"]["isError"], false, "{spawned}");
    let view = spawned["result"]["structuredContent"]["subagent"].clone();
    assert_eq!(view["host"], "host_studio", "{view}");
    assert_eq!(view["remote"]["machine_name"], "Studio", "{view}");
    assert_eq!(view["remote"]["reachable"], true, "{view}");
    let id = SubagentId::new(view["subagent_id"].as_str().expect("id"));
    let child = ThreadId::new(view["child_thread_id"].as_str().expect("child thread"));

    // The child is a thread of its own on the other computer, listed there.
    let meta = a.manager.thread_meta(&child).await.expect("child on A");
    assert_eq!(meta.subagent_id.as_ref(), Some(&id));
    // It runs in its parent's mode there, full access included, with the
    // model and effort the parent chose.
    assert_eq!(meta.runtime_mode, RuntimeMode::FullAccess);
    assert_eq!(meta.model, "fake-model");
    assert_eq!(meta.reasoning_effort.as_deref(), Some("high"));
    assert_eq!(meta.parent_thread_id, None);
    assert_eq!(meta.host, a.host);
    assert!(
        std::path::Path::new(&meta.workspace_path)
            .ends_with(a.project.path().file_name().expect("project folder name")),
        "the child runs in the named project there: {}",
        meta.workspace_path
    );
    assert!(
        a.manager
            .list_threads(&ThreadFilter::default())
            .await
            .iter()
            .any(|thread| thread.thread_id == child),
        "the child is listed on its computer"
    );
    assert!(
        b.manager.thread_meta(&child).await.is_none(),
        "no copy of the child thread on the parent's computer"
    );

    // The parent follows it to the end and gets the handoff.
    let done = wait_for(&b.subagents, &id, "the remote child to finish", |view| {
        view.is_terminal()
    })
    .await;
    assert_eq!(done.state, SubagentState::Completed, "{done:?}");
    assert!(
        done.result
            .as_ref()
            .is_some_and(|result| result.text.contains("echo: reply with pong")),
        "{done:?}"
    );
    let waited = rpc(
        "tools/call",
        json!({"name": "rein__get_subagent_result", "arguments": {"subagent_id": id, "wait_secs": 1}}),
    )
    .await;
    assert_eq!(
        waited["result"]["structuredContent"]["subagent"]["state"], "completed",
        "{waited}"
    );

    // The parent's journal has the delegation row and the finish (journaled
    // just after the record turns terminal).
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let events = loop {
        let events = b
            .manager
            .get_thread(&parent, 0)
            .await
            .expect("parent")
            .events;
        if events.iter().any(|wire| {
            matches!(&wire.event,
            Event::SubagentFinished { subagent, .. } if subagent.subagent_id == id)
        }) || tokio::time::Instant::now() >= deadline
        {
            break events;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert!(events.iter().any(|wire| matches!(&wire.event,
        Event::ItemCompleted { item: Item::Delegated { subagent_id, host, .. }, .. }
            if subagent_id == &id && host == &a.host)));
    assert!(events.iter().any(|wire| matches!(&wire.event,
        Event::SubagentFinished { subagent, .. } if subagent.subagent_id == id)));

    // A stricter child is as strict there, on its follow-up too, under the
    // title it was given; sent again, it is the same child.
    let mut stricter = spawn_on(&parent, "Studio", HarnessKind::Codex, "reply again");
    stricter.launch = rein_protocol::SubagentLaunch {
        title: Some("Strict check".into()),
        mode: Some(RuntimeMode::ApprovalRequired),
        request_id: Some("strict-1".into()),
        ..Default::default()
    };
    let strict = b
        .subagents
        .spawn(stricter.clone())
        .await
        .expect("a stricter child");
    let strict_child = strict.child_thread_id.clone().expect("child thread");
    let meta = a
        .manager
        .thread_meta(&strict_child)
        .await
        .expect("child on A");
    assert_eq!(meta.runtime_mode, RuntimeMode::ApprovalRequired);
    assert_eq!(meta.title, "Strict check");
    let again = b.subagents.spawn(stricter).await.expect("sent again");
    assert_eq!(again.subagent_id, strict.subagent_id);
    wait_for(
        &b.subagents,
        &strict.subagent_id,
        "the stricter child to finish",
        |view| view.is_terminal(),
    )
    .await;
    b.subagents
        .follow_up(&strict.subagent_id, "once more", None)
        .await
        .expect("follow up");
    let meta = a
        .manager
        .thread_meta(&strict_child)
        .await
        .expect("child on A");
    assert_eq!(meta.runtime_mode, RuntimeMode::ApprovalRequired);

    // A computer the account does not have is refused with the list.
    let error = b
        .subagents
        .spawn(spawn_on(&parent, "Nowhere", HarnessKind::Codex, "x"))
        .await
        .expect_err("an unknown computer");
    assert!(
        error.to_string().contains("Studio (host_studio)"),
        "{error}"
    );
    // A harness the other computer lacks is refused there.
    let error = b
        .subagents
        .spawn(spawn_on(&parent, "Studio", HarnessKind::Antigravity, "x"))
        .await
        .expect_err("a missing harness");
    assert!(error.to_string().starts_with("Studio: "), "{error}");
    assert!(error.to_string().contains("not installed"), "{error}");

    a.stop().await;
    b.stop().await;
}

/// A child's harness can return its answer while a background Agent it
/// started keeps working. That Agent's later hand still asks on the root's
/// card, and the root's answer reaches it: the link and its approval route
/// stay up until the task ends or the child's session is torn down.
#[tokio::test]
async fn a_background_task_asks_from_the_root_after_its_remote_child_answered() {
    let background = NativeSubagent {
        task_id: "agent_bg".into(),
        title: "Watch the build".into(),
        status: NativeSubagentStatus::Running,
        background: true,
        ..explorer()
    };
    let (fake, injector) = FakeHarness::with_events(vec![
        HarnessEvent::NativeSubagent {
            subagent: Box::new(background),
        },
        HarnessEvent::TextDelta {
            text: "started the watcher".into(),
        },
        HarnessEvent::TurnCompleted {
            status: rein_protocol::TurnStatus::Completed,
            usage: Default::default(),
        },
    ])
    .with_kind(HarnessKind::Antigravity)
    .with_event_injector();
    let (fake, answers) = fake.with_approval_answers();
    let (a, b, _a_dir, _b_dir) = pair_with(vec![fake]).await;
    let workspace = tempfile::tempdir().expect("workspace");
    let parent = create_parent(&b, workspace.path()).await;
    let view = b
        .subagents
        .spawn(spawn_on(
            &parent,
            "Studio",
            HarnessKind::Antigravity,
            "start a watcher",
        ))
        .await
        .expect("spawn on Studio");
    let id = view.subagent_id.clone();
    let child = view.child_thread_id.clone().expect("child thread");
    // The child returned its answer; its background task still runs.
    let done = wait_for(&b.subagents, &id, "the child's answer", |view| {
        view.is_terminal()
            && view.remote.as_ref().is_some_and(|remote| {
                remote
                    .native_subagents
                    .iter()
                    .any(|native| native.task_id == "agent_bg")
            })
    })
    .await;
    assert_eq!(done.state, SubagentState::Completed, "{done:?}");

    // Then the background task asks.
    injector.emit(HarnessEvent::ApprovalRequested {
        approval_id: "bg1".into(),
        kind: ApprovalKind::Command,
        prompt: "run the remote command".into(),
        options: Vec::<ApprovalOption>::new(),
        native_subagent: Some("agent_bg".into()),
        questions: Vec::new(),
    });
    let card = wait_for_parent_card(&b.manager, &parent, &id).await;
    b.manager
        .respond_approval(&parent, &card, ApprovalDecision::Approve, None, None)
        .await
        .expect("answer the background task from the root");
    wait_resolved(&a.manager, &child, None).await;
    wait_resolved(&b.manager, &parent, Some(&card)).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while !answers
        .get()
        .iter()
        .any(|(approval_id, _, _)| approval_id == "bg1")
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the answer never reached the background task: {:?}",
            answers.get()
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    a.stop().await;
    b.stop().await;
}

/// The approval requests a parent's computer has received from its children.
async fn parent_cards(manager: &ThreadManager, parent: &ThreadId, id: &SubagentId) -> usize {
    manager
        .get_thread(parent, 0)
        .await
        .expect("parent")
        .events
        .iter()
        .filter(|wire| {
            matches!(&wire.event, Event::ApprovalRequested { subagent_id: Some(owner), .. }
                if owner == id)
        })
        .count()
}

/// Everything `thread`'s journal holds on `manager`'s computer, as one string.
async fn journaled(manager: &ThreadManager, thread: &ThreadId) -> String {
    let snapshot = manager.get_thread(thread, 0).await.expect("thread");
    serde_json::to_string(
        &snapshot
            .events
            .iter()
            .map(|wire| &wire.event)
            .collect::<Vec<_>>(),
    )
    .expect("json")
}

/// GPT P0 r6: a background task's prompt and its hand are scrubbed when
/// they happen, and only that copy is exported. Once the 1Password process
/// that held the value ends, neither the parent's resync after its restart
/// (the child's approval snapshot) nor the child's shutdown (the stopped
/// task's record) can write the value into a journal.
///
/// GPT P0 r7: Claude's tracker repeats the task's title and prompt on every
/// update. A progress frame that comes after the mask ended (only an activity
/// and usage) keeps the copy of that text scrubbed when it first came: the
/// parent's remote view, the child's running record and its stopped record
/// after a restart never show the value.
#[tokio::test]
async fn a_background_tasks_masked_value_stays_out_of_both_journals_after_the_mask_ends() {
    let secret = ["bg", &"R8m".repeat(9)].concat();
    let held = rein_mcp::references::live_values()
        .hold(vec![zeroize::Zeroizing::new(secret.clone())])
        .expect("held");
    // The task as Claude's own stream reports it, through the real parser.
    let mut claude = rein_harness::ClaudeStreamParser::new();
    let mut parse = |frame: Value| {
        claude
            .push_line(&frame.to_string())
            .into_iter()
            .find(|event| matches!(event, HarnessEvent::NativeSubagent { .. }))
            .expect("a native subagent update")
    };
    let started = parse(json!({
        "type": "system",
        "subtype": "task_started",
        "task_id": "agent_bg",
        "tool_use_id": "toolu_bg",
        "description": format!("Watch the build with {secret}"),
        "subagent_type": "general-purpose",
        "is_backgrounded": true,
        "spawn_depth": 1,
        "task_type": "local_agent",
        "prompt": format!("deploy --key {secret}"),
    }));
    let (fake, injector) = FakeHarness::with_events(vec![
        started,
        HarnessEvent::TextDelta {
            text: "started the watcher".into(),
        },
        HarnessEvent::TurnCompleted {
            status: rein_protocol::TurnStatus::Completed,
            usage: Default::default(),
        },
    ])
    .with_kind(HarnessKind::ClaudeCode)
    .with_event_injector();
    let (a, b, a_dir, b_dir) = pair_with(vec![fake]).await;
    let workspace = tempfile::tempdir().expect("workspace");
    let parent = create_parent(&b, workspace.path()).await;
    let view = b
        .subagents
        .spawn(spawn_on(
            &parent,
            "Studio",
            HarnessKind::ClaudeCode,
            "start a watcher",
        ))
        .await
        .expect("spawn on Studio");
    let id = view.subagent_id.clone();
    let child = view.child_thread_id.clone().expect("child thread");
    wait_for(&b.subagents, &id, "the child's answer", |view| {
        view.is_terminal()
            && view.remote.as_ref().is_some_and(|remote| {
                remote
                    .native_subagents
                    .iter()
                    .any(|native| native.task_id == "agent_bg")
            })
    })
    .await;

    // The background task asks about the value while it is masked.
    injector.emit(HarnessEvent::ApprovalRequested {
        approval_id: "bg1".into(),
        kind: ApprovalKind::Command,
        prompt: format!("run deploy --key {secret}"),
        options: vec![ApprovalOption {
            id: "allow".into(),
            label: format!("Allow {secret}"),
            decision: Some(ApprovalDecision::Approve),
        }],
        native_subagent: Some("agent_bg".into()),
        questions: Vec::new(),
    });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while parent_cards(&b.manager, &parent, &id).await == 0 {
        assert!(tokio::time::Instant::now() < deadline, "no card");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    for (manager, thread, side) in [
        (&b.manager, &parent, "parent"),
        (&a.manager, &child, "child"),
    ] {
        let stored = journaled(manager, thread).await;
        assert!(!stored.contains(&secret), "{side}, while masked: {stored}");
    }

    // The process holding the value ends. Then the parent's computer
    // restarts, and the resync raises the child's hand on its card again.
    drop(held);

    // A progress frame with only an activity and usage comes after the
    // mask ended. Claude's tracker sends the whole task again with it.
    let progress = json!({
        "type": "system",
        "subtype": "task_progress",
        "task_id": "agent_bg",
        "tool_use_id": "toolu_bg",
        "description": "checking status",
        "usage": {"total_tokens": 300, "tool_uses": 1},
    });
    assert!(!progress.to_string().contains(&secret));
    let progressed = parse(progress);
    assert!(
        matches!(&progressed, HarnessEvent::NativeSubagent { subagent }
            if subagent.title.contains(&secret)),
        "the tracker repeats the raw title"
    );
    injector.emit(progressed);
    let remote = wait_for(&b.subagents, &id, "the task's progress", |view| {
        view.remote.as_ref().is_some_and(|remote| {
            remote.native_subagents.iter().any(|native| {
                native.task_id == "agent_bg"
                    && native.activity.as_deref() == Some("checking status")
            })
        })
    })
    .await;
    let remote = serde_json::to_string(&remote).expect("json");
    assert!(
        !remote.contains(&secret),
        "the progress put it in the parent's remote view: {remote}"
    );
    assert!(remote.contains("[redacted]"), "{remote}");
    let running = a
        .manager
        .native_subagents(&child)
        .await
        .expect("child's subagents");
    let running = serde_json::to_string(&running).expect("json");
    assert!(running.contains("checking status"), "{running}");
    assert!(
        !running.contains(&secret),
        "the progress put it in the child's running record: {running}"
    );
    let stored = journaled(&a.manager, &child).await;
    assert!(
        !stored.contains(&secret),
        "the progress wrote it into the child's journal: {stored}"
    );

    let raised = parent_cards(&b.manager, &parent, &id).await;
    let identity = b.identity.clone();
    b.stop().await;
    let b = boot("Laptop", b_dir.path().to_path_buf(), identity).await;
    link(&a, &b);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while parent_cards(&b.manager, &parent, &id).await <= raised {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the resync never raised the hand again: {}",
            journaled(&b.manager, &parent).await
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let stored = journaled(&b.manager, &parent).await;
    assert!(
        !stored.contains(&secret),
        "the resync wrote it into the parent's journal: {stored}"
    );
    assert!(stored.contains("[redacted]"), "{stored}");

    // The child's computer shuts down while the task still runs: its
    // stopped record is made from the copy scrubbed when it was reported.
    let identity = a.identity.clone();
    b.stop().await;
    a.stop().await;
    let a = boot("Studio", a_dir.path().to_path_buf(), identity).await;
    let snapshot = a.manager.get_thread(&child, 0).await.expect("child");
    assert!(
        snapshot.events.iter().any(|wire| matches!(
            &wire.event,
            Event::NativeSubagentUpdated { subagent, .. }
                if subagent.task_id == "agent_bg"
                    && subagent.status == NativeSubagentStatus::Stopped
        )),
        "the shutdown recorded the task as stopped"
    );
    let stored = journaled(&a.manager, &child).await;
    assert!(
        !stored.contains(&secret),
        "the shutdown wrote it into the child's journal: {stored}"
    );
    a.stop().await;
}

/// A child sent to another computer with no model runs on that computer's
/// own default, never on the parent's model: the two computers' catalogues
/// for the same harness need not share a model.
/// ADR-225: a child on another computer that finishes after its parent's
/// turn ended wakes the parent here once, as a child on this computer does.
#[tokio::test]
async fn a_finished_remote_child_wakes_its_idle_parent_once() {
    let (a, b, _a_dir, _b_dir) = pair().await;
    let workspace = tempfile::tempdir().expect("workspace");
    let parent = create_parent(&b, workspace.path()).await;
    let idle = || async {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while b.manager.turn_in_flight(&parent).await {
            assert!(tokio::time::Instant::now() < deadline, "never idle");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let wakes = || async {
        b.manager
            .get_thread(&parent, 0)
            .await
            .expect("parent")
            .events
            .into_iter()
            .filter_map(|wire| match wire.event {
                rein_protocol::Event::ItemCompleted {
                    item: rein_protocol::Item::Message { text, .. },
                    ..
                } if text.starts_with("[rein] ") && text.contains("finished while this thread") => {
                    Some(text)
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    idle().await;
    let view = b
        .subagents
        .spawn(spawn_on(&parent, "Studio", HarnessKind::Codex, "port it"))
        .await
        .expect("spawn on Studio");
    let id = view.subagent_id.clone();
    let done = wait_for(&b.subagents, &id, "the child's answer", |view| {
        view.is_terminal()
    })
    .await;
    assert_eq!(done.state, SubagentState::Completed, "{done:?}");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let first = loop {
        let found = wakes().await;
        if let Some(first) = found.first() {
            break first.clone();
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the parent was never told its remote child finished"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(first.contains(id.as_str()), "{first}");
    assert!(first.contains("[completed]"), "{first}");
    idle().await;
    tokio::time::sleep(Duration::from_millis(3000)).await;
    assert_eq!(wakes().await.len(), 1, "one wake per result");
    a.stop().await;
    b.stop().await;
}

#[tokio::test]
async fn a_remote_child_with_no_model_runs_on_that_computers_default() {
    let (codex, models) = FakeHarness::new()
        .with_kind(HarnessKind::Codex)
        .with_session_models();
    let (a, b, _a_dir, _b_dir) = pair_with(vec![codex]).await;
    let workspace = tempfile::tempdir().expect("workspace");
    // The parent runs a model only this computer's Codex offers.
    let parent = b
        .manager
        .create_thread(NewThread {
            thread_id: None,
            parent_thread_id: None,
            subagent_id: None,
            host: b.host.clone(),
            harness: HarnessKind::Codex,
            agent_id: None,
            workspace_path: workspace.path().display().to_string(),
            model: "gpt-laptop-only".into(),
            prompt: "parent thread".into(),
            attachments: Vec::new(),
            runtime_mode: RuntimeMode::FullAccess,
            // An effort and speed picked for that model.
            reasoning_effort: Some("high".into()),
            fast: true,
            worktree: None,
            start_from_origin: false,
            chat: false,
            start_id: None,
        })
        .await
        .expect("create parent")
        .thread_id;
    // GPT P1 r5: an omitted model and the `default` the untouched delegate
    // dialog sends are the same request; an effort or speed chosen
    // explicitly still goes through with either.
    // (model, effort, fast) asked, then the effort and fast the child gets.
    type Case<'a> = (
        Option<&'a str>,
        Option<&'a str>,
        Option<bool>,
        Option<&'a str>,
        bool,
    );
    let cases: [Case; 4] = [
        (None, None, None, None, false),
        (Some("default"), None, None, None, false),
        (
            Some("default"),
            Some("high"),
            Some(true),
            Some("high"),
            true,
        ),
        (None, Some("low"), None, Some("low"), false),
    ];
    for (model, effort, fast, want_effort, want_fast) in cases {
        let mut request = spawn_on(&parent, "Studio", HarnessKind::Codex, "port it");
        request.model = model.map(str::to_owned);
        request.reasoning_effort = effort.map(str::to_owned);
        request.fast = fast;
        let view = b.subagents.spawn(request).await.expect("spawn on Studio");
        let id = view.subagent_id.clone();
        let child = view.child_thread_id.clone().expect("child thread");
        let done = wait_for(&b.subagents, &id, "the child's answer", |view| {
            view.is_terminal()
        })
        .await;
        assert_eq!(done.state, SubagentState::Completed, "{model:?}: {done:?}");
        let meta = a
            .manager
            .thread_meta(&child)
            .await
            .expect("the child there");
        assert_eq!(meta.model, "default", "Studio's own default ({model:?})");
        // The parent's effort and speed were for its own model: the child
        // takes Studio's defaults for its default model instead, unless one
        // was chosen for this child.
        assert_eq!(
            meta.reasoning_effort.as_deref(),
            want_effort,
            "{model:?} {effort:?}: {meta:?}"
        );
        assert_eq!(meta.fast, want_fast, "{model:?} {fast:?}: {meta:?}");
    }
    let started = models.get();
    assert!(!started.is_empty(), "Studio's Codex started a session");
    assert!(
        started.iter().all(|model| model != "gpt-laptop-only"),
        "the parent's model never reached Studio's harness: {started:?}"
    );

    a.stop().await;
    b.stop().await;
}

#[tokio::test]
async fn a_remote_childs_approval_is_answered_from_the_parent_card() {
    let (a, b, _a_dir, _b_dir) = pair().await;
    let workspace = tempfile::tempdir().expect("workspace");
    let parent = create_parent(&b, workspace.path()).await;
    let view = b
        .subagents
        .spawn(spawn_on(
            &parent,
            "host_studio",
            HarnessKind::Opencode,
            "ask first",
        ))
        .await
        .expect("spawn on Studio");
    let id = view.subagent_id.clone();
    let child = view.child_thread_id.clone().expect("child thread");

    // The hand is on the child's own thread there, and on the parent's card
    // here, naming the subagent.
    let card = wait_for_parent_card(&b.manager, &parent, &id).await;
    assert!(card.starts_with("remote:"), "{card}");
    let snapshot = a.manager.get_thread(&child, 0).await.expect("child");
    assert!(snapshot.events.iter().any(|wire| matches!(&wire.event,
        Event::ApprovalRequested { thread_id, .. } if thread_id == &child)));
    wait_for(&b.subagents, &id, "awaiting approval", |view| {
        view.state == SubagentState::AwaitingApproval
    })
    .await;

    // Answering the parent's card resolves it there, then here.
    b.manager
        .respond_approval(&parent, &card, ApprovalDecision::Approve, None, None)
        .await
        .expect("answer the remote approval");
    wait_resolved(&a.manager, &child, None).await;
    wait_resolved(&b.manager, &parent, Some(&card)).await;
    wait_for(&b.subagents, &id, "running again", |view| {
        view.state == SubagentState::Running
    })
    .await;

    a.stop().await;
    b.stop().await;
}

/// A local child that delegates to another computer: the remote
/// grandchild's hand asks on the root too, stays answerable after the local
/// child in between finished, and an answer from the root reaches it.
#[tokio::test]
async fn a_remote_grandchilds_approval_is_answered_from_the_root_after_its_parent_ends() {
    let (a, b, _a_dir, _b_dir) = pair().await;
    let workspace = tempfile::tempdir().expect("workspace");
    let root = create_parent(&b, workspace.path()).await;
    // The local child asks once and waits, so it is still running when its
    // own subagent asks.
    let mut local = spawn_on(&root, "host_laptop", HarnessKind::Opencode, "split it");
    local.workspace = None;
    let child = b.subagents.spawn(local).await.expect("local child");
    let child_thread = child.child_thread_id.clone().expect("child thread");
    let grandchild = b
        .subagents
        .spawn(spawn_on(
            &child_thread,
            "host_studio",
            HarnessKind::Opencode,
            "ask first",
        ))
        .await
        .expect("grandchild on Studio");
    let id = grandchild.subagent_id.clone();
    let remote_thread = grandchild.child_thread_id.clone().expect("remote thread");

    // It asks on the local child's thread and on the root.
    let on_child = wait_for_parent_card(&b.manager, &child_thread, &id).await;
    let on_root = wait_for_parent_card(&b.manager, &root, &id).await;
    assert_ne!(on_child, on_root);

    // The local child in between ends; the grandchild still waits.
    b.subagents
        .cancel(&child.subagent_id)
        .await
        .expect("stop the child");
    wait_for(
        &b.subagents,
        &child.subagent_id,
        "the child ended",
        |view| view.is_terminal(),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(resolved(&b.manager, &root, Some(&on_root)).await, 0);
    assert_eq!(
        resolved(&b.manager, &child_thread, Some(&on_child)).await,
        0
    );

    // Answered from the root: it reaches Studio, and every copy comes down.
    b.manager
        .respond_approval(&root, &on_root, ApprovalDecision::Approve, None, None)
        .await
        .expect("answer from the root");
    wait_resolved(&a.manager, &remote_thread, None).await;
    wait_resolved(&b.manager, &root, Some(&on_root)).await;
    wait_resolved(&b.manager, &child_thread, Some(&on_child)).await;
    wait_for(&b.subagents, &id, "running again", |view| {
        view.state == SubagentState::Running
    })
    .await;

    a.stop().await;
    b.stop().await;
}

#[tokio::test]
async fn a_remote_childs_question_is_answered_from_the_parent_card() {
    let (a, b, _a_dir, _b_dir) = pair().await;
    let workspace = tempfile::tempdir().expect("workspace");
    let parent = create_parent(&b, workspace.path()).await;
    let view = b
        .subagents
        .spawn(spawn_on(
            &parent,
            "Studio",
            HarnessKind::ClaudeCode,
            "pick a color",
        ))
        .await
        .expect("spawn on Studio");
    let id = view.subagent_id.clone();
    let child = view.child_thread_id.clone().expect("child thread");

    // The parent's card carries the structured question and the harness
    // subagent that asked, so it can be answered as on the child's thread.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let card = loop {
        let snapshot = b.manager.get_thread(&parent, 0).await.expect("parent");
        let found = snapshot
            .events
            .into_iter()
            .find_map(|wire| match wire.event {
                Event::ApprovalRequested {
                    approval_id,
                    subagent_id: Some(owner),
                    kind,
                    questions,
                    native_subagent,
                    ..
                } if owner == id => Some((approval_id, kind, questions, native_subagent)),
                _ => None,
            });
        if let Some(found) = found {
            break found;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the remote question never reached the parent's card"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    let (card, kind, questions, native) = card;
    assert_eq!(kind, ApprovalKind::Question);
    assert_eq!(questions, vec![color_question()]);
    assert_eq!(native.as_deref(), Some("agent_1"));

    // The answer travels as the question's answers, and resolves it there.
    let answer = json!({"Which color?": "Blue"}).to_string();
    b.manager
        .respond_approval(
            &parent,
            &card,
            ApprovalDecision::Approve,
            Some(answer.clone()),
            None,
        )
        .await
        .expect("answer the remote question");
    wait_resolved(&a.manager, &child, None).await;
    let there = a.manager.get_thread(&child, 0).await.expect("child");
    assert!(
        there.events.iter().any(|wire| matches!(&wire.event,
            Event::ApprovalResolved { option_id: Some(option), .. } if option == &answer)),
        "the child's harness got the answers"
    );
    wait_resolved(&b.manager, &parent, Some(&card)).await;

    a.stop().await;
    b.stop().await;
}

#[tokio::test]
async fn a_finished_remote_child_takes_a_follow_up_there() {
    let (a, b, _a_dir, _b_dir) = pair().await;
    let workspace = tempfile::tempdir().expect("workspace");
    let parent = create_parent(&b, workspace.path()).await;
    let view = b
        .subagents
        .spawn(spawn_on(
            &parent,
            "Studio",
            HarnessKind::Codex,
            "reply with pong",
        ))
        .await
        .expect("spawn on Studio");
    let id = view.subagent_id.clone();
    let child = view.child_thread_id.clone().expect("child thread");
    let done = wait_for(&b.subagents, &id, "the first run", |view| {
        view.is_terminal()
    })
    .await;
    assert_eq!(done.state, SubagentState::Completed, "{done:?}");

    let followed = b
        .subagents
        .follow_up(&id, "and once more", None)
        .await
        .expect("follow up on Studio");
    // The fake child may already have answered; either way this is the new run.
    assert_ne!(followed.started_at, done.started_at, "{followed:?}");
    let again = wait_for(&b.subagents, &id, "the follow-up to finish", |view| {
        view.is_terminal()
    })
    .await;
    assert_eq!(again.state, SubagentState::Completed, "{again:?}");
    assert!(
        again
            .result
            .as_ref()
            .is_some_and(|result| result.text.contains("echo: and once more")),
        "{again:?}"
    );
    // It ran there, as the same thread's next turn.
    let there = a.subagents.get(&id).await.expect("Studio's record");
    assert_eq!(there.state, SubagentState::Completed);
    let turns = a
        .manager
        .get_thread(&child, 0)
        .await
        .expect("child")
        .events
        .iter()
        .filter(|wire| matches!(wire.event, Event::TurnStarted { .. }))
        .count();
    assert_eq!(turns, 2, "the follow-up is the child's second turn there");

    // A child still working takes none.
    let busy = b
        .subagents
        .spawn(spawn_on(&parent, "Studio", HarnessKind::Opencode, "wait"))
        .await
        .expect("spawn a waiting child");
    let error = b
        .subagents
        .follow_up(&busy.subagent_id, "hurry", None)
        .await
        .expect_err("still working");
    assert!(error.to_string().contains("still working"), "{error}");

    a.stop().await;
    b.stop().await;
}

#[tokio::test]
async fn a_remote_childs_own_subagents_nest_under_it_on_the_parent() {
    let (a, b, _a_dir, _b_dir) = pair().await;
    let workspace = tempfile::tempdir().expect("workspace");
    let parent = create_parent(&b, workspace.path()).await;
    let view = b
        .subagents
        .spawn(spawn_on(
            &parent,
            "Studio",
            HarnessKind::ClaudeCode,
            "pick a color",
        ))
        .await
        .expect("spawn on Studio");
    let id = view.subagent_id.clone();
    let child = view.child_thread_id.clone().expect("child thread");

    // Its harness's own subagent reaches the parent's record.
    let nested = wait_for(&b.subagents, &id, "the harness subagent", |view| {
        view.remote.as_ref().is_some_and(|remote| {
            remote
                .native_subagents
                .iter()
                .any(|n| n.task_id == "agent_1")
        })
    })
    .await;
    let remote = nested.remote.expect("remote");
    assert_eq!(remote.native_subagents[0].title, "Explore the palette");

    // A rein subagent the child starts there nests under it too, and its
    // hand asks on the parent's card, naming it.
    let grandchild = a
        .subagents
        .spawn(SpawnSubagentRequest {
            parent_thread: child.clone(),
            task: "ask the grandchild's question".into(),
            harness: Some(HarnessKind::Opencode),
            host: None,
            workspace: None,
            model: None,
            reasoning_effort: None,
            fast: None,
            isolation: SubagentIsolation::Shared,
            context: Default::default(),
            budget: Default::default(),
            launch: Default::default(),
        })
        .await
        .expect("the child spawns its own subagent");
    let grandchild_id = grandchild.subagent_id.clone();
    let grandchild_thread = grandchild
        .child_thread_id
        .clone()
        .expect("grandchild thread");
    wait_for(&b.subagents, &id, "the nested rein subagent", |view| {
        view.remote.as_ref().is_some_and(|remote| {
            remote
                .subagents
                .iter()
                .any(|nested| nested.subagent_id == grandchild_id)
        })
    })
    .await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let card = loop {
        let snapshot = b.manager.get_thread(&parent, 0).await.expect("parent");
        let found = snapshot
            .events
            .into_iter()
            .find_map(|wire| match wire.event {
                Event::ApprovalRequested {
                    approval_id,
                    subagent_id: Some(owner),
                    native_subagent: Some(asker),
                    ..
                } if owner == id && asker == grandchild_id.as_str() => Some(approval_id),
                _ => None,
            });
        if let Some(found) = found {
            break found;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the nested subagent's hand never reached the parent's card"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    b.manager
        .respond_approval(&parent, &card, ApprovalDecision::Approve, None, None)
        .await
        .expect("answer the nested subagent's hand");
    wait_resolved(&a.manager, &grandchild_thread, None).await;

    // Stopping the nested ones goes through Studio, which decides.
    b.subagents
        .stop_nested(&id, grandchild_id.as_str())
        .await
        .expect("stop the nested rein subagent");
    let stopped = wait_for(&a.subagents, &grandchild_id, "stopped there", |view| {
        view.is_terminal()
    })
    .await;
    assert_eq!(stopped.state, SubagentState::Cancelled, "{stopped:?}");
    wait_for(&b.subagents, &id, "the nested stop on the parent", |view| {
        view.remote.as_ref().is_some_and(|remote| {
            remote.subagents.iter().any(|nested| {
                nested.subagent_id == grandchild_id && nested.state == SubagentState::Cancelled
            })
        })
    })
    .await;
    // The fake harness cannot stop its own subagents; Studio says so.
    let error = b
        .subagents
        .stop_nested(&id, "agent_1")
        .await
        .expect_err("the fake harness cannot stop a subagent");
    assert!(error.to_string().starts_with("Studio: "), "{error}");
    // A subagent that is not nested in this child is not this child's.
    let stranger = b
        .subagents
        .stop_nested(&id, "sa_not_nested_here")
        .await
        .expect_err("not nested");
    assert!(stranger.to_string().starts_with("Studio: "), "{stranger}");

    a.stop().await;
    b.stop().await;
}

/// A remote child that delegates and then returns leaves its subagent
/// running there: the parent keeps following it, and its question keeps
/// asking on the parent's card, where it can still be answered.
#[tokio::test]
async fn a_remote_childs_running_subagent_outlives_the_child() {
    let (a, b, _a_dir, _b_dir) = pair().await;
    let workspace = tempfile::tempdir().expect("workspace");
    let parent = create_parent(&b, workspace.path()).await;
    let view = b
        .subagents
        .spawn(spawn_on(
            &parent,
            "Studio",
            HarnessKind::Opencode,
            "delegate",
        ))
        .await
        .expect("spawn on Studio");
    let id = view.subagent_id.clone();
    let child = view.child_thread_id.clone().expect("child thread");
    wait_for_parent_card(&b.manager, &parent, &id).await;

    // The child starts a subagent of its own there, which asks too.
    let grandchild = a
        .subagents
        .spawn(SpawnSubagentRequest {
            parent_thread: child.clone(),
            task: "ask".into(),
            harness: Some(HarnessKind::Opencode),
            host: None,
            workspace: None,
            model: None,
            reasoning_effort: None,
            fast: None,
            isolation: SubagentIsolation::Shared,
            context: Default::default(),
            budget: Default::default(),
            launch: Default::default(),
        })
        .await
        .expect("a grandchild on Studio");
    let asker = grandchild.subagent_id.as_str().to_owned();
    let card_for = |events: &[rein_daemon::journal::WireEvent]| {
        events.iter().find_map(|wire| match &wire.event {
            Event::ApprovalRequested {
                approval_id,
                native_subagent: Some(nested),
                ..
            } if nested == &asker => Some(approval_id.clone()),
            _ => None,
        })
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let card = loop {
        let events = b
            .manager
            .get_thread(&parent, 0)
            .await
            .expect("parent")
            .events;
        if let Some(card) = card_for(&events) {
            break card;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the grandchild never asked"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };

    // The child returns (stopped there) while its subagent still asks.
    a.subagents.cancel(&id).await.expect("the child ends");
    wait_for(&b.subagents, &id, "the child to end", |view| {
        view.is_terminal()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        resolved(&b.manager, &parent, Some(&card)).await,
        0,
        "the grandchild's card stays while it runs"
    );
    b.manager
        .respond_approval(&parent, &card, ApprovalDecision::Approve, None, None)
        .await
        .expect("answered from the parent's card");
    wait_resolved(&b.manager, &parent, Some(&card)).await;

    a.stop().await;
    b.stop().await;
}

/// A computer is named by its exact id first; a name two computers share is
/// refused with their ids, and this computer's own name means here.
#[tokio::test]
async fn computers_resolve_by_exact_id_and_never_by_a_shared_name() {
    let (a, b, _a_dir, _b_dir) = pair().await;
    let workspace = tempfile::tempdir().expect("workspace");
    let parent = create_parent(&b, workspace.path()).await;

    // This computer by its own name runs here, and the capabilities name it.
    let computers = b.subagents.capabilities().await;
    assert_eq!(computers[0].name, "Laptop");
    assert!(computers[0].here);
    let mut here = spawn_on(&parent, "laptop", HarnessKind::Codex, "here");
    here.workspace = None;
    let view = b.subagents.spawn(here).await.expect("spawn here");
    assert!(view.remote.is_none(), "{view:?}");

    // A second computer also called Studio.
    let twin = rein_daemon::mcp_peers::Peer {
        host: HostId::new("host_twin"),
        name: "Studio".into(),
        ..a.as_peer()
    };
    b.mcp
        .peers()
        .replace_source("static", vec![a.as_peer(), twin]);
    let error = b
        .subagents
        .spawn(spawn_on(&parent, "Studio", HarnessKind::Codex, "which?"))
        .await
        .expect_err("ambiguous");
    let message = error.to_string();
    assert!(
        message.contains("host_studio") && message.contains("host_twin"),
        "{message}"
    );
    let view = b
        .subagents
        .spawn(spawn_on(
            &parent,
            "host_studio",
            HarnessKind::Codex,
            "this one",
        ))
        .await
        .expect("by its id");
    assert_eq!(view.host, a.host);

    a.stop().await;
    b.stop().await;
}

/// A follow-up takes the parent's mode as it is for the calling turn, never
/// the mode an earlier run had: a supervised turn never resumes a child that
/// once ran with full access at full access (ADR-157).
#[tokio::test]
async fn a_remote_follow_up_takes_the_parents_mode_now() {
    let (a, b, _a_dir, _b_dir) = pair().await;
    let workspace = tempfile::tempdir().expect("workspace");
    let parent = create_parent(&b, workspace.path()).await;
    let view = b
        .subagents
        .spawn(spawn_on(&parent, "Studio", HarnessKind::Codex, "first"))
        .await
        .expect("spawn on Studio");
    let id = view.subagent_id.clone();
    let child = view.child_thread_id.clone().expect("child thread");
    wait_for(&b.subagents, &id, "the first run", |view| {
        view.is_terminal()
    })
    .await;
    let mode_there = || async {
        a.manager
            .thread_meta(&child)
            .await
            .expect("the child on Studio")
            .runtime_mode
    };
    assert_eq!(mode_there().await, RuntimeMode::FullAccess);

    b.manager
        .set_thread_runtime_mode(&parent, RuntimeMode::ApprovalRequired)
        .await
        .expect("supervise the parent");
    b.subagents
        .follow_up(&id, "again", None)
        .await
        .expect("follow up");
    wait_for(&b.subagents, &id, "the follow-up", |view| {
        view.is_terminal()
    })
    .await;
    assert_eq!(mode_there().await, RuntimeMode::ApprovalRequired);

    a.stop().await;
    b.stop().await;
}

/// Work a revoked sign-in asked for never leaves this computer: the other
/// computer cannot check this one's grants, so they are checked here.
#[tokio::test]
async fn a_revoked_grant_sends_nothing_to_another_computer() {
    let (a, b, _a_dir, _b_dir) = pair().await;
    let workspace = tempfile::tempdir().expect("workspace");
    let parent = create_parent(&b, workspace.path()).await;
    let revoked = rein_mcp::provider::ToolAdmission {
        turn_id: None,
        grant: Some(rein_protocol::WorkGrant {
            client_id: "client".into(),
            family: "no-such-family".into(),
            ceiling: None,
        }),
        ceiling: None,
    };
    let error = b
        .subagents
        .spawn_admitted(
            spawn_on(&parent, "Studio", HarnessKind::Codex, "x"),
            revoked.clone(),
        )
        .await
        .expect_err("refused");
    assert!(error.to_string().contains("revoked"), "{error}");
    assert!(a.subagents.list(None, true).await.is_empty());

    let view = b
        .subagents
        .spawn(spawn_on(&parent, "Studio", HarnessKind::Codex, "y"))
        .await
        .expect("spawn on Studio");
    let id = view.subagent_id.clone();
    wait_for(&b.subagents, &id, "the first run", |view| {
        view.is_terminal()
    })
    .await;
    let error = b
        .subagents
        .follow_up(&id, "again", Some(revoked))
        .await
        .expect_err("refused");
    assert!(error.to_string().contains("revoked"), "{error}");

    a.stop().await;
    b.stop().await;
}

#[tokio::test]
async fn stopping_a_remote_child_stops_it_there() {
    let (a, b, _a_dir, _b_dir) = pair().await;
    let workspace = tempfile::tempdir().expect("workspace");
    let parent = create_parent(&b, workspace.path()).await;
    let view = b
        .subagents
        .spawn(spawn_on(
            &parent,
            "Studio",
            HarnessKind::Opencode,
            "run forever",
        ))
        .await
        .expect("spawn on Studio");
    let id = view.subagent_id.clone();
    let card = wait_for_parent_card(&b.manager, &parent, &id).await;

    let stopped = b.subagents.cancel(&id).await.expect("cancel");
    assert_eq!(stopped.state, SubagentState::Cancelled, "{stopped:?}");
    let there = wait_for(&a.subagents, &id, "cancelled there", |view| {
        view.is_terminal()
    })
    .await;
    assert_eq!(there.state, SubagentState::Cancelled, "{there:?}");
    // The parent's card for it came down with it.
    wait_resolved(&b.manager, &parent, Some(&card)).await;

    a.stop().await;
    b.stop().await;
}

#[tokio::test]
async fn a_remote_child_is_followed_again_after_its_computer_restarts() {
    let (a, b, a_dir, _b_dir) = pair().await;
    let workspace = tempfile::tempdir().expect("workspace");
    let parent = create_parent(&b, workspace.path()).await;
    let view = b
        .subagents
        .spawn(spawn_on(
            &parent,
            "Studio",
            HarnessKind::Opencode,
            "wait for me",
        ))
        .await
        .expect("spawn on Studio");
    let id = view.subagent_id.clone();
    let card = wait_for_parent_card(&b.manager, &parent, &id).await;

    // The other computer drops off the account's list (in a real outage its
    // socket dies; in-process, the stopped daemon's sessions would live on):
    // the record says it is out of reach and keeps its state.
    b.mcp.peers().replace_source("static", Vec::new());
    let identity = a.identity.clone();
    a.stop().await;
    let away = wait_for(&b.subagents, &id, "out of reach", |view| {
        view.remote.as_ref().is_some_and(|remote| !remote.reachable)
    })
    .await;
    assert!(!away.is_terminal(), "{away:?}");

    // It comes back (on a new port), its restart ended the child, and the
    // parent learns that once the link is up again.
    let a = boot("Studio", a_dir.path().to_path_buf(), identity).await;
    link(&a, &b);
    let ended = wait_for(&b.subagents, &id, "the restart's outcome", |view| {
        view.is_terminal() && view.remote.as_ref().is_some_and(|remote| remote.reachable)
    })
    .await;
    assert_eq!(ended.state, SubagentState::Failed, "{ended:?}");
    assert!(
        ended
            .result
            .as_ref()
            .and_then(|result| result.error.as_deref())
            .is_some_and(|error| error.contains("restarted")),
        "{ended:?}"
    );
    wait_resolved(&b.manager, &parent, Some(&card)).await;

    a.stop().await;
    b.stop().await;
}

#[tokio::test]
async fn the_parents_computer_restarting_resyncs_its_remote_children() {
    let (a, b, _a_dir, b_dir) = pair().await;
    let workspace = tempfile::tempdir().expect("workspace");
    let parent = create_parent(&b, workspace.path()).await;
    let view = b
        .subagents
        .spawn(spawn_on(
            &parent,
            "Studio",
            HarnessKind::Opencode,
            "keep going",
        ))
        .await
        .expect("spawn on Studio");
    let id = view.subagent_id.clone();
    wait_for_parent_card(&b.manager, &parent, &id).await;

    let identity = b.identity.clone();
    b.stop().await;
    let b = boot("Laptop", b_dir.path().to_path_buf(), identity).await;
    // Restored as out of reach, not failed: it kept running there.
    let restored = b.subagents.get(&id).await.expect("restored record");
    assert!(!restored.is_terminal(), "{restored:?}");
    assert!(
        restored
            .remote
            .as_ref()
            .is_some_and(|remote| !remote.reachable),
        "{restored:?}"
    );
    link(&a, &b);
    wait_for(&b.subagents, &id, "resynced", |view| {
        view.state == SubagentState::AwaitingApproval
            && view.remote.as_ref().is_some_and(|remote| remote.reachable)
    })
    .await;
    // The waiting hand is back on the parent's card, and answering it works.
    let card = wait_for_parent_card(&b.manager, &parent, &id).await;
    // The card is raised again by the resync, a moment after the state.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        match b
            .manager
            .respond_approval(&parent, &card, ApprovalDecision::Deny, None, None)
            .await
        {
            Ok(()) => break,
            Err(error) => {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "answering after the restart: {error}"
                );
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
    }
    let child = view.child_thread_id.clone().expect("child");
    wait_resolved(&a.manager, &child, None).await;

    a.stop().await;
    b.stop().await;
}

#[tokio::test]
async fn a_computer_that_does_not_know_this_one_refuses_its_subagents() {
    let (a, b, _a_dir, _b_dir) = pair().await;
    // Studio no longer lists the laptop as one of the account's computers.
    a.mcp.peers().replace_source("static", Vec::new());
    let workspace = tempfile::tempdir().expect("workspace");
    let parent = create_parent(&b, workspace.path()).await;
    let error = b
        .subagents
        .spawn(spawn_on(&parent, "Studio", HarnessKind::Codex, "sneak in"))
        .await
        .expect_err("refused");
    assert!(error.to_string().contains("can't reach Studio"), "{error}");
    assert!(
        a.manager
            .list_threads(&ThreadFilter::default())
            .await
            .is_empty(),
        "nothing started on Studio"
    );
    assert!(b.subagents.list(Some(&parent), true).await.is_empty());

    a.stop().await;
    b.stop().await;
}

async fn allow_coordination(daemon: &TestDaemon, enabled: bool) {
    daemon
        .mcp
        .handle(rein_protocol::McpRequest::SetAgentCapability {
            capability: rein_protocol::mcp::AgentCapability::ThreadCoordination,
            enabled,
        })
        .await
        .expect("change the switch");
}

/// One computer lists another's threads only while both allow thread
/// coordination, and sees what that computer's own agents could reach.
#[tokio::test]
async fn threads_are_listed_between_computers_only_while_both_allow_it() {
    use rein_daemon::subagents::wire::RemoteThreadsQuery;
    let (a, b, _a_dir, _b_dir) = pair().await;
    let project = a.project.path().canonicalize().expect("project");
    let there = create_parent(&a, &project).await;
    let elsewhere = tempfile::tempdir().expect("elsewhere");
    let other = create_parent(&a, elsewhere.path()).await;
    // A child the laptop runs on Studio is not one of Studio's own threads.
    let workspace = tempfile::tempdir().expect("workspace");
    let parent = create_parent(&b, workspace.path()).await;
    let child = b
        .subagents
        .spawn(spawn_on(&parent, "Studio", HarnessKind::Codex, "help"))
        .await
        .expect("spawn")
        .child_thread_id
        .expect("a child thread");

    let query = |project: Option<&str>| RemoteThreadsQuery {
        project: project.map(str::to_owned),
        limit: 20,
        ..RemoteThreadsQuery::default()
    };
    let list = |project: Option<&'static str>| b.subagents.remote_threads("Studio", query(project));

    let error = list(None).await.expect_err("off on both").to_string();
    assert!(!error.starts_with("Studio"), "{error}");
    // Studio's switch alone does not let the laptop ask.
    allow_coordination(&a, true).await;
    let error = list(None).await.expect_err("off on the laptop").to_string();
    assert!(!error.starts_with("Studio"), "{error}");
    // Nor does the laptop's alone make Studio answer.
    allow_coordination(&a, false).await;
    allow_coordination(&b, true).await;
    let error = list(None).await.expect_err("off on Studio").to_string();
    assert!(error.starts_with("Studio: "), "{error}");

    allow_coordination(&a, true).await;
    let found = list(None).await.expect("both allow it");
    assert_eq!(found.host, a.host);
    assert_eq!(found.name, "Studio");
    let ids: Vec<&ThreadId> = found
        .page
        .threads
        .iter()
        .map(|thread| &thread.thread_id)
        .collect();
    assert_eq!(ids.len(), 2, "{ids:?}");
    assert!(ids.contains(&&there) && ids.contains(&&other), "{ids:?}");
    assert!(!ids.contains(&&child), "{ids:?}");
    assert_eq!(found.page.projects[0].name, "api");

    let found = list(Some("api")).await.expect("one project");
    assert_eq!(found.page.threads.len(), 1);
    assert_eq!(found.page.threads[0].thread_id, there);

    // Turning it off on Studio takes effect on the next request.
    allow_coordination(&a, false).await;
    assert!(list(None).await.is_err());

    // So does Studio no longer counting the laptop as the account's.
    allow_coordination(&a, true).await;
    a.mcp.peers().replace_source("static", Vec::new());
    assert!(list(None).await.is_err());

    a.stop().await;
    b.stop().await;
}

/// One computer reads another's free memory and CPU only while the person
/// lets agents manage computers on both, and gets totals only.
#[tokio::test]
async fn load_is_read_between_computers_only_while_both_allow_it() {
    async fn allow(daemon: &TestDaemon, enabled: bool) {
        daemon
            .mcp
            .handle(rein_protocol::McpRequest::SetAgentCapability {
                capability: rein_protocol::mcp::AgentCapability::EnvironmentManagement,
                enabled,
            })
            .await
            .expect("change the switch");
    }
    let (a, b, _a_dir, _b_dir) = pair().await;
    let project = a.project.path().canonicalize().expect("project");
    create_parent(&a, &project).await;
    let read = || b.subagents.remote_machine_load("Studio");

    // The laptop's own switch is off: Studio is not asked.
    allow(&a, true).await;
    let error = read().await.expect_err("off on the laptop").to_string();
    assert!(!error.starts_with("Studio"), "{error}");
    allow(&a, false).await;
    allow(&b, true).await;
    let error = read().await.expect_err("off on Studio").to_string();
    assert!(error.starts_with("Studio: "), "{error}");

    allow(&a, true).await;
    let found = read().await.expect("both allow it");
    assert_eq!(found.host, a.host);
    assert_eq!(found.name, "Studio");
    assert_eq!(found.load.platform, std::env::consts::OS);
    let sent = serde_json::to_string(&found.load).expect("json");
    assert!(!sent.contains(&project.display().to_string()), "{sent}");

    // Studio no longer counts the laptop as the account's.
    a.mcp.peers().replace_source("static", Vec::new());
    assert!(read().await.is_err());
    a.stop().await;
    b.stop().await;
}

/// GPT P0 r4: a child running on Studio under the laptop's sign-in stays
/// bound to it for its whole life there. After its result, a background task
/// wakes its session: that turn is stopped, and nothing it (or any other
/// caller with the child's own MCP token) asks to delegate is admitted,
/// neither a helper on Studio nor work on another computer.
#[tokio::test]
async fn a_peer_child_delegates_nothing_after_its_run() {
    let (claude, injector) = FakeHarness::new().with_event_injector();
    let (a, b, _a_dir, _b_dir) = pair_with(vec![claude]).await;
    let (_client, grant) = live_grant(&b);
    let workspace = tempfile::tempdir().expect("workspace");
    let parent = create_parent(&b, workspace.path()).await;
    let view = b
        .subagents
        .spawn_admitted(
            spawn_on(&parent, "Studio", HarnessKind::ClaudeCode, "reply"),
            under(&grant),
        )
        .await
        .expect("spawn on Studio");
    let id = view.subagent_id.clone();
    let child = view.child_thread_id.clone().expect("child thread");
    let done = wait_for(&b.subagents, &id, "the child's answer", |view| {
        view.is_terminal()
    })
    .await;
    assert_eq!(done.state, SubagentState::Completed, "{done:?}");

    // A background task wakes the child's session by itself.
    let mut events = a.manager.subscribe();
    injector.emit(HarnessEvent::ProviderTurnStarted);
    let said = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let wire = events.recv().await.expect("events");
            if wire.thread_id == child
                && let Event::Error { message, .. } = wire.event
            {
                return message;
            }
        }
    })
    .await
    .expect("the provider's own turn was refused");
    assert!(said.contains("did not confirm"), "{said}");

    // The child's own MCP token, between or during its turns.
    let rpc = thread_rpc(&a, &child);
    let before = a.subagents.list(None, true).await.len();
    for (host, what) in [(None, "a helper on Studio"), (Some("Laptop"), "the laptop")] {
        let mut arguments = json!({"task": "help", "harness": "claude_code"});
        if let Some(host) = host {
            arguments["host"] = json!(host);
            arguments["workspace"] = json!("api");
        }
        let answer = rpc(
            "tools/call",
            json!({"name": "rein__spawn_subagent", "arguments": arguments}),
        )
        .await;
        assert!(
            answer["result"]["structuredContent"]["subagent"].is_null(),
            "{what} was started: {answer}"
        );
        assert!(
            answer.to_string().contains("did not confirm"),
            "{what}: {answer}"
        );
    }
    assert_eq!(a.subagents.list(None, true).await.len(), before);
    assert_eq!(
        b.subagents.list(None, true).await.len(),
        1,
        "nothing reached the laptop"
    );
    drop(rpc);

    a.stop().await;
    b.stop().await;
}

/// Opus P1 r5: a run the laptop itself starts replaces the thread's binding
/// on Studio. A child an outside agent's grant started, followed up by the
/// person on the laptop with no grant, runs: the laptop checked that run, as
/// it checks a spawn without a grant, so the first run's closed family does
/// not refuse it. A later follow-up under a grant binds the thread again.
#[tokio::test]
async fn the_parents_follow_up_without_a_grant_replaces_the_binding() {
    let (a, b, _a_dir, _b_dir) = pair().await;
    let (_client, grant) = live_grant(&b);
    let workspace = tempfile::tempdir().expect("workspace");
    let parent = create_parent(&b, workspace.path()).await;
    let view = b
        .subagents
        .spawn_admitted(
            spawn_on(&parent, "Studio", HarnessKind::Codex, "reply with pong"),
            under(&grant),
        )
        .await
        .expect("spawn on Studio");
    let id = view.subagent_id.clone();
    let child = view.child_thread_id.clone().expect("child thread");
    let done = wait_for(&b.subagents, &id, "the first run", |view| {
        view.is_terminal()
    })
    .await;
    assert_eq!(done.state, SubagentState::Completed, "{done:?}");

    b.subagents
        .follow_up(&id, "and once more", None)
        .await
        .expect("follow up from the laptop");
    let again = wait_for(&b.subagents, &id, "the follow-up to finish", |view| {
        view.is_terminal() && view.started_at != done.started_at
    })
    .await;
    assert_eq!(again.state, SubagentState::Completed, "{again:?}");
    assert!(
        again
            .result
            .as_ref()
            .is_some_and(|result| result.text.contains("echo: and once more")),
        "{again:?}"
    );
    // Studio ran it unbound: the child's own tool calls carry no grant now.
    let (_, bound) = a.manager.tool_admission(&child).await;
    assert!(bound.is_none(), "{bound:?}");

    // A follow-up under a grant binds the thread to it again.
    b.subagents
        .follow_up(&id, "and again", Some(under(&grant)))
        .await
        .expect("follow up under the grant");
    let third = wait_for(&b.subagents, &id, "the third run", |view| {
        view.is_terminal() && view.started_at != again.started_at
    })
    .await;
    assert_eq!(third.state, SubagentState::Completed, "{third:?}");
    let (_, bound) = a.manager.tool_admission(&child).await;
    assert!(
        bound.is_some_and(|bound| rein_daemon::threads::is_peer_grant_family(&bound.family)),
        "the vouched follow-up binds the thread"
    );

    a.stop().await;
    b.stop().await;
}

/// The child the laptop's `spawn` started, once Studio has its record; the
/// spawn itself runs on, as its answer may wait for Studio's harness.
async fn spawn_held(
    a: &TestDaemon,
    b: &TestDaemon,
    request: SpawnSubagentRequest,
    grant: &rein_protocol::WorkGrant,
) -> SubagentId {
    let before: Vec<SubagentId> = a
        .subagents
        .list(None, true)
        .await
        .into_iter()
        .map(|view| view.subagent_id)
        .collect();
    let subagents = Arc::clone(&b.subagents);
    let admission = under(grant);
    tokio::spawn(async move {
        let _ = subagents.spawn_admitted(request, admission).await;
    });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(view) = a
            .subagents
            .list(None, true)
            .await
            .into_iter()
            .find(|view| !before.contains(&view.subagent_id))
        {
            return view.subagent_id;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "Studio never started it"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Studio's run ended refused, before its prompt reached the harness.
async fn refused_there(a: &TestDaemon, id: &SubagentId) {
    let view = wait_for(&a.subagents, id, "the refusal", |view| view.is_terminal()).await;
    assert_ne!(view.state, SubagentState::Completed, "{view:?}");
    let error = view
        .result
        .as_ref()
        .and_then(|result| result.error.clone())
        .unwrap_or_default();
    assert!(error.contains("did not confirm"), "{error}");
}

/// GPT P1 / Opus P1 r4: Studio admits a run the laptop's sign-in vouched for
/// only on the laptop's own fresh answer, over a live path, right before the
/// first write. A revoke on the laptop after the run was sent is heard
/// there; a real transport detach (the logical session kept) refuses the
/// write; and once the laptop is back, a follow-up is decided afresh by the
/// laptop's own grant store.
#[tokio::test]
async fn the_parents_computer_decides_each_run_over_the_live_link() {
    let (claude, claude_gate) = FakeHarness::new().with_start_gate();
    let (claude, claude_sends) = claude.with_send_count();
    let (codex, codex_gate) = FakeHarness::new()
        .with_kind(HarnessKind::Codex)
        .with_start_gate();
    let (codex, codex_sends) = codex.with_send_count();
    let (a, b, _a_dir, _b_dir) = pair_with(vec![claude, codex]).await;
    let workspace = tempfile::tempdir().expect("workspace");
    let parent = create_parent(&b, workspace.path()).await;

    // Revoked on the laptop while Studio holds the first write.
    let (revoked_client, revoked) = live_grant(&b);
    let first = spawn_held(
        &a,
        &b,
        spawn_on(&parent, "Studio", HarnessKind::ClaudeCode, "reply"),
        &revoked,
    )
    .await;
    b.outside
        .store()
        .revoke_client(&revoked_client)
        .expect("revoke on the laptop");
    claude_gate.release();
    refused_there(&a, &first).await;
    assert_eq!(claude_sends.get(), 0, "the revoked run wrote nothing");

    // The real path drops while Studio holds the next first write; the
    // logical session stays and could resume, but nothing is confirmed over
    // a session with no path.
    let (_client, grant) = live_grant(&b);
    let second = spawn_held(
        &a,
        &b,
        spawn_on(&parent, "Studio", HarnessKind::Codex, "reply"),
        &grant,
    )
    .await;
    a.secure.hold_paths(true);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while a.secure.attached_paths() > 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the path never dropped"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let released = tokio::time::Instant::now();
    codex_gate.release();
    refused_there(&a, &second).await;
    assert_eq!(codex_sends.get(), 0, "nothing was written without a path");
    // Refused because the session has no path, not after waiting out an
    // answer that could not come.
    assert!(
        released.elapsed() < Duration::from_secs(3),
        "the write waited {:?} on a session with no path",
        released.elapsed()
    );

    // The laptop is back on the same session: a follow-up is asked afresh,
    // and the laptop's own store says yes.
    a.secure.hold_paths(false);
    wait_for(
        &b.subagents,
        &second,
        "the laptop to hear the refusal",
        |view| view.is_terminal(),
    )
    .await;
    b.subagents
        .follow_up(&second, "try again", Some(under(&grant)))
        .await
        .expect("follow up");
    let done = wait_for(&b.subagents, &second, "the follow-up's answer", |view| {
        view.is_terminal()
    })
    .await;
    assert_eq!(done.state, SubagentState::Completed, "{done:?}");
    assert_eq!(codex_sends.get(), 1, "the confirmed write went through");

    a.stop().await;
    b.stop().await;
}

/// GPT P1 r4: the laptop stops a child while Studio is out of reach; the
/// stop reaches Studio once it is back. A follow-up after that starts a new
/// run, which is not the stopped one, so the laptop confirms its grant.
#[tokio::test]
async fn a_follow_up_after_an_offline_stop_is_confirmed() {
    // OpenCode on Studio asks once and then waits, so the child is working.
    let (opencode, sends) = FakeHarness::with_events(vec![HarnessEvent::ApprovalRequested {
        approval_id: "a1".into(),
        kind: ApprovalKind::Command,
        prompt: "run the remote command".into(),
        options: Vec::<ApprovalOption>::new(),
        native_subagent: None,
        questions: Vec::new(),
    }])
    .with_kind(HarnessKind::Opencode)
    .with_send_count();
    let (a, b, _a_dir, _b_dir) = pair_with(vec![opencode]).await;
    let (_client, grant) = live_grant(&b);
    let workspace = tempfile::tempdir().expect("workspace");
    let parent = create_parent(&b, workspace.path()).await;
    let view = b
        .subagents
        .spawn_admitted(
            spawn_on(&parent, "Studio", HarnessKind::Opencode, "build it"),
            under(&grant),
        )
        .await
        .expect("spawn on Studio");
    let id = view.subagent_id.clone();
    wait_for(&a.subagents, &id, "the child to ask", |view| {
        view.agent_state == rein_protocol::AgentState::AwaitingApproval
    })
    .await;
    // The fake asks as its session starts, before the prompt is written, and
    // Studio writes the prompt only once the laptop has confirmed its grant.
    // Going offline before that write lands would leave the first prompt
    // unwritten (its confirmation goes unanswered), so the one follow-up
    // below could never make two writes.
    tokio::time::timeout(Duration::from_secs(20), sends.wait_for(1))
        .await
        .expect("the first prompt was written on Studio");

    // Studio drops off the account's list of reachable computers.
    let mut offline = a.as_peer();
    offline.online = false;
    b.mcp.peers().replace_source("static", vec![offline]);
    let stopped = b.subagents.cancel(&id).await.expect("stop here");
    assert_eq!(stopped.state, SubagentState::Cancelled, "{stopped:?}");

    // Studio is back: the owed stop reaches it, and then a follow-up runs.
    link(&a, &b);
    wait_for(&a.subagents, &id, "the owed stop there", |view| {
        view.is_terminal()
    })
    .await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        match b
            .subagents
            .follow_up(&id, "carry on", Some(under(&grant)))
            .await
        {
            Ok(_) => break,
            Err(error) if error.to_string().contains("has not confirmed") => {
                assert!(tokio::time::Instant::now() < deadline, "{error}");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(error) => panic!("the follow-up was refused: {error}"),
        }
    }
    // The follow-up's prompt was confirmed and written there.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while sends.get() < 2 {
        let view = a.subagents.get(&id).await;
        assert!(
            !view.as_ref().is_some_and(|view| view.is_terminal()),
            "the laptop refused its own follow-up: {view:?}"
        );
        assert!(
            tokio::time::Instant::now() < deadline,
            "the follow-up was never written"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn thread_move_has_one_live_copy_across_two_noise_daemons() {
    use rein_protocol::MovePhase;
    let (harness, prompts) = FakeHarness::new().with_sent_prompts();
    let detection = harness.account_limits();
    let (studio, laptop, _a, _b) = pair_with(vec![harness]).await;
    for (here, there) in [(&studio, &laptop), (&laptop, &studio)] {
        let mut peer = there.as_peer();
        peer.machine_id = Some(there.name.clone());
        here.mcp.peers().replace_source("static", vec![peer]);
        here.manager
            .set_thread_lifecycle_settings(rein_protocol::ThreadLifecycleSettings {
                thread_moves: Some(true),
                ..Default::default()
            })
            .await
            .unwrap();
    }
    let source = laptop.project.path();
    let git = |path: &std::path::Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(path)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(source, &["init", "-b", "main"]);
    std::fs::write(source.join("file"), "base").unwrap();
    git(source, &["add", "."]);
    git(
        source,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-m",
            "base",
        ],
    );
    git(
        source,
        &["clone", ".", studio.project.path().to_str().unwrap()],
    );
    for path in [source, studio.project.path()] {
        git(
            path,
            &[
                "config",
                "remote.origin.url",
                "https://github.com/example/rein-move.git",
            ],
        );
    }
    git(source, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    git(source, &["switch", "-c", "feature/move"]);
    std::fs::write(source.join("untracked"), [0, 255, 1]).unwrap();
    let id = create_parent(&laptop, source).await;
    laptop.manager.pin_thread(&id, None).await.unwrap();
    // A finished child in a worktree of its own travels as a record (ADR-279).
    let child = laptop
        .subagents
        .spawn(SpawnSubagentRequest {
            host: None,
            workspace: None,
            isolation: SubagentIsolation::Worktree,
            ..spawn_on(&id, "", HarnessKind::ClaudeCode, "fix the parser")
        })
        .await
        .unwrap();
    wait_for(
        &laptop.subagents,
        &child.subagent_id,
        "the child's end",
        |view| view.is_terminal(),
    )
    .await;
    laptop.subagents.note_result_read(&child.subagent_id).await;
    detection.time_out_detect(true);
    let unavailable = laptop.subagents.thread_move_options(&id).await.unwrap();
    assert_eq!(
        unavailable[0].reason,
        Some(rein_protocol::MoveFailure::HarnessTimeout)
    );
    assert!(unavailable[0].projects.is_empty());
    detection.time_out_detect(false);
    let options = laptop.subagents.thread_move_options(&id).await.unwrap();
    assert_eq!(options.len(), 1);
    let target = &options[0];
    assert_eq!(target.reason, None);
    let project = target.projects[0].id.clone();
    laptop
        .subagents
        .move_thread_to_computer(id.clone(), target.computer.clone(), project)
        .await
        .unwrap();
    let arrived = tokio::time::timeout(Duration::from_secs(90), async {
        loop {
            let state = laptop
                .manager
                .thread_summary(&id)
                .await
                .unwrap()
                .computer_move
                .unwrap();
            match state.phase {
                MovePhase::Departed { thread_id } => break thread_id,
                MovePhase::Failed { reason } => panic!("move failed: {reason:?}"),
                _ => tokio::time::sleep(Duration::from_millis(30)).await,
            }
        }
    })
    .await
    .unwrap();
    let carried = studio.subagents.list(Some(&arrived), true).await;
    assert_eq!(carried.len(), 1);
    assert_eq!(carried[0].task, "fix the parser");
    assert_eq!(carried[0].branch, child.branch);
    assert_eq!(carried[0].parent_thread_id, arrived);
    let landing = carried[0].result.as_ref().unwrap().landing.as_ref();
    // It committed nothing, so its branch ends in the thread's own history.
    assert_eq!(
        landing.unwrap().state,
        rein_protocol::SubagentLandingState::InThread
    );
    let record = &carried[0].subagent_id;
    assert_eq!(
        studio.subagents.get(record).await.as_ref(),
        Some(&carried[0])
    );
    assert!(
        studio
            .subagents
            .follow_up(record, "again", None)
            .await
            .is_err()
    );
    let row = studio.manager.thread_summary(&arrived).await.unwrap();
    assert!(row.pinned);
    assert_eq!(row.runtime_mode, RuntimeMode::FullAccess);
    assert_eq!(row.branch.as_deref(), Some("feature/move"));
    assert_eq!(
        std::fs::read(std::path::Path::new(&row.workspace_path).join("untracked")).unwrap(),
        [0, 255, 1]
    );
    assert!(
        laptop
            .manager
            .send_message(&id, "old".into(), vec![])
            .await
            .is_err()
    );
    studio
        .manager
        .send_message(&arrived, "new".into(), vec![])
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while prompts.get().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(prompts.get()[0].contains("parent thread"));
    assert!(prompts.get()[0].contains("new checkout"));
    assert!(prompts.get()[0].contains("fix the parser"));
    laptop.stop().await;
    studio.stop().await;
}
