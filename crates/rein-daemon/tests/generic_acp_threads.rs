//! End-to-end: a user-configured local ACP command through the thread manager.
//!
//! The agent is the `agy-fixture` peer from `rein-test-fixtures`, launched by
//! path as any other configured command would be. It echoes prompts, emits a
//! tool call, asks for permission and honours a cancel — the four protocol
//! paths the generic adapter must not re-implement.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use rein_daemon::acp_agents::AcpAgentService;
use rein_daemon::harnesses::StaticHarnessCatalog;
use rein_daemon::journal::SqliteJournal;
use rein_daemon::provider_switch::SwitchRequest;
use rein_daemon::threads::{NewThread, ThreadManager, ThreadManagerOptions};
use rein_harness::{FakeHarness, GenericAcpHarness};
use rein_protocol::{
    AcpAgentSpec, AcpWorkingDir, ApprovalDecision, DroppedSettingKind, Event, HarnessKind, HostId,
    RuntimeMode, ThreadId, TurnStatus,
};
use tokio::sync::broadcast;

const TURN_TIMEOUT: Duration = Duration::from_secs(60);

fn fixture_binary() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("REIN_AGY_FIXTURE") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    static BINARY: OnceLock<Option<PathBuf>> = OnceLock::new();
    BINARY.get_or_init(build_fixture).clone()
}

fn fixture_target_dir() -> &'static PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    static OWNED: OnceLock<tempfile::TempDir> = OnceLock::new();
    DIR.get_or_init(|| match std::env::var_os("CARGO_TARGET_TMPDIR") {
        Some(dir) => {
            use std::hash::{DefaultHasher, Hash, Hasher};
            let mut hasher = DefaultHasher::new();
            env!("CARGO_MANIFEST_DIR").hash(&mut hasher);
            PathBuf::from(dir).join(format!("generic-acp-fixture-{:016x}", hasher.finish()))
        }
        None => OWNED
            .get_or_init(|| tempfile::tempdir().expect("a temporary build directory"))
            .path()
            .to_path_buf(),
    })
}

