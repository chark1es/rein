//! Cross-harness subagent integration through the real MCP hub (ADR-038).
//!
//! The parent and child are both [`FakeHarness`] adapters, but every tool call
//! travels the shipping path: a streamable-HTTP POST to the daemon's `/mcp`
//! endpoint, authenticated with a bearer token minted for the parent thread.
//! That proves token scope, `rein__*` tool registration, supervision, approval
//! mirroring and the worktree lifecycle without spending model tokens.

use std::sync::Arc;
use std::time::Duration;

use rein_core::LifecycleSettings;
use rein_daemon::config::Config;
use rein_daemon::daemon::DaemonBuilder;
use rein_daemon::harnesses::{HarnessCatalog, StaticHarnessCatalog};
use rein_daemon::hosts::HostInventory;
use rein_daemon::threads::{NewThread, ThreadManager, ThreadManagerOptions};
use rein_harness::{FakeHarness, HarnessEvent};
use rein_mcp::session::McpScope;
use rein_protocol::{
    AgentState, ApprovalDecision, ApprovalKind, ApprovalOption, AutoResumePolicy, Event,
    HarnessKind, Item, RuntimeMode, SubagentId, SubagentState, ThreadFilter, ThreadId, TurnStatus,
    Usage, UsageGroupBy, UsageScope,
};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

struct TestDaemon {
    addr: std::net::SocketAddr,
    manager: Arc<ThreadManager>,
    subagents: Arc<rein_daemon::subagents::SubagentManager>,
    mcp: Arc<rein_daemon::mcp::McpService>,
    data_dir: std::path::PathBuf,
    shutdown: Option<oneshot::Sender<()>>,
    task: JoinHandle<anyhow::Result<()>>,
    _dir: Option<tempfile::TempDir>,
}

impl TestDaemon {
    async fn stop(mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        let _ = self.task.await;
    }
}

fn git_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let run = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?} failed");
    };
    run(&["init", "-q"]);
    run(&["config", "user.email", "subagents@rein.invalid"]);
    run(&["config", "user.name", "rein subagents"]);
    std::fs::write(dir.path().join("README.md"), "# subagents\n").expect("write readme");
    run(&["add", "README.md"]);
    run(&["commit", "-q", "-m", "init"]);
    dir
}

fn catalog() -> Arc<StaticHarnessCatalog> {
    let mut catalog = StaticHarnessCatalog::new();
    catalog.register(Arc::new(FakeHarness::new()));
    catalog.register(Arc::new(FakeHarness::new().with_kind(HarnessKind::Codex)));
    catalog.register(Arc::new(
        FakeHarness::with_events(vec![HarnessEvent::ApprovalRequested {
            approval_id: "a1".into(),
            kind: ApprovalKind::Command,
            prompt: "run the child command".into(),
            options: Vec::<ApprovalOption>::new(),
            native_subagent: None,
            questions: Vec::new(),
        }])
        .with_kind(HarnessKind::Opencode),
    ));
    Arc::new(catalog)
}

async fn boot() -> TestDaemon {
    boot_with_catalog(catalog()).await
}

async fn boot_with_catalog(catalog: Arc<StaticHarnessCatalog>) -> TestDaemon {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut daemon = boot_in(dir.path().to_path_buf(), catalog).await;
    daemon._dir = Some(dir);
    daemon
}

async fn boot_in(data_dir: std::path::PathBuf, catalog: Arc<StaticHarnessCatalog>) -> TestDaemon {
    boot_in_with(data_dir, catalog, None).await
}

/// [`boot_in`] that reads Claude Code's and Codex's own folders at `homes`.
async fn boot_in_with(
    data_dir: std::path::PathBuf,
    catalog: Arc<StaticHarnessCatalog>,
    homes: Option<(std::path::PathBuf, std::path::PathBuf)>,
) -> TestDaemon {
    let config = Config {
        data_dir: data_dir.clone(),
        bind: "127.0.0.1:0".parse().expect("bind"),
        extra_bind: None,
        log_level: "off".to_owned(),
        tailscale: rein_daemon::remote::TailscaleMode::Auto,
        network_access: None,
        network_port: 0,
    };
    let options = ThreadManagerOptions {
        settings: LifecycleSettings::default()
            .with_working_exit_grace(chrono::TimeDelta::milliseconds(200)),
        tick_interval: Duration::from_millis(20),
        clock: None,
    };
    let mut builder = DaemonBuilder::new(config)
        // Titles never spawn the machine's own claude or codex.
        .without_title_agents()
        .with_catalog(catalog)
        .with_lifecycle(options);
    if let Some((claude, codex)) = homes {
        builder = builder.with_harness_homes(claude, codex);
    }
    let daemon = builder.build().await.expect("build daemon");
    let manager = daemon.manager();
    let subagents = daemon.subagents();
    let mcp = daemon.mcp();
    let bound = daemon.bind().await.expect("bind daemon");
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
        manager,
        subagents,
        mcp,
        data_dir,
        shutdown: Some(shutdown),
        task,
        _dir: None,
    }
}

/// A raw streamable-HTTP MCP client authenticated as one harness session.
struct HubClient {
    url: String,
    token: String,
    http: reqwest::Client,
}

impl HubClient {
    fn new(daemon: &TestDaemon, parent: &ThreadId) -> Self {
        let catalog = Arc::new(StaticHarnessCatalog::new());
        let host = HostInventory::detect(catalog as Arc<dyn HarnessCatalog>).local_id();
        let token = daemon
            .mcp
            .hub()
            .issue_session(McpScope::harness(
                HarnessKind::ClaudeCode,
                host,
                Some(parent.clone()),
            ))
            .token;
        Self {
            url: format!("http://{}/mcp", daemon.addr),
            token,
            http: reqwest::Client::new(),
        }
    }

    async fn rpc(&self, method: &str, params: Value) -> Value {
        let response = self
            .http
            .post(&self.url)
            .bearer_auth(&self.token)
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
            .send()
            .await
            .expect("MCP request");
        assert_eq!(response.status(), 200, "HTTP status for {method}");
        let body: Value = response.json().await.expect("MCP body");
        assert_eq!(body["jsonrpc"], "2.0", "body for {method}: {body}");
        body
    }

    async fn call(&self, name: &str, arguments: Value) -> Value {
        let body = self
            .rpc("tools/call", json!({"name": name, "arguments": arguments}))
            .await;
        assert!(body.get("error").is_none(), "{name} failed: {body}");
        body["result"].clone()
    }

    async fn spawn(&self, arguments: Value) -> Value {
        let result = self.call("rein__spawn_subagent", arguments).await;
        assert_eq!(result["isError"], false, "spawn failed: {result}");
        result["structuredContent"]["subagent"].clone()
    }
}

fn subagent_id(view: &Value) -> SubagentId {
    SubagentId::new(
        view["subagent_id"]
            .as_str()
            .expect("subagent id in the spawn result"),
    )
}

fn real_catalog() -> Arc<StaticHarnessCatalog> {
    let mut catalog = StaticHarnessCatalog::new();
    for adapter in rein_harness::registry::builtin_adapters() {
        catalog.register(adapter);
    }
    Arc::new(catalog)
}