fn build_fixture() -> Option<PathBuf> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let output = std::process::Command::new(cargo)
        .args([
            "build",
            "--package",
            "rein-test-fixtures",
            "--bin",
            "agy-fixture",
            "--manifest-path",
        ])
        .arg(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"))
        .args(["--target-dir"])
        .arg(fixture_target_dir())
        .args(["--message-format=json"])
        .output()
        .ok()?;
    if !output.status.success() {
        eprintln!(
            "skipping: cargo could not build the ACP fixture: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines() {
        let Ok(message) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if message.get("reason").and_then(serde_json::Value::as_str) != Some("compiler-artifact") {
            continue;
        }
        if message
            .get("target")
            .and_then(|target| target.get("name"))
            .and_then(serde_json::Value::as_str)
            != Some("agy-fixture")
        {
            continue;
        }
        return message
            .get("executable")
            .and_then(serde_json::Value::as_str)
            .map(PathBuf::from);
    }
    None
}

/// A manager and the agent service behind it. The data directory is returned
/// too: editing a configuration later writes `acp-agents.json`.
async fn manager_with_agents() -> Option<(ThreadManager, Arc<AcpAgentService>, tempfile::TempDir)> {
    manager_with_agent_env(std::collections::BTreeMap::new()).await
}

/// The same manager with extra environment for the configured agent, so a test
/// can switch a fixture behaviour (a resume-only handshake, a preamble gate).
async fn manager_with_agent_env(
    env: std::collections::BTreeMap<String, String>,
) -> Option<(ThreadManager, Arc<AcpAgentService>, tempfile::TempDir)> {
    manager_with_agent(env, AcpWorkingDir::ThreadWorkspace).await
}

/// A manager whose configured agent may run in a fixed directory.
async fn manager_with_agent(
    env: std::collections::BTreeMap<String, String>,
    working_dir: AcpWorkingDir,
) -> Option<(ThreadManager, Arc<AcpAgentService>, tempfile::TempDir)> {
    let binary = fixture_binary()?;
    let data = tempfile::tempdir().expect("data dir");
    let agents = Arc::new(AcpAgentService::open(data.path()).expect("agent service"));
    agents
        .add(AcpAgentSpec {
            id: "fixture".into(),
            name: "ACP fixture".into(),
            command: binary.display().to_string(),
            args: Vec::new(),
            env,
            working_dir,
        })
        .expect("configure the fixture");
    let catalog = StaticHarnessCatalog::with(Arc::new(GenericAcpHarness::new(agents.clone())));
    let manager = ThreadManager::open(
        Arc::new(SqliteJournal::in_memory().await.expect("journal")),
        Arc::new(catalog),
        HostId::new("host_test"),
        ThreadManagerOptions {
            tick_interval: Duration::from_secs(3600),
            ..ThreadManagerOptions::default()
        },
        None,
    )
    .await
    .expect("manager");
    Some((manager, agents, data))
}

async fn manager() -> Option<ThreadManager> {
    manager_with_agents()
        .await
        .map(|(manager, _agents, _data)| manager)
}

async fn create(manager: &ThreadManager, workspace: &std::path::Path) -> ThreadId {
    create_with_model(manager, workspace, "default").await
}

async fn create_with_model(
    manager: &ThreadManager,
    workspace: &std::path::Path,
    model: &str,
) -> ThreadId {
    manager
        .create_thread(NewThread {
            thread_id: None,
            parent_thread_id: None,
            subagent_id: None,
            host: HostId::new("host_test"),
            harness: HarnessKind::Acp,
            agent_id: Some("fixture".into()),
            workspace_path: workspace.display().to_string(),
            model: model.into(),
            prompt: "hello".into(),
            attachments: Vec::new(),
            runtime_mode: RuntimeMode::ApprovalRequired,
            reasoning_effort: None,
            fast: false,
            worktree: None,
            start_from_origin: false,
            chat: false,
            start_id: None,
        })
        .await
        .expect("create")
        .thread_id
}

fn skip_without_fixture() {
    eprintln!("skipping: the ACP fixture could not be built");
}

async fn next_turn(
    events: &mut broadcast::Receiver<rein_daemon::journal::WireEvent>,
    mut on_event: impl FnMut(&Event),
) -> (TurnStatus, String, Vec<String>) {
    tokio::time::timeout(TURN_TIMEOUT, async {
        let mut text = String::new();
        let mut tools = Vec::new();
        loop {
            let Ok(wire) = events.recv().await else {
                panic!("the event stream closed before the turn ended");
            };
            on_event(&wire.event);
            match wire.event {
                Event::MessageDelta { text: delta, .. } => text.push_str(&delta),
                Event::ToolCall { tool_call, .. } => {
                    tools.push(format!("{}:{:?}", tool_call.name, tool_call.status))
                }
                Event::TurnCompleted { status, .. } => return (status, text, tools),
                _ => {}
            }
        }
    })
    .await
    .expect("the turn ended in time")
}

#[cfg(unix)]
#[tokio::test]
async fn a_configured_agent_can_be_probed_for_its_version_and_models() {
    let Some(binary) = fixture_binary() else {
        return skip_without_fixture();
    };
    let data = tempfile::tempdir().expect("data dir");
    let agents = AcpAgentService::open(data.path()).expect("agent service");
    agents
        .add(AcpAgentSpec {
            id: "fixture".into(),
            name: "ACP fixture".into(),
            command: binary.display().to_string(),
            args: Vec::new(),
            env: std::collections::BTreeMap::new(),
            working_dir: AcpWorkingDir::ThreadWorkspace,
        })
        .expect("configure");
    let probe = agents.probe("fixture").await.expect("probe");
    assert!(probe.installed);
    assert!(probe.error.is_none(), "probe failed: {probe:?}");
    assert!(probe.version.is_some(), "the fixture reports a version");
    assert_eq!(
        probe
            .models
            .iter()
            .map(|model| model.id.as_str())
            .collect::<Vec<_>>(),
        vec!["fixture-model"]
    );
    // A successful probe remembers the reported version for Settings.
    assert_eq!(
        agents.list()[0].version.as_deref(),
        probe.version.as_deref()
    );
    // The list carries the models for view-scoped devices, without a probe.
    assert_eq!(
        agents.list()[0]
            .models
            .iter()
            .map(|model| model.id.as_str())
            .collect::<Vec<_>>(),
        vec!["fixture-model"]
    );
}

/// A switch to a configured ACP agent resolves that agent's own catalogue.
///
/// The UI sends a switch with the configured agent's id. The daemon resolves
/// what that agent really offers through the same source Settings uses (a
/// probe when this daemon has no answer yet), then carries over only what the
/// agent advertised. The agent here publishes a single `default` mode; the
/// thread's Plan mode is dropped to approval required and reported, and the
/// switched thread runs on that agent.
#[cfg(unix)]
#[tokio::test]
async fn a_switch_to_a_configured_agent_resolves_its_catalogue() {
    let Some(binary) = fixture_binary() else {
        return skip_without_fixture();
    };
    let workspace = tempfile::tempdir().expect("workspace");
    let data = tempfile::tempdir().expect("data dir");
    let agents = Arc::new(AcpAgentService::open(data.path()).expect("agent service"));
    agents
        .add(AcpAgentSpec {
            id: "fixture".into(),
            name: "ACP fixture".into(),
            command: binary.display().to_string(),
            args: Vec::new(),
            env: std::collections::BTreeMap::new(),
            working_dir: AcpWorkingDir::ThreadWorkspace,
        })
        .expect("configure");
    let catalog = StaticHarnessCatalog::with(Arc::new(FakeHarness::new()))
        .and(Arc::new(GenericAcpHarness::new(agents.clone())));
    let manager = Arc::new(
        ThreadManager::open(
            Arc::new(SqliteJournal::in_memory().await.expect("journal")),
            Arc::new(catalog),
            HostId::new("host_test"),
            ThreadManagerOptions {
                tick_interval: Duration::from_secs(3600),
                ..ThreadManagerOptions::default()
            },
            None,
        )
        .await
        .expect("manager"),
    );
    // The switch resolves the target through this source, exactly as Settings
    // and the thread header's picker do.
    manager.set_acp_capabilities(agents.clone());
    let mut events = manager.subscribe();
    let created = manager
        .create_thread(NewThread {
            thread_id: None,
            parent_thread_id: None,
            subagent_id: None,
            host: HostId::new("host_test"),
            harness: HarnessKind::ClaudeCode,
            agent_id: None,
            workspace_path: workspace.path().display().to_string(),
            model: "claude-sonnet-5".into(),
            prompt: "plan the work".into(),
            attachments: Vec::new(),
            runtime_mode: RuntimeMode::Plan,
            reasoning_effort: None,
            fast: false,
            worktree: None,
            start_from_origin: false,
            chat: false,
            start_id: None,
        })
        .await
        .expect("create")
        .thread_id;
    let (status, _, _) = next_turn(&mut events, |_| {}).await;
    assert_eq!(status, TurnStatus::Completed);

    let switched = manager
        .switch_thread_harness(
            &created,
            SwitchRequest {
                harness: HarnessKind::Acp,
                agent_id: Some("fixture".into()),
                model: "fixture-model".into(),
            },
        )
        .await
        .expect("switch to the configured agent");
    assert_eq!(switched.summary.harness, HarnessKind::Acp);
    assert_eq!(switched.summary.agent_id.as_deref(), Some("fixture"));
    assert_eq!(
        switched.summary.runtime_mode,
        RuntimeMode::ApprovalRequired,
        "the agent does not offer Plan"
    );
    assert!(
        switched
            .dropped
            .iter()
            .any(|setting| setting.setting == DroppedSettingKind::RuntimeMode),
        "the dropped Plan mode was not reported: {:?}",
        switched.dropped
    );
    // The resolution was a real probe: the catalogue the fixture advertises is
    // now what Settings shows for this agent.
    assert!(
        agents.list()[0]
            .modes
            .iter()
            .any(|mode| mode.id == "default"),
        "the switch did not resolve the agent's own catalogue"
    );

    // The switched thread really runs on that agent.
    manager
        .send_message(&created, "after the switch".into(), Vec::new())
        .await
        .expect("send");
    let (status, text, _) = next_turn(&mut events, |_| {}).await;
    assert_eq!(status, TurnStatus::Completed);
    assert!(text.contains("after the switch"), "got {text:?}");
    manager.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_stale_resume_id_does_not_survive_a_failed_start() {
    let workspace = tempfile::tempdir().expect("workspace");
    let Some((manager, agents, _data)) = manager_with_agents().await else {
        return skip_without_fixture();
    };
    let mut events = manager.subscribe();
    let thread = create(&manager, workspace.path()).await;
    let (status, text, _) = next_turn(&mut events, |_| {}).await;
    assert_eq!(status, TurnStatus::Completed);
    assert!(text.contains("echo: hello"), "got {text:?}");

    // The live session is dropped so the next prompt starts one from the
    // stored id, as a daemon restart or a proxy switch would.
    manager.restart_sessions(&[HarnessKind::Acp]).await;

    // The command line is edited, and the first start under it fails before
    // the handshake: the fingerprint matches from now on, so only clearing the
    // recorded id keeps the retry honest.
    let gate = workspace.path().join(".agy-fixture-fail-initialize");
    std::fs::write(&gate, b"").expect("gate");
    let mut edited = agents.spec("fixture").expect("spec");
    edited.args = vec!["--edited".into()];
    agents.update("fixture", edited).expect("update");
    manager
        .send_message(&thread, "after the edit".into(), Vec::new())
        .await
        .expect("send");
    let (status, _, _) = next_turn(&mut events, |_| {}).await;
    assert_eq!(
        status,
        TurnStatus::Failed,
        "the edited command could not start"
    );

    std::fs::remove_file(&gate).expect("remove gate");
    manager
        .send_message(&thread, "after the retry".into(), Vec::new())
        .await
        .expect("send");
    let (status, text, _) = next_turn(&mut events, |_| {}).await;
    assert_eq!(status, TurnStatus::Completed);
    assert!(text.contains("echo: after the retry"), "got {text:?}");

    let starts = std::fs::read_to_string(workspace.path().join(".agy-fixture-sessions"))
        .expect("the fixture recorded its sessions");
    assert!(
        !starts.contains("load"),
        "a failed start must not leave the old session id to be replayed: {starts:?}"
    );

    manager.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn an_empty_argument_edit_starts_a_fresh_session() {
    let workspace = tempfile::tempdir().expect("workspace");
    let Some((manager, agents, _data)) = manager_with_agents().await else {
        return skip_without_fixture();
    };
    let mut events = manager.subscribe();
    let thread = create(&manager, workspace.path()).await;
    let (status, _, _) = next_turn(&mut events, |_| {}).await;
    assert_eq!(status, TurnStatus::Completed);

    manager.restart_sessions(&[HarnessKind::Acp]).await;

    // `[]` and `[""]` are different command lines even though joining them
    // would look identical. The thread must open a new session, not replay the
    // id the old command line produced.
    let mut edited = agents.spec("fixture").expect("spec");
    edited.args = vec![String::new()];
    agents.update("fixture", edited).expect("update");
    manager
        .send_message(&thread, "after the empty argument".into(), Vec::new())
        .await
        .expect("send");
    let (status, text, _) = next_turn(&mut events, |_| {}).await;
    assert_eq!(status, TurnStatus::Completed);
    assert!(
        text.contains("echo: after the empty argument"),
        "got {text:?}"
    );

    let starts = std::fs::read_to_string(workspace.path().join(".agy-fixture-sessions"))
        .expect("the fixture recorded its sessions");
    let last = starts.lines().last().unwrap_or_default();
    assert!(
        last.starts_with("new"),
        "the edited command line opens a new session: {starts:?}"
    );
    assert!(
        !starts.contains("load"),
        "an empty argument is not the same command line as no arguments: {starts:?}"
    );

    manager.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_resume_only_agent_restarts_with_session_resume() {
    let workspace = tempfile::tempdir().expect("workspace");
    let mut env = std::collections::BTreeMap::new();
    env.insert("REIN_FIXTURE_RESUME_ONLY".into(), "1".into());
    let Some((manager, _agents, _data)) = manager_with_agent_env(env).await else {
        return skip_without_fixture();
    };
    let mut events = manager.subscribe();
    let thread = create(&manager, workspace.path()).await;
    let (status, text, _) = next_turn(&mut events, |_| {}).await;
    assert_eq!(status, TurnStatus::Completed);
    assert!(text.contains("echo: hello"), "got {text:?}");

    // A restart reopens the stored id. The agent advertises `resume` but not
    // `load`, so the daemon must call the method the agent actually has.
    manager.restart_sessions(&[HarnessKind::Acp]).await;
    manager
        .send_message(&thread, "after the restart".into(), Vec::new())
        .await
        .expect("send");
    let (status, text, _) = next_turn(&mut events, |_| {}).await;
    assert_eq!(status, TurnStatus::Completed);
    assert!(text.contains("echo: after the restart"), "got {text:?}");

    let starts = std::fs::read_to_string(workspace.path().join(".agy-fixture-sessions"))
        .expect("the fixture recorded its sessions");
    assert!(
        starts.lines().any(|line| line.starts_with("resume")),
        "a resume-only agent is continued with session/resume: {starts:?}"
    );
    assert!(!starts.contains("load"), "resume is not load: {starts:?}");

    manager.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_probe_for_a_configuration_that_changed_is_discarded() {
    let Some(binary) = fixture_binary() else {
        return skip_without_fixture();
    };
    let data = tempfile::tempdir().expect("data dir");
    let agents = Arc::new(AcpAgentService::open(data.path()).expect("agent service"));
    let gate = data.path().join("probe-gate");
    let mut spec = AcpAgentSpec {
        id: "fixture".into(),
        name: "ACP fixture".into(),
        command: binary.display().to_string(),
        args: Vec::new(),
        env: std::collections::BTreeMap::new(),
        working_dir: AcpWorkingDir::ThreadWorkspace,
    };
    spec.env.insert(
        "REIN_FIXTURE_INITIALIZE_GATE".into(),
        gate.display().to_string(),
    );
    agents.add(spec).expect("configure");

    let probing = {
        let agents = Arc::clone(&agents);
        tokio::spawn(async move { agents.probe("fixture").await })
    };
    // The fixture parks before the handshake and says so; edit the entry while
    // the probe is in flight.
    let waiting = gate.with_extension("waiting");
    for _ in 0..200 {
        if waiting.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(waiting.exists(), "the fixture never reached its gate");
    let mut renamed = agents.spec("fixture").expect("spec");
    renamed.name = "Renamed while probing".into();
    agents.update("fixture", renamed).expect("update");
    std::fs::write(&gate, b"").expect("release the fixture");

    let probe = tokio::time::timeout(TURN_TIMEOUT, probing)
        .await
        .expect("the probe finished")
        .expect("probe task");
    let error = probe.expect_err("a result for the old configuration is not success");
    assert_eq!(
        error.code,
        rein_protocol::ProtoErrorCode::Conflict,
        "the daemon names the discarded probe: {error:?}"
    );
    let listed = agents.list();
    assert!(
        listed[0].version.is_none() && listed[0].models.is_empty(),
        "a result for the old configuration must not be stored: {listed:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_generic_agent_forwards_plan_updates() {
    let workspace = tempfile::tempdir().expect("workspace");
    let Some(manager) = manager().await else {
        return skip_without_fixture();
    };
    let mut events = manager.subscribe();
    let thread = create(&manager, workspace.path()).await;
    let _ = next_turn(&mut events, |_| {}).await;

    manager
        .send_message(&thread, "show REIN_FIXTURE_PLAN".into(), Vec::new())
        .await
        .expect("send");
    let mut plans = Vec::new();
    let (status, text, _) = next_turn(&mut events, |event| {
        if let Event::Plan { entries, .. } = event {
            plans.push(entries.clone());
        }
    })
    .await;
    assert_eq!(status, TurnStatus::Completed);
    assert!(text.contains("plan: done"), "got {text:?}");
    let entries = plans.first().expect("a plan event reached the thread");
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].content, "Inspect the workspace");
    assert_eq!(entries[0].status, "completed");
    assert_eq!(entries[1].status, "in_progress");
    assert_eq!(entries[1].priority, "medium");

    manager.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_generic_agent_runs_a_prompt_and_a_tool_call() {
    let workspace = tempfile::tempdir().expect("workspace");
    let Some(manager) = manager().await else {
        return skip_without_fixture();
    };
    let mut events = manager.subscribe();
    let thread = create(&manager, workspace.path()).await;
    let (status, text, _) = next_turn(&mut events, |_| {}).await;
    assert_eq!(status, TurnStatus::Completed);
    assert!(text.contains("echo: hello"), "got {text:?}");

    manager
        .send_message(&thread, "run REIN_FIXTURE_TOOL".into(), Vec::new())
        .await
        .expect("send");
    let (status, text, tools) = next_turn(&mut events, |_| {}).await;
    assert_eq!(status, TurnStatus::Completed);
    assert!(text.contains("echo: run REIN_FIXTURE_TOOL"), "got {text:?}");
    assert!(
        tools
            .iter()
            .any(|tool| tool.contains("Run the fixture command:Running")),
        "the generic adapter maps tool calls: {tools:?}"
    );
    assert!(
        tools
            .iter()
            .any(|tool| tool.contains("Run the fixture command:Completed")),
        "the completion reaches the same row: {tools:?}"
    );

    manager.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_generic_agent_asks_for_and_receives_permission() {
    let workspace = tempfile::tempdir().expect("workspace");
    let Some(manager) = manager().await else {
        return skip_without_fixture();
    };
    let mut events = manager.subscribe();
    let thread = create(&manager, workspace.path()).await;
    let (status, _, _) = next_turn(&mut events, |_| {}).await;
    assert_eq!(status, TurnStatus::Completed);

    manager
        .send_message(&thread, "ask REIN_FIXTURE_PERMISSION".into(), Vec::new())
        .await
        .expect("send");

    // Answer the hand from inside the pump, then keep draining the same turn.
    let (status, text, tools) = {
        let mut answered = false;
        let mut approvals = Vec::new();
        let outcome = tokio::time::timeout(TURN_TIMEOUT, async {
            let mut text = String::new();
            let mut tools = Vec::new();
            loop {
                let wire = events.recv().await.expect("event");
                match wire.event {
                    Event::MessageDelta { text: delta, .. } => text.push_str(&delta),
                    Event::ToolCall { tool_call, .. } => {
                        tools.push(format!("{}:{:?}", tool_call.name, tool_call.status));
                    }
                    Event::ApprovalRequested {
                        approval_id, kind, ..
                    } => {
                        approvals.push(format!("{kind:?}"));
                        if answered {
                            continue;
                        }
                        answered = true;
                        manager
                            .respond_approval(
                                &thread,
                                &approval_id,
                                ApprovalDecision::Approve,
                                Some("allow".into()),
                                None,
                            )
                            .await
                            .expect("answer the approval");
                    }
                    Event::TurnCompleted { status, .. } => {
                        return (status, text, tools);
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("the turn ended");
        assert_eq!(approvals, vec!["Command"], "one command approval");
        outcome
    };

    assert_eq!(status, TurnStatus::Completed);
    assert!(
        text.contains("permission answered"),
        "the agent continued after the answer: {text:?}"
    );
    assert!(
        tools
            .iter()
            .any(|tool| tool.contains("Run the fixture command")),
        "the approval names the tool call: {tools:?}"
    );

    manager.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_generic_agents_turn_can_be_cancelled() {
    let workspace = tempfile::tempdir().expect("workspace");
    let Some(manager) = manager().await else {
        return skip_without_fixture();
    };
    let mut events = manager.subscribe();
    let thread = create(&manager, workspace.path()).await;
    let (status, _, _) = next_turn(&mut events, |_| {}).await;
    assert_eq!(status, TurnStatus::Completed);

    manager
        .send_message(&thread, "hold REIN_FIXTURE_CANCEL".into(), Vec::new())
        .await
        .expect("send");
    manager.interrupt(&thread).await.expect("interrupt");

    let (status, _, _) = next_turn(&mut events, |_| {}).await;
    assert_eq!(status, TurnStatus::Interrupted);

    // The same agent process keeps the session for the next prompt.
    manager
        .send_message(&thread, "after cancel".into(), Vec::new())
        .await
        .expect("send");
    let (status, text, _) = next_turn(&mut events, |_| {}).await;
    assert_eq!(status, TurnStatus::Completed);
    assert!(text.contains("echo: after cancel"), "got {text:?}");

    manager.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_dual_catalogue_agent_probes_and_starts_with_its_v1_catalogue() {
    let Some(binary) = fixture_binary() else {
        return skip_without_fixture();
    };
    let mut env = std::collections::BTreeMap::new();
    env.insert("REIN_FIXTURE_DUAL_CATALOGUE".into(), "1".into());

    // A probe must offer the catalogue a start selects from. This fixture
    // publishes the legacy objects and ACP v1 `configOptions` with different
    // ids; the generic adapter uses the v1 pair.
    let data = tempfile::tempdir().expect("data dir");
    let agents = AcpAgentService::open(data.path()).expect("agent service");
    agents
        .add(AcpAgentSpec {
            id: "fixture".into(),
            name: "ACP fixture".into(),
            command: binary.display().to_string(),
            args: Vec::new(),
            env: env.clone(),
            working_dir: AcpWorkingDir::ThreadWorkspace,
        })
        .expect("configure");
    let probe = agents.probe("fixture").await.expect("probe");
    assert!(probe.error.is_none(), "probe failed: {probe:?}");
    assert_eq!(
        probe
            .models
            .iter()
            .map(|model| model.id.as_str())
            .collect::<Vec<_>>(),
        vec!["v1-model"],
        "the probe reports the catalogue the adapter selects from"
    );
    assert_eq!(
        probe
            .modes
            .iter()
            .map(|mode| mode.id.as_str())
            .collect::<Vec<_>>(),
        vec!["default"]
    );

    // The same catalogue starts a thread: the model the picker offers is one
    // the startup path accepts.
    let workspace = tempfile::tempdir().expect("workspace");
    let Some((manager, _agents, _data)) = manager_with_agent_env(env).await else {
        return skip_without_fixture();
    };
    let mut events = manager.subscribe();
    let _thread = create_with_model(&manager, workspace.path(), "v1-model").await;
    let (status, text, _) = next_turn(&mut events, |_| {}).await;
    assert_eq!(status, TurnStatus::Completed);
    assert!(text.contains("echo: hello"), "got {text:?}");

    manager.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn an_empty_resume_reply_cannot_confirm_a_non_full_access_mode() {
    let workspace = tempfile::tempdir().expect("workspace");
    let mut env = std::collections::BTreeMap::new();
    // Resume-only, and the reply names the session without repeating a
    // catalogue.
    env.insert("REIN_FIXTURE_RESUME_ONLY".into(), "1".into());
    env.insert("REIN_FIXTURE_EMPTY_RESUME".into(), "1".into());
    let Some((manager, _agents, _data)) = manager_with_agent_env(env).await else {
        return skip_without_fixture();
    };
    let mut events = manager.subscribe();
    let thread = create_with_model(&manager, workspace.path(), "fixture-model").await;
    let (status, text, _) = next_turn(&mut events, |_| {}).await;
    assert_eq!(status, TurnStatus::Completed);
    assert!(text.contains("echo: hello"), "got {text:?}");

    // The reply names no mode, so rein cannot prove the resumed session is not
    // running wider than this approval-required thread (or an outside grant's
    // ceiling). The resumed session is refused, the stored id is dropped, and
    // the same turn is retried on a fresh session, which applies and checks the
    // mode itself. The refusal must not strand the thread on the same resume.
    manager.restart_sessions(&[HarnessKind::Acp]).await;
    manager
        .send_message(&thread, "after the empty resume".into(), Vec::new())
        .await
        .expect("send");
    let (status, text, _) = next_turn(&mut events, |_| {}).await;
    assert_eq!(
        status,
        TurnStatus::Completed,
        "the refused resume must fall back to a fresh session instead of failing the turn"
    );
    assert!(
        text.contains("after the empty resume"),
        "the fresh session answered the same prompt: {text:?}"
    );
    assert!(
        text.contains("echo: hello"),
        "the fresh session's handoff carried the saved conversation: {text:?}"
    );

    let starts = std::fs::read_to_string(workspace.path().join(".agy-fixture-sessions"))
        .expect("the fixture recorded its sessions");
    let resumed_at = starts
        .lines()
        .position(|line| line.starts_with("resume"))
        .expect("the restart used session/resume");
    assert!(
        starts
            .lines()
            .skip(resumed_at + 1)
            .any(|line| line.starts_with("new")),
        "the refused resume did not start a fresh session: {starts:?}"
    );

    // The fresh session is live, so the next send must not try the refused
    // resume again.
    manager
        .send_message(&thread, "and again".into(), Vec::new())
        .await
        .expect("send");
    let (status, text, _) = next_turn(&mut events, |_| {}).await;
    assert_eq!(status, TurnStatus::Completed);
    assert!(text.contains("echo: and again"), "got {text:?}");

    manager.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_load_replay_larger_than_the_event_queue_is_not_live_output() {
    let workspace = tempfile::tempdir().expect("workspace");
    let mut env = std::collections::BTreeMap::new();
    // The client's event queue holds 1,024 frames. A replay past that used to
    // block the reader before it could deliver the load reply.
    env.insert("REIN_FIXTURE_LOAD_REPLAY".into(), "1500".into());
    let Some((manager, _agents, _data)) = manager_with_agent_env(env).await else {
        return skip_without_fixture();
    };
    let mut events = manager.subscribe();
    let thread = create(&manager, workspace.path()).await;
    let (status, _, _) = next_turn(&mut events, |_| {}).await;
    assert_eq!(status, TurnStatus::Completed);

    manager.restart_sessions(&[HarnessKind::Acp]).await;
    manager
        .send_message(&thread, "after the long replay".into(), Vec::new())
        .await
        .expect("send");
    let (status, text, _) = next_turn(&mut events, |_| {}).await;
    assert_eq!(
        status,
        TurnStatus::Completed,
        "a long replay must not deadlock the load"
    );
    assert!(text.contains("echo: after the long replay"), "got {text:?}");
    assert!(
        !text.contains("replayed history"),
        "the agent's replay is history the thread already shows, not this turn's output: {text:?}"
    );

    manager.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_fixed_working_directory_is_the_threads_workspace() {
    let fixed = tempfile::tempdir().expect("fixed directory");
    let thread_workspace = tempfile::tempdir().expect("thread workspace");
    let Some((manager, _agents, _data)) = manager_with_agent(
        std::collections::BTreeMap::new(),
        AcpWorkingDir::FixedPath {
            path: fixed.path().display().to_string(),
        },
    )
    .await
    else {
        return skip_without_fixture();
    };

    let created = manager
        .create_thread(NewThread {
            thread_id: None,
            parent_thread_id: None,
            subagent_id: None,
            host: HostId::new("host_test"),
            harness: HarnessKind::Acp,
            agent_id: Some("fixture".into()),
            workspace_path: thread_workspace.path().display().to_string(),
            model: "default".into(),
            prompt: "hello".into(),
            attachments: Vec::new(),
            runtime_mode: RuntimeMode::ApprovalRequired,
            reasoning_effort: None,
            fast: false,
            worktree: None,
            start_from_origin: false,
            chat: false,
            start_id: None,
        })
        .await
        .expect("create");
    assert_eq!(
        created.summary.workspace_path,
        fixed.path().display().to_string(),
        "Files/Changes must name the directory the agent runs in, not the one the client sent"
    );

    manager.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_failed_probe_for_a_configuration_that_changed_is_a_conflict() {
    let data = tempfile::tempdir().expect("data dir");
    let agents = Arc::new(AcpAgentService::open(data.path()).expect("agent service"));
    let gate = data.path().join("probe-gate");
    let marker = data.path().join("probe-started");
    let mut env = std::collections::BTreeMap::new();
    env.insert("REIN_TEST_MARKER".into(), marker.display().to_string());
    env.insert("REIN_TEST_GATE".into(), gate.display().to_string());
    agents
        .add(AcpAgentSpec {
            id: "fixture".into(),
            name: "ACP fixture".into(),
            command: "sh".into(),
            // Park until the test edits the entry, then fail the handshake.
            args: vec![
                "-c".into(),
                "touch \"$REIN_TEST_MARKER\"; while [ ! -f \"$REIN_TEST_GATE\" ]; do sleep 0.02; done; exit 3"
                    .into(),
            ],
            env,
            working_dir: AcpWorkingDir::ThreadWorkspace,
        })
        .expect("configure");

    let probing = {
        let agents = Arc::clone(&agents);
        tokio::spawn(async move { agents.probe("fixture").await })
    };
    for _ in 0..200 {
        if marker.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(marker.exists(), "the probe started its command");
    let mut renamed = agents.spec("fixture").expect("spec");
    renamed.name = "Renamed while probing".into();
    agents.update("fixture", renamed).expect("update");
    std::fs::write(&gate, b"").expect("release the command");

    let probe = tokio::time::timeout(TURN_TIMEOUT, probing)
        .await
        .expect("the probe finished")
        .expect("probe task");
    let error = probe.expect_err("a failed result for the old configuration is a conflict");
    assert_eq!(
        error.code,
        rein_protocol::ProtoErrorCode::Conflict,
        "a superseded failure names the same conflict as a superseded success: {error:?}"
    );
}

/// Council A A6 / WP05 acceptance: a generic agent without `systemPrompt`
/// gets the person's instructions with its first plain prompt, once, and
/// again in the first prompt of the new conversation it opens after a
/// restart (it can neither load nor resume, so it starts over).
#[cfg(unix)]
#[tokio::test]
async fn a_generic_agent_gets_instructions_first_and_again_after_a_restart_that_starts_over() {
    let workspace = tempfile::tempdir().expect("workspace");
    let mut env = std::collections::BTreeMap::new();
    env.insert("REIN_FIXTURE_NO_RESUME".into(), "1".into());
    let Some((manager, _agents, data)) = manager_with_agent_env(env).await else {
        return skip_without_fixture();
    };
    let store = rein_memory::MemoryStore::open(data.path().join("memory.db"))
        .await
        .expect("memory store");
    let service = Arc::new(
        rein_daemon::instructions::InstructionService::open(
            rein_memory::layers::LayerStore::new(store),
            "host_test".into(),
        )
        .await,
    );
    service
        .put(
            &rein_protocol::InstructionLayerRef::Global,
            "Always answer in haiku.",
            None,
            0,
            "person",
        )
        .await
        .expect("save the layer");
    manager.set_instructions(service);
    let mut events = manager.subscribe();
    let thread = create(&manager, workspace.path()).await;
    let (status, text, _) = next_turn(&mut events, |_| {}).await;
    assert_eq!(status, TurnStatus::Completed);
    assert!(
        text.contains("<rein_instructions>") && text.contains("Always answer in haiku."),
        "the first plain prompt carries the block: {text:?}"
    );
    assert!(text.contains("hello"), "got {text:?}");

    manager
        .send_message(&thread, "second".into(), Vec::new())
        .await
        .expect("send");
    let (_, text, _) = next_turn(&mut events, |_| {}).await;
    assert!(text.contains("echo: second"), "got {text:?}");
    assert!(
        !text.contains("<rein_instructions"),
        "the same conversation is not told twice: {text:?}"
    );

    // The restart reopens the stored id; the agent cannot continue it and
    // starts a new conversation, which has never seen the block.
    manager.restart_sessions(&[HarnessKind::Acp]).await;
    manager
        .send_message(&thread, "after the restart".into(), Vec::new())
        .await
        .expect("send");
    let (status, text, _) = next_turn(&mut events, |_| {}).await;
    assert_eq!(status, TurnStatus::Completed);
    assert!(
        text.contains("<rein_instructions>") && text.contains("Always answer in haiku."),
        "the new conversation gets the block again: {text:?}"
    );

    let starts = std::fs::read_to_string(workspace.path().join(".agy-fixture-sessions"))
        .expect("the fixture recorded its sessions");
    assert_eq!(
        starts
            .lines()
            .filter(|line| line.starts_with("new"))
            .count(),
        2,
        "{starts:?}"
    );
    assert!(
        !starts.contains("load") && !starts.contains("resume"),
        "{starts:?}"
    );

    manager.shutdown().await;
}