async fn create_parent_with(
    daemon: &TestDaemon,
    workspace: &std::path::Path,
    prompt: &str,
    runtime_mode: RuntimeMode,
) -> ThreadId {
    let catalog = Arc::new(StaticHarnessCatalog::new());
    let host = HostInventory::detect(catalog as Arc<dyn HarnessCatalog>).local_id();
    daemon
        .manager
        .create_thread(NewThread {
            thread_id: None,
            parent_thread_id: None,
            subagent_id: None,
            host,
            harness: HarnessKind::ClaudeCode,
            agent_id: None,
            workspace_path: workspace.display().to_string(),
            model: "default".into(),
            prompt: prompt.to_owned(),
            attachments: Vec::new(),
            runtime_mode,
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

async fn create_parent(daemon: &TestDaemon, workspace: &std::path::Path) -> ThreadId {
    create_parent_with(
        daemon,
        workspace,
        "parent thread",
        RuntimeMode::ApprovalRequired,
    )
    .await
}

/// The child's own cue id, which is what reaches its harness session.
async fn wait_for_child_approval(manager: &ThreadManager, child: &ThreadId) -> String {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let snapshot = manager.get_thread(child, 0).await.expect("child thread");
        for wire in snapshot.events {
            if let Event::ApprovalRequested { approval_id, .. } = wire.event {
                return approval_id;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the child approval never reached the child thread"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn wait_for_parent_approval(
    manager: &ThreadManager,
    parent: &ThreadId,
    subagent: &SubagentId,
) -> String {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let snapshot = manager.get_thread(parent, 0).await.expect("parent thread");
        for wire in snapshot.events {
            if let Event::ApprovalRequested {
                approval_id,
                subagent_id: Some(owner),
                prompt,
                ..
            } = wire.event
                && &owner == subagent
            {
                assert!(
                    prompt.starts_with("[Subagent] "),
                    "mirrored prompt should be attributed: {prompt:?}"
                );
                return approval_id;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the child approval never reached the parent thread"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// Waits until `parent` has journaled `count` resolutions of one mirrored
/// approval. Cancelling a child resolves the mirror on a task of its own, so
/// the count is a state to wait for, not a fact to read once.
async fn wait_for_mirrored_resolutions(
    manager: &ThreadManager,
    parent: &ThreadId,
    approval_id: &str,
    count: usize,
) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let snapshot = manager.get_thread(parent, 0).await.expect("parent thread");
        let resolved = snapshot
            .events
            .iter()
            .filter(|wire| {
                matches!(
                    &wire.event,
                    Event::ApprovalResolved { approval_id: id, .. } if id == approval_id
                )
            })
            .count();
        if resolved >= count {
            assert_eq!(
                resolved, count,
                "the mirror resolves once per answered or settled hand"
            );
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "expected {count} resolutions of {approval_id}, saw {resolved}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn subagents_round_trip_through_the_mcp_hub() {
    let repo = git_repo();
    let daemon = boot().await;
    let parent = create_parent(&daemon, repo.path()).await;
    let hub = HubClient::new(&daemon, &parent);

    let tools = hub.rpc("tools/list", json!({})).await;
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .expect("tool list")
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    for expected in [
        "rein__spawn_subagent",
        "rein__get_subagent_status",
        "rein__get_subagent_result",
        "rein__cancel_subagent",
        "rein__list_subagents",
    ] {
        assert!(names.contains(&expected), "missing {expected}: {names:?}");
    }

    // 1. A cross-harness child in an isolated git worktree.
    let spawned = hub
        .spawn(json!({
            "task": "reply with pong",
            "harness": "codex",
            "isolation": "worktree",
            "budget": {"max_turns": 4, "max_wall_time_secs": 60}
        }))
        .await;
    let echo_child = subagent_id(&spawned);
    assert_eq!(spawned["harness"], "codex");
    assert_eq!(spawned["isolation"], "worktree");
    assert_eq!(spawned["depth"], 1);
    assert!(
        spawned["branch"]
            .as_str()
            .is_some_and(|branch| branch.starts_with("rein/sa-")),
        "{spawned}"
    );

    // The parent journal gets a durable Delegated row, which names the child
    // thread; child threads stay out of the top-level list unless asked for.
    let parent_view = daemon
        .manager
        .get_thread(&parent, 0)
        .await
        .expect("parent projection");
    let child_thread = parent_view
        .events
        .iter()
        .find_map(|wire| match &wire.event {
            Event::ItemCompleted {
                item:
                    Item::Delegated {
                        subagent_id: id,
                        thread_id,
                        ..
                    },
                ..
            } if id == &echo_child => thread_id.clone(),
            _ => None,
        });
    assert!(
        child_thread.is_some(),
        "the parent journal needs a Delegated row"
    );
    let child_thread = child_thread.expect("delegated child thread id");
    let top_level = daemon.manager.list_threads(&ThreadFilter::default()).await;
    assert!(
        top_level
            .iter()
            .all(|thread| thread.thread_id != child_thread),
        "top-level listing must hide child threads"
    );

    let finished = hub
        .call(
            "rein__get_subagent_result",
            json!({"subagent_id": echo_child, "wait_secs": 10}),
        )
        .await;
    assert_eq!(finished["isError"], false, "{finished}");
    let view = &finished["structuredContent"]["subagent"];
    assert_eq!(view["state"], "completed", "{view}");
    assert!(
        view["result"]["text"]
            .as_str()
            .is_some_and(|text| text.contains("echo: reply with pong")),
        "child result text: {view}"
    );
    let worktree = daemon
        .data_dir
        .join("subagents")
        .join(echo_child.as_str())
        .join("worktree");
    assert!(
        !worktree.exists(),
        "the worktree must be removed when the child settles: {}",
        worktree.display()
    );
    let branches = std::process::Command::new("git")
        .args(["branch", "--list", "rein/sa-*"])
        .current_dir(repo.path())
        .output()
        .expect("list branches");
    assert!(
        !String::from_utf8_lossy(&branches.stdout).trim().is_empty(),
        "a completed worktree child keeps its branch"
    );

    let status = hub
        .call(
            "rein__get_subagent_status",
            json!({"subagent_id": echo_child}),
        )
        .await;
    assert_eq!(
        status["structuredContent"]["subagent"]["state"],
        "completed"
    );

    let listed = hub
        .call("rein__list_subagents", json!({"include_finished": true}))
        .await;
    let list = listed["structuredContent"]["subagents"]
        .as_array()
        .expect("subagent list");
    assert!(
        list.iter()
            .any(|entry| entry["subagent_id"] == echo_child.as_str()),
        "{list:?}"
    );

    // 2. A child approval is mirrored onto the parent, and answering it on the
    //    parent reaches the child's harness.
    let approval_child = subagent_id(
        &hub.spawn(json!({"task": "needs approval", "harness": "opencode"}))
            .await,
    );
    let parent_approval = wait_for_parent_approval(&daemon.manager, &parent, &approval_child).await;
    assert!(
        parent_approval.starts_with("ap_"),
        "the parent cue is daemon-minted: {parent_approval}"
    );
    daemon
        .manager
        .respond_approval(
            &parent,
            &parent_approval,
            ApprovalDecision::Approve,
            None,
            None,
        )
        .await
        .expect("answer the mirrored approval");

    let cancelled = hub
        .call(
            "rein__cancel_subagent",
            json!({"subagent_id": approval_child}),
        )
        .await;
    assert_eq!(cancelled["isError"], false, "{cancelled}");
    assert_eq!(
        cancelled["structuredContent"]["subagent"]["state"], "cancelled",
        "{cancelled}"
    );

    // 3. Cancelling a child that is still waiting for approval resolves its
    //    mirrored hand on the parent.
    let pending_child = subagent_id(
        &hub.spawn(json!({"task": "cancel while approving", "harness": "opencode"}))
            .await,
    );
    let pending_parent = wait_for_parent_approval(&daemon.manager, &parent, &pending_child).await;
    let cancelled = hub
        .call(
            "rein__cancel_subagent",
            json!({"subagent_id": pending_child}),
        )
        .await;
    assert_eq!(
        cancelled["structuredContent"]["subagent"]["state"],
        "cancelled"
    );
    let pending_view = &cancelled["structuredContent"]["subagent"];
    let child_thread = pending_view["child_thread_id"]
        .as_str()
        .expect("child thread id")
        .to_owned();
    let child_thread = ThreadId::new(child_thread);
    let child_approval = wait_for_child_approval(&daemon.manager, &child_thread).await;
    wait_for_mirrored_resolutions(&daemon.manager, &child_thread, &child_approval, 1).await;
    wait_for_mirrored_resolutions(&daemon.manager, &parent, &pending_parent, 1).await;
    wait_for_mirrored_resolutions(&daemon.manager, &parent, &parent_approval, 1).await;

    // 4. A token scoped to another thread cannot touch this parent's child.
    let stranger = create_parent(&daemon, repo.path()).await;
    let intruder = HubClient::new(&daemon, &stranger);
    let denied = intruder
        .rpc(
            "tools/call",
            json!({"name": "rein__get_subagent_status", "arguments": {"subagent_id": echo_child}}),
        )
        .await;
    assert!(
        denied["error"]["message"]
            .as_str()
            .is_some_and(|text| text.contains("belongs to another thread")),
        "{denied}"
    );

    daemon.stop().await;
}

#[tokio::test]
async fn the_parent_chooses_the_target_and_the_child_inherits_its_permissions() {
    let repo = git_repo();
    let daemon = boot().await;
    let parent = create_parent_with(
        &daemon,
        repo.path(),
        "parent thread",
        RuntimeMode::FullAccess,
    )
    .await;
    let hub = HubClient::new(&daemon, &parent);

    // The capabilities come from the harnesses' own model lists.
    let capabilities = hub.call("rein__subagent_capabilities", json!({})).await;
    let listed = &capabilities["structuredContent"];
    assert_eq!(listed["runtime_mode"], "full_access", "{listed}");
    assert_eq!(listed["parent"]["harness"], "claude-code", "{listed}");
    let here = &listed["computers"][0];
    assert_eq!(here["here"], true, "{here}");
    let codex = here["harnesses"]
        .as_array()
        .expect("harnesses")
        .iter()
        .find(|harness| harness["harness"] == "codex")
        .expect("codex is installed");
    assert_eq!(codex["models_status"], "ready", "{codex}");
    assert_eq!(codex["models"][0]["id"], "fake-model", "{codex}");
    assert_eq!(codex["models"][0]["default"], true, "{codex}");

    // A different harness, model and effort, as the parent chose; the
    // permission mode is the parent's, full access included.
    let spawned = hub
        .spawn(json!({
            "task": "reply with pong",
            "harness": "codex",
            "model": "fake-model",
            "effort": "high"
        }))
        .await;
    let child = ThreadId::new(spawned["child_thread_id"].as_str().expect("child thread"));
    let meta = daemon.manager.thread_meta(&child).await.expect("child");
    assert_eq!(meta.harness, HarnessKind::Codex);
    assert_eq!(meta.model, "fake-model");
    assert_eq!(meta.reasoning_effort.as_deref(), Some("high"));
    assert_eq!(meta.runtime_mode, RuntimeMode::FullAccess);

    // A follow-up takes the parent's mode as it is now, not the first run's:
    // a supervised parent never resumes its child at full access.
    let id = subagent_id(&spawned);
    daemon
        .subagents
        .wait(&id, std::time::Duration::from_secs(10))
        .await
        .expect("the first run");
    daemon
        .manager
        .set_thread_runtime_mode(&parent, RuntimeMode::ApprovalRequired)
        .await
        .expect("supervise the parent");
    daemon
        .subagents
        .follow_up(&id, "again", None)
        .await
        .expect("follow up");
    let meta = daemon.manager.thread_meta(&child).await.expect("child");
    assert_eq!(meta.runtime_mode, RuntimeMode::ApprovalRequired);
    daemon
        .manager
        .set_thread_runtime_mode(&parent, RuntimeMode::FullAccess)
        .await
        .expect("full access again");

    // A target the harness does not list is refused with what it does list.
    let error = |arguments: Value| {
        let hub = &hub;
        async move {
            hub.rpc(
                "tools/call",
                json!({"name": "rein__spawn_subagent", "arguments": arguments}),
            )
            .await
            .to_string()
        }
    };
    let unknown = error(json!({"task": "x", "harness": "codex", "model": "gpt-nope"})).await;
    assert!(unknown.contains("fake-model"), "{unknown}");
    assert!(unknown.contains("subagent_capabilities"), "{unknown}");
    let effort = error(json!({"task": "x", "harness": "codex", "effort": "max"})).await;
    assert!(effort.contains("low, high"), "{effort}");
    let fast = error(json!({"task": "x", "fast": "yes"})).await;
    assert!(fast.contains("fast must be true or false"), "{fast}");

    // A supervised parent's child is supervised too.
    let supervised = create_parent(&daemon, repo.path()).await;
    let hub = HubClient::new(&daemon, &supervised);
    let spawned = hub.spawn(json!({"task": "reply with pong"})).await;
    let child = ThreadId::new(spawned["child_thread_id"].as_str().expect("child thread"));
    let meta = daemon.manager.thread_meta(&child).await.expect("child");
    assert_eq!(meta.runtime_mode, RuntimeMode::ApprovalRequired);

    daemon.stop().await;
}

/// Title, role, a stricter mode, plan mode and a request id, as the agent
/// sends them.
#[tokio::test]
async fn the_parent_shapes_and_limits_a_child_through_the_mcp_hub() {
    let repo = git_repo();
    let daemon = boot().await;
    let parent = create_parent_with(
        &daemon,
        repo.path(),
        "parent thread",
        RuntimeMode::FullAccess,
    )
    .await;
    let hub = HubClient::new(&daemon, &parent);

    let arguments = json!({
        "task": "reply with pong",
        "harness": "codex",
        "title": "Pong check",
        "role": "echo tester",
        "mode": "auto_accept_edits",
        "request_id": "7b1c4f0e-pong"
    });
    let spawned = hub.spawn(arguments.clone()).await;
    assert_eq!(spawned["launch"]["title"], "Pong check", "{spawned}");
    assert_eq!(spawned["launch"]["mode"], "auto_accept_edits", "{spawned}");
    let child = ThreadId::new(spawned["child_thread_id"].as_str().expect("child thread"));
    let meta = daemon.manager.thread_meta(&child).await.expect("child");
    assert_eq!(meta.runtime_mode, RuntimeMode::AutoAcceptEdits);
    assert_eq!(meta.title, "Pong check");
    let result = hub
        .call(
            "rein__get_subagent_result",
            json!({"subagent_id": spawned["subagent_id"], "wait_secs": 10}),
        )
        .await;
    assert!(
        result["structuredContent"]["result"]["text"]
            .as_str()
            .is_some_and(|text| text.contains("echo tester")),
        "the child was told its role: {result}"
    );

    // Sent again, it is the same child; for another task it is refused.
    let again = hub.spawn(arguments.clone()).await;
    assert_eq!(again["subagent_id"], spawned["subagent_id"]);
    let refused = |arguments: Value| {
        let hub = &hub;
        async move {
            hub.rpc(
                "tools/call",
                json!({"name": "rein__spawn_subagent", "arguments": arguments}),
            )
            .await
            .to_string()
        }
    };
    let mut other = arguments;
    other["task"] = json!("something else");
    let conflict = refused(other).await;
    assert!(conflict.contains("other arguments"), "{conflict}");

    // Plan mode is its own switch, and only where the harness has one.
    let planner = hub
        .spawn(json!({"task": "plan it", "harness": "claude-code", "plan": true}))
        .await;
    let child = ThreadId::new(planner["child_thread_id"].as_str().expect("child thread"));
    let meta = daemon.manager.thread_meta(&child).await.expect("child");
    assert_eq!(meta.runtime_mode, RuntimeMode::Plan);
    let no_plan = refused(json!({"task": "plan it", "harness": "codex", "plan": true})).await;
    assert!(no_plan.contains("no plan mode"), "{no_plan}");

    // An agent nobody configured, and more than the parent may do.
    let agent = refused(json!({"task": "x", "agent": "deepseek"})).await;
    assert!(agent.contains("no ACP agent"), "{agent}");
    let supervised = create_parent(&daemon, repo.path()).await;
    let hub = HubClient::new(&daemon, &supervised);
    let wider = hub
        .rpc(
            "tools/call",
            json!({"name": "rein__spawn_subagent", "arguments": {
                "task": "x", "mode": "full_access"
            }}),
        )
        .await
        .to_string();
    assert!(wider.contains("approval_required"), "{wider}");
    assert!(
        daemon
            .subagents
            .list(Some(&supervised), true)
            .await
            .is_empty()
    );
    daemon.stop().await;
}

#[tokio::test]
async fn a_finished_subagent_takes_a_follow_up_through_the_mcp_hub() {
    let repo = git_repo();
    let daemon = boot().await;
    let parent = create_parent(&daemon, repo.path()).await;
    let hub = HubClient::new(&daemon, &parent);

    let tools = hub.rpc("tools/list", json!({})).await;
    assert!(
        tools["result"]["tools"]
            .as_array()
            .expect("tool list")
            .iter()
            .any(|tool| tool["name"] == "rein__follow_up_subagent"),
        "{tools}"
    );

    // A worktree child finishes; its worktree goes, its branch stays.
    let spawned = hub
        .spawn(json!({
            "task": "reply with pong",
            "harness": "codex",
            "isolation": "worktree",
            "budget": {"max_turns": 1}
        }))
        .await;
    let id = subagent_id(&spawned);
    let first = hub
        .call(
            "rein__get_subagent_result",
            json!({"subagent_id": id, "wait_secs": 10}),
        )
        .await;
    assert_eq!(
        first["structuredContent"]["subagent"]["state"], "completed",
        "{first}"
    );
    let worktree = daemon
        .data_dir
        .join("subagents")
        .join(id.as_str())
        .join("worktree");
    assert!(!worktree.exists());

    // The follow-up continues the same thread, in its worktree again, with a
    // fresh budget (one turn was its whole budget the first time).
    let followed = hub
        .call(
            "rein__follow_up_subagent",
            json!({"subagent_id": id, "message": "now run the tests"}),
        )
        .await;
    assert_eq!(followed["isError"], false, "{followed}");
    let view = &followed["structuredContent"]["subagent"];
    assert_ne!(view["state"], "completed", "{view}");
    assert!(view["result"].is_null(), "{view}");
    let done = hub
        .call(
            "rein__get_subagent_result",
            json!({"subagent_id": id, "wait_secs": 10}),
        )
        .await;
    let view = &done["structuredContent"]["subagent"];
    assert_eq!(view["state"], "completed", "{view}");
    assert_eq!(view["progress"]["turns_started"], 1, "{view}");
    assert!(
        view["result"]["text"]
            .as_str()
            .is_some_and(|text| text.contains("echo: now run the tests")),
        "{view}"
    );
    assert!(
        !worktree.exists(),
        "the worktree is removed again when the follow-up settles"
    );
    let child = ThreadId::new(view["child_thread_id"].as_str().expect("child thread"));
    let child_events = daemon
        .manager
        .get_thread(&child, 0)
        .await
        .expect("child")
        .events;
    assert_eq!(
        child_events
            .iter()
            .filter(|wire| matches!(wire.event, Event::TurnStarted { .. }))
            .count(),
        2,
        "the follow-up is the child thread's second turn"
    );
    // The parent's journal saw it reopen and finish again.
    let parent_events = daemon
        .manager
        .get_thread(&parent, 0)
        .await
        .expect("parent")
        .events;
    let finishes = parent_events
        .iter()
        .filter(|wire| {
            matches!(&wire.event,
            Event::SubagentFinished { subagent, .. } if subagent.subagent_id == id)
        })
        .count();
    assert_eq!(finishes, 2, "one finish per run");

    // Something else now at the worktree's path is not the child's checkout:
    // the follow-up is refused and the folder is left exactly as it is.
    std::fs::create_dir_all(&worktree).expect("a stranger's folder");
    std::fs::write(worktree.join("keep.txt"), "not yours").expect("keep");
    let refused = hub
        .rpc(
            "tools/call",
            json!({"name": "rein__follow_up_subagent", "arguments": {
                "subagent_id": id, "message": "one more"
            }}),
        )
        .await;
    assert!(
        refused
            .to_string()
            .contains("is not the subagent's checkout"),
        "{refused}"
    );
    assert_eq!(
        std::fs::read_to_string(worktree.join("keep.txt")).expect("kept"),
        "not yours"
    );
    std::fs::remove_dir_all(&worktree).expect("tidy");

    // A subagent that is still working takes no follow-up.
    let waiting = hub
        .spawn(json!({"task": "ask first", "harness": "opencode"}))
        .await;
    let busy = hub
        .rpc(
            "tools/call",
            json!({"name": "rein__follow_up_subagent", "arguments": {
                "subagent_id": subagent_id(&waiting), "message": "hurry"
            }}),
        )
        .await;
    assert!(busy.to_string().contains("still working"), "{busy}");

    daemon.stop().await;
}

/// t3code #42432: a worktree child that finishes without committing keeps its
/// checkout, the only place its work exists. The parent is told where it is,
/// a follow-up works there again, and once the work is committed the folder
/// goes and the branch holds it.
#[tokio::test]
async fn a_finished_worktree_child_keeps_uncommitted_work() {
    let repo = git_repo();
    let (codex, gate) = FakeHarness::new()
        .with_kind(HarnessKind::Codex)
        .with_completion_gate();
    let daemon = boot_with_catalog(catalog_with_child(codex)).await;
    let parent = create_parent(&daemon, repo.path()).await;
    let hub = HubClient::new(&daemon, &parent);
    let spawned = hub
        .spawn(json!({
            "task": "add the retry loop",
            "harness": "codex",
            "isolation": "worktree"
        }))
        .await;
    let id = subagent_id(&spawned);
    let checkout = std::path::PathBuf::from(spawned["workspace_path"].as_str().expect("path"));
    let branch = spawned["branch"].as_str().expect("branch").to_owned();
    std::fs::write(checkout.join("retry.rs"), "loop {}\n").expect("the child's work");
    gate.release();

    let result = async || {
        let finished = hub
            .call(
                "rein__get_subagent_result",
                json!({"subagent_id": id, "wait_secs": 10}),
            )
            .await;
        finished["structuredContent"]["subagent"].clone()
    };
    let first = result().await;
    assert_eq!(first["state"], "completed", "{first}");
    assert_eq!(
        first["result"]["files_changed"][0]["path"], "retry.rs",
        "{first}"
    );
    let text = first["result"]["text"].as_str().expect("text");
    assert!(text.contains("echo: add the retry loop"), "{text}");
    assert!(text.contains("it has uncommitted changes"), "{text}");
    assert!(text.contains(&checkout.display().to_string()), "{text}");
    assert!(text.contains(&branch), "{text}");
    assert!(
        checkout.join("retry.rs").exists(),
        "the work is still there"
    );

    let git = |dir: &std::path::Path, args: &[&str]| {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?} failed");
    };
    git(&checkout, &["add", "retry.rs"]);
    git(&checkout, &["commit", "-q", "-m", "retry"]);
    let followed = hub
        .call(
            "rein__follow_up_subagent",
            json!({"subagent_id": id, "message": "anything left?"}),
        )
        .await;
    assert_eq!(followed["isError"], false, "{followed}");
    let second = result().await;
    assert_eq!(second["state"], "completed", "{second}");
    assert!(!checkout.exists(), "a clean checkout is removed");
    git(
        repo.path(),
        &["cat-file", "-e", &format!("{branch}:retry.rs")],
    );

    daemon.stop().await;
}

/// What a parent reads once a worktree child on `branch` is done, after
/// `meanwhile` happened to the child's checkout.
async fn settled_text(meanwhile: impl FnOnce(&std::path::Path)) -> (String, String) {
    let repo = git_repo();
    let (codex, gate) = FakeHarness::new()
        .with_kind(HarnessKind::Codex)
        .with_completion_gate();
    let daemon = boot_with_catalog(catalog_with_child(codex)).await;
    let parent = create_parent(&daemon, repo.path()).await;
    let child = daemon
        .subagents
        .spawn(worktree_request(&parent, "add the retry loop"))
        .await
        .expect("child");
    meanwhile(std::path::Path::new(&child.workspace_path));
    gate.release();
    let done = daemon
        .subagents
        .wait(&child.subagent_id, Duration::from_secs(10))
        .await
        .expect("record");
    assert_eq!(done.state, SubagentState::Completed, "{done:?}");
    let text = done.result.expect("result").text;
    assert!(text.contains(&child.workspace_path), "{text}");
    daemon.stop().await;
    (text, child.branch.expect("branch"))
}

/// The kept files are on the branch the child left its checkout on, which
/// need not be the one rein made for it.
#[tokio::test]
async fn a_kept_checkout_is_reported_on_the_branch_it_is_on() {
    for (switch, on) in [
        (
            &["checkout", "-q", "-b", "feature/x"][..],
            "(branch feature/x)",
        ),
        (&["checkout", "-q", "--detach"][..], "(detached HEAD)"),
    ] {
        let (text, made_for_it) = settled_text(|checkout| {
            assert!(git_ok(checkout, switch));
            std::fs::write(checkout.join("retry.rs"), "loop {}\n").expect("the child's work");
        })
        .await;
        assert!(text.contains(on), "{text}");
        assert!(!text.contains(&made_for_it), "{text}");
    }
}

/// Files rein could not read may be the child's work all the same, so the
/// parent hears where they are and why nothing else is said of them.
#[tokio::test]
async fn a_checkout_that_cannot_be_confirmed_is_reported() {
    let (text, made_for_it) = settled_text(|checkout| {
        std::fs::remove_file(checkout.join(".git")).expect("cut it off");
        std::fs::write(checkout.join("retry.rs"), "loop {}\n").expect("the child's work");
    })
    .await;
    assert!(text.contains("could not be confirmed"), "{text}");
    assert!(!text.contains(&format!("(branch {made_for_it})")), "{text}");
}

/// Waits until `id` has ended its turn and waits for work it started.
async fn until_waiting(daemon: &TestDaemon, id: &SubagentId) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let view = daemon.subagents.get(id).await.expect("record");
        assert!(!view.is_terminal(), "the run ended early: {view:?}");
        if view.progress.current.as_deref() == Some("waiting for background work") {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the child never waited: {view:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn shared_request(
    parent: &ThreadId,
    harness: HarnessKind,
    task: &str,
) -> rein_protocol::SpawnSubagentRequest {
    rein_protocol::SpawnSubagentRequest {
        parent_thread: parent.clone(),
        task: task.into(),
        harness: Some(harness),
        host: None,
        workspace: None,
        model: None,
        reasoning_effort: None,
        fast: None,
        isolation: rein_protocol::SubagentIsolation::Shared,
        context: Default::default(),
        budget: Default::default(),
        launch: Default::default(),
    }
}

/// t3code #34958: a child that starts a helper and ends its turn is still
/// working. It is woken with the helper's result, and its parent hears once,
/// with the answer that came after it.
#[tokio::test]
async fn a_child_waiting_on_its_own_helper_is_not_finished() {
    let repo = git_repo();
    let (codex, child_gate) = FakeHarness::new()
        .with_kind(HarnessKind::Codex)
        .with_completion_gate();
    let (opencode, helper_gate) = FakeHarness::new()
        .with_kind(HarnessKind::Opencode)
        .with_completion_gate();
    let mut catalog = StaticHarnessCatalog::new();
    catalog.register(Arc::new(FakeHarness::new()));
    catalog.register(Arc::new(codex));
    catalog.register(Arc::new(opencode));
    let daemon = boot_with_catalog(Arc::new(catalog)).await;
    let root = create_parent(&daemon, repo.path()).await;
    until_idle(&daemon, &root).await;

    let child = daemon
        .subagents
        .spawn(shared_request(&root, HarnessKind::Codex, "delegate"))
        .await
        .expect("child");
    let child_thread = child.child_thread_id.clone().expect("child thread");
    let helper = daemon
        .subagents
        .spawn(shared_request(
            &child_thread,
            HarnessKind::Opencode,
            "count",
        ))
        .await
        .expect("helper");
    child_gate.release();
    until_waiting(&daemon, &child.subagent_id).await;
    tokio::time::sleep(PAST_THE_SETTLE).await;
    until_waiting(&daemon, &child.subagent_id).await;
    assert!(
        wake_messages(&daemon, &root).await.is_empty(),
        "the interim answer is not news"
    );

    helper_gate.release();
    let wakes = until_wakes(&daemon, &child_thread, 1).await;
    assert!(
        wakes[0].contains(helper.subagent_id.as_str()),
        "{}",
        wakes[0]
    );
    let done = daemon
        .subagents
        .wait(&child.subagent_id, Duration::from_secs(10))
        .await
        .expect("record");
    assert_eq!(done.state, SubagentState::Completed, "{done:?}");
    assert_eq!(done.progress.turns_started, 2, "{done:?}");
    let text = done.result.expect("result").text;
    assert!(
        text.contains(helper.subagent_id.as_str()) && !text.contains("echo: delegate"),
        "the answer after the helper's result is the child's: {text}"
    );

    let told = until_wakes(&daemon, &root, 1).await;
    assert!(told[0].contains(child.subagent_id.as_str()), "{}", told[0]);
    until_idle(&daemon, &root).await;
    tokio::time::sleep(PAST_THE_SETTLE).await;
    assert_eq!(wake_messages(&daemon, &root).await.len(), 1, "one wake");
    daemon.stop().await;
}

/// A child on a harness that keeps a background agent running after its turn.
fn child_with_a_background_agent() -> (FakeHarness, rein_harness::EventInjector) {
    child_with_background_work(rein_protocol::WaitTaskKind::Agent, true)
}

/// A child on a harness that keeps a task of `kind` running, whose turn ends
/// by itself when it `completes`.
fn child_with_background_work(
    kind: rein_protocol::WaitTaskKind,
    completes: bool,
) -> (FakeHarness, rein_harness::EventInjector) {
    let mut events = vec![
        HarnessEvent::BackgroundWork {
            tasks: vec![rein_harness::NativeBackgroundTask {
                task_id: "agent_bg".into(),
                kind,
                label: Some("review the diff".into()),
            }],
            wakeup_at: None,
            crons: Vec::new(),
        },
        HarnessEvent::TextDelta {
            text: "started a reviewer".into(),
        },
    ];
    if completes {
        events.push(HarnessEvent::TurnCompleted {
            status: TurnStatus::Completed,
            usage: Usage::default(),
        });
    }
    FakeHarness::with_events(events)
        .with_kind(HarnessKind::Codex)
        .with_event_injector()
}

/// t3code #36411: a harness's own background agent ends the child's wait with
/// a turn of the harness's own, whose answer is the result.
#[tokio::test]
async fn a_child_waiting_on_a_background_agent_answers_with_its_later_turn() {
    let repo = git_repo();
    let (child, injector) = child_with_a_background_agent();
    let daemon = boot_with_catalog(catalog_with_child(child)).await;
    let root = create_parent(&daemon, repo.path()).await;
    let child = daemon
        .subagents
        .spawn(shared_request(&root, HarnessKind::Codex, "review"))
        .await
        .expect("child");
    until_waiting(&daemon, &child.subagent_id).await;

    // The task is reported gone a moment before the turn it wakes starts.
    injector.emit(HarnessEvent::BackgroundWork {
        tasks: Vec::new(),
        wakeup_at: None,
        crons: Vec::new(),
    });
    tokio::time::sleep(Duration::from_millis(1200)).await;
    until_waiting(&daemon, &child.subagent_id).await;
    injector.emit(HarnessEvent::ProviderTurnStarted);
    injector.emit(HarnessEvent::TextDelta {
        text: "two bugs found".into(),
    });
    injector.emit(HarnessEvent::TurnCompleted {
        status: TurnStatus::Completed,
        usage: Usage::default(),
    });
    let done = daemon
        .subagents
        .wait(&child.subagent_id, Duration::from_secs(10))
        .await
        .expect("record");
    assert_eq!(done.state, SubagentState::Completed, "{done:?}");
    assert_eq!(done.result.expect("result").text, "two bugs found");
    daemon.stop().await;
}

/// Cancelling a child that only waits ends it at once: no turn has to end
/// first.
#[tokio::test]
async fn a_waiting_child_is_cancelled_at_once() {
    let repo = git_repo();
    let (child, _injector) = child_with_a_background_agent();
    let daemon = boot_with_catalog(catalog_with_child(child)).await;
    let root = create_parent(&daemon, repo.path()).await;
    let child = daemon
        .subagents
        .spawn(shared_request(&root, HarnessKind::Codex, "review"))
        .await
        .expect("child");
    until_waiting(&daemon, &child.subagent_id).await;
    let stopped = tokio::time::timeout(
        Duration::from_secs(4),
        daemon.subagents.cancel(&child.subagent_id),
    )
    .await
    .expect("the cancel waited for a turn")
    .expect("cancel");
    assert_eq!(stopped.state, SubagentState::Cancelled, "{stopped:?}");
    daemon.stop().await;
}

/// [`shared_request`] for a child on Codex in a checkout of its own.
fn worktree_request(parent: &ThreadId, task: &str) -> rein_protocol::SpawnSubagentRequest {
    rein_protocol::SpawnSubagentRequest {
        isolation: rein_protocol::SubagentIsolation::Worktree,
        ..shared_request(parent, HarnessKind::Codex, task)
    }
}

fn git_ok(dir: &std::path::Path, args: &[&str]) -> bool {
    std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .expect("run git")
        .success()
}

/// Commits `file` in the child's checkout, as its first turn would have.
fn commit_in(checkout: &std::path::Path, file: &str) {
    std::fs::write(checkout.join(file), "work\n").expect("the child's work");
    assert!(git_ok(checkout, &["add", file]));
    assert!(git_ok(checkout, &["commit", "-q", "-m", "work"]));
}

/// A child that has answered handed its work over: cancelling it while it
/// waits for a background agent keeps the branch with its commits, and a
/// follow-up goes on there.
#[tokio::test]
async fn cancelling_a_child_that_answered_keeps_its_branch() {
    let repo = git_repo();
    let (child, _injector) = child_with_a_background_agent();
    let daemon = boot_with_catalog(catalog_with_child(child)).await;
    let root = create_parent(&daemon, repo.path()).await;
    let child = daemon
        .subagents
        .spawn(worktree_request(&root, "review"))
        .await
        .expect("child");
    until_waiting(&daemon, &child.subagent_id).await;
    commit_in(std::path::Path::new(&child.workspace_path), "done.rs");

    let stopped = daemon
        .subagents
        .cancel(&child.subagent_id)
        .await
        .expect("cancel");
    assert_eq!(stopped.state, SubagentState::Cancelled, "{stopped:?}");
    let branch = child.branch.expect("branch");
    assert!(
        git_ok(
            repo.path(),
            &["cat-file", "-e", &format!("{branch}:done.rs")]
        ),
        "the committed work is still on its branch"
    );
    daemon
        .subagents
        .follow_up(&child.subagent_id, "go on", None)
        .await
        .expect("its branch is there to go on with");
    daemon.stop().await;
}

/// The child's run is over while its work goes on: its checkout stays, clean
/// as it is, and the parent reads where.
fn assert_kept_for_its_work(done: &rein_protocol::SubagentView, how: &str) {
    let checkout = std::path::Path::new(&done.workspace_path);
    assert!(checkout.join(".git").exists(), "{how}: {done:?}");
    let text = &done.result.as_ref().expect("result").text;
    assert!(text.contains(&done.workspace_path), "{how}: {text}");
    assert!(
        text.contains("work it started may still be using it"),
        "{how}: {text}"
    );
}

/// A Stop or a cancel ends the wait for a child's background work, not the
/// work: a harness goes on with it. Its clean checkout stays under it.
#[tokio::test]
async fn ending_a_wait_never_removes_the_checkout_under_its_work() {
    for by_the_person in [true, false] {
        let repo = git_repo();
        let (child, _injector) = child_with_a_background_agent();
        let daemon = boot_with_catalog(catalog_with_child(child)).await;
        let root = create_parent(&daemon, repo.path()).await;
        let child = daemon
            .subagents
            .spawn(worktree_request(&root, "review"))
            .await
            .expect("child");
        until_waiting(&daemon, &child.subagent_id).await;
        commit_in(std::path::Path::new(&child.workspace_path), "done.rs");
        if by_the_person {
            daemon
                .manager
                .interrupt(child.child_thread_id.as_ref().expect("child thread"))
                .await
                .expect("the person's Stop");
        } else {
            daemon
                .subagents
                .cancel(&child.subagent_id)
                .await
                .expect("cancel");
        }
        let done = daemon
            .subagents
            .wait(&child.subagent_id, Duration::from_secs(10))
            .await
            .expect("record");
        if by_the_person {
            assert_eq!(done.state, SubagentState::Completed, "{done:?}");
            let text = &done.result.as_ref().expect("result").text;
            assert!(text.contains("interim"), "its work was not done: {text}");
            assert_kept_for_its_work(&done, "Stop");
        } else {
            assert_eq!(done.state, SubagentState::Cancelled, "{done:?}");
            assert_kept_for_its_work(&done, "cancel");
        }
        daemon.stop().await;
    }
}

/// A command the agent left running without marking it holds no wait, and is
/// still a reason to leave the checkout. So is a child cancelled before it
/// answered, whose checkout is otherwise thrown away.
#[tokio::test]
async fn an_unmarked_command_keeps_the_checkout() {
    for cancelled in [false, true] {
        let repo = git_repo();
        let (child, _injector) =
            child_with_background_work(rein_protocol::WaitTaskKind::Command, !cancelled);
        let daemon = boot_with_catalog(catalog_with_child(child)).await;
        let root = create_parent(&daemon, repo.path()).await;
        let child = daemon
            .subagents
            .spawn(worktree_request(&root, "build"))
            .await
            .expect("child");
        let id = &child.subagent_id;
        let state = if cancelled {
            until_streamed(&daemon, child.child_thread_id.as_ref().expect("thread")).await;
            daemon.subagents.cancel(id).await.expect("cancel");
            SubagentState::Cancelled
        } else {
            SubagentState::Completed
        };
        let done = daemon
            .subagents
            .wait(id, Duration::from_secs(10))
            .await
            .expect("record");
        assert_eq!(done.state, state, "{done:?}");
        assert_kept_for_its_work(&done, "unmarked");
        daemon.stop().await;
    }
}

/// Waits until the child's harness has said something, so what it reported
/// before that is known.
async fn until_streamed(daemon: &TestDaemon, child: &ThreadId) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let thread = daemon.manager.get_thread(child, 0).await.expect("thread");
        if thread
            .events
            .iter()
            .any(|wire| matches!(wire.event, Event::MessageDelta { .. }))
        {
            return;
        }
        assert!(tokio::time::Instant::now() < deadline, "nothing streamed");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// The turn a wake starts can run over the budget. The answer from before it
/// stands, marked as an interim one, and so does the work.
#[tokio::test]
async fn an_overrun_after_a_wake_keeps_the_answer_and_the_branch() {
    let repo = git_repo();
    let (child, injector) = child_with_a_background_agent();
    let daemon = boot_with_catalog(catalog_with_child(child)).await;
    let root = create_parent(&daemon, repo.path()).await;
    let mut request = worktree_request(&root, "review");
    request.budget.max_turns = Some(1);
    let child = daemon.subagents.spawn(request).await.expect("child");
    until_waiting(&daemon, &child.subagent_id).await;
    commit_in(std::path::Path::new(&child.workspace_path), "done.rs");

    injector.emit(HarnessEvent::BackgroundWork {
        tasks: Vec::new(),
        wakeup_at: None,
        crons: Vec::new(),
    });
    injector.emit(HarnessEvent::ProviderTurnStarted);
    injector.emit(HarnessEvent::TextDelta {
        text: "half a second answer".into(),
    });
    let done = daemon
        .subagents
        .wait(&child.subagent_id, Duration::from_secs(10))
        .await
        .expect("record");
    assert_eq!(done.state, SubagentState::Completed, "{done:?}");
    let text = done.result.expect("result").text;
    assert!(text.starts_with("started a reviewer"), "{text}");
    assert!(text.contains("turn budget of 1 turns exceeded"), "{text}");
    assert!(text.contains("interim"), "{text}");
    assert!(!text.contains("half a second answer"), "{text}");
    let branch = child.branch.expect("branch");
    assert!(git_ok(
        repo.path(),
        &["cat-file", "-e", &format!("{branch}:done.rs")]
    ));
    daemon.stop().await;
}

/// A person's Stop during a follow-up ends that run, not the work of the run
/// before it. A child stopped in its very first turn leaves nothing.
#[tokio::test]
async fn stopping_a_follow_up_keeps_the_earlier_runs_branch() {
    let repo = git_repo();
    let working = HarnessEvent::TextDelta {
        text: "working".into(),
    };
    let child = FakeHarness::with_session_scripts(vec![
        vec![
            working.clone(),
            HarnessEvent::TurnCompleted {
                status: TurnStatus::Completed,
                usage: Usage::default(),
            },
        ],
        vec![working],
    ])
    .with_kind(HarnessKind::Codex);
    let daemon = boot_with_catalog(catalog_with_child(child)).await;
    let root = create_parent(&daemon, repo.path()).await;
    let child = daemon
        .subagents
        .spawn(worktree_request(&root, "write it"))
        .await
        .expect("child");
    let id = &child.subagent_id;
    let first = daemon
        .subagents
        .wait(id, Duration::from_secs(10))
        .await
        .expect("record");
    assert_eq!(first.state, SubagentState::Completed, "{first:?}");
    let branch = child.branch.clone().expect("branch");
    let reference = format!("refs/heads/{branch}");

    daemon
        .subagents
        .follow_up(id, "and the tests", None)
        .await
        .expect("follow up");
    daemon
        .manager
        .interrupt(child.child_thread_id.as_ref().expect("child thread"))
        .await
        .expect("the person's Stop");
    let second = daemon
        .subagents
        .wait(id, Duration::from_secs(10))
        .await
        .expect("record");
    assert_eq!(second.state, SubagentState::Cancelled, "{second:?}");
    assert!(git_ok(repo.path(), &["rev-parse", "--verify", &reference]));

    // The scripts' last one repeats: this child never completes a turn.
    let unwanted = daemon
        .subagents
        .spawn(worktree_request(&root, "never mind"))
        .await
        .expect("child");
    daemon
        .subagents
        .cancel(&unwanted.subagent_id)
        .await
        .expect("cancel");
    assert!(!std::path::Path::new(&unwanted.workspace_path).exists());
    let reference = format!("refs/heads/{}", unwanted.branch.expect("branch"));
    assert!(!git_ok(repo.path(), &["rev-parse", "--verify", &reference]));
    daemon.stop().await;
}

/// A child cut off by its time limit in its very first turn keeps its branch and
/// what it committed: nobody chose to throw that away.
#[tokio::test]
async fn a_child_over_its_time_limit_keeps_what_it_committed() {
    let repo = git_repo();
    let child = FakeHarness::with_events(vec![HarnessEvent::TextDelta {
        text: "working".into(),
    }])
    .with_kind(HarnessKind::Codex);
    let daemon = boot_with_catalog(catalog_with_child(child)).await;
    let root = create_parent(&daemon, repo.path()).await;
    let mut request = worktree_request(&root, "write it");
    request.budget.max_wall_time_secs = Some(3);
    let child = daemon.subagents.spawn(request).await.expect("child");
    let checkout = std::path::PathBuf::from(&child.workspace_path);
    std::fs::write(checkout.join("work.txt"), "an hour of work").expect("work");
    assert!(git_ok(&checkout, &["add", "work.txt"]));
    assert!(git_ok(
        &checkout,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@rein.invalid",
            "commit",
            "-q",
            "-m",
            "work"
        ]
    ));
    let done = daemon
        .subagents
        .wait(&child.subagent_id, Duration::from_secs(20))
        .await
        .expect("record");
    assert_eq!(done.state, SubagentState::BudgetExceeded, "{done:?}");
    let file = format!("refs/heads/{}:work.txt", child.branch.expect("branch"));
    assert!(git_ok(repo.path(), &["cat-file", "-e", &file]));
    daemon.stop().await;
}

#[tokio::test]
async fn a_wall_time_budget_interrupts_the_child() {
    let daemon = boot().await;
    let parent = create_parent(&daemon, daemon.data_dir.as_path()).await;
    let hub = HubClient::new(&daemon, &parent);

    // The scripted approval child never finishes on its own, so only the
    // supervisor's wall-clock enforcement can end it.
    let spawned = hub
        .spawn(json!({
            "task": "run forever",
            "harness": "opencode",
            "budget": {"max_wall_time_secs": 1}
        }))
        .await;
    let id = subagent_id(&spawned);
    let finished = hub
        .call(
            "rein__get_subagent_result",
            json!({"subagent_id": id, "wait_secs": 10}),
        )
        .await;
    let view = &finished["structuredContent"]["subagent"];
    assert_eq!(view["state"], "budget_exceeded", "{view}");
    assert!(
        view["result"]["error"]
            .as_str()
            .is_some_and(|error| error.contains("wall-time budget")),
        "{view}"
    );

    daemon.stop().await;
}

// ---------------------------------------------------------------------------
// Metering, auto-resume and durability integration (ADR-024, ADR-038).
// ---------------------------------------------------------------------------

fn catalog_with_child(child: FakeHarness) -> Arc<StaticHarnessCatalog> {
    let mut catalog = StaticHarnessCatalog::new();
    catalog.register(Arc::new(FakeHarness::new()));
    catalog.register(Arc::new(child));
    Arc::new(catalog)
}

/// A child's harness raises a hand for a background task it started, then
/// returns its answer while that task keeps working. The hand stays on the
/// root's card after the child finished, and the root's answer reaches the
/// task: a finished child keeps its live tasks' approval routes.
#[tokio::test]
async fn a_background_tasks_hand_outlives_its_childs_answer() {
    let background = rein_protocol::NativeSubagent {
        task_id: "agent_bg".into(),
        tool_call_id: None,
        title: "Watch the build".into(),
        prompt: None,
        agent_type: None,
        model: None,
        status: rein_protocol::NativeSubagentStatus::Running,
        background: true,
        depth: 1,
        parent_task_id: None,
        started_at: chrono::Utc::now(),
        finished_at: None,
        activity: None,
        tool_uses: 0,
        tokens: 0,
        summary: None,
        harness: Some(HarnessKind::Codex),
        session_id: None,
    };
    let (child, answers) = FakeHarness::with_events(vec![
        HarnessEvent::NativeSubagent {
            subagent: Box::new(background),
        },
        HarnessEvent::ApprovalRequested {
            approval_id: "bg1".into(),
            kind: ApprovalKind::Command,
            prompt: "run the watcher's command".into(),
            options: Vec::<ApprovalOption>::new(),
            native_subagent: Some("agent_bg".into()),
            questions: Vec::new(),
        },
        HarnessEvent::TextDelta {
            text: "started the watcher".into(),
        },
        HarnessEvent::TurnCompleted {
            status: TurnStatus::Completed,
            usage: Usage::default(),
        },
    ])
    .with_kind(HarnessKind::Codex)
    .with_approval_answers();
    let repo = git_repo();
    let daemon = boot_with_catalog(catalog_with_child(child)).await;
    let parent = create_parent(&daemon, repo.path()).await;
    let view = daemon
        .subagents
        .spawn(rein_protocol::SpawnSubagentRequest {
            parent_thread: parent.clone(),
            task: "start a watcher".into(),
            harness: Some(HarnessKind::Codex),
            host: None,
            workspace: None,
            model: None,
            reasoning_effort: None,
            fast: None,
            isolation: rein_protocol::SubagentIsolation::Shared,
            context: Default::default(),
            budget: Default::default(),
            launch: Default::default(),
        })
        .await
        .expect("spawn");
    let id = view.subagent_id.clone();
    let card = wait_for_parent_approval(&daemon.manager, &parent, &id).await;
    let done = daemon
        .subagents
        .wait(&id, Duration::from_secs(10))
        .await
        .expect("the child's answer");
    assert_eq!(done.state, SubagentState::Completed, "{done:?}");

    daemon
        .manager
        .respond_approval(&parent, &card, ApprovalDecision::Approve, None, None)
        .await
        .expect("the root answers the background task");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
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
    daemon.stop().await;
}

fn limit_then_resume_child(reset_at: chrono::DateTime<chrono::Utc>) -> FakeHarness {
    let first = vec![
        HarnessEvent::Usage {
            usage: Usage {
                input_tokens: 10,
                output_tokens: 5,
                ..Usage::default()
            },
        },
        HarnessEvent::LimitHit {
            reset_at: Some(reset_at),
            auto_resume: true,
        },
        HarnessEvent::TurnCompleted {
            status: TurnStatus::Failed,
            usage: Usage::default(),
        },
    ];
    let second = vec![
        HarnessEvent::TextDelta {
            text: "resumed".into(),
        },
        HarnessEvent::TurnCompleted {
            status: TurnStatus::Completed,
            usage: Usage {
                input_tokens: 1,
                output_tokens: 2,
                ..Usage::default()
            },
        },
    ];
    FakeHarness::with_session_scripts(vec![first, second]).with_kind(HarnessKind::Codex)
}

/// A local child's own subagents nest under it on the root's panel, and a
/// grandchild's request asks on the root too, naming the grandchild; an
/// answer there reaches the grandchild and takes every copy down.
#[tokio::test]
async fn a_grandchild_nests_under_its_child_and_asks_on_the_root() {
    let repo = git_repo();
    let daemon = boot().await;
    let root = create_parent(&daemon, repo.path()).await;
    let request = |parent: &ThreadId, harness: HarnessKind| rein_protocol::SpawnSubagentRequest {
        parent_thread: parent.clone(),
        task: "work".into(),
        harness: Some(harness),
        host: None,
        workspace: None,
        model: None,
        reasoning_effort: None,
        fast: None,
        isolation: rein_protocol::SubagentIsolation::Shared,
        context: Default::default(),
        budget: Default::default(),
        launch: Default::default(),
    };
    let child = daemon
        .subagents
        .spawn(request(&root, HarnessKind::Codex))
        .await
        .expect("child");
    let child_thread = child.child_thread_id.clone().expect("child thread");
    let grandchild = daemon
        .subagents
        .spawn(request(&child_thread, HarnessKind::Opencode))
        .await
        .expect("grandchild");
    let grandchild_thread = grandchild
        .child_thread_id
        .clone()
        .expect("grandchild thread");

    // It asks on its own thread, its parent's and the root's, as itself.
    let own = wait_for_child_approval(&daemon.manager, &grandchild_thread).await;
    let on_child =
        wait_for_parent_approval(&daemon.manager, &child_thread, &grandchild.subagent_id).await;
    let on_root = wait_for_parent_approval(&daemon.manager, &root, &grandchild.subagent_id).await;

    // The root's list nests it under the child.
    let listed = daemon.subagents.list(Some(&root), true).await;
    let holder = listed
        .iter()
        .find(|view| view.subagent_id == child.subagent_id)
        .expect("the child");
    let nested = holder.nested.as_ref().expect("nested rows");
    assert!(
        nested
            .subagents
            .iter()
            .any(|view| view.subagent_id == grandchild.subagent_id),
        "{nested:?}"
    );

    // Answered on the root: the grandchild gets it, every copy comes down.
    daemon
        .manager
        .respond_approval(&root, &on_root, ApprovalDecision::Approve, None, None)
        .await
        .expect("answer on the root");
    wait_for_mirrored_resolutions(&daemon.manager, &root, &on_root, 1).await;
    wait_for_mirrored_resolutions(&daemon.manager, &child_thread, &on_child, 1).await;
    wait_for_mirrored_resolutions(&daemon.manager, &grandchild_thread, &own, 1).await;
    daemon.stop().await;
}

/// A grandchild that finishes while its child waits for it reaches a root
/// that is already following: the child is sent again with the grandchild
/// ended in its nested rows, with no list request and no other update to
/// carry it. The child's own run then ends too.
#[tokio::test]
async fn a_root_following_along_sees_the_last_grandchild_finish() {
    let repo = git_repo();
    let (codex, child_gate) = FakeHarness::new()
        .with_kind(HarnessKind::Codex)
        .with_completion_gate();
    let mut harnesses = StaticHarnessCatalog::new();
    harnesses.register(Arc::new(FakeHarness::new()));
    harnesses.register(Arc::new(codex));
    harnesses.register(
        catalog()
            .get(HarnessKind::Opencode)
            .expect("the asking harness"),
    );
    let daemon = boot_with_catalog(Arc::new(harnesses)).await;
    let root = create_parent(&daemon, repo.path()).await;
    let child = daemon
        .subagents
        .spawn(shared_request(&root, HarnessKind::Codex, "work"))
        .await
        .expect("child");
    let child_thread = child.child_thread_id.clone().expect("child thread");
    let grandchild = daemon
        .subagents
        .spawn(shared_request(&child_thread, HarnessKind::Opencode, "work"))
        .await
        .expect("grandchild");
    let on_root = wait_for_parent_approval(&daemon.manager, &root, &grandchild.subagent_id).await;
    // The child's own turn ends first.
    child_gate.release();
    until_waiting(&daemon, &child.subagent_id).await;

    // From here the root only listens.
    let mut updates = daemon.subagents.subscribe();
    daemon
        .manager
        .respond_approval(&root, &on_root, ApprovalDecision::Approve, None, None)
        .await
        .expect("answer on the root");
    // Stop the grandchild so it ends now, whatever its harness does next.
    daemon
        .subagents
        .cancel(&grandchild.subagent_id)
        .await
        .expect("stop the grandchild");
    let seen = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let rein_daemon::subagents::SubagentEvent::Updated(view) =
                updates.recv().await.expect("updates");
            if view.subagent_id != child.subagent_id {
                continue;
            }
            let ended = view.nested.as_ref().is_some_and(|nested| {
                nested.subagents.iter().any(|nested| {
                    nested.subagent_id == grandchild.subagent_id && nested.is_terminal()
                })
            });
            if ended {
                return view;
            }
        }
    })
    .await;
    assert!(
        seen.is_ok(),
        "the root never heard that the grandchild finished"
    );
    // A stopped helper wakes nobody, so nothing is left to wait for.
    let done = daemon
        .subagents
        .wait(&child.subagent_id, Duration::from_secs(15))
        .await
        .expect("record");
    assert_eq!(done.state, SubagentState::Completed, "{done:?}");
    daemon.stop().await;
}

/// Sends one request over the websocket as a signed-in client.
async fn ws_request(
    daemon: &TestDaemon,
    body: rein_protocol::ClientRequest,
) -> Result<rein_protocol::ResponseBody, rein_protocol::ProtoError> {
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    let token = rein_daemon::auth::TokenStore::new(&daemon.data_dir)
        .load()
        .expect("read token")
        .expect("token exists");
    let (mut ws, _) =
        tokio_tungstenite::connect_async(format!("ws://{}/ws?token={token}", daemon.addr))
            .await
            .expect("connect");
    let frames = [
        rein_protocol::ClientRequest::Hello {
            protocol_version: rein_protocol::PROTOCOL_VERSION,
            device: rein_protocol::DeviceInfo {
                device_id: rein_protocol::DeviceId::new("dev_transcripts"),
                name: "test".into(),
                platform: "linux".into(),
                app_version: "0.0.0".into(),
            },
        },
        body,
    ];
    let mut answer = None;
    for (id, body) in frames.into_iter().enumerate() {
        let frame = rein_protocol::ClientFrame {
            id: id as u64,
            body,
        };
        ws.send(Message::Text(
            serde_json::to_string(&frame).expect("frame").into(),
        ))
        .await
        .expect("send");
        loop {
            let message = tokio::time::timeout(Duration::from_secs(30), ws.next())
                .await
                .expect("a frame")
                .expect("open")
                .expect("websocket");
            if let Message::Text(text) = message
                && let rein_protocol::ServerFrame::Response { id: got, result } =
                    serde_json::from_str(&text).expect("server frame")
                && got == id as u64
            {
                answer = Some(result);
                break;
            }
        }
    }
    answer.expect("an answer")
}

/// One read of a harness subagent's transcript over the client protocol.
async fn read_transcript(
    daemon: &TestDaemon,
    thread_id: &ThreadId,
    task_id: &str,
    after: Option<u64>,
) -> rein_protocol::NativeSubagentTranscript {
    let body = rein_protocol::ClientRequest::Subagent {
        request: rein_protocol::SubagentRequest::GetNativeSubagentTranscript {
            thread_id: thread_id.clone(),
            task_id: task_id.into(),
            after,
        },
    };
    match ws_request(daemon, body).await.expect("read") {
        rein_protocol::ResponseBody::NativeSubagentTranscript { transcript } => transcript,
        other => panic!("{other:?}"),
    }
}

/// A transcript is read only for a subagent the thread's journal records,
/// and where to look comes from that record, never from the request.
#[tokio::test]
async fn the_transcript_endpoint_reads_only_a_recorded_subagent() {
    let recorded = rein_protocol::NativeSubagent {
        task_id: "agent_recorded".into(),
        tool_call_id: None,
        title: "Explore".into(),
        prompt: None,
        agent_type: None,
        model: None,
        status: rein_protocol::NativeSubagentStatus::Completed,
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
    };
    let mut catalog = StaticHarnessCatalog::new();
    catalog.register(Arc::new(FakeHarness::with_events(vec![
        HarnessEvent::NativeSubagent {
            subagent: Box::new(recorded),
        },
        HarnessEvent::TurnCompleted {
            status: TurnStatus::Completed,
            usage: Usage::default(),
        },
    ])));
    let daemon = boot_with_catalog(Arc::new(catalog)).await;
    let workspace = tempfile::tempdir().expect("workspace");
    let parent = create_parent(&daemon, workspace.path()).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while daemon
        .manager
        .native_subagents(&parent)
        .await
        .expect("journal")
        .is_empty()
    {
        assert!(tokio::time::Instant::now() < deadline, "never recorded");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let read = |task_id: &str| {
        let body = rein_protocol::ClientRequest::Subagent {
            request: rein_protocol::SubagentRequest::GetNativeSubagentTranscript {
                thread_id: parent.clone(),
                task_id: task_id.into(),
                after: None,
            },
        };
        let daemon = &daemon;
        async move { ws_request(daemon, body).await }
    };
    // A task id the thread never ran (a Codex rollout id, say) is refused
    // before anything on disk is looked at.
    let refused = read("01a272a7-8f06-71b2-bc40-ec88dc0ae341")
        .await
        .expect_err("not this thread's");
    assert_eq!(refused.code, rein_protocol::ProtoErrorCode::NotFound);
    // The recorded one is looked up (and is simply not on this disk).
    match read("agent_recorded").await.expect("read") {
        rein_protocol::ResponseBody::NativeSubagentTranscript { transcript } => {
            assert!(!transcript.found);
        }
        other => panic!("{other:?}"),
    }
    daemon.stop().await;
}

/// A harness's own subagent transcript is read from the harness's file, not
/// from the journal, so it is scrubbed on its way out like the thread's own
/// events (ADR-151): on the read that opens the file and on one that carries
/// on from it. Once the family had a secret it is only ever shown from a
/// scrubbed copy (ADR-157, GPT P0 r5): after the 1Password process that held
/// the value ends, and after a restart, what was read is still scrubbed and
/// what was not is withheld.
#[tokio::test]
async fn a_native_transcript_never_shows_a_masked_value() {
    let secret = ["tx", &"Q7w".repeat(9)].concat();
    let held = rein_mcp::references::live_values()
        .hold(vec![zeroize::Zeroizing::new(secret.clone())])
        .expect("held");
    let recorded = rein_protocol::NativeSubagent {
        task_id: "agent_secret".into(),
        tool_call_id: None,
        title: "Explore".into(),
        prompt: None,
        agent_type: None,
        model: None,
        status: rein_protocol::NativeSubagentStatus::Completed,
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
        session_id: Some("sess-secret".into()),
    };
    let mut catalog = StaticHarnessCatalog::new();
    catalog.register(Arc::new(FakeHarness::with_events(vec![
        HarnessEvent::NativeSubagent {
            subagent: Box::new(recorded),
        },
        HarnessEvent::TurnCompleted {
            status: TurnStatus::Completed,
            usage: Usage::default(),
        },
    ])));
    let dir = tempfile::tempdir().expect("tempdir");
    let homes = tempfile::tempdir().expect("homes");
    let claude_home = homes.path().join("claude");
    let catalog = Arc::new(catalog);
    let daemon = boot_in_with(
        dir.path().to_path_buf(),
        Arc::clone(&catalog),
        Some((claude_home.clone(), homes.path().join("codex"))),
    )
    .await;
    let workspace = tempfile::tempdir().expect("workspace");
    let parent = create_parent(&daemon, workspace.path()).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while daemon
        .manager
        .native_subagents(&parent)
        .await
        .expect("journal")
        .is_empty()
    {
        assert!(tokio::time::Instant::now() < deadline, "never recorded");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    // Claude's own record of the subagent, echoing the value in its prompt
    // and in a tool's input.
    let folder = claude_home
        .join("projects")
        .join("some-project")
        .join("sess-secret")
        .join("subagents");
    std::fs::create_dir_all(&folder).expect("folder");
    let file = folder.join("agent-agent_secret.jsonl");
    // Written now, while the daemon runs; a moment ahead, so the copy made
    // at the read is of text written after anything that stopped being
    // masked before it.
    let line = |kind: &str, content: Value| {
        json!({
            "type": kind,
            "agentId": "agent_secret",
            "isSidechain": true,
            "message": {"role": kind, "id": format!("msg_{kind}"), "content": content},
            "timestamp": (chrono::Utc::now() + chrono::TimeDelta::seconds(1)).to_rfc3339(),
        })
        .to_string()
    };
    std::fs::write(
        &file,
        format!(
            "{}\n{}\n",
            line("user", json!(format!("deploy with {secret}"))),
            line(
                "assistant",
                json!([{"type": "tool_use", "id": "toolu_1", "name": "Bash",
                        "input": {"command": format!("deploy --key {secret}")}}])
            ),
        ),
    )
    .expect("transcript");
    let read = |after: Option<u64>| read_transcript(&daemon, &parent, "agent_secret", after);
    let first = read(None).await;
    assert!(first.found, "{first:?}");
    assert!(!first.entries.is_empty(), "{first:?}");
    let shown = serde_json::to_string(&first).expect("json");
    assert!(
        !shown.contains(&secret),
        "the first read showed it: {shown}"
    );
    assert!(shown.contains("[redacted]"), "{shown}");

    // The harness writes on; the next read carries on from the cached file.
    let mut more = std::fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .expect("append");
    use std::io::Write as _;
    writeln!(
        more,
        "{}",
        line(
            "assistant",
            json!([{"type": "text", "text": format!("done, the key was {secret}")}])
        )
    )
    .expect("write");
    drop(more);
    let next = read(Some(first.cursor)).await;
    assert!(next.partial, "{next:?}");
    assert!(!next.entries.is_empty(), "{next:?}");
    let shown = serde_json::to_string(&next).expect("json");
    assert!(!shown.contains(&secret), "the next read showed it: {shown}");

    // The harness writes once more, and the process holding the value ends
    // before anyone reads it.
    let mut more = std::fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .expect("append");
    writeln!(
        more,
        "{}",
        json!({
            "type": "assistant",
            "agentId": "agent_secret",
            "isSidechain": true,
            "message": {"role": "assistant", "id": "msg_last", "content": [{"type": "tool_use",
                        "id": "toolu_2", "name": "Bash",
                        "input": {"command": format!("verify --key {secret}")}}]},
            "timestamp": chrono::Utc::now().to_rfc3339(),
        })
    )
    .expect("write");
    drop(more);
    drop(held);
    let check = |transcript: &rein_protocol::NativeSubagentTranscript, when: &str| {
        let shown = serde_json::to_string(transcript).expect("json");
        assert!(!shown.contains(&secret), "{when}: {shown}");
        assert!(
            shown.contains("[redacted]"),
            "{when}, the kept copy: {shown}"
        );
        assert!(
            transcript.entries.iter().any(|entry| entry.withheld),
            "{when}, the entry read only after: {shown}"
        );
    };
    check(&read(None).await, "after the process ended");

    // And after a restart.
    daemon.stop().await;
    let daemon = boot_in_with(
        dir.path().to_path_buf(),
        catalog,
        Some((claude_home.clone(), homes.path().join("codex"))),
    )
    .await;
    check(
        &read_transcript(&daemon, &parent, "agent_secret", None).await,
        "after a restart",
    );
    daemon.stop().await;
}

/// GPT P0 + Opus P2 r6: a running harness subagent's transcript is copied,
/// scrubbed, as its updates are journaled while the family's mask is live,
/// not only when someone opens it. Nobody reads it, the 1Password process
/// holding the value ends and the daemon restarts: every step is then shown
/// from those copies, scrubbed, and none is withheld.
#[tokio::test]
async fn an_unread_native_transcript_is_shown_scrubbed_after_its_mask_ends() {
    let secret = ["un", &"T5x".repeat(9)].concat();
    let held = rein_mcp::references::live_values()
        .hold(vec![zeroize::Zeroizing::new(secret.clone())])
        .expect("held");
    let running = rein_protocol::NativeSubagent {
        task_id: "agent_unread".into(),
        tool_call_id: None,
        title: "Deploy".into(),
        prompt: None,
        agent_type: None,
        model: None,
        status: rein_protocol::NativeSubagentStatus::Running,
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
        session_id: Some("sess-unread".into()),
    };
    let (fake, injector) = FakeHarness::with_events(vec![
        HarnessEvent::NativeSubagent {
            subagent: Box::new(running.clone()),
        },
        HarnessEvent::TurnCompleted {
            status: TurnStatus::Completed,
            usage: Usage::default(),
        },
    ])
    .with_event_injector();
    let mut catalog = StaticHarnessCatalog::new();
    catalog.register(Arc::new(fake));
    let catalog = Arc::new(catalog);
    let dir = tempfile::tempdir().expect("tempdir");
    let homes = tempfile::tempdir().expect("homes");
    let claude_home = homes.path().join("claude");
    let codex_home = homes.path().join("codex");
    let daemon = boot_in_with(
        dir.path().to_path_buf(),
        Arc::clone(&catalog),
        Some((claude_home.clone(), codex_home.clone())),
    )
    .await;
    let workspace = tempfile::tempdir().expect("workspace");
    let parent = create_parent(&daemon, workspace.path()).await;
    // The first update's copy found no file yet.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while daemon.manager.native_copies_made() == 0 {
        assert!(tokio::time::Instant::now() < deadline, "never copied");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Claude writes the subagent's steps, echoing the value; a moment ahead,
    // so they are newer than anything another test stopped masking.
    let folder = claude_home
        .join("projects")
        .join("some-project")
        .join("sess-unread")
        .join("subagents");
    std::fs::create_dir_all(&folder).expect("folder");
    let at = (chrono::Utc::now() + chrono::TimeDelta::seconds(1)).to_rfc3339();
    let line = |kind: &str, id: &str, content: Value| {
        json!({
            "type": kind,
            "agentId": "agent_unread",
            "isSidechain": true,
            "message": {"role": kind, "id": id, "content": content},
            "timestamp": at,
        })
        .to_string()
    };
    std::fs::write(
        folder.join("agent-agent_unread.jsonl"),
        format!(
            "{}\n{}\n{}\n",
            line("user", "msg_u", json!(format!("deploy with {secret}"))),
            line(
                "assistant",
                "msg_a",
                json!([{"type": "tool_use", "id": "toolu_1", "name": "Bash",
                        "input": {"command": format!("deploy --key {secret}")}}])
            ),
            line(
                "assistant",
                "msg_b",
                json!([{"type": "text", "text": "all done"}])
            ),
        ),
    )
    .expect("transcript");
    // The subagent reports progress; nobody opens its transcript.
    let made = daemon.manager.native_copies_made();
    injector.emit(HarnessEvent::NativeSubagent {
        subagent: Box::new(rein_protocol::NativeSubagent {
            status: rein_protocol::NativeSubagentStatus::Completed,
            ..running
        }),
    });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while daemon.manager.native_copies_made() <= made {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the update was never copied"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // The value stops being masked, and the daemon restarts.
    drop(held);
    daemon.stop().await;
    let daemon = boot_in_with(
        dir.path().to_path_buf(),
        catalog,
        Some((claude_home, codex_home)),
    )
    .await;
    let transcript = read_transcript(&daemon, &parent, "agent_unread", None).await;
    let shown = serde_json::to_string(&transcript).expect("json");
    assert!(transcript.found, "{shown}");
    assert_eq!(transcript.entries.len(), 3, "{shown}");
    assert!(
        transcript.entries.iter().all(|entry| !entry.withheld),
        "a step copied while masked was withheld: {shown}"
    );
    assert!(!shown.contains(&secret), "{shown}");
    assert!(shown.contains("[redacted]"), "{shown}");
    assert!(shown.contains("all done"), "{shown}");
    daemon.stop().await;
}

/// A follow-up's result is that run's own: an answer of nothing when the
/// run said nothing, and only the run's usage, never the run before's.
#[tokio::test]
async fn a_follow_up_result_is_only_that_runs() {
    let first = vec![
        HarnessEvent::TextDelta {
            text: "first answer".into(),
        },
        HarnessEvent::TurnCompleted {
            status: TurnStatus::Completed,
            usage: Usage {
                input_tokens: 100,
                output_tokens: 50,
                ..Usage::default()
            },
        },
    ];
    let quiet = vec![HarnessEvent::TurnCompleted {
        status: TurnStatus::Completed,
        usage: Usage {
            input_tokens: 1,
            output_tokens: 2,
            ..Usage::default()
        },
    }];
    let daemon = boot_with_catalog(catalog_with_child(
        FakeHarness::with_session_scripts(vec![first, quiet]).with_kind(HarnessKind::Codex),
    ))
    .await;
    let repo = git_repo();
    let parent = create_parent(&daemon, repo.path()).await;
    let hub = HubClient::new(&daemon, &parent);
    let id = subagent_id(
        &hub.spawn(json!({"task": "answer", "harness": "codex"}))
            .await,
    );
    let done = daemon
        .subagents
        .wait(&id, Duration::from_secs(10))
        .await
        .expect("first run");
    let result = done.result.expect("a result");
    assert_eq!(result.text, "first answer");

    daemon
        .subagents
        .follow_up(&id, "now only use tools", None)
        .await
        .expect("follow up");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let again = loop {
        let view = daemon.subagents.get(&id).await.expect("record");
        if view.is_terminal() {
            break view;
        }
        assert!(tokio::time::Instant::now() < deadline, "{view:?}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    let result = again.result.expect("a result");
    assert_eq!(result.text, "", "the run said nothing: {result:?}");
    assert!(
        result.usage.input_tokens < 100 && result.usage.output_tokens < 50,
        "only the follow-up's usage: {:?}",
        result.usage
    );
    daemon.stop().await;
}

async fn parent_usage(
    manager: &ThreadManager,
    parent: &ThreadId,
    include_children: bool,
) -> rein_protocol::UsageReport {
    manager
        .usage_report(rein_meter::ReportQuery {
            scope: UsageScope::Thread,
            scope_id: Some(parent.as_str().to_owned()),
            include_children,
            range: Default::default(),
            group_by: UsageGroupBy::None,
            bucket: None,
            series_group_by: None,
            merge_models: false,
        })
        .await
        .expect("usage report")
}

#[tokio::test]
async fn subagent_usage_is_metered_and_rolls_up_into_the_parent() {
    let repo = git_repo();
    let daemon = boot_with_catalog(catalog_with_child(
        FakeHarness::new().with_kind(HarnessKind::Codex),
    ))
    .await;
    let parent = create_parent(&daemon, repo.path()).await;
    let hub = HubClient::new(&daemon, &parent);

    let id = subagent_id(
        &hub.spawn(json!({
            "task": "reply with pong",
            "harness": "codex",
            "budget": {"max_wall_time_secs": 30}
        }))
        .await,
    );
    let finished = hub
        .call(
            "rein__get_subagent_result",
            json!({"subagent_id": id, "wait_secs": 10}),
        )
        .await;
    assert_eq!(
        finished["structuredContent"]["subagent"]["state"], "completed",
        "{finished}"
    );

    let own = parent_usage(&daemon.manager, &parent, false).await;
    let rolled = parent_usage(&daemon.manager, &parent, true).await;
    assert_eq!(own.totals.turns, 1, "only the parent's own turn counts");
    assert_eq!(
        rolled.totals.turns,
        own.totals.turns + 1,
        "the child's turn rolls up into the parent"
    );

    // The child's row keeps its own thread id and names the parent, so it can
    // also be reported on its own.
    let meter = daemon.manager.meter().expect("metering is enabled");
    let rows = meter
        .store()
        .rows(&rein_meter::UsageFilter {
            thread_id: Some(parent.as_str().to_owned()),
            include_children: true,
            ..Default::default()
        })
        .await
        .expect("ledger rows");
    assert!(
        rows.iter()
            .any(|row| row.parent_thread_id.as_deref() == Some(parent.as_str())),
        "a child row must record its parent: {rows:?}"
    );

    daemon.stop().await;
}

#[tokio::test]
async fn a_subagent_limit_follows_auto_resume_and_the_parent_sees_scheduled() {
    // The reset is far off, so the resume waits until the parent has seen the
    // child as Scheduled and the test fires the armed schedule itself. A near
    // reset is already due once the daemon has booted, and the ticker's
    // once-a-second scan then fires it anywhere from at once to a second
    // after the limit: whether the parent ever saw Scheduled depended on
    // where boot left that scan, not on the subagent.
    let reset_at = chrono::Utc::now() + chrono::Duration::minutes(30);
    let daemon = boot_with_catalog(catalog_with_child(limit_then_resume_child(reset_at))).await;
    daemon.manager.set_auto_resume_policy(AutoResumePolicy {
        failover: false,
        max_wait_ms: 3_600_000,
        prompt: "continue after the limit".into(),
        jitter_ms: 0,
    });
    let repo = git_repo();
    let parent = create_parent(&daemon, repo.path()).await;
    let hub = HubClient::new(&daemon, &parent);

    let id = subagent_id(
        &hub.spawn(json!({
            "task": "hit a usage limit",
            "harness": "codex",
            "budget": {"max_wall_time_secs": 120}
        }))
        .await,
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let scheduled = loop {
        let views = daemon.subagents.list(Some(&parent), true).await;
        if let Some(view) = views.iter().find(|view| view.subagent_id == id)
            && view.state == SubagentState::Scheduled
        {
            break view.clone();
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the parent never saw the child as Scheduled"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert_eq!(scheduled.agent_state, AgentState::Scheduled);
    assert!(
        scheduled.result.is_none(),
        "a scheduled child has no result yet"
    );
    assert!(
        daemon
            .manager
            .limits_report()
            .await
            .expect("limits")
            .limits
            .iter()
            .any(|limit| limit.thread_id.as_ref() == scheduled.child_thread_id.as_ref()),
        "the child's limit is recorded in the ledger"
    );

    // The armed auto-resume is what continues the child: firing it now goes
    // through the same claim and delivery as a due schedule on the ticker.
    let child = scheduled
        .child_thread_id
        .clone()
        .expect("a scheduled child has a thread");
    daemon
        .manager
        .resume_now(&child)
        .await
        .expect("the child's armed auto-resume fires");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let views = daemon.subagents.list(Some(&parent), true).await;
        if let Some(view) = views.iter().find(|view| view.subagent_id == id)
            && view.state.is_terminal()
        {
            assert_eq!(view.state, SubagentState::Completed, "{view:?}");
            let result = view.result.as_ref().expect("a completed result");
            assert!(
                result.text.contains("resumed"),
                "the resumed turn's text is the result: {result:?}"
            );
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the child never resumed after its usage limit"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let own = parent_usage(&daemon.manager, &parent, false).await;
    let rolled = parent_usage(&daemon.manager, &parent, true).await;
    assert_eq!(
        rolled.totals.turns,
        own.totals.turns + 2,
        "the limited turn and the resumed turn both roll up"
    );

    daemon.stop().await;
}

#[tokio::test]
async fn a_subagent_token_budget_is_enforced_from_the_metered_ledger() {
    let child = FakeHarness::with_session_scripts(vec![vec![
        HarnessEvent::Usage {
            usage: Usage {
                input_tokens: 50,
                output_tokens: 10,
                ..Usage::default()
            },
        },
        HarnessEvent::TurnCompleted {
            status: TurnStatus::Completed,
            usage: Usage::default(),
        },
    ]])
    .with_kind(HarnessKind::Codex);
    let daemon = boot_with_catalog(catalog_with_child(child)).await;
    let repo = git_repo();
    let parent = create_parent(&daemon, repo.path()).await;
    let hub = HubClient::new(&daemon, &parent);

    let id = subagent_id(
        &hub.spawn(json!({
            "task": "spend too many tokens",
            "harness": "codex",
            "budget": {"max_tokens": 5, "max_wall_time_secs": 30}
        }))
        .await,
    );
    let finished = hub
        .call(
            "rein__get_subagent_result",
            json!({"subagent_id": id, "wait_secs": 10}),
        )
        .await;
    let view = &finished["structuredContent"]["subagent"];
    assert_eq!(view["state"], "budget_exceeded", "{view}");
    assert!(
        view["result"]["error"]
            .as_str()
            .is_some_and(|error| error.contains("token budget")),
        "{view}"
    );
    assert!(
        view["progress"]["tokens"].as_u64().unwrap_or(0) >= 60,
        "the meter's count is what the card shows: {view}"
    );

    daemon.stop().await;
}

#[tokio::test]
async fn subagent_records_survive_a_daemon_restart() {
    let dir = tempfile::tempdir().expect("tempdir");
    let data_dir = dir.path().to_path_buf();

    let first = boot_in(data_dir.clone(), catalog()).await;
    let parent = create_parent(&first, dir.path()).await;
    let hub = HubClient::new(&first, &parent);
    let id = subagent_id(
        &hub.spawn(json!({
            "task": "reply with pong",
            "harness": "codex",
            "budget": {"max_wall_time_secs": 30}
        }))
        .await,
    );
    let finished = hub
        .call(
            "rein__get_subagent_result",
            json!({"subagent_id": id, "wait_secs": 10}),
        )
        .await;
    assert_eq!(
        finished["structuredContent"]["subagent"]["state"], "completed",
        "{finished}"
    );
    first.stop().await;

    // A fresh daemon on the same data directory rebuilds the record, status and
    // result, and the parent's journal still has the durable Delegated card.
    let second = boot_in(data_dir, catalog()).await;
    let views = second.subagents.list(Some(&parent), true).await;
    assert_eq!(views.len(), 1, "the subagent record survives the restart");
    assert_eq!(views[0].subagent_id, id);
    assert_eq!(views[0].state, SubagentState::Completed);
    let result = views[0].result.as_ref().expect("restored result");
    assert!(
        result.text.contains("echo: reply with pong"),
        "the result is rebuilt: {result:?}"
    );
    let fetched = second
        .subagents
        .get(&id)
        .await
        .expect("get by id after restart");
    assert_eq!(fetched.state, SubagentState::Completed);

    let snapshot = second
        .manager
        .get_thread(&parent, 0)
        .await
        .expect("parent projection");
    assert!(
        snapshot.events.iter().any(|wire| matches!(
            &wire.event,
            Event::ItemCompleted {
                item: Item::Delegated { subagent_id, .. },
                ..
            } if subagent_id == &id
        )),
        "the parent keeps its Delegated card across a restart"
    );

    second.stop().await;
}

/// The wake messages a parent got for its finished subagents (ADR-225).
async fn wake_messages(daemon: &TestDaemon, parent: &ThreadId) -> Vec<String> {
    daemon
        .manager
        .get_thread(parent, 0)
        .await
        .expect("parent")
        .events
        .into_iter()
        .filter_map(|wire| match wire.event {
            Event::ItemCompleted {
                item:
                    Item::Message {
                        role: rein_protocol::MessageRole::User,
                        text,
                        ..
                    },
                ..
            } if text.starts_with("[rein] ") && text.contains("finished while this thread") => {
                Some(text)
            }
            _ => None,
        })
        .collect()
}

async fn until_idle(daemon: &TestDaemon, thread: &ThreadId) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while daemon.manager.turn_in_flight(thread).await {
        assert!(
            tokio::time::Instant::now() < deadline,
            "{thread} never went idle"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// t3code #32573/#23542: a child that finishes after its parent's turn ended
/// wakes the parent once, with the result, instead of leaving it unread.
#[tokio::test]
async fn a_finished_subagent_wakes_its_idle_parent_once() {
    let repo = git_repo();
    let daemon = boot().await;
    let parent = create_parent(&daemon, repo.path()).await;
    until_idle(&daemon, &parent).await;
    let hub = HubClient::new(&daemon, &parent);
    let id = subagent_id(
        &hub.spawn(json!({"task": "reply with pong", "harness": "codex"}))
            .await,
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let wakes = loop {
        let wakes = wake_messages(&daemon, &parent).await;
        if !wakes.is_empty() {
            break wakes;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the idle parent was never told its child finished"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(wakes[0].contains(id.as_str()), "{}", wakes[0]);
    assert!(wakes[0].contains("[completed]"), "{}", wakes[0]);
    assert!(
        wakes[0].contains("echo: reply with pong"),
        "the result is inline: {}",
        wakes[0]
    );
    // The wake started a parent turn, and nothing wakes it a second time.
    until_idle(&daemon, &parent).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(
        wake_messages(&daemon, &parent).await.len(),
        1,
        "one wake per result"
    );
    let stored = daemon.subagents.get(&id).await.expect("record");
    assert_eq!(stored.state, SubagentState::Completed);
    daemon.stop().await;
}

/// A parent that reads the result in its own running turn already has it:
/// no wake follows when that turn ends.
#[tokio::test]
async fn a_result_read_inside_the_parents_turn_does_not_wake_it() {
    let repo = git_repo();
    let (claude, gate) = FakeHarness::new().with_completion_gate();
    let mut catalog = StaticHarnessCatalog::new();
    catalog.register(Arc::new(claude));
    catalog.register(Arc::new(FakeHarness::new().with_kind(HarnessKind::Codex)));
    let daemon = boot_with_catalog(Arc::new(catalog)).await;
    let parent = create_parent(&daemon, repo.path()).await;
    assert!(
        daemon.manager.turn_in_flight(&parent).await,
        "the parent works"
    );
    let hub = HubClient::new(&daemon, &parent);
    let id = subagent_id(
        &hub.spawn(json!({"task": "reply with pong", "harness": "codex"}))
            .await,
    );
    let read = hub
        .call(
            "rein__get_subagent_result",
            json!({"subagent_id": id, "wait_secs": 10}),
        )
        .await;
    assert_eq!(
        read["structuredContent"]["subagent"]["state"], "completed",
        "{read}"
    );
    // Ticks pass while the parent still works: nothing is sent into it.
    tokio::time::sleep(Duration::from_millis(1200)).await;
    gate.release();
    until_idle(&daemon, &parent).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(
        wake_messages(&daemon, &parent).await.is_empty(),
        "the parent read the result itself"
    );
    daemon.stop().await;
}

/// Start a gated child with a resumable session so the restart tests exercise
/// the continuation policy, including the per-thread opt-out.
async fn start_resumable_child(daemon: &TestDaemon, parent: &ThreadId) -> (SubagentId, ThreadId) {
    let hub = HubClient::new(daemon, parent);
    let mut events = daemon.manager.subscribe();
    let spawned = hub
        .spawn(json!({"task": "a long job", "harness": "codex"}))
        .await;
    let id = subagent_id(&spawned);
    let child = ThreadId::new(spawned["child_thread_id"].as_str().expect("child"));
    // A turn is in flight before SessionStarted supplies its resume id.
    // The fake's first output follows that event and completion stays gated.
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let wire = events.recv().await.expect("thread event");
            if wire.thread_id == child && matches!(wire.event, Event::MessageDelta { .. }) {
                break;
            }
        }
    })
    .await
    .expect("the child never produced output");
    assert!(daemon.manager.turn_in_flight(&child).await);
    (id, child)
}

/// t3code #15323: a daemon restart (every update is one) continues a running
/// local subagent's child instead of failing it, and its end still reaches
/// the parent.
#[tokio::test]
async fn a_restart_continues_a_running_subagent_instead_of_failing_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let data_dir = dir.path().to_path_buf();
    let repo = git_repo();
    let (codex, _gate) = FakeHarness::new()
        .with_kind(HarnessKind::Codex)
        .with_completion_gate();
    let mut gated = StaticHarnessCatalog::new();
    gated.register(Arc::new(FakeHarness::new()));
    gated.register(Arc::new(codex));
    let first = boot_in(data_dir.clone(), Arc::new(gated)).await;
    let parent = create_parent(&first, repo.path()).await;
    until_idle(&first, &parent).await;
    let (id, _) = start_resumable_child(&first, &parent).await;
    first.stop().await;

    let second = boot_in(data_dir, catalog()).await;
    let view = second
        .subagents
        .wait(&id, Duration::from_secs(20))
        .await
        .expect("record");
    assert_eq!(
        view.state,
        SubagentState::Completed,
        "the continued child finished its run: {view:?}"
    );
    let result = view.result.expect("result");
    assert!(result.error.is_none(), "{result:?}");
    assert!(
        result
            .text
            .contains("rein restarted while you were working"),
        "the continuation's answer is the result: {result:?}"
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while wake_messages(&second, &parent).await.is_empty() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the parent was never told"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    second.stop().await;
}

/// Waits until `parent` got `count` wakes, and returns them.
async fn until_wakes(daemon: &TestDaemon, parent: &ThreadId, count: usize) -> Vec<String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let wakes = wake_messages(daemon, parent).await;
        if wakes.len() >= count {
            return wakes;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the parent got {} of {count} wakes",
            wakes.len()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Past the wake's settle (2 s) and a few supervisor ticks.
const PAST_THE_SETTLE: Duration = Duration::from_millis(3000);

/// The core "queue it" path: a child that ends while its parent works is not
/// sent into that turn, and the parent hears once its turn ends, though it
/// never read the result.
#[tokio::test]
async fn a_wake_waits_for_a_busy_parent_and_comes_once_its_turn_ends() {
    let repo = git_repo();
    let (claude, gate) = FakeHarness::new().with_completion_gate();
    let mut catalog = StaticHarnessCatalog::new();
    catalog.register(Arc::new(claude));
    catalog.register(Arc::new(FakeHarness::new().with_kind(HarnessKind::Codex)));
    let daemon = boot_with_catalog(Arc::new(catalog)).await;
    let parent = create_parent(&daemon, repo.path()).await;
    let hub = HubClient::new(&daemon, &parent);
    let id = subagent_id(
        &hub.spawn(json!({"task": "reply with pong", "harness": "codex"}))
            .await,
    );
    let view = daemon
        .subagents
        .wait(&id, Duration::from_secs(10))
        .await
        .expect("record");
    assert_eq!(view.state, SubagentState::Completed);
    tokio::time::sleep(PAST_THE_SETTLE).await;
    assert!(
        daemon.manager.turn_in_flight(&parent).await,
        "the parent still works"
    );
    assert!(
        wake_messages(&daemon, &parent).await.is_empty(),
        "nothing is sent into a running turn"
    );
    gate.release();
    let wakes = until_wakes(&daemon, &parent, 1).await;
    assert!(wakes[0].contains(id.as_str()), "{}", wakes[0]);
    until_idle(&daemon, &parent).await;
    tokio::time::sleep(PAST_THE_SETTLE).await;
    assert_eq!(wake_messages(&daemon, &parent).await.len(), 1, "one wake");
    daemon.stop().await;
}

/// ADR-182: the person's Stop on a parent means rein starts nothing there on
/// its own. A child that finishes afterwards wakes nobody, until the person
/// writes to the parent again.
#[tokio::test]
async fn a_persons_stop_on_the_parent_drops_its_childrens_wakes() {
    let repo = git_repo();
    let (claude, parent_gate) = FakeHarness::new().with_completion_gate();
    let (codex, child_gate) = FakeHarness::new()
        .with_kind(HarnessKind::Codex)
        .with_completion_gate();
    let mut catalog = StaticHarnessCatalog::new();
    catalog.register(Arc::new(claude));
    catalog.register(Arc::new(codex));
    let daemon = boot_with_catalog(Arc::new(catalog)).await;
    let parent = create_parent(&daemon, repo.path()).await;
    let hub = HubClient::new(&daemon, &parent);
    let spawned = hub
        .spawn(json!({"task": "a long job", "harness": "codex"}))
        .await;
    let first = subagent_id(&spawned);
    let child = ThreadId::new(spawned["child_thread_id"].as_str().expect("child"));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !daemon.manager.turn_in_flight(&child).await {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the child never started"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    daemon.manager.interrupt(&parent).await.expect("stop");
    parent_gate.release();
    // Stop does not stop the child, and the parent's turn holds its end while
    // its child works: both end once the child finishes.
    child_gate.release();
    let view = daemon
        .subagents
        .wait(&first, Duration::from_secs(10))
        .await
        .expect("record");
    assert_eq!(view.state, SubagentState::Completed);
    until_idle(&daemon, &parent).await;
    tokio::time::sleep(PAST_THE_SETTLE).await;
    assert!(
        wake_messages(&daemon, &parent).await.is_empty(),
        "a stopped parent is not woken"
    );

    // The person writes again: later news reaches the parent as usual, and
    // the dropped wake stays dropped.
    daemon
        .manager
        .send_message(&parent, "carry on".into(), Vec::new())
        .await
        .expect("send");
    until_idle(&daemon, &parent).await;
    let second = subagent_id(
        &hub.spawn(json!({"task": "reply with pong", "harness": "codex"}))
            .await,
    );
    let wakes = until_wakes(&daemon, &parent, 1).await;
    assert!(wakes[0].contains(second.as_str()), "{}", wakes[0]);
    assert!(!wakes[0].contains(first.as_str()), "{}", wakes[0]);
    until_idle(&daemon, &parent).await;
    tokio::time::sleep(PAST_THE_SETTLE).await;
    assert_eq!(wake_messages(&daemon, &parent).await.len(), 1);
    daemon.stop().await;
}

/// ADR-182/183: after a Stop, the person usually resumes with Send now on the
/// follow-up the Stop held. That is them writing again: the turn it starts
/// can spawn a child, and that child's news wakes the parent once.
#[tokio::test]
async fn send_now_on_a_held_row_after_a_stop_lets_later_wakes_through() {
    let repo = git_repo();
    let (claude, parent_gate) = FakeHarness::new().with_completion_gate();
    let mut catalog = StaticHarnessCatalog::new();
    catalog.register(Arc::new(claude));
    catalog.register(Arc::new(FakeHarness::new().with_kind(HarnessKind::Codex)));
    let daemon = boot_with_catalog(Arc::new(catalog)).await;
    let parent = create_parent(&daemon, repo.path()).await;
    assert!(
        daemon.manager.turn_in_flight(&parent).await,
        "the parent works"
    );
    let queued = daemon
        .manager
        .send_message(&parent, "and then this".into(), Vec::new())
        .await
        .expect("queue a follow-up")
        .queued_message_id
        .expect("the follow-up waits in the queue");

    daemon.manager.interrupt(&parent).await.expect("stop");
    parent_gate.release();
    until_idle(&daemon, &parent).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !daemon.manager.turn_in_flight(&parent).await,
        "the Stop holds the queue"
    );

    daemon
        .manager
        .queue_message(
            &parent,
            &queued,
            rein_protocol::QueueAction::SendNow { turn_id: None },
        )
        .await
        .expect("send now");
    until_idle(&daemon, &parent).await;
    let hub = HubClient::new(&daemon, &parent);
    let id = subagent_id(
        &hub.spawn(json!({"task": "reply with pong", "harness": "codex"}))
            .await,
    );
    let wakes = until_wakes(&daemon, &parent, 1).await;
    assert!(wakes[0].contains(id.as_str()), "{}", wakes[0]);
    until_idle(&daemon, &parent).await;
    tokio::time::sleep(PAST_THE_SETTLE).await;
    assert_eq!(wake_messages(&daemon, &parent).await.len(), 1, "one wake");
    daemon.stop().await;
}

/// A stop is not news (the parent or the person asked for it), and a parent
/// the person settled takes no automatic turn.
#[tokio::test]
async fn a_cancelled_child_or_a_settled_parent_gets_no_wake() {
    let repo = git_repo();
    let (codex, gate) = FakeHarness::new()
        .with_kind(HarnessKind::Codex)
        .with_completion_gate();
    let mut catalog = StaticHarnessCatalog::new();
    catalog.register(Arc::new(FakeHarness::new()));
    catalog.register(Arc::new(codex));
    let daemon = boot_with_catalog(Arc::new(catalog)).await;
    let parent = create_parent(&daemon, repo.path()).await;
    until_idle(&daemon, &parent).await;
    let hub = HubClient::new(&daemon, &parent);

    let cancelled = subagent_id(
        &hub.spawn(json!({"task": "a long job", "harness": "codex"}))
            .await,
    );
    let result = hub
        .call("rein__cancel_subagent", json!({"subagent_id": cancelled}))
        .await;
    assert_eq!(result["isError"], false, "{result}");
    let view = daemon
        .subagents
        .wait(&cancelled, Duration::from_secs(15))
        .await
        .expect("record");
    assert_eq!(view.state, SubagentState::Cancelled);
    tokio::time::sleep(PAST_THE_SETTLE).await;
    assert!(
        wake_messages(&daemon, &parent).await.is_empty(),
        "a cancelled child wakes nobody"
    );

    let late = subagent_id(
        &hub.spawn(json!({"task": "another long job", "harness": "codex"}))
            .await,
    );
    daemon.manager.settle_thread(&parent).await.expect("settle");
    gate.release();
    let view = daemon
        .subagents
        .wait(&late, Duration::from_secs(10))
        .await
        .expect("record");
    assert_eq!(view.state, SubagentState::Completed);
    tokio::time::sleep(PAST_THE_SETTLE).await;
    assert!(
        wake_messages(&daemon, &parent).await.is_empty(),
        "a settled parent is not woken"
    );
    assert!(!daemon.manager.turn_in_flight(&parent).await);
    daemon.stop().await;
}

/// A restart rein does not continue the child through (here, the person
/// turned Continue after restarts off for it) ends the run failed, and the
/// parent that ended its turn to wait hears so once.
#[tokio::test]
async fn a_restart_that_fails_a_subagent_wakes_its_parent_once() {
    let dir = tempfile::tempdir().expect("tempdir");
    let data_dir = dir.path().to_path_buf();
    let repo = git_repo();
    let (codex, _gate) = FakeHarness::new()
        .with_kind(HarnessKind::Codex)
        .with_completion_gate();
    let mut gated = StaticHarnessCatalog::new();
    gated.register(Arc::new(FakeHarness::new()));
    gated.register(Arc::new(codex));
    let first = boot_in(data_dir.clone(), Arc::new(gated)).await;
    let parent = create_parent(&first, repo.path()).await;
    until_idle(&first, &parent).await;
    let (id, child) = start_resumable_child(&first, &parent).await;
    first
        .manager
        .set_thread_continue_after_restart(&child, false)
        .await
        .expect("opt out");
    first.stop().await;

    let second = boot_in(data_dir, catalog()).await;
    let view = second.subagents.get(&id).await.expect("record");
    assert_eq!(view.state, SubagentState::Failed, "{view:?}");
    let wakes = until_wakes(&second, &parent, 1).await;
    assert!(wakes[0].contains(id.as_str()), "{}", wakes[0]);
    assert!(wakes[0].contains("[failed]"), "{}", wakes[0]);
    until_idle(&second, &parent).await;
    tokio::time::sleep(PAST_THE_SETTLE).await;
    assert_eq!(wake_messages(&second, &parent).await.len(), 1, "one wake");
    second.stop().await;
}

/// Real cross-harness delegation: Claude Code drives the `rein__*` tools and a
/// Codex child answers. Ignored by default; it spawns both binaries and spends
/// tokens.
///
/// ```text
/// cargo test -p rein-daemon --test integration -- --ignored --nocapture --exact \
///     e2e_subagents::real_claude_delegates_to_codex
/// ```
#[tokio::test]
#[ignore = "spawns real Claude Code and Codex processes and spends tokens"]
async fn real_claude_delegates_to_codex() {
    let catalog = real_catalog();
    if catalog.detect(HarnessKind::ClaudeCode).is_none()
        || catalog.detect(HarnessKind::Codex).is_none()
    {
        eprintln!("skipping: Claude Code and Codex must both be installed");
        return;
    }

    let repo = git_repo();
    let daemon = boot_with_catalog(catalog).await;
    let prompt = "Use the MCP tool `rein__spawn_subagent` exactly once with arguments \
                  {\"task\":\"Reply with exactly: pong\",\"harness\":\"codex\"}. \
                  Then call `rein__get_subagent_result` with the returned subagent_id and \
                  wait_secs 120. Do not do anything else.";
    let parent = create_parent_with(&daemon, repo.path(), prompt, RuntimeMode::FullAccess).await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(300);
    loop {
        let children = daemon.subagents.list(Some(&parent), true).await;
        if let Some(child) = children.first()
            && child.state.is_terminal()
        {
            assert_eq!(
                child.state,
                SubagentState::Completed,
                "the Codex child did not complete: {child:?}"
            );
            let result = child.result.as_ref().expect("a completed result");
            assert!(
                result.text.to_lowercase().contains("pong"),
                "the Codex child did not answer pong: {:?}",
                result.text
            );
            daemon.stop().await;
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the Claude parent did not finish delegating in time"
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}
