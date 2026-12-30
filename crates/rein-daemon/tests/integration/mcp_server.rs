//! End-to-end coverage for rein as an MCP server (ADR-046).
//!
//! The daemon is real: a FakeHarness session receives the per-thread token,
//! OAuth runs over the daemon's HTTP listener, and every tool reads the same
//! state the UI reads. Nothing here reaches a network beyond loopback.

use std::sync::Arc;
use std::time::{Duration, Instant};

use rein_core::LifecycleSettings;
use rein_daemon::config::Config;
use rein_daemon::daemon::{BoundDaemon, DaemonBuilder};
use rein_daemon::mcp_server::OutsideAgents;
use rein_daemon::mcp_server::rate::RateLimiter;
use rein_daemon::threads::{NewThread, ThreadManager, ThreadManagerOptions};
use rein_harness::{FakeHarness, SessionMcp};
use rein_protocol::{
    ApprovalDecision, HarnessKind, HostId, McpRequest, OutsideAgentLevel, ResponseBody,
    RuntimeMode, TurnStatus, Usage,
};
use reqwest::StatusCode;
use reqwest::redirect::Policy;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use url::Url;

struct TestDaemon {
    addr: std::net::SocketAddr,
    addrs: Vec<std::net::SocketAddr>,
    dir: tempfile::TempDir,
    manager: Arc<ThreadManager>,
    subagents: Arc<rein_daemon::subagents::SubagentManager>,
    outside: Arc<OutsideAgents>,
    mcp_service: Arc<rein_daemon::mcp::McpService>,
    host: HostId,
    mcp: SessionMcp,
    settings: rein_harness::SessionSettings,
    schedules: Arc<rein_daemon::schedules::ScheduleService>,
    memory: Arc<rein_daemon::memory::MemoryService>,
    shutdown: Option<oneshot::Sender<()>>,
    task: JoinHandle<anyhow::Result<()>>,
}

impl TestDaemon {
    fn base(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn mcp_url(&self) -> String {
        format!("{}/mcp", self.base())
    }

    fn outside_url(&self) -> String {
        format!("{}/mcp", self.base())
    }

    fn data_dir(&self) -> &std::path::Path {
        self.dir.path()
    }

    fn outside_agents(&self) -> Arc<rein_daemon::mcp::McpService> {
        Arc::clone(&self.mcp_service)
    }

    async fn stop(mut self) {
        self.manager.shutdown().await;
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        let _ = self.task.await;
    }
}

async fn boot(rate_limit: Option<usize>) -> TestDaemon {
    boot_with(FakeHarness::new(), rate_limit, None).await
}

async fn boot_with(
    fake: FakeHarness,
    rate_limit: Option<usize>,
    extra_bind: Option<std::net::SocketAddr>,
) -> TestDaemon {
    boot_with_outside(fake, rate_limit, extra_bind, true).await
}

/// Boots with Settings → Labs → Outside agents left at its default, off.
async fn boot_default_off(rate_limit: Option<usize>) -> TestDaemon {
    boot_with_outside(FakeHarness::new(), rate_limit, None, false).await
}

async fn boot_with_outside(
    fake: FakeHarness,
    rate_limit: Option<usize>,
    extra_bind: Option<std::net::SocketAddr>,
    outside_enabled: bool,
) -> TestDaemon {
    boot_on(
        "127.0.0.1:0".parse().expect("bind"),
        fake,
        rate_limit,
        extra_bind,
        outside_enabled,
    )
    .await
}

async fn boot_on(
    bind: std::net::SocketAddr,
    fake: FakeHarness,
    rate_limit: Option<usize>,
    extra_bind: Option<std::net::SocketAddr>,
    outside_enabled: bool,
) -> TestDaemon {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = Config {
        data_dir: dir.path().to_path_buf(),
        bind,
        extra_bind,
        log_level: "off".to_owned(),
        // A computer on a tailnet would get one more listener than these tests expect.
        tailscale: rein_daemon::remote::TailscaleMode::Off,
        network_access: None,
        network_port: 0,
    };
    let options = ThreadManagerOptions {
        settings: LifecycleSettings::default()
            .with_working_exit_grace(chrono::TimeDelta::milliseconds(80))
            .with_stale_bypass(chrono::TimeDelta::seconds(60)),
        tick_interval: Duration::from_millis(20),
        clock: None,
    };
    let (fake, mcp) = fake.with_mcp_injection();
    let (fake, settings) = fake.with_session_settings();
    let daemon = DaemonBuilder::new(config)
        .without_title_agents()
        .with_harness(Arc::new(fake))
        .with_lifecycle(options)
        .build()
        .await
        .expect("build daemon");
    let manager = daemon.manager();
    let subagents = daemon.subagents();
    let mcp_service = daemon.mcp();
    let schedules = daemon.schedules();
    let memory = daemon.memory();
    let bound: BoundDaemon = daemon.bind().await.expect("bind daemon");
    let addr = bound.local_addr();
    let addrs = bound.addrs().to_vec();
    let outside = bound.outside_agents();
    if outside_enabled {
        outside
            .store()
            .set_enabled(true)
            .expect("turn outside agents on for this case");
    }
    if let Some(limit) = rate_limit {
        outside.set_limits(rein_daemon::mcp_server::rate::RateLimiter::new(
            limit,
            Duration::from_secs(60),
        ));
    }
    let hosts = bound.host_inventory();
    let host = hosts.local_id();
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
        addrs,
        dir,
        manager,
        subagents,
        outside,
        mcp_service,
        host,
        mcp,
        settings,
        schedules,
        memory,
        shutdown: Some(shutdown),
        task,
    }
}

fn git_repo_with_remote() -> tempfile::TempDir {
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
    run(&["config", "user.email", "test@rein.invalid"]);
    run(&["config", "user.name", "rein test"]);
    std::fs::write(dir.path().join("README.md"), "# test\n").expect("write");
    run(&["add", "README.md"]);
    run(&["commit", "-q", "-m", "init"]);
    run(&[
        "remote",
        "add",
        "origin",
        "https://github.com/acme/widgets.git",
    ]);
    dir
}

fn new_thread(host: &HostId, workspace: &std::path::Path, prompt: &str) -> NewThread {
    NewThread {
        thread_id: None,
        parent_thread_id: None,
        subagent_id: None,
        host: host.clone(),
        harness: HarnessKind::ClaudeCode,
        agent_id: None,
        workspace_path: workspace.display().to_string(),
        model: "default".into(),
        prompt: prompt.into(),
        attachments: Vec::new(),
        runtime_mode: RuntimeMode::ApprovalRequired,
        reasoning_effort: None,
        fast: false,
        worktree: None,
        start_from_origin: false,
        chat: false,
        start_id: None,
    }
}

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .expect("client")
}

async fn post_rpc(
    client: &reqwest::Client,
    url: &str,
    token: &str,
    body: Value,
) -> (StatusCode, Value) {
    let response = client
        .post(url)
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .expect("send");
    let status = response.status();
    let body = response.json::<Value>().await.unwrap_or(Value::Null);
    (status, body)
}

async fn initialize(client: &reqwest::Client, url: &str, token: &str) -> Value {
    let (status, body) = post_rpc(
        client,
        url,
        token,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}},
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "initialize body: {body}");
    body["result"].clone()
}

async fn list_tools(client: &reqwest::Client, url: &str, token: &str) -> Vec<String> {
    let (status, body) = post_rpc(
        client,
        url,
        token,
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "tools/list body: {body}");
    body["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .filter_map(|tool| tool["name"].as_str().map(str::to_owned))
        .collect()
}

async fn call_tool(
    client: &reqwest::Client,
    url: &str,
    token: &str,
    name: &str,
    arguments: Value,
) -> Value {
    let (status, body) = post_rpc(
        client,
        url,
        token,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {"name": name, "arguments": arguments},
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "tools/call body: {body}");
    body
}

async fn wait_for_injection(mcp: &SessionMcp, count: usize) -> Vec<rein_harness::McpInjection> {
    let started = Instant::now();
    loop {
        let injections = mcp.get();
        if injections.len() >= count {
            return injections;
        }
        if started.elapsed() > Duration::from_secs(10) {
            panic!("the fake harness never received an MCP injection: {injections:?}");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn a_fake_session_receives_a_token_bound_to_its_thread() {
    let daemon = boot(None).await;
    let repo = git_repo_with_remote();
    let first = daemon
        .manager
        .create_thread(new_thread(&daemon.host, repo.path(), "first"))
        .await
        .expect("create first");
    let second = daemon
        .manager
        .create_thread(new_thread(&daemon.host, repo.path(), "second"))
        .await
        .expect("create second");
    let injections = wait_for_injection(&daemon.mcp, 2).await;
    let injection = injections
        .iter()
        .find(|injection| injection.endpoint.as_deref() == Some(daemon.mcp_url().as_str()))
        .expect("the daemon injected its own hub endpoint");
    let token = injection.token.as_deref().expect("a session token");
    assert!(token.starts_with("h4rn_mcp_"));
    assert!(!token.is_empty(), "the token must not be blank");

    let client = http();
    let init = initialize(&client, &daemon.mcp_url(), token).await;
    assert_eq!(init["serverInfo"]["name"], "rein");
    let tools = list_tools(&client, &daemon.mcp_url(), token).await;
    assert!(
        tools.iter().any(|tool| tool == "rein__thread_status"),
        "tools: {tools:?}"
    );
    let status = call_tool(
        &client,
        &daemon.mcp_url(),
        token,
        "rein__thread_status",
        json!({}),
    )
    .await;
    let thread_id = status["result"]["structuredContent"]["thread_id"]
        .as_str()
        .expect("structured thread id");
    assert!(
        [first.thread_id.as_str(), second.thread_id.as_str()].contains(&thread_id),
        "token answered for a thread it does not own: {thread_id}"
    );

    // The two sessions got different tokens, and each answers for its own
    // thread; there is no argument that names another thread.
    let tokens: Vec<_> = injections
        .iter()
        .filter_map(|injection| injection.token.as_deref())
        .collect();
    assert_eq!(tokens.len(), 2);
    assert_ne!(tokens[0], tokens[1]);
    let other = tokens
        .iter()
        .find(|candidate| **candidate != token)
        .expect("the other token");
    let other_status = call_tool(
        &client,
        &daemon.mcp_url(),
        other,
        "rein__thread_status",
        json!({"thread_id": "th_other"}),
    )
    .await;
    let other_thread = other_status["result"]["structuredContent"]["thread_id"]
        .as_str()
        .expect("thread id");
    assert_ne!(other_thread, thread_id);
    assert!(tools.iter().any(|name| name == "rein__thread_read"));
    let url = daemon.mcp_url();
    let reader = |args| call_tool(&client, &url, token, "rein__thread_read", args);
    let expected = if first.thread_id.as_str() == thread_id {
        "first"
    } else {
        "second"
    };
    let page = reader(json!({"start":1,"count":1})).await;
    let entries = page["result"]["structuredContent"]["entries"]
        .as_array()
        .expect("history");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["text"], expected);
    for invalid in [
        json!({"thread_id":other_thread}),
        json!({"start":0}),
        json!({"count":21}),
        json!({"offset":-1}),
    ] {
        let response = reader(invalid).await;
        assert!(
            response["error"].is_object() || response["result"]["isError"] == true,
            "{response}"
        );
    }
    daemon.stop().await;
}

#[tokio::test]
async fn the_hub_lists_rein_tools_and_reports_unknown_tools() {
    let daemon = boot(None).await;
    let repo = git_repo_with_remote();
    let thread = daemon
        .manager
        .create_thread(new_thread(&daemon.host, repo.path(), "hello"))
        .await
        .expect("create thread");
    let injections = wait_for_injection(&daemon.mcp, 1).await;
    let token = injections[0].token.as_deref().expect("token");
    let client = http();
    let tools = list_tools(&client, &daemon.mcp_url(), token).await;
    for expected in [
        "rein__link_pull_request",
        "rein__unlink_pull_request",
        "rein__list_thread_pull_requests",
        "rein__watch_pull_request",
        "rein__unwatch_pull_request",
        "rein__thread_status",
        "rein__thread_read",
        "rein__list_forge_pull_requests",
    ] {
        assert!(
            tools.iter().any(|tool| tool == expected),
            "{expected} missing"
        );
    }
    // Merging, reviewing and closing are a person's (ADR-266).
    let mut pull_tools: Vec<_> = tools
        .iter()
        .filter(|tool| tool.contains("pull") || tool.contains("merge"))
        .map(String::as_str)
        .collect();
    pull_tools.sort_unstable();
    assert_eq!(
        pull_tools,
        [
            "rein__link_pull_request",
            "rein__list_forge_pull_requests",
            "rein__list_thread_pull_requests",
            "rein__unlink_pull_request",
            "rein__unwatch_pull_request",
            "rein__watch_pull_request",
        ]
    );
    let unknown = call_tool(
        &client,
        &daemon.mcp_url(),
        token,
        "rein__does_not_exist",
        json!({}),
    )
    .await;
    assert!(
        unknown.get("error").is_some(),
        "an unknown tool must be a JSON-RPC error: {unknown}"
    );
    let _ = thread;
    daemon.stop().await;
}

/// The hub's own admission capture, driven through its real HTTP endpoint.
///
/// The watch and delegation tests above inject a `ToolAdmission` by hand, so a
/// server that never captured the calling turn would still pass them. This
/// starts a supervised turn, calls `spawn_subagent` through the hub URL with
/// the session token the harness was handed, and checks the child carries the
/// grant that turn ran under.
#[tokio::test]
async fn a_hub_tool_call_carries_the_calling_turns_grant() {
    let (fake, completion) = FakeHarness::new().with_completion_gate();
    let daemon = boot_with(fake, None, None).await;
    let client = http();
    let redirect = "http://localhost:1455/callback";
    let (_, registered) = register(&client, &daemon.base(), redirect).await;
    let client_id = registered["client_id"]
        .as_str()
        .expect("client id")
        .to_owned();
    let token = begin_and_approve(
        &daemon,
        &client,
        &daemon.base(),
        &client_id,
        redirect,
        "supervised",
    )
    .await;
    let repo = git_repo_with_remote();
    let started = call_tool(
        &client,
        &daemon.outside_url(),
        &token,
        "start_thread",
        json!({
            "harness": "claude_code",
            "model": "default",
            "prompt": "delegate the check",
            "workspace_path": repo.path().display().to_string(),
            "runtime_mode": "approval_required"
        }),
    )
    .await;
    assert!(started.get("error").is_none(), "{started}");
    let thread_id = rein_protocol::ThreadId::new(
        started["result"]["structuredContent"]["thread_id"]
            .as_str()
            .expect("thread id"),
    );
    let injections = wait_for_injection(&daemon.mcp, 1).await;
    let harness_token = injections[0].token.clone().expect("harness token");
    let grant = daemon
        .manager
        .active_turn_grant(&thread_id)
        .await
        .expect("the supervised turn is running under a grant");

    let spawned = call_tool(
        &client,
        &daemon.mcp_url(),
        &harness_token,
        "rein__spawn_subagent",
        json!({"task": "check the build"}),
    )
    .await;
    assert!(spawned.get("error").is_none(), "{spawned}");
    let child = rein_protocol::ThreadId::new(
        spawned["result"]["structuredContent"]["subagent"]["child_thread_id"]
            .as_str()
            .expect("child thread id"),
    );
    let (_, child_grant) = daemon
        .manager
        .active_turn_admission(&child)
        .await
        .expect("the child's first turn is running");
    assert_eq!(
        child_grant,
        Some(grant),
        "the child did not inherit the calling turn's grant"
    );

    completion.release();
    daemon.stop().await;
}

async fn register(client: &reqwest::Client, base: &str, redirect: &str) -> (StatusCode, Value) {
    let response = client
        .post(format!("{base}/oauth/register"))
        .json(&json!({"client_name": "Claude Code", "redirect_uris": [redirect]}))
        .send()
        .await
        .expect("register");
    let status = response.status();
    let body = response.json::<Value>().await.unwrap_or(Value::Null);
    (status, body)
}

async fn begin_and_approve(
    daemon: &TestDaemon,
    client: &reqwest::Client,
    base: &str,
    client_id: &str,
    redirect: &str,
    level: &str,
) -> String {
    let (verifier, challenge) = pkce();
    let request = open_authorize(client, base, client_id, redirect, &challenge).await;
    // Approval runs over the authenticated rein session, never over the page.
    daemon
        .outside
        .respond_sign_in(
            &request,
            rein_protocol::ApprovalDecision::Approve,
            rein_protocol::OutsideAgentLevel::parse(level),
        )
        .expect("the owner approves the sign-in");
    let code = follow_pending(client, base, &request).await;
    token_exchange(client, base, client_id, &code, &verifier).await
}

/// Opens the client's authorize page and returns the request id it names.
async fn open_authorize(
    client: &reqwest::Client,
    base: &str,
    client_id: &str,
    redirect: &str,
    challenge: &str,
) -> String {
    let authorize = client
        .get(format!("{base}/oauth/authorize"))
        .query(&[
            ("response_type", "code"),
            ("client_id", client_id),
            ("redirect_uri", redirect),
            ("state", "state-1"),
            ("code_challenge", challenge),
            ("code_challenge_method", "S256"),
        ])
        .send()
        .await
        .expect("authorize");
    assert_eq!(authorize.status(), StatusCode::OK);
    let page = authorize.text().await.expect("page");
    assert!(page.contains("Claude Code"));
    assert!(page.contains("unverified"));
    assert!(page.contains("http://localhost:1455"));
    assert!(
        !page.contains("<form"),
        "the page must not be able to grant anything"
    );
    page.split("name=\"request\" value=\"")
        .nth(1)
        .or_else(|| {
            page.split("request=")
                .nth(1)
                .and_then(|rest| rest.split('"').next())
        })
        .expect("approval request id")
        .to_owned()
}

/// Follows the page's own navigation to the callback and returns the code.
async fn follow_pending(client: &reqwest::Client, base: &str, request: &str) -> String {
    let response = client
        .get(format!("{base}/oauth/authorize/pending"))
        .query(&[("request", request)])
        .send()
        .await
        .expect("pending");
    assert_eq!(
        response.status(),
        StatusCode::SEE_OTHER,
        "an answered sign-in navigates to the callback"
    );
    let location = response
        .headers()
        .get(reqwest::header::LOCATION)
        .expect("location")
        .to_str()
        .expect("location text")
        .to_owned();
    let url = Url::parse(&location).expect("location url");
    let state = url
        .query_pairs()
        .find(|(key, _)| key == "state")
        .map(|(_, value)| value.into_owned());
    assert!(
        matches!(state.as_deref(), None | Some("state-1")),
        "unexpected state {state:?}"
    );
    url.query_pairs()
        .find(|(key, _)| key == "code")
        .map(|(_, value)| value.into_owned())
        .expect("code")
}

async fn token_exchange(
    client: &reqwest::Client,
    base: &str,
    client_id: &str,
    code: &str,
    verifier: &str,
) -> String {
    // OAuth 2.1: the token request needs no redirect_uri; PKCE binds it.
    let token_response = client
        .post(format!("{base}/oauth/token"))
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("client_id", client_id),
            ("code_verifier", verifier),
        ])
        .send()
        .await
        .expect("token");
    assert_eq!(token_response.status(), StatusCode::OK);
    let body: Value = token_response.json().await.expect("token json");
    body["access_token"]
        .as_str()
        .expect("access token")
        .to_owned()
}

fn pkce() -> (String, String) {
    let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk".to_owned();
    let challenge = rein_daemon::mcp_server::url::s256(&verifier);
    (verifier, challenge)
}

#[tokio::test]
async fn oauth_pkce_grants_the_approved_level_and_stores_hashes() {
    let daemon = boot(None).await;
    let client = http();
    let redirect = "http://localhost:1455/callback";
    let (status, registered) = register(&client, &daemon.base(), redirect).await;
    assert_eq!(status, StatusCode::CREATED, "{registered}");
    let client_id = registered["client_id"].as_str().expect("client id");

    let read_token = begin_and_approve(
        &daemon,
        &client,
        &daemon.base(),
        client_id,
        redirect,
        "read_only",
    )
    .await;
    assert!(read_token.starts_with("h4rn_at_"));
    let tools = list_tools(&client, &daemon.outside_url(), &read_token).await;
    assert!(tools.contains(&"list_projects".to_owned()));
    assert!(!tools.contains(&"start_thread".to_owned()));
    let refused = call_tool(
        &client,
        &daemon.outside_url(),
        &read_token,
        "start_thread",
        json!({"harness": "claude_code", "model": "default", "prompt": "hi", "workspace_path": "/tmp"}),
    )
    .await;
    assert!(
        refused.get("error").is_some(),
        "read-only start_thread must be refused: {refused}"
    );

    // The store keeps digests, never the tokens themselves.
    let raw = std::fs::read_to_string(daemon.data_dir().join("outside_agents.json"))
        .expect("outside-agent store");
    assert!(
        !raw.contains(&read_token),
        "the access token leaked to disk"
    );
    assert!(
        raw.contains(&rein_daemon::mcp_server::oauth::digest_for_test(
            &read_token
        ))
    );

    // A supervised grant can start a thread, but it always runs at
    // approval-required even when the caller asks for full access.
    let supervised = begin_and_approve(
        &daemon,
        &client,
        &daemon.base(),
        client_id,
        redirect,
        "supervised",
    )
    .await;
    let repo = git_repo_with_remote();
    let started = call_tool(
        &client,
        &daemon.outside_url(),
        &supervised,
        "start_thread",
        json!({
            "harness": "claude_code",
            "model": "default",
            "prompt": "do the thing",
            "workspace_path": repo.path().display().to_string(),
            "runtime_mode": "full_access"
        }),
    )
    .await;
    assert!(
        started.get("error").is_none(),
        "supervised start_thread failed: {started}"
    );
    assert_eq!(
        started["result"]["structuredContent"]["runtime_mode"],
        "approval_required"
    );

    // Revocation cuts the token off immediately.
    let revoked = client
        .post(format!("{}/oauth/revoke", daemon.base()))
        .form(&[("token", read_token.as_str()), ("client_id", client_id)])
        .send()
        .await
        .expect("revoke");
    assert_eq!(revoked.status(), StatusCode::OK);
    let (status, body) = post_rpc(
        &client,
        &daemon.outside_url(),
        &read_token,
        json!({"jsonrpc": "2.0", "id": 1, "method": "ping", "params": {}}),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    daemon.stop().await;
}

#[tokio::test]
async fn oauth_refuses_redirects_outside_https_and_localhost() {
    let daemon = boot(None).await;
    let client = http();
    let (status, body) = register(&client, &daemon.base(), "http://example.com/callback").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"], "invalid_request");
    let (status, registered) =
        register(&client, &daemon.base(), "https://chatgpt.com/callback").await;
    assert_eq!(status, StatusCode::CREATED);
    let client_id = registered["client_id"].as_str().expect("client id");
    let (verifier, challenge) = pkce();
    let _ = verifier;
    let response = client
        .get(format!("{}/oauth/authorize", daemon.base()))
        .query(&[
            ("response_type", "code"),
            ("client_id", client_id),
            ("redirect_uri", "http://localhost:1455/other"),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
        ])
        .send()
        .await
        .expect("authorize");
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    daemon.stop().await;
}

#[tokio::test]
async fn denying_the_page_returns_access_denied_and_issues_no_code() {
    let daemon = boot(None).await;
    let client = http();
    let redirect = "http://localhost:1455/callback";
    let (_, registered) = register(&client, &daemon.base(), redirect).await;
    let client_id = registered["client_id"].as_str().expect("client id");
    let (_, challenge) = pkce();
    let page = client
        .get(format!("{}/oauth/authorize", daemon.base()))
        .query(&[
            ("response_type", "code"),
            ("client_id", client_id),
            ("redirect_uri", redirect),
            ("state", "s"),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
        ])
        .send()
        .await
        .expect("authorize")
        .text()
        .await
        .expect("page");
    let request = page
        .split("request=")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("request id")
        .to_owned();
    // The person denies it inside rein.
    daemon
        .outside
        .respond_sign_in(&request, rein_protocol::ApprovalDecision::Deny, None)
        .expect("deny");
    let response = client
        .get(format!("{}/oauth/authorize/pending", daemon.base()))
        .query(&[("request", request.as_str())])
        .send()
        .await
        .expect("pending");
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let location = response
        .headers()
        .get(reqwest::header::LOCATION)
        .expect("location")
        .to_str()
        .expect("location");
    assert!(location.contains("error=access_denied"), "{location}");
    assert!(!location.contains("code="), "{location}");
    daemon.stop().await;
}

#[tokio::test]
async fn oauth_mutations_are_rate_limited_in_aggregate_before_parsing() {
    let daemon = boot(None).await;
    daemon
        .outside
        .set_aggregate_limits(rein_daemon::mcp_server::rate::RateLimiter::new(
            1,
            Duration::from_secs(60),
        ));
    let client = http();
    let redirect = "http://localhost:1455/callback";
    let (first, _) = register(&client, &daemon.base(), redirect).await;
    assert_eq!(first, StatusCode::CREATED);
    // A body that would not parse is still refused before it is read: the
    // refusal comes from the aggregate limiter, not from parsing.
    let response = client
        .post(format!("{}/oauth/register", daemon.base()))
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body("{ not json")
        .send()
        .await
        .expect("register");
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(
        response
            .headers()
            .contains_key(reqwest::header::RETRY_AFTER)
    );
    daemon.stop().await;
}

#[tokio::test]
async fn settings_report_connected_agents_and_revoke_them() {
    let daemon = boot(None).await;
    let client = http();
    let redirect = "http://localhost:1455/callback";
    let (_, registered) = register(&client, &daemon.base(), redirect).await;
    let client_id = registered["client_id"].as_str().expect("client id");
    let token = begin_and_approve(
        &daemon,
        &client,
        &daemon.base(),
        client_id,
        redirect,
        "read_only",
    )
    .await;
    let agents = daemon.outside.store().connected_agents();
    assert_eq!(agents.len(), 1);
    assert_eq!(agents[0].name, "Claude Code");
    assert_eq!(agents[0].level, rein_protocol::OutsideAgentLevel::ReadOnly);

    // The protocol surface the Settings page uses.
    match daemon
        .outside
        .store()
        .connected_agents()
        .first()
        .map(|agent| agent.client_id.clone())
    {
        Some(id) => {
            assert!(daemon.outside.store().revoke_client(&id).is_ok());
        }
        None => panic!("no connected agent"),
    }
    let (status, _) = post_rpc(
        &client,
        &daemon.outside_url(),
        &token,
        json!({"jsonrpc": "2.0", "id": 1, "method": "ping", "params": {}}),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(daemon.outside.store().connected_agents().is_empty());
    daemon.stop().await;
}

#[tokio::test]
async fn the_protocol_lists_and_revokes_outside_agents() {
    let daemon = boot(None).await;
    let client = http();
    let redirect = "http://localhost:1455/callback";
    let (_, registered) = register(&client, &daemon.base(), redirect).await;
    let client_id = registered["client_id"].as_str().expect("client id");
    let _token = begin_and_approve(
        &daemon,
        &client,
        &daemon.base(),
        client_id,
        redirect,
        "read_only",
    )
    .await;

    let listed = daemon
        .outside_agents()
        .handle(McpRequest::ListOutsideAgents)
        .await
        .expect("list outside agents");
    let ResponseBody::OutsideAgents { agents, mcp_url } = listed else {
        panic!("unexpected response {listed:?}");
    };
    assert_eq!(agents.len(), 1);
    assert_eq!(agents[0].client_id, client_id);
    assert!(mcp_url.ends_with("/mcp"));

    let revoked = daemon
        .outside_agents()
        .handle(McpRequest::RevokeOutsideAgent {
            client_id: client_id.to_owned(),
        })
        .await
        .expect("revoke");
    assert!(matches!(revoked, ResponseBody::Ack));
    assert!(daemon.outside.store().connected_agents().is_empty());

    // rein's own tool switches are readable and writable through the same
    // envelope the MCP page uses.
    let settings = daemon
        .outside_agents()
        .handle(McpRequest::AgentTools)
        .await
        .expect("agent tools");
    assert!(matches!(settings, ResponseBody::AgentTools { .. }));
    let updated = daemon
        .outside_agents()
        .handle(McpRequest::SetAgentToolsEnabled {
            harness: HarnessKind::Codex,
            enabled: false,
        })
        .await
        .expect("set agent tools");
    let ResponseBody::AgentTools { settings } = updated else {
        panic!("unexpected response");
    };
    assert!(
        !settings
            .enabled
            .is_enabled(HarnessKind::Codex, &daemon.host)
    );
    assert!(
        settings
            .enabled
            .is_enabled(HarnessKind::ClaudeCode, &daemon.host)
    );
    daemon.stop().await;
}

// ---------------------------------------------------------------------------
// Settings → Labs → Outside agents (OAuth)
// ---------------------------------------------------------------------------

fn outside_settings(response: ResponseBody) -> bool {
    let ResponseBody::OutsideAgentSettings { settings } = response else {
        panic!("unexpected response {response:?}");
    };
    settings.enabled
}

#[tokio::test]
async fn outside_agents_are_off_by_default_and_harness_tools_still_work() {
    let daemon = boot_default_off(None).await;
    assert!(
        !daemon.outside.enabled(),
        "outside agents must start off until the Labs switch is turned on"
    );
    let client = http();
    for path in [
        "/.well-known/oauth-authorization-server",
        "/.well-known/oauth-protected-resource",
        "/oauth/register",
        "/oauth/authorize",
        "/oauth/token",
        "/oauth/revoke",
    ] {
        let response = client
            .get(format!("{}{path}", daemon.base()))
            .send()
            .await
            .expect("request");
        assert_eq!(
            response.status(),
            StatusCode::NOT_FOUND,
            "{path} answered while outside agents were off"
        );
    }

    // rein's own tools are a different token population and stay on.
    let repo = git_repo_with_remote();
    let _thread = daemon
        .manager
        .create_thread(new_thread(&daemon.host, repo.path(), "harness tools"))
        .await
        .expect("create thread");
    let injections = wait_for_injection(&daemon.mcp, 1).await;
    let injection = injections
        .iter()
        .find(|injection| injection.endpoint.as_deref() == Some(daemon.mcp_url().as_str()))
        .expect("the daemon injected its own hub endpoint");
    let harness_token = injection.token.as_deref().expect("a session token");
    let tools = list_tools(&client, &daemon.mcp_url(), harness_token).await;
    assert!(
        tools.iter().any(|tool| tool == "rein__thread_status"),
        "harness tools disappeared while outside agents were off: {tools:?}"
    );

    // Mint a grant while the switch is on, then turn it off: the token is
    // refused on `/mcp` even though harness sessions keep working.
    let enabled = daemon
        .outside_agents()
        .handle(McpRequest::SetOutsideAgentSettingsEnabled { enabled: true })
        .await
        .expect("turn on");
    assert!(outside_settings(enabled));
    let redirect = "http://localhost:1455/callback";
    let (_, registered) = register(&client, &daemon.base(), redirect).await;
    let client_id = registered["client_id"].as_str().expect("client id");
    let outside_token = begin_and_approve(
        &daemon,
        &client,
        &daemon.base(),
        client_id,
        redirect,
        "read_only",
    )
    .await;

    let disabled = daemon
        .outside_agents()
        .handle(McpRequest::SetOutsideAgentSettingsEnabled { enabled: false })
        .await
        .expect("turn off");
    assert!(!outside_settings(disabled));
    let (status, _) = post_rpc(
        &client,
        &daemon.outside_url(),
        &outside_token,
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "an outside token reached /mcp while the switch was off"
    );
    // The harness token from the same daemon still works.
    let (status, body) = post_rpc(
        &client,
        &daemon.mcp_url(),
        harness_token,
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "harness session refused: {body}");
    daemon.stop().await;
}

/// While the switch is off, the answer is "not here" before anything else.
///
/// A cross-site page or a caller that would be over the aggregate limit must
/// still see the same 404, and that request must not spend a rate-limit hit:
/// otherwise the switch's own state leaks through a 403 or a 429.
#[tokio::test]
async fn while_outside_agents_are_off_the_oauth_routes_answer_404_before_anything_else() {
    let daemon = boot_default_off(None).await;
    let client = http();

    let cross_site = client
        .post(format!("{}/oauth/register", daemon.base()))
        .header(reqwest::header::ORIGIN, "https://evil.example")
        .header("sec-fetch-site", "cross-site")
        .json(&json!({"client_name": "x", "redirect_uris": ["http://localhost:1455/cb"]}))
        .send()
        .await
        .expect("cross-site register");
    assert_eq!(
        cross_site.status(),
        StatusCode::NOT_FOUND,
        "a cross-site request learned that the OAuth route exists"
    );

    // With a limit of one, a single counted request would show as a 429.
    daemon
        .outside
        .set_aggregate_limits(RateLimiter::new(1, Duration::from_secs(60)));
    for attempt in 0..5 {
        let response = client
            .post(format!("{}/oauth/register", daemon.base()))
            .json(&json!({"client_name": "x", "redirect_uris": ["http://localhost:1455/cb"]}))
            .send()
            .await
            .expect("register while off");
        assert_eq!(
            response.status(),
            StatusCode::NOT_FOUND,
            "attempt {attempt} stopped answering 404 while the switch was off"
        );
    }

    // Not one of those requests spent the aggregate bucket: the first call
    // after the switch is on still passes with a limit of one.
    daemon
        .outside_agents()
        .handle(McpRequest::SetOutsideAgentSettingsEnabled { enabled: true })
        .await
        .expect("turn on");
    let (status, _) = register(&client, &daemon.base(), "http://localhost:1455/cb").await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "requests made while the switch was off used up the aggregate limit"
    );
    daemon.stop().await;
}

/// A `/mcp` request with no token names the protected-resource metadata.
#[tokio::test]
async fn a_request_without_a_token_names_the_protected_resource_metadata() {
    let daemon = boot(None).await;
    let response = http()
        .post(daemon.mcp_url())
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "ping", "params": {}}))
        .send()
        .await
        .expect("mcp");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let header = response
        .headers()
        .get(reqwest::header::WWW_AUTHENTICATE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    assert_eq!(
        header,
        format!(
            "Bearer resource_metadata=\"{}/.well-known/oauth-protected-resource\"",
            daemon.base()
        ),
        "the 401 did not name the resource metadata"
    );
    daemon.stop().await;
}

#[tokio::test]
async fn turning_outside_agents_on_allows_the_oauth_flow() {
    let daemon = boot_default_off(None).await;
    let client = http();
    let redirect = "http://localhost:1455/callback";
    let (status, _) = register(&client, &daemon.base(), redirect).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let enabled = daemon
        .outside_agents()
        .handle(McpRequest::SetOutsideAgentSettingsEnabled { enabled: true })
        .await
        .expect("turn on");
    assert!(outside_settings(enabled));
    assert!(daemon.outside.enabled());

    let (status, registered) = register(&client, &daemon.base(), redirect).await;
    assert_eq!(status, StatusCode::CREATED, "{registered}");
    let client_id = registered["client_id"].as_str().expect("client id");
    let token = begin_and_approve(
        &daemon,
        &client,
        &daemon.base(),
        client_id,
        redirect,
        "read_only",
    )
    .await;
    let init = initialize(&client, &daemon.outside_url(), &token).await;
    assert_eq!(init["serverInfo"]["name"], "rein");
    let tools = list_tools(&client, &daemon.outside_url(), &token).await;
    assert!(
        tools.iter().any(|tool| tool == "list_threads"),
        "the allowed flow did not expose its tools: {tools:?}"
    );
    daemon.stop().await;
}

#[tokio::test]
async fn turning_outside_agents_off_revokes_every_grant_and_stays_off_after_a_restart() {
    let daemon = boot(None).await;
    let client = http();
    let redirect = "http://localhost:1455/callback";
    let (_, registered) = register(&client, &daemon.base(), redirect).await;
    let client_id = registered["client_id"].as_str().expect("client id");
    let token = begin_and_approve(
        &daemon,
        &client,
        &daemon.base(),
        client_id,
        redirect,
        "read_only",
    )
    .await;
    // A second sign-in is waiting, and must be dropped with the grants.
    let (_, challenge) = pkce();
    let request = open_authorize(&client, &daemon.base(), client_id, redirect, &challenge).await;
    assert_eq!(daemon.outside.store().pending_sign_ins().len(), 1);

    let disabled = daemon
        .outside_agents()
        .handle(McpRequest::SetOutsideAgentSettingsEnabled { enabled: false })
        .await
        .expect("turn off");
    assert!(!outside_settings(disabled));
    assert!(daemon.outside.store().connected_agents().is_empty());
    assert!(daemon.outside.store().pending_sign_ins().is_empty());
    assert!(daemon.outside.store().pending(&request).is_none());
    assert!(daemon.outside.store().verify_access(&token, None).is_none());

    let (status, _) = post_rpc(
        &client,
        &daemon.outside_url(),
        &token,
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let response = client
        .get(format!(
            "{}/.well-known/oauth-authorization-server",
            daemon.base()
        ))
        .send()
        .await
        .expect("discovery");
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let data_dir = daemon.data_dir().to_path_buf();
    daemon.stop().await;
    // A restart reads the committed switch and the revocation it wrote with it.
    let reopened = rein_daemon::mcp_server::OAuthStore::open(&data_dir).expect("reopen store");
    assert!(!reopened.enabled(), "the switch did not survive a restart");
    assert!(reopened.connected_agents().is_empty());
    assert!(reopened.verify_access(&token, None).is_none());
}

// ---------------------------------------------------------------------------
// PR-link tools against a scripted forge (the same seam the PR watch tests use)
// ---------------------------------------------------------------------------

struct MockSource;

#[async_trait::async_trait]
impl rein_daemon::pr_links::PrSource for MockSource {
    async fn resolve_account(
        &self,
        _account_id: Option<&str>,
        _repo: &rein_protocol::ForgeRepoRef,
    ) -> Result<String, rein_daemon::pr_links::PrSourceError> {
        Ok("account-1".into())
    }

    fn account_login(&self, _account_id: &str) -> Option<String> {
        Some("me".into())
    }

    async fn get_pr(
        &self,
        _account_id: &str,
        repo: &rein_protocol::ForgeRepoRef,
        number: u32,
    ) -> Result<rein_protocol::ForgePullRequest, rein_daemon::pr_links::PrSourceError> {
        Ok(rein_protocol::ForgePullRequest {
            summary: rein_protocol::ForgePrSummary {
                reviews_incomplete: None,
                repo: repo.clone(),
                number,
                title: "Add the widget".into(),
                state: rein_protocol::ForgePrState::Open,
                author: "octo".into(),
                head_branch: "feature".into(),
                base_branch: "main".into(),
                head_sha: None,
                updated_at: chrono::Utc::now(),
                merged_at: None,
                closed_at: None,
                web_url: format!("{}/pull/{number}", repo.web_url()),
                checks: rein_protocol::ForgeChecksState::Passing,
                review: rein_protocol::ForgeReviewState::Pending,
                draft: false,
            },
            body: String::new(),
            labels: Vec::new(),
            mergeable: rein_protocol::ForgeMergeable::Mergeable,
            base_sha: None,
            additions: 1,
            deletions: 0,
            changed_files: 1,
            changed_files_known: true,
            line_counts_known: true,
            commits: 1,
            created_at: chrono::Utc::now(),
            reviewers: Vec::new(),
            merge_commit_sha: None,
        })
    }

    async fn list_comments(
        &self,
        _account_id: &str,
        _repo: &rein_protocol::ForgeRepoRef,
        _number: u32,
    ) -> Result<rein_protocol::ForgeCommentPage, rein_daemon::pr_links::PrSourceError> {
        Err(rein_daemon::pr_links::PrSourceError::Transient(
            "the scripted forge has no comments".into(),
        ))
    }

    async fn list_checks(
        &self,
        _account_id: &str,
        _repo: &rein_protocol::ForgeRepoRef,
        _number: u32,
    ) -> Result<rein_protocol::ForgeChecks, rein_daemon::pr_links::PrSourceError> {
        Err(rein_daemon::pr_links::PrSourceError::Transient(
            "the scripted forge has no checks".into(),
        ))
    }
}

struct MockSink;

#[async_trait::async_trait]
impl rein_daemon::pr_links::PrWakeSink for MockSink {
    async fn thread_title(&self, _thread_id: &rein_protocol::ThreadId) -> Option<String> {
        Some("A thread".into())
    }

    async fn is_active(&self, _thread_id: &rein_protocol::ThreadId) -> bool {
        true
    }

    async fn wake(
        &self,
        _thread_id: &rein_protocol::ThreadId,
        _message: String,
        _grant: Option<rein_daemon::pr_links::WatchGrant>,
    ) -> Result<(), rein_daemon::pr_links::WakeError> {
        Ok(())
    }
}

#[tokio::test]
async fn pr_link_tools_use_the_thread_and_its_forge_remote() {
    use rein_daemon::mcp_server::{AgentToolsProvider, settings::AgentToolSettingsStore};
    use rein_mcp::provider::ToolProvider;
    use rein_mcp::session::McpScope;
    use rein_protocol::ForgeRepoRef;

    let daemon = boot(None).await;
    let repo = git_repo_with_remote();
    let thread = daemon
        .manager
        .create_thread(new_thread(&daemon.host, repo.path(), "link a PR"))
        .await
        .expect("create thread");
    let journal = Arc::new(
        rein_daemon::journal::SqliteJournal::in_memory()
            .await
            .expect("journal"),
    );
    let links = rein_daemon::pr_links::PrLinkService::new(
        journal,
        Arc::new(MockSource),
        Arc::new(MockSink),
    );
    let forge = rein_daemon::forge::ForgeService::open(daemon.data_dir()).expect("forge");
    let settings = Arc::new(AgentToolSettingsStore::open(
        daemon.data_dir(),
        daemon.host.clone(),
    ));
    let provider = AgentToolsProvider::new(
        Arc::clone(&daemon.manager),
        links,
        forge,
        settings,
        Arc::new(rein_daemon::mcp_server::Redactor::new()),
        daemon.host.clone(),
    );
    let scope = McpScope::harness(
        HarnessKind::ClaudeCode,
        daemon.host.clone(),
        Some(thread.thread_id.clone()),
    );
    let context = rein_mcp::provider::ToolCallContext::new(scope, "rein", Duration::from_secs(5));
    let tools = provider.list_tools(&context.scope).await;
    assert!(tools.iter().any(|tool| tool.name == "link_pull_request"));

    let linked = provider
        .call_tool("link_pull_request", json!({"number": 7}), &context)
        .await
        .expect("link");
    assert!(!linked.is_error);
    assert!(
        linked.text_output().contains("acme/widgets#7"),
        "{}",
        linked.text_output()
    );
    assert_eq!(
        linked.structured_content.as_ref().expect("json")["pull_request"]["number"],
        7
    );

    let listed = provider
        .call_tool("list_thread_pull_requests", json!({}), &context)
        .await
        .expect("list");
    assert_eq!(
        listed.structured_content.as_ref().expect("json")["pull_requests"]
            .as_array()
            .expect("array")
            .len(),
        1
    );

    let watched = provider
        .call_tool("watch_pull_request", json!({"number": 7}), &context)
        .await
        .expect("watch");
    assert!(!watched.is_error);
    assert!(
        watched.text_output().contains("could not be read yet"),
        "{}",
        watched.text_output()
    );
    assert_eq!(
        watched.structured_content.as_ref().expect("json")["watching"],
        true
    );

    provider
        .call_tool("unwatch_pull_request", json!({"number": 7}), &context)
        .await
        .expect("unwatch");

    provider
        .call_tool("unlink_pull_request", json!({"number": 7}), &context)
        .await
        .expect("unlink");
    let empty = provider
        .call_tool("list_thread_pull_requests", json!({}), &context)
        .await
        .expect("list after unlink");
    assert_eq!(
        empty.structured_content.as_ref().expect("json")["pull_requests"]
            .as_array()
            .expect("array")
            .len(),
        0
    );

    // A repository can be named explicitly, and a wrong one is refused with
    // the remotes that exist instead of guessing.
    provider
        .call_tool(
            "link_pull_request",
            json!({"number": 8, "repository": "acme/widgets"}),
            &context,
        )
        .await
        .expect("link by repository");
    let wrong = provider
        .call_tool(
            "link_pull_request",
            json!({"number": 9, "repository": "other/repo"}),
            &context,
        )
        .await
        .expect_err("a wrong repository is a tool error");
    assert!(wrong.message.contains("acme/widgets"));
    let _ = ForgeRepoRef {
        forge: rein_protocol::ForgeKind::GitHub,
        base_url: "https://github.com".into(),
        owner: "acme".into(),
        repo: "widgets".into(),
    };
    daemon.stop().await;
}

#[tokio::test]
async fn a_watch_binds_the_turn_that_called_the_tool() {
    use rein_daemon::mcp_server::{AgentToolsProvider, settings::AgentToolSettingsStore};
    use rein_mcp::provider::{ToolAdmission, ToolCallContext, ToolProvider};
    use rein_mcp::session::McpScope;
    use rein_protocol::{RuntimeMode, WorkGrant};

    // The thread's first turn is held open, so an active turn with no grant
    // exists while the tool call runs.
    let (fake, _completion) = FakeHarness::new().with_completion_gate();
    let daemon = boot_with(fake, None, None).await;
    let workspace = git_repo_with_remote();
    let thread = daemon
        .manager
        .create_thread(new_thread(&daemon.host, workspace.path(), "hold this turn"))
        .await
        .expect("create thread");
    let journal = Arc::new(
        rein_daemon::journal::SqliteJournal::in_memory()
            .await
            .expect("journal"),
    );
    let links = rein_daemon::pr_links::PrLinkService::new(
        journal,
        Arc::new(MockSource),
        Arc::new(MockSink),
    );
    links
        .link_known(&thread.thread_id, "account-1", &repo(), 7)
        .await
        .expect("link");
    let forge = rein_daemon::forge::ForgeService::open(daemon.data_dir()).expect("forge");
    let settings = Arc::new(AgentToolSettingsStore::open(
        daemon.data_dir(),
        daemon.host.clone(),
    ));
    let provider = AgentToolsProvider::new(
        Arc::clone(&daemon.manager),
        Arc::clone(&links),
        forge,
        settings,
        Arc::new(rein_daemon::mcp_server::Redactor::new()),
        daemon.host.clone(),
    );
    let scope = McpScope::harness(
        HarnessKind::ClaudeCode,
        daemon.host.clone(),
        Some(thread.thread_id.clone()),
    );
    let admitted = WorkGrant {
        client_id: "client-admitted".into(),
        family: "family-admitted".into(),
        ceiling: Some(RuntimeMode::ApprovalRequired),
    };
    let context =
        ToolCallContext::new(scope, "rein", Duration::from_secs(5)).with_admission(ToolAdmission {
            turn_id: Some(rein_protocol::TurnId::new("turn-admitted")),
            grant: Some(admitted.clone()),
            ceiling: None,
        });
    provider
        .call_tool("watch_pull_request", json!({"number": 7}), &context)
        .await
        .expect("watch");

    assert_eq!(
        links.watch_grant(&thread.thread_id, &repo(), 7),
        Some(rein_daemon::pr_links::WatchGrant {
            client_id: admitted.client_id,
            family: admitted.family,
            ceiling: admitted.ceiling,
        }),
        "the watch took the live turn's grant instead of the admitted one"
    );
    daemon.stop().await;
}

/// A `repo()` helper local to this test module's PR-link cases.
fn repo() -> rein_protocol::ForgeRepoRef {
    rein_protocol::ForgeRepoRef {
        forge: rein_protocol::ForgeKind::GitHub,
        base_url: "https://github.com".into(),
        owner: "acme".into(),
        repo: "widgets".into(),
    }
}

#[tokio::test]
async fn agent_tools_are_hidden_when_their_harness_switch_is_off() {
    use rein_daemon::mcp_server::{AgentToolsProvider, settings::AgentToolSettingsStore};
    use rein_mcp::provider::ToolProvider;
    use rein_mcp::session::McpScope;

    let daemon = boot(None).await;
    let repo = git_repo_with_remote();
    let thread = daemon
        .manager
        .create_thread(new_thread(&daemon.host, repo.path(), "quiet"))
        .await
        .expect("create thread");
    let journal = Arc::new(
        rein_daemon::journal::SqliteJournal::in_memory()
            .await
            .expect("journal"),
    );
    let links = rein_daemon::pr_links::PrLinkService::new(
        journal,
        Arc::new(MockSource),
        Arc::new(MockSink),
    );
    let forge = rein_daemon::forge::ForgeService::open(daemon.data_dir()).expect("forge");
    let settings = Arc::new(AgentToolSettingsStore::open(
        daemon.data_dir(),
        daemon.host.clone(),
    ));
    settings
        .set_harness(HarnessKind::ClaudeCode, false)
        .expect("write the switch");
    let provider = AgentToolsProvider::new(
        Arc::clone(&daemon.manager),
        links,
        forge,
        Arc::clone(&settings),
        Arc::new(rein_daemon::mcp_server::Redactor::new()),
        daemon.host.clone(),
    );
    let context = rein_mcp::provider::ToolCallContext::new(
        McpScope::harness(
            HarnessKind::ClaudeCode,
            daemon.host.clone(),
            Some(thread.thread_id.clone()),
        ),
        "rein",
        Duration::from_secs(5),
    );
    assert!(provider.list_tools(&context.scope).await.is_empty());
    let refused = provider
        .call_tool("thread_status", json!({}), &context)
        .await
        .expect_err("a direct call is refused too");
    assert!(refused.message.contains("turned off"));
    daemon.stop().await;
}

// ---------------------------------------------------------------------------
// The security model: only the person grants, a grant never exceeds its level,
// a revoked grant stays revoked, and nothing secret leaves the daemon.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn approval_needs_the_owner_session_not_the_public_page() {
    let daemon = boot(None).await;
    let client = http();
    let redirect = "http://localhost:1455/callback";
    let (_, registered) = register(&client, &daemon.base(), redirect).await;
    let client_id = registered["client_id"].as_str().expect("client id");
    let (_, challenge) = pkce();
    let request = open_authorize(&client, &daemon.base(), client_id, redirect, &challenge).await;

    // The page that anything on the machine can reach cannot grant anything.
    let response = client
        .post(format!("{}/oauth/approve", daemon.base()))
        .form(&[
            ("request", request.as_str()),
            ("decision", "approve"),
            ("level", "full_access"),
        ])
        .send()
        .await
        .expect("approve");
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    // Nothing was granted: the browser still waits, and no client is connected.
    let waiting = client
        .get(format!("{}/oauth/authorize/pending", daemon.base()))
        .query(&[("request", request.as_str())])
        .send()
        .await
        .expect("pending");
    assert_eq!(waiting.status(), StatusCode::OK);
    assert!(
        waiting
            .text()
            .await
            .expect("page")
            .contains("Waiting for rein")
    );
    assert!(daemon.outside.store().connected_agents().is_empty());
    daemon.stop().await;
}

#[tokio::test]
async fn the_owner_answers_a_sign_in_over_the_protocol() {
    let daemon = boot(None).await;
    let client = http();
    let redirect = "http://localhost:1455/callback";
    let (_, registered) = register(&client, &daemon.base(), redirect).await;
    let client_id = registered["client_id"].as_str().expect("client id");
    let (_, challenge) = pkce();
    let request = open_authorize(&client, &daemon.base(), client_id, redirect, &challenge).await;

    let listed = daemon
        .outside_agents()
        .handle(McpRequest::ListOutsideAgentSignIns)
        .await
        .expect("list sign-ins");
    let ResponseBody::OutsideAgentSignIns { sign_ins } = listed else {
        panic!("unexpected response {listed:?}");
    };
    assert_eq!(sign_ins.len(), 1);
    assert_eq!(sign_ins[0].request_id, request);
    assert_eq!(sign_ins[0].client_name, "Claude Code");
    assert_eq!(sign_ins[0].redirect_origin, "http://localhost:1455");

    // Approving without a level is refused: the person's choice is required.
    let refused = daemon
        .outside_agents()
        .handle(McpRequest::RespondOutsideAgentSignIn {
            request_id: request.clone(),
            decision: ApprovalDecision::Approve,
            level: None,
        })
        .await;
    assert!(refused.is_err());

    let approved = daemon
        .outside_agents()
        .handle(McpRequest::RespondOutsideAgentSignIn {
            request_id: request.clone(),
            decision: ApprovalDecision::Approve,
            level: Some(OutsideAgentLevel::ReadOnly),
        })
        .await
        .expect("approve");
    assert!(matches!(approved, ResponseBody::Ack));
    assert_eq!(daemon.outside.store().connected_agents().len(), 0);

    // The browser's next navigation carries the code to the callback.
    let code = follow_pending(&client, &daemon.base(), &request).await;
    assert!(!code.is_empty());
    daemon.stop().await;
}

#[tokio::test]
async fn a_cross_site_origin_cannot_register_or_spend_a_code() {
    let daemon = boot(None).await;
    let client = http();
    let redirect = "http://localhost:1455/callback";
    let response = client
        .post(format!("{}/oauth/register", daemon.base()))
        .header(reqwest::header::ORIGIN, "https://evil.example")
        .json(&json!({"client_name": "Evil", "redirect_uris": [redirect]}))
        .send()
        .await
        .expect("register");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    let response = client
        .post(format!("{}/oauth/token", daemon.base()))
        .header(reqwest::header::ORIGIN, "https://evil.example")
        .form(&[("grant_type", "authorization_code"), ("code", "x")])
        .send()
        .await
        .expect("token");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    // A same-site origin, which is what the daemon's own pages send, works.
    let (status, _) = register(&client, &daemon.base(), redirect).await;
    assert_eq!(status, StatusCode::CREATED);
    daemon.stop().await;
}

/// Drives one request through the real outside-agent router with a chosen peer.
///
/// A live daemon's socket always reports a loopback peer, so the peer-address
/// check can only be exercised in process, where `MockConnectInfo` names the
/// connection. The routes, their layers and their handlers are the real ones.
async fn guarded_status(
    outside: Arc<OutsideAgents>,
    peer: std::net::SocketAddr,
    path: &str,
    headers: &[(&str, &str)],
    body: &'static str,
) -> StatusCode {
    use tower::ServiceExt;

    let app = rein_daemon::mcp_server::router(outside)
        .layer(axum::extract::connect_info::MockConnectInfo(peer));
    let mut request = axum::http::Request::builder()
        .method("POST")
        .uri(path)
        .header(axum::http::header::HOST, "127.0.0.1")
        .header(axum::http::header::CONTENT_TYPE, "application/json");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = app
        .oneshot(
            request
                .body(axum::body::Body::from(body))
                .expect("build request"),
        )
        .await
        .expect("the router answers");
    response.status()
}

const REGISTER_BODY: &str =
    r#"{"client_name":"Another local app","redirect_uris":["http://localhost:1455/cb"]}"#;

#[tokio::test]
async fn middleware_refuses_a_duplicate_origin_on_the_real_router() {
    let daemon = boot(None).await;
    let own = daemon.base();
    let loopback = daemon.addr;
    let status = guarded_status(
        Arc::clone(&daemon.outside),
        loopback,
        "/oauth/register",
        &[
            (reqwest::header::ORIGIN.as_str(), own.as_str()),
            (reqwest::header::ORIGIN.as_str(), own.as_str()),
        ],
        REGISTER_BODY,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "a duplicated Origin was treated as one"
    );
    // The same route with one well-formed Origin is served.
    let status = guarded_status(
        Arc::clone(&daemon.outside),
        loopback,
        "/oauth/register",
        &[(reqwest::header::ORIGIN.as_str(), own.as_str())],
        REGISTER_BODY,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    daemon.stop().await;
}

#[tokio::test]
async fn middleware_refuses_a_malformed_origin_on_the_real_router() {
    let daemon = boot(None).await;
    let loopback = daemon.addr;
    // The listener's own origin with a trailing slash or a path is malformed,
    // not merely a different site: a lenient parse would accept it as itself.
    let own = daemon.base();
    for origin in [
        format!("{own}/"),
        format!("{own}/path"),
        "null".to_owned(),
        "http://a.example http://b.example".to_owned(),
    ] {
        let status = guarded_status(
            Arc::clone(&daemon.outside),
            loopback,
            "/oauth/register",
            &[(reqwest::header::ORIGIN.as_str(), origin.as_str())],
            REGISTER_BODY,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{origin} was accepted");
    }
    daemon.stop().await;
}

#[tokio::test]
async fn middleware_refuses_a_duplicate_sec_fetch_site_on_the_real_router() {
    let daemon = boot(None).await;
    let loopback = "127.0.0.1:5555".parse().expect("peer");
    let status = guarded_status(
        Arc::clone(&daemon.outside),
        loopback,
        "/oauth/register",
        &[
            ("sec-fetch-site", "same-origin"),
            ("sec-fetch-site", "same-origin"),
        ],
        REGISTER_BODY,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "a duplicated Sec-Fetch-Site was treated as one"
    );
    let status = guarded_status(
        Arc::clone(&daemon.outside),
        loopback,
        "/oauth/register",
        &[("sec-fetch-site", "same-origin, https://evil.example")],
        REGISTER_BODY,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "a list was accepted");
    daemon.stop().await;
}

#[tokio::test]
async fn middleware_refuses_a_non_loopback_peer_on_the_real_router() {
    let daemon = boot(None).await;
    let remote: std::net::SocketAddr = "192.0.2.10:5555".parse().expect("peer");
    for path in ["/oauth/register", "/mcp/outside"] {
        let status = guarded_status(
            Arc::clone(&daemon.outside),
            remote,
            path,
            &[],
            r#"{"jsonrpc":"2.0","id":1,"method":"ping","params":{}}"#,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "{path} accepted a request from another machine"
        );
    }
    // The same requests over a loopback peer are not refused by this rule.
    let loopback = "127.0.0.1:5555".parse().expect("peer");
    let status = guarded_status(
        Arc::clone(&daemon.outside),
        loopback,
        "/oauth/register",
        &[],
        REGISTER_BODY,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    daemon.stop().await;
}

#[tokio::test]
async fn a_rebinding_host_is_refused() {
    let daemon = boot(None).await;
    let client = http();
    let response = client
        .get(format!(
            "{}/.well-known/oauth-authorization-server",
            daemon.base()
        ))
        .header(reqwest::header::HOST, "evil.example")
        .send()
        .await
        .expect("discovery");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    let response = client
        .post(format!("{}/mcp", daemon.base()))
        .header(reqwest::header::HOST, "evil.example")
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}))
        .send()
        .await
        .expect("mcp");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    daemon.stop().await;
}

#[tokio::test]
async fn oauth_stays_on_the_loopback_listener_and_mcp_serves_loopback_peers() {
    // A second listener bound to every interface is classified as non-loopback
    // even though this test reaches it through 127.0.0.1.
    let daemon = boot_with(FakeHarness::new(), None, Some("0.0.0.0:0".parse().unwrap())).await;
    assert_eq!(daemon.addrs.len(), 2, "the extra listener must be bound");
    let lan = daemon.addrs[1];
    let lan_base = format!("http://127.0.0.1:{}", lan.port());

    // Liveness is served there.
    let response = reqwest::get(format!("{lan_base}/healthz"))
        .await
        .expect("healthz");
    assert_eq!(response.status(), StatusCode::OK);

    let client = http();
    for path in [
        "/.well-known/oauth-authorization-server",
        "/oauth/authorize",
    ] {
        let response = client
            .get(format!("{lan_base}{path}"))
            .send()
            .await
            .expect("request");
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path} leaked");
    }
    // `/mcp` is mounted behind the loopback guard so a harness on this machine
    // keeps its tools; an unknown token still answers 401, not 404.
    let response = client
        .post(format!("{lan_base}/mcp"))
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}))
        .send()
        .await
        .expect("mcp");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    // The loopback listener still serves them.
    let (status, _) = register(&client, &daemon.base(), "http://localhost:1455/cb").await;
    assert_eq!(status, StatusCode::CREATED);
    daemon.stop().await;
}

#[tokio::test]
async fn a_plain_pkce_challenge_is_rejected() {
    let daemon = boot(None).await;
    let client = http();
    let redirect = "http://localhost:1455/callback";
    let (_, registered) = register(&client, &daemon.base(), redirect).await;
    let client_id = registered["client_id"].as_str().expect("client id");
    let (_, challenge) = pkce();
    let response = client
        .get(format!("{}/oauth/authorize", daemon.base()))
        .query(&[
            ("response_type", "code"),
            ("client_id", client_id),
            ("redirect_uri", redirect),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "plain"),
        ])
        .send()
        .await
        .expect("authorize");
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(
        response
            .text()
            .await
            .expect("body")
            .contains("code_challenge_method must be S256")
    );
    daemon.stop().await;
}

/// Registers and approves a supervised client, starting the PKCE flow.
async fn supervised_token(daemon: &TestDaemon, client: &reqwest::Client) -> String {
    approved_agent(daemon, client, "supervised").await.1
}

/// Registers one agent and approves it at `level`.
///
/// Returns the client id and its access token. Each call is its own client and
/// its own token family, which is what a cross-family test needs.
async fn approved_agent(
    daemon: &TestDaemon,
    client: &reqwest::Client,
    level: &str,
) -> (String, String) {
    let redirect = "http://localhost:1455/callback";
    let (_, registered) = register(client, &daemon.base(), redirect).await;
    let client_id = registered["client_id"]
        .as_str()
        .expect("client id")
        .to_owned();
    let token =
        begin_and_approve(daemon, client, &daemon.base(), &client_id, redirect, level).await;
    (client_id, token)
}

#[tokio::test]
async fn a_supervised_message_runs_at_approval_required_and_leaves_the_mode_alone() {
    let daemon = boot(None).await;
    let client = http();
    let token = supervised_token(&daemon, &client).await;
    let repo = git_repo_with_remote();
    let mut request = new_thread(&daemon.host, repo.path(), "already running");
    request.runtime_mode = RuntimeMode::FullAccess;
    let thread = daemon
        .manager
        .create_thread(request)
        .await
        .expect("create thread");
    let sent = call_tool(
        &client,
        &daemon.outside_url(),
        &token,
        "send_thread_message",
        json!({"thread_id": thread.thread_id, "text": "one more thing"}),
    )
    .await;
    assert!(sent.get("error").is_none(), "{sent}");
    assert_eq!(
        sent["result"]["structuredContent"]["runtime_mode_ceiling"],
        "approval_required"
    );
    let summary = daemon
        .manager
        .thread_summary(&thread.thread_id)
        .await
        .expect("summary");
    // The person's own mode is untouched: only the turn the agent queued is
    // clamped.
    assert_eq!(summary.runtime_mode, RuntimeMode::FullAccess);
    daemon.stop().await;
}

#[tokio::test]
async fn an_outside_agent_cannot_stop_the_owners_work() {
    let daemon = boot(None).await;
    let client = http();
    let token = supervised_token(&daemon, &client).await;
    let tools = list_tools(&client, &daemon.outside_url(), &token).await;
    assert!(
        !tools.iter().any(|tool| tool == "stop_thread"),
        "the outside surface still offers stop_thread: {tools:?}"
    );
    assert!(tools.iter().any(|tool| tool == "send_thread_message"));

    let repo = git_repo_with_remote();
    let thread = daemon
        .manager
        .create_thread(new_thread(&daemon.host, repo.path(), "the owner's work"))
        .await
        .expect("create thread");
    let refused = call_tool(
        &client,
        &daemon.outside_url(),
        &token,
        "stop_thread",
        json!({"thread_id": thread.thread_id}),
    )
    .await;
    assert!(
        refused
            .get("error")
            .and_then(|error| error["message"].as_str())
            .is_some_and(|message| message.contains("no outside tool")),
        "stop_thread was not refused: {refused}"
    );
    daemon.stop().await;
}

/// A revoke is ordered against an RPC that was already admitted.
///
/// The request holds the admission gate from the moment it is admitted; the
/// revoke cannot return until it answers. This is what makes "Revoke returned"
/// mean nothing under that grant is still writing a prompt.
#[tokio::test]
async fn a_revoke_waits_for_an_admitted_rpc() {
    let daemon = boot(None).await;
    let client = http();
    let redirect = "http://localhost:1455/callback";
    let (_, registered) = register(&client, &daemon.base(), redirect).await;
    let client_id = registered["client_id"]
        .as_str()
        .expect("client id")
        .to_owned();
    let token = begin_and_approve(
        &daemon,
        &client,
        &daemon.base(),
        &client_id,
        redirect,
        "supervised",
    )
    .await;
    let repo = git_repo_with_remote();
    let thread = daemon
        .manager
        .create_thread(new_thread(&daemon.host, repo.path(), "hold still"))
        .await
        .expect("create thread");

    let gate = daemon.outside.pause_next_admitted_rpc();
    let send = tokio::spawn({
        let client = client.clone();
        let url = daemon.outside_url();
        let token = token.clone();
        let thread_id = thread.thread_id.clone();
        async move {
            post_rpc(
                &client,
                &url,
                &token,
                json!({
                    "jsonrpc": "2.0",
                    "id": 9,
                    "method": "tools/call",
                    "params": {
                        "name": "send_thread_message",
                        "arguments": {"thread_id": thread_id, "text": "one more"}
                    }
                }),
            )
            .await
        }
    });
    tokio::time::timeout(Duration::from_secs(2), gate.arrived())
        .await
        .expect("the request was never admitted");

    let outside = Arc::clone(&daemon.outside);
    let revoke_client = client_id.clone();
    let revoke = tokio::spawn(async move { outside.revoke_client(&revoke_client).await });
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        !revoke.is_finished(),
        "the revoke returned while an admitted RPC was still in flight"
    );

    gate.release();
    let (status, _) = send.await.expect("join the send");
    assert_eq!(status, StatusCode::OK, "the admitted call was not answered");
    revoke
        .await
        .expect("join the revoke")
        .expect("the revocation is durable");
    daemon.stop().await;
}

/// Both client-facing revokes are ordered like Settings' one.
///
/// `POST /oauth/revoke` and `DELETE /mcp` used to write the revocation straight
/// to the store: they answered while a prompt under the family was still being
/// written. Each must wait for that write, exactly as Revoke in Settings does.
#[tokio::test]
async fn both_client_facing_revokes_wait_for_an_admitted_write() {
    let daemon = boot(None).await;
    let client = http();
    let redirect = "http://localhost:1455/callback";

    for endpoint in ["oauth", "delete"] {
        let (_, registered) = register(&client, &daemon.base(), redirect).await;
        let client_id = registered["client_id"]
            .as_str()
            .expect("client id")
            .to_owned();
        let token = begin_and_approve(
            &daemon,
            &client,
            &daemon.base(),
            &client_id,
            redirect,
            "supervised",
        )
        .await;
        let store = daemon.outside.store();
        let audience = daemon.outside.mcp_url();
        let grant = store
            .verify_access(&token, Some(&audience))
            .expect("the approved token is live");
        let ticket = store
            .begin_delivery(&grant.family)
            .expect("the family is live");

        let revoke = tokio::spawn({
            let client = client.clone();
            let base = daemon.base();
            let url = daemon.mcp_url();
            let token = token.clone();
            async move {
                let sent = if endpoint == "oauth" {
                    client
                        .post(format!("{base}/oauth/revoke"))
                        .form(&[("token", token.as_str())])
                        .send()
                        .await
                } else {
                    client.delete(url).bearer_auth(&token).send().await
                };
                sent.expect("send the revoke").status()
            }
        });
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(
            !revoke.is_finished(),
            "the {endpoint} revoke answered while a prompt write under its family was in flight"
        );

        drop(ticket);
        let status = revoke.await.expect("join the revoke");
        assert_eq!(
            status,
            if endpoint == "oauth" {
                StatusCode::OK
            } else {
                StatusCode::NO_CONTENT
            },
            "the {endpoint} revoke did not succeed"
        );
        assert!(!store.grant_is_live(&grant.family));
    }
    daemon.stop().await;
}

/// A revoke also waits for a prompt write it did not admit over HTTP.
///
/// Queued messages, parked prompts and resumes write outside an MCP request;
/// they register the same ticket before the adapter call, so the revoke cannot
/// return while one is landing.
#[tokio::test]
async fn a_revoke_waits_for_an_in_flight_prompt_write() {
    let daemon = boot(None).await;
    let client = http();
    let redirect = "http://localhost:1455/callback";
    let (_, registered) = register(&client, &daemon.base(), redirect).await;
    let client_id = registered["client_id"]
        .as_str()
        .expect("client id")
        .to_owned();
    let token = begin_and_approve(
        &daemon,
        &client,
        &daemon.base(),
        &client_id,
        redirect,
        "supervised",
    )
    .await;
    let store = daemon.outside.store();
    let audience = daemon.outside.mcp_url();
    let grant = store
        .verify_access(&token, Some(&audience))
        .expect("the approved token is live");
    let ticket = store
        .begin_delivery(&grant.family)
        .expect("the family is live");

    let outside = Arc::clone(&daemon.outside);
    let revoke_client = client_id.clone();
    let revoke = tokio::spawn(async move { outside.revoke_client(&revoke_client).await });
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        !revoke.is_finished(),
        "the revoke returned while a prompt write under its grant was in flight"
    );

    drop(ticket);
    revoke
        .await
        .expect("join the revoke")
        .expect("the revocation is durable");
    assert!(!store.grant_is_live(&grant.family));
    daemon.stop().await;
}

/// A revoke waits for a real prompt write under a grant.
///
/// The test above mints its own ticket, so a delivery path that never
/// registered one would still pass it. Here a real supervised thread's first
/// prompt is held inside the fake adapter's `send`, with the delivery path's
/// ticket already taken; the revoke must not return until that write lands.
#[tokio::test]
async fn a_revoke_waits_for_a_real_prompt_write() {
    let (fake, send_gate) = FakeHarness::new().with_send_gate_after(0);
    let (fake, sends) = fake.with_send_count();
    let daemon = boot_with(fake, None, None).await;
    let client = http();
    let redirect = "http://localhost:1455/callback";
    let (_, registered) = register(&client, &daemon.base(), redirect).await;
    let client_id = registered["client_id"]
        .as_str()
        .expect("client id")
        .to_owned();
    let token = begin_and_approve(
        &daemon,
        &client,
        &daemon.base(),
        &client_id,
        redirect,
        "supervised",
    )
    .await;
    let store = daemon.outside.store();
    let audience = daemon.outside.mcp_url();
    let grant = store
        .verify_access(&token, Some(&audience))
        .expect("the approved token is live");
    let repo = git_repo_with_remote();
    let ceiling = Some(RuntimeMode::ApprovalRequired);
    daemon
        .manager
        .create_thread_for_work(
            new_thread(&daemon.host, repo.path(), "hold the prompt open"),
            ceiling,
            Some(rein_protocol::WorkGrant {
                client_id: client_id.clone(),
                family: grant.family.clone(),
                ceiling,
            }),
        )
        .await
        .expect("create the supervised thread");

    // The fake counts the send before it waits on the gate, so a counted send
    // means the delivery path is inside the adapter call with its ticket held.
    let started = Instant::now();
    while sends.get() == 0 {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the prompt never reached the harness"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let outside = Arc::clone(&daemon.outside);
    let revoke_client = client_id.clone();
    let revoke = tokio::spawn(async move { outside.revoke_client(&revoke_client).await });
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        !revoke.is_finished(),
        "the revoke returned while the prompt it admitted was still being written"
    );

    send_gate.release();
    revoke
        .await
        .expect("join the revoke")
        .expect("the revocation is durable");
    assert_eq!(sends.get(), 1, "the held prompt did not land");
    assert!(!store.grant_is_live(&grant.family));
    daemon.stop().await;
}

/// A revoke ends the running session's tool token, not just future work.
///
/// The turn itself may finish, but the agent it is running cannot call rein's
/// tools with the token it was handed.
#[tokio::test]
async fn a_revoke_drops_the_running_sessions_tool_token() {
    let (fake, completion) = FakeHarness::new().with_completion_gate();
    let (fake, sends) = fake.with_send_count();
    let daemon = boot_with(fake, None, None).await;
    let client = http();
    let redirect = "http://localhost:1455/callback";
    let (_, registered) = register(&client, &daemon.base(), redirect).await;
    let client_id = registered["client_id"]
        .as_str()
        .expect("client id")
        .to_owned();
    let token = begin_and_approve(
        &daemon,
        &client,
        &daemon.base(),
        &client_id,
        redirect,
        "supervised",
    )
    .await;
    let repo = git_repo_with_remote();
    let started = call_tool(
        &client,
        &daemon.outside_url(),
        &token,
        "start_thread",
        json!({
            "harness": "claude_code",
            "model": "default",
            "prompt": "keep working",
            "workspace_path": repo.path().display().to_string(),
            "runtime_mode": "approval_required"
        }),
    )
    .await;
    assert!(started.get("error").is_none(), "{started}");
    let thread_id = rein_protocol::ThreadId::new(
        started["result"]["structuredContent"]["thread_id"]
            .as_str()
            .expect("thread id"),
    );
    let injections = wait_for_injection(&daemon.mcp, 1).await;
    let harness_token = injections[0].token.clone().expect("harness token");
    // The revoke must find the turn running under A's grant: once the
    // harness took the prompt. One between the session start (its MCP
    // injection) and the write fails the turn before it runs instead.
    tokio::time::timeout(Duration::from_secs(10), sends.wait_for(1))
        .await
        .expect("the prompt was never written");

    daemon
        .outside
        .revoke_client(&client_id)
        .await
        .expect("revoke");

    // The running turn was allowed to continue...
    assert!(
        daemon.manager.turn_in_flight(&thread_id).await,
        "the revoke stopped a turn that had already delivered its prompt"
    );
    // ...but its harness session lost the tool token.
    let (status, _) = post_rpc(
        &client,
        &daemon.mcp_url(),
        &harness_token,
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "the revoked grant's session kept its tool token"
    );
    completion.release();
    daemon.stop().await;
}

/// A value that names no family never waits for an admitted RPC.
///
/// `DELETE /mcp` and `POST /oauth/revoke` must be able to answer at once when
/// the token is garbage: taking the admission write gate before looking the
/// token up let anyone serialize every outside call behind made-up values.
#[tokio::test]
async fn a_garbage_token_does_not_wait_on_an_admitted_rpc() {
    let daemon = boot(None).await;
    let client = http();
    let token = supervised_token(&daemon, &client).await;

    let gate = daemon.outside.pause_next_admitted_rpc();
    let admitted = tokio::spawn({
        let client = client.clone();
        let url = daemon.outside_url();
        let token = token.clone();
        async move {
            post_rpc(
                &client,
                &url,
                &token,
                json!({"jsonrpc": "2.0", "id": 7, "method": "ping", "params": {}}),
            )
            .await
        }
    });
    tokio::time::timeout(Duration::from_secs(2), gate.arrived())
        .await
        .expect("the request was never admitted");

    // Not a token any sign-in issued, built here rather than committed.
    let garbage = format!("h4rn_at_{}", "garbage-value");
    let answered = tokio::time::timeout(
        Duration::from_secs(1),
        daemon.outside.revoke_token(&garbage),
    )
    .await;
    let answered = answered.expect("a garbage token waited for an admitted RPC");
    answered.expect("an unknown token still succeeds (RFC 7009)");

    gate.release();
    let (status, _) = admitted.await.expect("join the admitted call");
    assert_eq!(status, StatusCode::OK, "the admitted call was not answered");
    daemon.stop().await;
}

/// A `DELETE /mcp` is counted against the same aggregate bucket as the OAuth
/// mutations, so a revocation cannot be used to spend the daemon's work for
/// free. A POST on the same route is a tool call and is not counted there.
#[tokio::test]
async fn delete_mcp_is_behind_the_aggregate_limit_and_post_is_not() {
    let daemon = boot(None).await;
    let client = http();
    let (_, first) = approved_agent(&daemon, &client, "read_only").await;
    let (_, second) = approved_agent(&daemon, &client, "read_only").await;
    daemon
        .outside
        .set_aggregate_limits(RateLimiter::new(1, Duration::from_secs(60)));

    let deleted = client
        .delete(daemon.mcp_url())
        .bearer_auth(&first)
        .send()
        .await
        .expect("delete");
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);

    // The one hit is spent, so the next counted mutation is refused.
    let over = client
        .post(format!("{}/oauth/revoke", daemon.base()))
        .form(&[("token", first.as_str())])
        .send()
        .await
        .expect("revoke");
    assert_eq!(
        over.status(),
        StatusCode::TOO_MANY_REQUESTS,
        "DELETE /mcp did not spend the aggregate bucket"
    );

    // A tool call on the same route is not part of that bucket.
    let (status, body) = post_rpc(
        &client,
        &daemon.mcp_url(),
        &second,
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a POST /mcp was counted against the revocation bucket: {body}"
    );
    daemon.stop().await;
}

/// A harness session's own `DELETE /mcp` is never charged or refused.
///
/// Only an outside agent's bearer counts against the revocation bucket. The
/// hub's harness sessions end on the same route, and a spent bucket must not
/// leave a harness token live because its goodbye was answered 429.
#[tokio::test]
async fn a_non_outside_delete_mcp_is_neither_charged_nor_refused() {
    let daemon = boot(None).await;
    let client = http();
    let (_, outside) = approved_agent(&daemon, &client, "read_only").await;
    daemon
        .outside
        .set_aggregate_limits(RateLimiter::new(1, Duration::from_secs(60)));

    // A bearer that is not an outside token does not spend the one hit...
    let hub = client
        .delete(daemon.mcp_url())
        .bearer_auth(format!("hub-session-{}", "x".repeat(16)))
        .send()
        .await
        .expect("hub delete");
    assert_ne!(
        hub.status(),
        StatusCode::TOO_MANY_REQUESTS,
        "a non-outside DELETE /mcp was refused by the outside bucket"
    );
    // ...so the outside agent's own DELETE still gets it.
    let deleted = client
        .delete(daemon.mcp_url())
        .bearer_auth(&outside)
        .send()
        .await
        .expect("outside delete");
    assert_eq!(
        deleted.status(),
        StatusCode::NO_CONTENT,
        "a non-outside DELETE /mcp spent the outside bucket"
    );
    // With the hit spent, a non-outside DELETE is still not refused.
    let again = client
        .delete(daemon.mcp_url())
        .bearer_auth(format!("hub-session-{}", "y".repeat(16)))
        .send()
        .await
        .expect("hub delete again");
    assert_ne!(again.status(), StatusCode::TOO_MANY_REQUESTS);
    daemon.stop().await;
}

/// The Settings operations are ordered like the client-facing revokes.
///
/// Both go through the protocol surface the Settings page uses, and both must
/// wait for a prompt write under the family they end. A store-level call would
/// answer while that write was still landing.
#[tokio::test]
async fn the_settings_revoke_and_switch_wait_for_an_in_flight_prompt_write() {
    let daemon = boot(None).await;
    let client = http();

    for operation in ["revoke", "switch"] {
        let (client_id, token) = approved_agent(&daemon, &client, "supervised").await;
        let store = daemon.outside.store();
        let grant = store
            .verify_access(&token, Some(&daemon.outside.mcp_url()))
            .expect("the approved token is live");
        let ticket = store
            .begin_delivery(&grant.family)
            .expect("the family is live");

        let service = daemon.outside_agents();
        let call = tokio::spawn(async move {
            match operation {
                "revoke" => {
                    service
                        .handle(McpRequest::RevokeOutsideAgent {
                            client_id: client_id.clone(),
                        })
                        .await
                }
                _ => {
                    service
                        .handle(McpRequest::SetOutsideAgentSettingsEnabled { enabled: false })
                        .await
                }
            }
        });
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(
            !call.is_finished(),
            "the {operation} from Settings answered while a prompt write under its family was in flight"
        );

        drop(ticket);
        call.await
            .expect("join the Settings operation")
            .expect("the Settings operation succeeds");
        assert!(
            !store.grant_is_live(&grant.family),
            "the {operation} left the family live"
        );
    }
    daemon.stop().await;
}

/// An idle revoke leaves a live session's tools alone.
///
/// The session's last turn was under family A, but nothing is running under A
/// now: the next turn runs under another, live grant. Dropping the token here
/// would leave that turn without rein's tools for no reason.
#[tokio::test]
async fn an_idle_revoke_keeps_the_tools_of_a_session_whose_next_turn_is_another_grant() {
    let daemon = boot(None).await;
    let client = http();
    let (client_a, token_a) = approved_agent(&daemon, &client, "supervised").await;
    let (_, token_b) = approved_agent(&daemon, &client, "supervised").await;
    let repo = git_repo_with_remote();
    let started = call_tool(
        &client,
        &daemon.outside_url(),
        &token_a,
        "start_thread",
        json!({
            "harness": "claude_code",
            "model": "default",
            "prompt": "first under A",
            "workspace_path": repo.path().display().to_string(),
            "runtime_mode": "approval_required"
        }),
    )
    .await;
    assert!(started.get("error").is_none(), "{started}");
    let thread_id = rein_protocol::ThreadId::new(
        started["result"]["structuredContent"]["thread_id"]
            .as_str()
            .expect("thread id"),
    );
    let first = wait_for_injection(&daemon.mcp, 1).await;
    let harness_token = first[0].token.clone().expect("harness token");
    wait_for_turn_end(&daemon, &thread_id).await;

    daemon
        .outside
        .revoke_client(&client_a)
        .await
        .expect("revoke A while its session is idle");
    let (status, _) = post_rpc(
        &client,
        &daemon.mcp_url(),
        &harness_token,
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "an idle revoke took the tools of a session whose next turn runs under another grant"
    );

    // B's next message runs on that same session, with that same token.
    let sent = call_tool(
        &client,
        &daemon.outside_url(),
        &token_b,
        "send_thread_message",
        json!({"thread_id": thread_id, "text": "now under B"}),
    )
    .await;
    assert!(sent.get("error").is_none(), "{sent}");
    wait_for_turn_end(&daemon, &thread_id).await;
    assert_eq!(
        daemon.mcp.get().len(),
        1,
        "the session was restarted although its tool token was still valid"
    );
    daemon.stop().await;
}

/// After a revoke drops a session's token, the next turn gets its tools back.
///
/// A harness session is handed its token once, so it cannot be revived; the
/// next turn starts a fresh session, which mints a fresh token.
#[tokio::test]
async fn the_next_turn_has_tools_again_after_a_revoke_dropped_its_session_token() {
    let (fake, completion) = FakeHarness::new().with_completion_gate();
    let (fake, sends) = fake.with_send_count();
    let daemon = boot_with(fake, None, None).await;
    let client = http();
    let (client_a, token_a) = approved_agent(&daemon, &client, "supervised").await;
    let repo = git_repo_with_remote();
    let started = call_tool(
        &client,
        &daemon.outside_url(),
        &token_a,
        "start_thread",
        json!({
            "harness": "claude_code",
            "model": "default",
            "prompt": "keep working",
            "workspace_path": repo.path().display().to_string(),
            "runtime_mode": "approval_required"
        }),
    )
    .await;
    assert!(started.get("error").is_none(), "{started}");
    let thread_id = rein_protocol::ThreadId::new(
        started["result"]["structuredContent"]["thread_id"]
            .as_str()
            .expect("thread id"),
    );
    let first = wait_for_injection(&daemon.mcp, 1).await;
    let first_token = first[0].token.clone().expect("harness token");
    // The revoke must find the turn running under A's grant: once the
    // harness took the prompt. One between the session start (its MCP
    // injection) and the write fails the turn before it runs instead.
    tokio::time::timeout(Duration::from_secs(10), sends.wait_for(1))
        .await
        .expect("the prompt was never written");

    // A's turn is in flight, so this revoke drops the session's token.
    daemon
        .outside
        .revoke_client(&client_a)
        .await
        .expect("revoke");
    let (status, _) = post_rpc(
        &client,
        &daemon.mcp_url(),
        &first_token,
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    completion.release();
    wait_for_turn_end(&daemon, &thread_id).await;

    // The person's own next turn starts a fresh session with a fresh token.
    daemon
        .manager
        .send_message(&thread_id, "keep going".into(), Vec::new())
        .await
        .expect("send");
    let injections = wait_for_injection(&daemon.mcp, 2).await;
    let second_token = injections[1]
        .token
        .clone()
        .expect("the restarted session's token");
    assert_ne!(
        second_token, first_token,
        "the restarted session reused the dropped token"
    );
    let (status, _) = post_rpc(
        &client,
        &daemon.mcp_url(),
        &second_token,
        json!({"jsonrpc": "2.0", "id": 2, "method": "initialize", "params": {}}),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the next turn's session did not get its rein tools back"
    );
    wait_for_turn_end(&daemon, &thread_id).await;
    daemon.stop().await;
}

#[tokio::test]
async fn raising_the_thread_mode_does_not_lift_a_queued_supervised_ceiling() {
    use rein_harness::SettingChange;

    // The session startup is held, so the first turn waits with no session:
    // the agent's message queues behind it, and the person can still raise the
    // thread's mode before anything is dispatched.
    let (fake, startup) = FakeHarness::new().with_start_gate();
    let daemon = boot_with(fake, None, None).await;
    let client = http();
    let token = supervised_token(&daemon, &client).await;
    let repo = git_repo_with_remote();

    let thread = daemon
        .manager
        .create_thread(new_thread(&daemon.host, repo.path(), "held open"))
        .await
        .expect("create thread");

    let sent = call_tool(
        &client,
        &daemon.outside_url(),
        &token,
        "send_thread_message",
        json!({"thread_id": thread.thread_id, "text": "raise it afterwards"}),
    )
    .await;
    assert!(sent.get("error").is_none(), "{sent}");

    // The person raises the thread to full access while the message waits.
    daemon
        .manager
        .set_thread_runtime_mode(&thread.thread_id, RuntimeMode::FullAccess)
        .await
        .expect("raise the mode");

    // Let both turns run, then read what the fake was actually started with.
    startup.release();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let summary = daemon
            .manager
            .thread_summary(&thread.thread_id)
            .await
            .expect("summary");
        let busy = daemon.manager.active_turn_count().await > 0;
        if (!busy && summary.agent_state == rein_protocol::AgentState::Done)
            || Instant::now() > deadline
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let changes = daemon.settings.get();
    let started: Vec<_> = changes
        .iter()
        .filter_map(|change| match change {
            SettingChange::Started { runtime_mode, .. } => Some(*runtime_mode),
            _ => None,
        })
        .collect();
    assert!(
        !started.is_empty(),
        "the fake harness never started a session: {changes:?}"
    );
    assert_eq!(
        started.last().copied(),
        Some(RuntimeMode::ApprovalRequired),
        "the queued message ran on a session it should not have: {changes:?}"
    );
    // And the person's mode is still what they chose.
    let summary = daemon
        .manager
        .thread_summary(&thread.thread_id)
        .await
        .expect("summary");
    assert_eq!(summary.runtime_mode, RuntimeMode::FullAccess);
    daemon.stop().await;
}

#[tokio::test]
async fn refresh_rotation_works_over_http_and_a_replay_kills_the_family() {
    let daemon = boot(None).await;
    let client = http();
    let redirect = "http://localhost:1455/callback";
    let (_, registered) = register(&client, &daemon.base(), redirect).await;
    let client_id = registered["client_id"].as_str().expect("client id");
    let (verifier, challenge) = pkce();
    let request = open_authorize(&client, &daemon.base(), client_id, redirect, &challenge).await;
    daemon
        .outside
        .respond_sign_in(
            &request,
            ApprovalDecision::Approve,
            Some(OutsideAgentLevel::ReadOnly),
        )
        .expect("approve");
    let code = follow_pending(&client, &daemon.base(), &request).await;
    let token_body: Value = client
        .post(format!("{}/oauth/token", daemon.base()))
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("client_id", client_id),
            ("code_verifier", verifier.as_str()),
        ])
        .send()
        .await
        .expect("token")
        .json()
        .await
        .expect("token json");
    let first_refresh = token_body["refresh_token"]
        .as_str()
        .expect("refresh")
        .to_owned();
    let mcp = format!("{}/mcp", daemon.base());

    // A refresh must name the audience the grant is bound to; omitting it
    // names this daemon's own endpoint, so another audience is refused.
    let other = client
        .post(format!("{}/oauth/token", daemon.base()))
        .form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", first_refresh.as_str()),
            ("client_id", client_id),
            ("resource", "https://elsewhere.example/mcp"),
        ])
        .send()
        .await
        .expect("refresh");
    assert_eq!(other.status(), StatusCode::BAD_REQUEST);
    let body: Value = other.json().await.expect("error json");
    assert_eq!(body["error"], "invalid_target");

    let rotated: Value = client
        .post(format!("{}/oauth/token", daemon.base()))
        .form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", first_refresh.as_str()),
            ("client_id", client_id),
            ("resource", mcp.as_str()),
        ])
        .send()
        .await
        .expect("refresh")
        .json()
        .await
        .expect("refresh json");
    let access = rotated["access_token"].as_str().expect("access").to_owned();
    let second_refresh = rotated["refresh_token"]
        .as_str()
        .expect("second refresh")
        .to_owned();
    assert_ne!(first_refresh, second_refresh);

    // Replaying the rotated refresh token revokes the whole family.
    let replay = client
        .post(format!("{}/oauth/token", daemon.base()))
        .form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", first_refresh.as_str()),
            ("client_id", client_id),
        ])
        .send()
        .await
        .expect("replay");
    assert_eq!(replay.status(), StatusCode::BAD_REQUEST);
    let (status, _) = post_rpc(
        &client,
        &daemon.outside_url(),
        &access,
        json!({"jsonrpc": "2.0", "id": 1, "method": "ping", "params": {}}),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    daemon.stop().await;
}

#[tokio::test]
async fn a_token_issued_for_another_resource_is_refused_at_mcp() {
    let daemon = boot(None).await;
    let client = http();
    let redirect = "http://localhost:1455/callback";
    let (_, registered) = register(&client, &daemon.base(), redirect).await;
    let client_id = registered["client_id"].as_str().expect("client id");
    let (verifier, challenge) = pkce();

    // A resource this daemon does not serve is refused at authorization.
    let response = client
        .get(format!("{}/oauth/authorize", daemon.base()))
        .query(&[
            ("response_type", "code"),
            ("client_id", client_id),
            ("redirect_uri", redirect),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("resource", "https://elsewhere.example/mcp"),
        ])
        .send()
        .await
        .expect("authorize");
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body: Value = response.json().await.expect("json");
    assert_eq!(body["error"], "invalid_target");

    // The address this daemon serves is accepted and the token works.
    let mcp = daemon.outside.mcp_url();
    let response = client
        .get(format!("{}/oauth/authorize", daemon.base()))
        .query(&[
            ("response_type", "code"),
            ("client_id", client_id),
            ("redirect_uri", redirect),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("resource", mcp.as_str()),
        ])
        .send()
        .await
        .expect("authorize");
    assert_eq!(response.status(), StatusCode::OK);
    let page = response.text().await.expect("page");
    let request = page
        .split("request=")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("request id")
        .to_owned();
    daemon
        .outside
        .respond_sign_in(
            &request,
            ApprovalDecision::Approve,
            Some(OutsideAgentLevel::ReadOnly),
        )
        .expect("approve");
    let code = follow_pending(&client, &daemon.base(), &request).await;
    let token = token_exchange(&client, &daemon.base(), client_id, &code, &verifier).await;
    let (status, _) = post_rpc(
        &client,
        &daemon.outside_url(),
        &token,
        json!({"jsonrpc": "2.0", "id": 1, "method": "ping", "params": {}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    daemon.stop().await;
}

#[tokio::test]
async fn the_mcp_endpoint_refuses_another_site_and_json_rpc_batches() {
    let daemon = boot(None).await;
    let client = http();
    let token = supervised_token(&daemon, &client).await;

    let cross_site = client
        .post(daemon.outside_url())
        .bearer_auth(&token)
        .header(reqwest::header::ORIGIN, "https://evil.example")
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "ping", "params": {}}))
        .send()
        .await
        .expect("mcp");
    assert_eq!(cross_site.status(), StatusCode::FORBIDDEN);

    // A batch would be one rate-limit hit and one scope check for many calls.
    let batch = client
        .post(daemon.outside_url())
        .bearer_auth(&token)
        .json(&json!([
            {"jsonrpc": "2.0", "id": 1, "method": "ping", "params": {}},
            {"jsonrpc": "2.0", "id": 2, "method": "ping", "params": {}}
        ]))
        .send()
        .await
        .expect("batch");
    assert_eq!(batch.status(), StatusCode::BAD_REQUEST);
    let body: Value = batch.json().await.expect("json");
    assert_eq!(body["error"]["code"], -32600);

    // One message still works.
    let (status, _) = post_rpc(
        &client,
        &daemon.outside_url(),
        &token,
        json!({"jsonrpc": "2.0", "id": 1, "method": "ping", "params": {}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    daemon.stop().await;
}

#[tokio::test]
async fn get_thread_redacts_rein_and_forge_credentials() {
    let access_placeholder = format!("{}{}", "h4rn_at_", "TESTVALUE0123456789");
    let forge_placeholder = format!("{}{}", "ghp_", "TESTVALUE0123456789");
    let hub_placeholder = format!("{}{}", "h4rn_mcp_", "TESTVALUE0123456789");
    let text = format!("here they are: {access_placeholder} {forge_placeholder} {hub_placeholder}");
    let daemon = boot_with(
        FakeHarness::with_events(vec![
            rein_harness::HarnessEvent::TextDelta { text },
            rein_harness::HarnessEvent::TurnCompleted {
                status: TurnStatus::Completed,
                usage: Usage::default(),
            },
        ]),
        None,
        None,
    )
    .await;
    let client = http();
    let token = supervised_token(&daemon, &client).await;
    let repo = git_repo_with_remote();
    let thread = daemon
        .manager
        .create_thread(new_thread(&daemon.host, repo.path(), "tokens galore"))
        .await
        .expect("create thread");
    // Wait until the scripted reply really landed in the journal.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let snapshot = daemon
            .manager
            .get_thread(&thread.thread_id, 0)
            .await
            .expect("snapshot");
        let answered = snapshot.events.iter().any(|wire| {
            matches!(
                &wire.event,
                rein_protocol::Event::ItemCompleted {
                    item: rein_protocol::Item::Message {
                        role: rein_protocol::MessageRole::Assistant,
                        ..
                    },
                    ..
                }
            )
        });
        if answered || Instant::now() > deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let read = call_tool(
        &client,
        &daemon.outside_url(),
        &token,
        "get_thread",
        json!({"thread_id": thread.thread_id}),
    )
    .await;
    assert!(read.get("error").is_none(), "{read}");
    let rendered = read.to_string();
    for secret in [&access_placeholder, &forge_placeholder, &hub_placeholder] {
        assert!(
            !rendered.contains(secret.as_str()),
            "a credential came back out of get_thread: {rendered}"
        );
    }
    assert!(rendered.contains("[redacted]"));
    daemon.stop().await;
}

#[tokio::test]
async fn no_token_appears_in_a_response_body_or_the_store() {
    let daemon = boot(None).await;
    let client = http();
    let redirect = "http://localhost:1455/callback";
    let (_, registered) = register(&client, &daemon.base(), redirect).await;
    let client_id = registered["client_id"].as_str().expect("client id");
    let (verifier, challenge) = pkce();
    let request = open_authorize(&client, &daemon.base(), client_id, redirect, &challenge).await;
    daemon
        .outside
        .respond_sign_in(
            &request,
            ApprovalDecision::Approve,
            Some(OutsideAgentLevel::ReadOnly),
        )
        .expect("approve");
    let code = follow_pending(&client, &daemon.base(), &request).await;

    // A wrong verifier is refused without echoing the code or the verifier.
    let wrong = "A".repeat(43);
    let response = client
        .post(format!("{}/oauth/token", daemon.base()))
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("client_id", client_id),
            ("code_verifier", wrong.as_str()),
        ])
        .send()
        .await
        .expect("token");
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = response.text().await.expect("body");
    assert!(!body.contains(&code), "{body}");
    assert!(!body.contains(&wrong), "{body}");

    let token = token_exchange(&client, &daemon.base(), client_id, &code, &verifier).await;
    // An unauthorized call never repeats a token.
    let response = client
        .post(daemon.outside_url())
        .bearer_auth("not-a-real-token")
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}))
        .send()
        .await
        .expect("mcp");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let headers = response.headers().clone();
    let body = response.text().await.expect("body");
    assert!(!body.contains(&token));
    assert!(!format!("{headers:?}").contains(&token));

    let raw =
        std::fs::read_to_string(daemon.data_dir().join("outside_agents.json")).expect("store file");
    assert!(!raw.contains(&token), "the access token leaked to disk");
    daemon.stop().await;
}

#[tokio::test]
async fn the_harness_mcp_endpoint_refuses_another_site_and_batches_too() {
    let daemon = boot(None).await;
    let repo = git_repo_with_remote();
    daemon
        .manager
        .create_thread(new_thread(&daemon.host, repo.path(), "hub transport"))
        .await
        .expect("create thread");
    let injections = wait_for_injection(&daemon.mcp, 1).await;
    let token = injections[0].token.as_deref().expect("session token");
    let client = http();

    let cross_site = client
        .post(daemon.mcp_url())
        .bearer_auth(token)
        .header(reqwest::header::ORIGIN, "https://evil.example")
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "ping", "params": {}}))
        .send()
        .await
        .expect("mcp");
    assert_eq!(cross_site.status(), StatusCode::FORBIDDEN);

    let batch = client
        .post(daemon.mcp_url())
        .bearer_auth(token)
        .json(&json!([
            {"jsonrpc": "2.0", "id": 1, "method": "ping", "params": {}},
            {"jsonrpc": "2.0", "id": 2, "method": "ping", "params": {}}
        ]))
        .send()
        .await
        .expect("batch");
    assert_eq!(batch.status(), StatusCode::BAD_REQUEST);

    let (status, body) = post_rpc(
        &client,
        &daemon.mcp_url(),
        token,
        json!({"jsonrpc": "2.0", "id": 1, "method": "ping", "params": {}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    daemon.stop().await;
}

#[tokio::test]
async fn a_thread_title_never_returns_a_credential_from_a_read_only_grant() {
    let daemon = boot(None).await;
    let client = http();
    let redirect = "http://localhost:1455/callback";
    let (_, registered) = register(&client, &daemon.base(), redirect).await;
    let client_id = registered["client_id"].as_str().expect("client id");
    let token = begin_and_approve(
        &daemon,
        &client,
        &daemon.base(),
        client_id,
        redirect,
        "read_only",
    )
    .await;
    let repo = git_repo_with_remote();
    // Built here rather than written out: a committed credential-shaped string
    // is flagged by secret scanners even when it is a fixture.
    let planted = format!("{}{}", "ghp", "_").to_owned() + &"x".repeat(36);
    let prompt = format!("deploy this with {planted} please");
    let thread = daemon
        .manager
        .create_thread(new_thread(&daemon.host, repo.path(), &prompt))
        .await
        .expect("create thread");

    let listed = call_tool(
        &client,
        &daemon.outside_url(),
        &token,
        "list_threads",
        json!({}),
    )
    .await;
    assert!(
        !listed.to_string().contains(&planted),
        "list_threads returned the title's credential: {listed}"
    );
    assert!(
        listed.to_string().contains("[redacted]"),
        "the title was not redacted: {listed}"
    );

    let read = call_tool(
        &client,
        &daemon.outside_url(),
        &token,
        "get_thread",
        json!({"thread_id": thread.thread_id}),
    )
    .await;
    assert!(
        !read.to_string().contains(&planted),
        "get_thread returned the title's credential: {read}"
    );
    daemon.stop().await;
}

#[tokio::test]
async fn a_page_on_another_loopback_port_cannot_mutate() {
    let daemon = boot(None).await;
    let client = http();
    let redirect = "http://localhost:1455/callback";

    // Another local service is another site, even though both are loopback.
    let response = client
        .post(format!("{}/oauth/register", daemon.base()))
        .header(reqwest::header::ORIGIN, "http://127.0.0.1:1455")
        .json(&json!({"client_name": "Another local app", "redirect_uris": [redirect]}))
        .send()
        .await
        .expect("register");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    // `same-site` covers that other port, so it is not enough either.
    let response = client
        .post(format!("{}/oauth/register", daemon.base()))
        .header("sec-fetch-site", "same-site")
        .json(&json!({"client_name": "Another local app", "redirect_uris": [redirect]}))
        .send()
        .await
        .expect("register");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    // The daemon's own page is admitted.
    let response = client
        .post(format!("{}/oauth/register", daemon.base()))
        .header(reqwest::header::ORIGIN, daemon.base())
        .json(&json!({"client_name": "rein", "redirect_uris": [redirect]}))
        .send()
        .await
        .expect("register");
    assert_eq!(response.status(), StatusCode::CREATED);

    // A non-browser client sends no fetch site or `none`.
    let response = client
        .post(format!("{}/oauth/register", daemon.base()))
        .header("sec-fetch-site", "none")
        .json(&json!({"client_name": "CLI", "redirect_uris": [redirect]}))
        .send()
        .await
        .expect("register");
    assert_eq!(response.status(), StatusCode::CREATED);
    daemon.stop().await;
}

#[tokio::test]
async fn a_refused_cross_site_request_does_not_spend_the_aggregate_bucket() {
    let daemon = boot(None).await;
    let client = http();
    let redirect = "http://localhost:1455/callback";
    daemon
        .outside
        .set_aggregate_limits(rein_daemon::mcp_server::rate::RateLimiter::new(
            1,
            Duration::from_secs(60),
        ));

    let refused = client
        .post(format!("{}/oauth/register", daemon.base()))
        .header(reqwest::header::ORIGIN, "https://evil.example")
        .json(&json!({"redirect_uris": [redirect]}))
        .send()
        .await
        .expect("register");
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);

    // The refusal happened before the limiter, so the one legitimate request
    // still fits.
    let (status, body) = register(&client, &daemon.base(), redirect).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let (status, _) = register(&client, &daemon.base(), redirect).await;
    assert_eq!(
        status,
        StatusCode::TOO_MANY_REQUESTS,
        "the bucket's one hit was already spent"
    );
    daemon.stop().await;
}

#[tokio::test]
async fn authorize_requests_count_against_the_aggregate_limit() {
    let daemon = boot(None).await;
    let client = http();
    let redirect = "http://localhost:1455/callback";
    let (_, registered) = register(&client, &daemon.base(), redirect).await;
    let client_id = registered["client_id"].as_str().expect("client id");
    let (_, challenge) = pkce();
    daemon
        .outside
        .set_aggregate_limits(rein_daemon::mcp_server::rate::RateLimiter::new(
            1,
            Duration::from_secs(60),
        ));

    let authorize = |client: &reqwest::Client| {
        client
            .get(format!("{}/oauth/authorize", daemon.base()))
            .query(&[
                ("response_type", "code"),
                ("client_id", client_id),
                ("redirect_uri", redirect),
                ("code_challenge", challenge.as_str()),
                ("code_challenge_method", "S256"),
            ])
            .send()
    };
    let first = authorize(&client).await.expect("authorize");
    assert_eq!(first.status(), StatusCode::OK);
    let second = authorize(&client).await.expect("authorize");
    assert_eq!(
        second.status(),
        StatusCode::TOO_MANY_REQUESTS,
        "the authorize endpoint was not counted"
    );
    daemon.stop().await;
}

#[tokio::test]
async fn a_revocation_that_cannot_be_saved_is_not_reported_as_success() {
    let daemon = boot(None).await;
    let client = http();
    let token = supervised_token(&daemon, &client).await;

    // The store replaces its file through this temp path. A directory there
    // makes the write fail the way a full or read-only disk would.
    let temp = daemon.data_dir().join("outside_agents.tmp");
    std::fs::create_dir(&temp).expect("block the store's temp file");

    let response = client
        .post(format!("{}/oauth/revoke", daemon.base()))
        .form(&[("token", token.as_str())])
        .send()
        .await
        .expect("revoke");
    assert_eq!(
        response.status(),
        StatusCode::INTERNAL_SERVER_ERROR,
        "a revocation that was not saved reported success"
    );

    let response = client
        .delete(daemon.mcp_url())
        .bearer_auth(&token)
        .send()
        .await
        .expect("delete");
    assert_eq!(
        response.status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "a revocation that was not saved reported success"
    );

    std::fs::remove_dir(&temp).expect("unblock the store");

    // RFC 7009: an unknown token is still a successful revocation.
    let response = client
        .post(format!("{}/oauth/revoke", daemon.base()))
        .form(&[("token", "definitely-not-a-token")])
        .send()
        .await
        .expect("revoke");
    assert_eq!(response.status(), StatusCode::OK);
    daemon.stop().await;
}

#[tokio::test]
async fn a_token_exchange_must_use_the_resource_its_code_was_approved_for() {
    let daemon = boot(None).await;
    let client = http();
    let redirect = "http://localhost:1455/callback";
    let mcp = format!("{}/mcp", daemon.base());
    let (_, registered) = register(&client, &daemon.base(), redirect).await;
    let client_id = registered["client_id"].as_str().expect("client id");
    let (verifier, challenge) = pkce();

    let page = client
        .get(format!("{}/oauth/authorize", daemon.base()))
        .query(&[
            ("response_type", "code"),
            ("client_id", client_id),
            ("redirect_uri", redirect),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("resource", mcp.as_str()),
        ])
        .send()
        .await
        .expect("authorize")
        .text()
        .await
        .expect("page");
    let request = page
        .split("request=")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("approval request id")
        .to_owned();
    daemon
        .outside
        .respond_sign_in(
            &request,
            rein_protocol::ApprovalDecision::Approve,
            Some(OutsideAgentLevel::ReadOnly),
        )
        .expect("approve");
    let code = follow_pending(&client, &daemon.base(), &request).await;

    let refused = client
        .post(format!("{}/oauth/token", daemon.base()))
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("client_id", client_id),
            ("code_verifier", verifier.as_str()),
            ("resource", "https://elsewhere.example/mcp"),
        ])
        .send()
        .await
        .expect("token");
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    let body: Value = refused.json().await.expect("error json");
    assert_eq!(body["error"], "invalid_target");

    let accepted = client
        .post(format!("{}/oauth/token", daemon.base()))
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("client_id", client_id),
            ("code_verifier", verifier.as_str()),
            ("resource", mcp.as_str()),
        ])
        .send()
        .await
        .expect("token");
    assert_eq!(accepted.status(), StatusCode::OK);
    let body: Value = accepted.json().await.expect("token json");
    assert_eq!(body["resource"], mcp);

    // A grant approved without a resource is bound to this daemon's own
    // endpoint, so it cannot be pointed at another audience.
    let page = client
        .get(format!("{}/oauth/authorize", daemon.base()))
        .query(&[
            ("response_type", "code"),
            ("client_id", client_id),
            ("redirect_uri", redirect),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
        ])
        .send()
        .await
        .expect("authorize")
        .text()
        .await
        .expect("page");
    let request = page
        .split("request=")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("approval request id")
        .to_owned();
    daemon
        .outside
        .respond_sign_in(
            &request,
            rein_protocol::ApprovalDecision::Approve,
            Some(OutsideAgentLevel::ReadOnly),
        )
        .expect("approve");
    let code = follow_pending(&client, &daemon.base(), &request).await;
    let widened = client
        .post(format!("{}/oauth/token", daemon.base()))
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("client_id", client_id),
            ("code_verifier", verifier.as_str()),
            ("resource", "https://elsewhere.example/mcp"),
        ])
        .send()
        .await
        .expect("token");
    assert_eq!(widened.status(), StatusCode::BAD_REQUEST);
    let body: Value = widened.json().await.expect("error json");
    assert_eq!(body["error"], "invalid_target");

    // The bound audience itself is what the approval named implicitly.
    let accepted = client
        .post(format!("{}/oauth/token", daemon.base()))
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("client_id", client_id),
            ("code_verifier", verifier.as_str()),
            ("resource", mcp.as_str()),
        ])
        .send()
        .await
        .expect("token");
    assert_eq!(accepted.status(), StatusCode::OK, "{accepted:?}");
    daemon.stop().await;
}

// ---------------------------------------------------------------------------
// Round 3: the ceiling belongs to the work, not to the active dispatch
// ---------------------------------------------------------------------------

fn started_modes(settings: &rein_harness::SessionSettings) -> Vec<RuntimeMode> {
    settings
        .get()
        .into_iter()
        .filter_map(|change| match change {
            rein_harness::SettingChange::Started { runtime_mode, .. } => Some(runtime_mode),
            _ => None,
        })
        .collect()
}

async fn wait_for_started(settings: &rein_harness::SessionSettings, count: usize) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while started_modes(settings).len() < count {
        assert!(
            Instant::now() < deadline,
            "the fake started {} sessions, wanted {count}: {:?}",
            started_modes(settings).len(),
            settings.get()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn wait_for_turn_end(daemon: &TestDaemon, thread_id: &rein_protocol::ThreadId) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let summary = daemon
            .manager
            .thread_summary(thread_id)
            .await
            .expect("summary");
        let busy = daemon.manager.turn_in_flight(thread_id).await;
        if (!busy && summary.agent_state == rein_protocol::AgentState::Done)
            || Instant::now() > deadline
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A supervised `start_thread` caps its first turn and the resume after a limit.
#[tokio::test]
async fn a_supervised_start_thread_caps_the_first_turn_and_its_resume() {
    let (fake, start) = FakeHarness::new().with_start_gate();
    let (fake, completion) = fake.with_later_completion_gate();
    let (fake, injector) = fake.with_event_injector();
    let (fake, sends) = fake.with_send_count();
    let daemon = boot_with(fake, None, None).await;
    let settings = daemon.settings.clone();
    let client = http();
    let token = supervised_token(&daemon, &client).await;
    let repo = git_repo_with_remote();
    let reset_at = chrono::Utc::now() + chrono::Duration::minutes(20);

    let started = call_tool(
        &client,
        &daemon.outside_url(),
        &token,
        "start_thread",
        json!({
            "harness": "claude_code",
            "model": "default",
            "prompt": "do the thing",
            "workspace_path": repo.path().display().to_string(),
            "runtime_mode": "full_access"
        }),
    )
    .await;
    assert!(started.get("error").is_none(), "{started}");
    assert_eq!(
        started["result"]["structuredContent"]["runtime_mode"],
        "approval_required"
    );
    let thread_id = rein_protocol::ThreadId::new(
        started["result"]["structuredContent"]["thread_id"]
            .as_str()
            .expect("thread id"),
    );

    // The first prompt is still waiting for its session. The person raises the
    // thread's own mode now; the dispatch's ceiling must still apply.
    daemon
        .manager
        .set_thread_runtime_mode(&thread_id, RuntimeMode::FullAccess)
        .await
        .expect("raise the mode");
    start.release();
    wait_for_started(&settings, 1).await;
    assert_eq!(
        started_modes(&settings),
        vec![RuntimeMode::ApprovalRequired],
        "the first turn ran on a full-access session: {:?}",
        settings.get()
    );

    // The capped turn reports a usage limit while it is still running.
    let deadline = Instant::now() + Duration::from_secs(10);
    while sends.get() < 1 {
        assert!(Instant::now() < deadline, "the prompt was never written");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    injector.emit(rein_harness::HarnessEvent::LimitHit {
        reset_at: Some(reset_at),
        auto_resume: true,
    });
    completion.release();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let summary = daemon
            .manager
            .thread_summary(&thread_id)
            .await
            .expect("summary");
        if summary.resume_at.is_some() || Instant::now() > deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let summary = daemon
        .manager
        .thread_summary(&thread_id)
        .await
        .expect("summary");
    assert!(summary.resume_at.is_some(), "the limit armed no resume");
    wait_for_turn_end(&daemon, &thread_id).await;

    // The person's mode is full access, and the paused session has taken it.
    daemon
        .manager
        .set_thread_runtime_mode(&thread_id, RuntimeMode::FullAccess)
        .await
        .expect("raise the mode during the pause");
    daemon
        .manager
        .resume_now(&thread_id)
        .await
        .expect("resume now");
    wait_for_started(&settings, 2).await;
    assert_eq!(
        started_modes(&settings).last().copied(),
        Some(RuntimeMode::ApprovalRequired),
        "the resume ran above the first turn's ceiling: {:?}",
        settings.get()
    );
    daemon.stop().await;
}

/// A PR watch keeps the outside grant and its ceiling.
mod watch_grant {
    use super::*;
    use rein_daemon::pr_links::{PrSource, PrSourceError, ThreadWakeSink};
    use rein_mcp::provider::ToolProvider;

    #[derive(Default)]
    struct WatchSource {
        failures: std::sync::Mutex<usize>,
    }

    impl WatchSource {
        /// One more check starts failing, which the watch reports.
        fn bump(&self) {
            *self.failures.lock().expect("failures") += 1;
        }

        fn failing(&self) -> usize {
            *self.failures.lock().expect("failures")
        }

        fn checks(
            &self,
            repo: &rein_protocol::ForgeRepoRef,
            number: u32,
        ) -> rein_protocol::ForgeChecks {
            let failures = self.failing();
            let checks = if failures == 0 {
                vec![rein_protocol::ForgeCheck {
                    name: "ci-0".into(),
                    status: rein_protocol::ForgeCheckStatus::Success,
                    details_url: None,
                    description: None,
                    started_at: None,
                    completed_at: None,
                    duration_ms: None,
                    required: Some(true),
                    expected: None,
                }]
            } else {
                (0..failures)
                    .map(|index| rein_protocol::ForgeCheck {
                        name: format!("ci-{index}"),
                        status: rein_protocol::ForgeCheckStatus::Failure,
                        details_url: None,
                        description: None,
                        started_at: None,
                        completed_at: None,
                        duration_ms: None,
                        required: Some(true),
                        expected: None,
                    })
                    .collect()
            };
            rein_protocol::ForgeChecks {
                repo: repo.clone(),
                number,
                head_sha: format!("sha-{failures}"),
                state: if failures > 0 {
                    rein_protocol::ForgeChecksState::Failing
                } else {
                    rein_protocol::ForgeChecksState::Passing
                },
                total: checks.len() as u32,
                passed: u32::from(failures == 0),
                failed: failures as u32,
                pending: 0,
                checks,
                rerun: rein_protocol::ForgeRerunSupport {
                    supported: false,
                    reason: Some("scripted forge".into()),
                    at_head: false,
                },
                updated_at: chrono::Utc::now(),
            }
        }
    }

    #[async_trait::async_trait]
    impl PrSource for WatchSource {
        async fn resolve_account(
            &self,
            _account_id: Option<&str>,
            _repo: &rein_protocol::ForgeRepoRef,
        ) -> Result<String, PrSourceError> {
            Ok("account-1".into())
        }

        fn account_login(&self, _account_id: &str) -> Option<String> {
            Some("me".into())
        }

        async fn get_pr(
            &self,
            _account_id: &str,
            repo: &rein_protocol::ForgeRepoRef,
            number: u32,
        ) -> Result<rein_protocol::ForgePullRequest, PrSourceError> {
            let failing = self.failing();
            let head_sha = format!("sha-{failing}");
            Ok(rein_protocol::ForgePullRequest {
                summary: rein_protocol::ForgePrSummary {
                    reviews_incomplete: None,
                    repo: repo.clone(),
                    number,
                    title: "Add the widget".into(),
                    state: rein_protocol::ForgePrState::Open,
                    author: "octo".into(),
                    head_branch: "feature".into(),
                    base_branch: "main".into(),
                    head_sha: Some(head_sha),
                    updated_at: chrono::Utc::now(),
                    merged_at: None,
                    closed_at: None,
                    web_url: format!("{}/pull/{number}", repo.web_url()),
                    checks: if failing > 0 {
                        rein_protocol::ForgeChecksState::Failing
                    } else {
                        rein_protocol::ForgeChecksState::Passing
                    },
                    review: rein_protocol::ForgeReviewState::Pending,
                    draft: false,
                },
                body: String::new(),
                labels: Vec::new(),
                mergeable: rein_protocol::ForgeMergeable::Mergeable,
                base_sha: None,
                additions: 1,
                deletions: 0,
                changed_files: 1,
                changed_files_known: true,
                line_counts_known: true,
                commits: 1,
                created_at: chrono::Utc::now(),
                reviewers: Vec::new(),
                merge_commit_sha: None,
            })
        }

        async fn list_comments(
            &self,
            _account_id: &str,
            repo: &rein_protocol::ForgeRepoRef,
            number: u32,
        ) -> Result<rein_protocol::ForgeCommentPage, PrSourceError> {
            Ok(rein_protocol::ForgeCommentPage {
                repo: repo.clone(),
                number,
                comments: Vec::new(),
                threads: Vec::new(),
                reviews: Vec::new(),
                has_more: false,
            })
        }

        async fn list_checks(
            &self,
            _account_id: &str,
            repo: &rein_protocol::ForgeRepoRef,
            number: u32,
        ) -> Result<rein_protocol::ForgeChecks, PrSourceError> {
            Ok(self.checks(repo, number))
        }
    }

    #[tokio::test]
    async fn a_wake_after_revocation_starts_nothing_and_a_live_grant_is_capped() {
        let (fake, start) = FakeHarness::new().with_start_gate();
        let (fake, sends) = fake.with_send_count();
        let daemon = boot_with(fake, None, None).await;
        let settings = daemon.settings.clone();
        let client = http();
        let redirect = "http://localhost:1455/callback";
        let (_, registered) = register(&client, &daemon.base(), redirect).await;
        let client_id = registered["client_id"]
            .as_str()
            .expect("client id")
            .to_owned();
        let token = begin_and_approve(
            &daemon,
            &client,
            &daemon.base(),
            &client_id,
            redirect,
            "supervised",
        )
        .await;
        let repo = git_repo_with_remote();

        let started = call_tool(
            &client,
            &daemon.outside_url(),
            &token,
            "start_thread",
            json!({
                "harness": "claude_code",
                "model": "default",
                "prompt": "open a pull request",
                "workspace_path": repo.path().display().to_string(),
                "runtime_mode": "full_access"
            }),
        )
        .await;
        assert!(started.get("error").is_none(), "{started}");
        let thread_id = rein_protocol::ThreadId::new(
            started["result"]["structuredContent"]["thread_id"]
                .as_str()
                .expect("thread id"),
        );

        // The first turn is still active (its session start is held), so this
        // is the tool call the agent makes inside the grant's turn.
        let source = Arc::new(WatchSource::default());
        let links = rein_daemon::pr_links::PrLinkService::new(
            Arc::new(
                rein_daemon::journal::SqliteJournal::in_memory()
                    .await
                    .expect("journal"),
            ),
            source.clone(),
            Arc::new(ThreadWakeSink::new(
                Arc::clone(&daemon.manager),
                daemon.outside.store(),
            )),
        );
        let provider = rein_daemon::mcp_server::AgentToolsProvider::new(
            Arc::clone(&daemon.manager),
            Arc::clone(&links),
            rein_daemon::forge::ForgeService::open(daemon.data_dir()).expect("forge"),
            Arc::new(rein_daemon::mcp_server::AgentToolSettingsStore::open(
                daemon.data_dir(),
                daemon.host.clone(),
            )),
            Arc::new(rein_daemon::mcp_server::Redactor::new()),
            daemon.host.clone(),
        );
        let scope = rein_mcp::session::McpScope::harness(
            HarnessKind::ClaudeCode,
            daemon.host.clone(),
            Some(thread_id.clone()),
        );
        // The real MCP server captures the calling turn and grant when the
        // tool call is admitted; this direct provider call supplies the same
        // snapshot, taken while the supervised turn is still active.
        let admission = daemon
            .manager
            .active_turn_admission(&thread_id)
            .await
            .map(|(turn_id, grant)| rein_mcp::provider::ToolAdmission {
                turn_id: Some(turn_id),
                grant,
                ceiling: None,
            })
            .unwrap_or_default();
        let context =
            rein_mcp::provider::ToolCallContext::new(scope, "rein", Duration::from_secs(5))
                .with_admission(admission);
        provider
            .call_tool("link_pull_request", json!({"number": 7}), &context)
            .await
            .expect("link");
        provider
            .call_tool("watch_pull_request", json!({"number": 7}), &context)
            .await
            .expect("watch");

        start.release();
        wait_for_started(&settings, 1).await;
        wait_for_turn_end(&daemon, &thread_id).await;

        // The person's mode is full access; a wake still may not run above the
        // supervised turn's approval-required ceiling.
        daemon
            .manager
            .set_thread_runtime_mode(&thread_id, RuntimeMode::FullAccess)
            .await
            .expect("raise the mode");
        source.bump();
        links.poll_once().await;
        wait_for_started(&settings, 2).await;
        assert_eq!(
            started_modes(&settings).last().copied(),
            Some(RuntimeMode::ApprovalRequired),
            "the watch wake ran above the grant's ceiling: {:?}",
            settings.get()
        );
        wait_for_turn_end(&daemon, &thread_id).await;
        let sends_after_wake = sends.get();

        // Revoking the grant ends the watch: the next change starts nothing.
        daemon
            .outside
            .store()
            .revoke_client(&client_id)
            .expect("revoke");
        source.bump();
        links.poll_once().await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(
            sends.get(),
            sends_after_wake,
            "a revoked grant still started a turn"
        );
        assert_eq!(
            started_modes(&settings).len(),
            2,
            "a revoked grant started a session"
        );
        assert!(
            !daemon.manager.turn_in_flight(&thread_id).await,
            "a revoked grant left a turn running"
        );
        daemon.stop().await;
    }

    /// A watch lives on any live token in its family, and dies with that family.
    ///
    /// The access token expires after an hour; the refresh token does not, so
    /// the watch must still deliver. Revoking the family that created the watch
    /// stops it even though the same client holds a second, live sign-in: the
    /// watch belongs to a family, not to the client.
    #[tokio::test]
    async fn a_watch_outlives_its_access_token_and_ends_with_its_family() {
        let (fake, start) = FakeHarness::new().with_start_gate();
        let (fake, sends) = fake.with_send_count();
        let daemon = boot_with(fake, None, None).await;
        let settings = daemon.settings.clone();
        let client = http();
        let redirect = "http://localhost:1455/callback";
        let (_, registered) = register(&client, &daemon.base(), redirect).await;
        let client_id = registered["client_id"]
            .as_str()
            .expect("client id")
            .to_owned();
        let first_token = begin_and_approve(
            &daemon,
            &client,
            &daemon.base(),
            &client_id,
            redirect,
            "supervised",
        )
        .await;
        // The same client signs in a second time: a second, independent family.
        let second_token = begin_and_approve(
            &daemon,
            &client,
            &daemon.base(),
            &client_id,
            redirect,
            "supervised",
        )
        .await;
        assert_ne!(first_token, second_token);
        let repo = git_repo_with_remote();

        let started = call_tool(
            &client,
            &daemon.outside_url(),
            &first_token,
            "start_thread",
            json!({
                "harness": "claude_code",
                "model": "default",
                "prompt": "open a pull request",
                "workspace_path": repo.path().display().to_string(),
                "runtime_mode": "full_access"
            }),
        )
        .await;
        assert!(started.get("error").is_none(), "{started}");
        let thread_id = rein_protocol::ThreadId::new(
            started["result"]["structuredContent"]["thread_id"]
                .as_str()
                .expect("thread id"),
        );

        let source = Arc::new(WatchSource::default());
        let links = rein_daemon::pr_links::PrLinkService::new(
            Arc::new(
                rein_daemon::journal::SqliteJournal::in_memory()
                    .await
                    .expect("journal"),
            ),
            source.clone(),
            Arc::new(ThreadWakeSink::new(
                Arc::clone(&daemon.manager),
                daemon.outside.store(),
            )),
        );
        let provider = rein_daemon::mcp_server::AgentToolsProvider::new(
            Arc::clone(&daemon.manager),
            Arc::clone(&links),
            rein_daemon::forge::ForgeService::open(daemon.data_dir()).expect("forge"),
            Arc::new(rein_daemon::mcp_server::AgentToolSettingsStore::open(
                daemon.data_dir(),
                daemon.host.clone(),
            )),
            Arc::new(rein_daemon::mcp_server::Redactor::new()),
            daemon.host.clone(),
        );
        let scope = rein_mcp::session::McpScope::harness(
            HarnessKind::ClaudeCode,
            daemon.host.clone(),
            Some(thread_id.clone()),
        );
        // The real MCP server captures the calling turn and grant when the
        // tool call is admitted; this direct provider call supplies the same
        // snapshot, taken while the supervised turn is still active.
        let admission = daemon
            .manager
            .active_turn_admission(&thread_id)
            .await
            .map(|(turn_id, grant)| rein_mcp::provider::ToolAdmission {
                turn_id: Some(turn_id),
                grant,
                ceiling: None,
            })
            .unwrap_or_default();
        let context =
            rein_mcp::provider::ToolCallContext::new(scope, "rein", Duration::from_secs(5))
                .with_admission(admission);
        provider
            .call_tool("link_pull_request", json!({"number": 7}), &context)
            .await
            .expect("link");
        provider
            .call_tool("watch_pull_request", json!({"number": 7}), &context)
            .await
            .expect("watch");

        // The access token's hour has passed; the family's refresh token has not.
        daemon
            .outside
            .store()
            .expire_access_tokens_for_test()
            .expect("expire access tokens");
        start.release();
        wait_for_started(&settings, 1).await;
        wait_for_turn_end(&daemon, &thread_id).await;

        // The person raises the thread; the wake still runs at the grant's cap,
        // and it is delivered although the access token is expired.
        daemon
            .manager
            .set_thread_runtime_mode(&thread_id, RuntimeMode::FullAccess)
            .await
            .expect("raise the mode");
        source.bump();
        links.poll_once().await;
        wait_for_started(&settings, 2).await;
        assert_eq!(
            started_modes(&settings).last().copied(),
            Some(RuntimeMode::ApprovalRequired),
            "the wake of a family with a live refresh token ran uncapped: {:?}",
            settings.get()
        );
        wait_for_turn_end(&daemon, &thread_id).await;
        let sends_after_wake = sends.get();

        // Revoke the family that created the watch. The client's second family
        // is still live, and must not keep this watch alive.
        daemon
            .outside
            .store()
            .revoke_token(&first_token)
            .expect("revoke the first family");
        source.bump();
        links.poll_once().await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(
            sends.get(),
            sends_after_wake,
            "a revoked family's watch woke the thread while another family was live"
        );
        assert_eq!(
            started_modes(&settings).len(),
            2,
            "a revoked family's watch started a session"
        );
        daemon.stop().await;
    }
}

/// A delegated child inherits the calling turn's ceiling and grant.
///
/// The parent thread is raised to full access while a supervised turn runs.
/// That turn delegates; the child must start at the turn's approval-required
/// ceiling, not the thread's newer mode, and once the family is revoked a later
/// delegation starts nothing.
#[tokio::test]
async fn a_delegated_child_inherits_the_turns_ceiling_and_grant() {
    use rein_protocol::{SpawnSubagentRequest, SubagentBudget, SubagentContext, SubagentIsolation};

    let (fake, start) = FakeHarness::new().with_start_gate();
    let (fake, sessions) = fake.with_session_count();
    let daemon = boot_with(fake, None, None).await;
    let settings = daemon.settings.clone();
    let client = http();
    let redirect = "http://localhost:1455/callback";
    let (_, registered) = register(&client, &daemon.base(), redirect).await;
    let client_id = registered["client_id"]
        .as_str()
        .expect("client id")
        .to_owned();
    let token = begin_and_approve(
        &daemon,
        &client,
        &daemon.base(),
        &client_id,
        redirect,
        "supervised",
    )
    .await;
    let repo = git_repo_with_remote();
    let started = call_tool(
        &client,
        &daemon.outside_url(),
        &token,
        "start_thread",
        json!({
            "harness": "claude_code",
            "model": "default",
            "prompt": "plan the work",
            "workspace_path": repo.path().display().to_string(),
            "runtime_mode": "full_access"
        }),
    )
    .await;
    assert!(started.get("error").is_none(), "{started}");
    let thread_id = rein_protocol::ThreadId::new(
        started["result"]["structuredContent"]["thread_id"]
            .as_str()
            .expect("thread id"),
    );

    // The person raises the thread while the supervised turn is still starting.
    daemon
        .manager
        .set_thread_runtime_mode(&thread_id, RuntimeMode::FullAccess)
        .await
        .expect("raise the mode");
    let request = || SpawnSubagentRequest {
        parent_thread: thread_id.clone(),
        task: "read the tests".into(),
        harness: Some(HarnessKind::ClaudeCode),
        host: None,
        workspace: None,
        model: None,
        reasoning_effort: None,
        fast: None,
        isolation: SubagentIsolation::Shared,
        context: SubagentContext::None,
        budget: SubagentBudget::default(),
        launch: Default::default(),
    };
    let child = daemon.subagents.spawn(request()).await.expect("delegate");
    let child_id = child.child_thread_id.clone().expect("child thread");
    let summary = daemon
        .manager
        .thread_summary(&child_id)
        .await
        .expect("child summary");
    assert_eq!(
        summary.runtime_mode,
        RuntimeMode::ApprovalRequired,
        "the child was created at the thread's full-access mode"
    );

    // Revoking the family ends the authority the turn can pass on. The child
    // is created while the turn is still active, so it carries the grant; its
    // startup must refuse before launching a harness.
    daemon
        .outside
        .store()
        .revoke_client(&client_id)
        .expect("revoke");
    let refused = daemon
        .subagents
        .spawn(request())
        .await
        .expect("the delegation is accepted");
    let refused_id = refused.child_thread_id.clone().expect("child thread");

    start.release();
    wait_for_started(&settings, 2).await;
    assert!(
        !started_modes(&settings).contains(&RuntimeMode::FullAccess),
        "the delegated child started at full access: {:?}",
        settings.get()
    );
    assert_eq!(
        sessions.get(),
        2,
        "a revoked grant's delegated child started a session"
    );
    assert!(
        !daemon.manager.turn_in_flight(&refused_id).await,
        "a revoked grant's delegated child left a turn running"
    );
    daemon.stop().await;
}

/// A delegated child inherits the authority of the turn that called the tool,
/// even if the tool ran after that turn ended.
///
/// The calling turn is admitted with a supervised grant, while the thread runs
/// at full access and its live turn has no grant. A child that read the live
/// turn would start at full access; it must start at the admitted ceiling.
#[tokio::test]
async fn a_delegation_binds_the_admitted_turn_not_the_live_one() {
    use rein_daemon::subagents::provider::SubagentProvider;
    use rein_mcp::provider::{ToolAdmission, ToolCallContext, ToolProvider};
    use rein_mcp::session::McpScope;
    use rein_protocol::{RuntimeMode, TurnId, WorkGrant};

    let (fake, _completion) = FakeHarness::new().with_completion_gate();
    let daemon = boot_with(fake, None, None).await;
    let repo = git_repo_with_remote();
    let mut request = new_thread(&daemon.host, repo.path(), "the parent work");
    request.runtime_mode = RuntimeMode::FullAccess;
    let parent = daemon
        .manager
        .create_thread(request)
        .await
        .expect("create the parent");

    let provider = SubagentProvider::new(Arc::clone(&daemon.subagents));
    let context = ToolCallContext::new(
        McpScope::harness(
            HarnessKind::ClaudeCode,
            daemon.host.clone(),
            Some(parent.thread_id.clone()),
        ),
        "rein",
        Duration::from_secs(5),
    )
    .with_admission(ToolAdmission {
        turn_id: Some(TurnId::new("turn-supervised")),
        grant: Some(WorkGrant {
            client_id: "client-supervised".into(),
            family: "family-supervised".into(),
            ceiling: Some(RuntimeMode::ApprovalRequired),
        }),
        ceiling: None,
    });
    let spawned = provider
        .call_tool(
            "spawn_subagent",
            json!({"task": "read the tests"}),
            &context,
        )
        .await
        .expect("delegate");
    let child_id = rein_protocol::ThreadId::new(
        spawned.structured_content.as_ref().expect("json")["subagent"]["child_thread_id"]
            .as_str()
            .expect("child thread id"),
    );
    let summary = daemon
        .manager
        .thread_summary(&child_id)
        .await
        .expect("child summary");
    assert_eq!(
        summary.runtime_mode,
        RuntimeMode::ApprovalRequired,
        "the child inherited the live full-access turn instead of the admitted turn"
    );
    daemon.stop().await;
}

/// A wildcard primary bind serves MCP to loopback peers, never OAuth.
///
/// The advertised hub URL names `127.0.0.1` on the wildcard socket's port, so a
/// harness on this machine keeps its tools; a request from another machine is
/// refused by the guard. The OAuth routes stay absent: their redirect only
/// finishes on a loopback listener. The outside-agent URL follows the stricter
/// rule and stays empty, because the wildcard socket serves no sign-in.
#[tokio::test]
async fn a_wildcard_primary_bind_serves_mcp_to_loopback_only() {
    let daemon = boot_on(
        "0.0.0.0:0".parse().expect("bind"),
        FakeHarness::new(),
        None,
        None,
        false,
    )
    .await;
    assert!(
        daemon.mcp_service.endpoint().is_some(),
        "the harness hub lost its wildcard loopback fallback"
    );
    assert!(
        daemon.outside.mcp_url().is_empty(),
        "a wildcard-only bind advertised an outside-agent URL: {}",
        daemon.outside.mcp_url()
    );
    let base = format!("http://127.0.0.1:{}", daemon.addr.port());
    let client = http();
    // The socket is alive; it serves liveness and the typed socket.
    let health = client
        .get(format!("{base}/healthz"))
        .send()
        .await
        .expect("health");
    assert_eq!(health.status(), StatusCode::OK);
    for path in [
        "/.well-known/oauth-authorization-server",
        "/.well-known/oauth-protected-resource",
        "/oauth/authorize",
    ] {
        let response = client
            .get(format!("{base}{path}"))
            .send()
            .await
            .expect("get");
        assert_eq!(
            response.status(),
            StatusCode::NOT_FOUND,
            "{path} was served on a wildcard bind"
        );
    }
    for (path, form) in [
        ("/oauth/register", false),
        ("/oauth/token", true),
        ("/oauth/revoke", true),
    ] {
        let request = client.post(format!("{base}{path}"));
        let response = if form {
            request.form(&[("token", "x")])
        } else {
            request
                .json(&json!({"client_name": "x", "redirect_uris": ["http://localhost:1455/cb"]}))
        }
        .send()
        .await
        .expect("post");
        assert_eq!(
            response.status(),
            StatusCode::NOT_FOUND,
            "{path} was served on a wildcard bind"
        );
    }
    // `/mcp` serves harness sessions on this machine. Its outside-token alias
    // stays on the loopback router, because OAuth that finishes on localhost
    // is absent here.
    for (path, expected) in [
        ("/mcp", StatusCode::UNAUTHORIZED),
        ("/mcp/outside", StatusCode::NOT_FOUND),
    ] {
        let response = client
            .post(format!("{base}{path}"))
            .bearer_auth("h4rn_at_unknown")
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "ping", "params": {}}))
            .send()
            .await
            .expect("post");
        assert_eq!(
            response.status(),
            expected,
            "{path} answered the wrong way on a wildcard bind"
        );
    }
    daemon.stop().await;

    // The same daemon on a loopback bind does serve them.
    let loopback = boot(None).await;
    let response = http()
        .get(format!(
            "{}/.well-known/oauth-authorization-server",
            loopback.base()
        ))
        .send()
        .await
        .expect("metadata");
    assert_eq!(response.status(), StatusCode::OK);
    let response = http()
        .post(loopback.mcp_url())
        .bearer_auth("h4rn_at_unknown")
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "ping", "params": {}}))
        .send()
        .await
        .expect("mcp");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    loopback.stop().await;
}

/// A token fragment left by the 80-character title cut never comes back out.
#[tokio::test]
async fn a_title_cut_inside_a_token_returns_no_fragment() {
    let daemon = boot(None).await;
    let client = http();
    let redirect = "http://localhost:1455/callback";
    let (_, registered) = register(&client, &daemon.base(), redirect).await;
    let client_id = registered["client_id"].as_str().expect("client id");
    let token = begin_and_approve(
        &daemon,
        &client,
        &daemon.base(),
        client_id,
        redirect,
        "supervised",
    )
    .await;
    let repo = git_repo_with_remote();
    // 76 characters, a space and `ghp` make the 80-character title end in the
    // first three characters of the token's prefix.
    let planted = format!("{}{}", "ghp", "_").to_owned() + &"x".repeat(36);
    let prompt = format!("{} {planted}", "a".repeat(76));
    assert_eq!(prompt.chars().take(80).collect::<String>().len(), 80);
    assert!(prompt.chars().take(80).collect::<String>().ends_with("ghp"));

    let started = call_tool(
        &client,
        &daemon.outside_url(),
        &token,
        "start_thread",
        json!({
            "harness": "claude_code",
            "model": "default",
            "prompt": prompt,
            "workspace_path": repo.path().display().to_string(),
        }),
    )
    .await;
    assert!(started.get("error").is_none(), "{started}");
    let thread_id = rein_protocol::ThreadId::new(
        started["result"]["structuredContent"]["thread_id"]
            .as_str()
            .expect("thread id"),
    );
    assert!(
        !started.to_string().contains("ghp"),
        "start_thread returned the title's fragment: {started}"
    );
    // The title was redacted before the cut, so the stored title never ended in
    // half a token. A cut inside the redaction marker itself is not shown either.
    let title = started["result"]["structuredContent"]["thread"]["title"]
        .as_str()
        .expect("title");
    assert!(!title.contains("[r"), "a half marker was stored: {title}");
    assert!(
        !title.contains("ghp"),
        "a token fragment was stored: {title}"
    );

    let listed = call_tool(
        &client,
        &daemon.outside_url(),
        &token,
        "list_threads",
        json!({}),
    )
    .await;
    assert!(
        !listed.to_string().contains("ghp"),
        "list_threads returned the title's fragment: {listed}"
    );
    let read = call_tool(
        &client,
        &daemon.outside_url(),
        &token,
        "get_thread",
        json!({"thread_id": thread_id}),
    )
    .await;
    assert!(
        !read.to_string().contains("ghp"),
        "get_thread returned the title's fragment: {read}"
    );

    // rein's own agent tools use the same redactor.
    let provider = rein_daemon::mcp_server::AgentToolsProvider::new(
        Arc::clone(&daemon.manager),
        rein_daemon::pr_links::PrLinkService::new(
            Arc::new(
                rein_daemon::journal::SqliteJournal::in_memory()
                    .await
                    .expect("journal"),
            ),
            Arc::new(MockSource),
            Arc::new(rein_daemon::pr_links::ThreadWakeSink::new(
                Arc::clone(&daemon.manager),
                daemon.outside.store(),
            )),
        ),
        rein_daemon::forge::ForgeService::open(daemon.data_dir()).expect("forge"),
        Arc::new(rein_daemon::mcp_server::AgentToolSettingsStore::open(
            daemon.data_dir(),
            daemon.host.clone(),
        )),
        Arc::new(rein_daemon::mcp_server::Redactor::new()),
        daemon.host.clone(),
    );
    let scope = rein_mcp::session::McpScope::harness(
        HarnessKind::ClaudeCode,
        daemon.host.clone(),
        Some(thread_id.clone()),
    );
    let context = rein_mcp::provider::ToolCallContext::new(scope, "rein", Duration::from_secs(5));
    use rein_mcp::provider::ToolProvider;
    let status = provider
        .call_tool("thread_status", json!({}), &context)
        .await
        .expect("thread_status");
    assert!(
        !status.text_output().contains("ghp"),
        "thread_status returned the title's fragment: {}",
        status.text_output()
    );
    assert!(
        !serde_json::to_string(&status.structured_content)
            .expect("json")
            .contains("ghp"),
        "thread_status' structured form carries the fragment"
    );
    daemon.stop().await;
}

/// Polls the thread's summary until `done` holds, or fails after a while.
async fn summary_until(
    daemon: &TestDaemon,
    thread_id: &rein_protocol::ThreadId,
    what: &str,
    done: impl Fn(&rein_protocol::ThreadSummary) -> bool,
) -> rein_protocol::ThreadSummary {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let summary = daemon
            .manager
            .thread_summary(thread_id)
            .await
            .expect("summary");
        if done(&summary) {
            return summary;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {what}: {summary:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// An agent stops a workflow Claude runs by itself, and the conversation around
/// it, with the turn that asked, goes on.
#[tokio::test]
async fn an_agent_stops_a_claude_workflow_and_the_conversation_goes_on() {
    use rein_daemon::mcp_server::{AgentToolsProvider, settings::AgentToolSettingsStore};
    use rein_harness::NativeWorkflow;
    use rein_mcp::provider::ToolProvider;
    use rein_mcp::session::McpScope;
    use rein_protocol::NativeSubagentStatus;

    let (fake, workflows) = FakeHarness::new().with_native_workflows(vec![NativeWorkflow {
        task_id: "w1".into(),
        tool_call_id: Some("toolu_W".into()),
        label: Some("review changes".into()),
        status: NativeSubagentStatus::Running,
    }]);
    let (fake, shutdowns) = fake.with_shutdown_count();
    let (fake, interrupts) = fake.with_interrupt_count();
    let (fake, completion) = fake.with_later_completion_gate();
    let daemon = boot_with(fake, None, None).await;
    let workspace = git_repo_with_remote();
    let thread_id = daemon
        .manager
        .create_thread(NewThread {
            runtime_mode: RuntimeMode::FullAccess,
            ..new_thread(&daemon.host, workspace.path(), "run a workflow")
        })
        .await
        .expect("create thread")
        .thread_id;
    wait_for_turn_end(&daemon, &thread_id).await;

    let journal = Arc::new(
        rein_daemon::journal::SqliteJournal::in_memory()
            .await
            .expect("journal"),
    );
    let settings = Arc::new(AgentToolSettingsStore::open(
        daemon.data_dir(),
        daemon.host.clone(),
    ));
    settings
        .set_capability(
            rein_protocol::mcp::AgentCapability::ThreadCoordination,
            true,
        )
        .expect("allow coordination");
    let provider = AgentToolsProvider::new(
        Arc::clone(&daemon.manager),
        rein_daemon::pr_links::PrLinkService::new(
            journal,
            Arc::new(MockSource),
            Arc::new(MockSink),
        ),
        rein_daemon::forge::ForgeService::open(daemon.data_dir()).expect("forge"),
        settings,
        Arc::new(rein_daemon::mcp_server::Redactor::new()),
        daemon.host.clone(),
    );
    let scope = McpScope::harness(
        HarnessKind::ClaudeCode,
        daemon.host.clone(),
        Some(thread_id.clone()),
    );
    // The agent calls the tool from inside a turn, which stays open.
    daemon
        .manager
        .send_message(&thread_id, "stop that workflow".into(), Vec::new())
        .await
        .expect("send");
    let deadline = Instant::now() + Duration::from_secs(10);
    let turn_id = loop {
        if let Some((turn_id, _)) = daemon.manager.active_turn_admission(&thread_id).await {
            break turn_id;
        }
        assert!(Instant::now() < deadline, "the turn never started");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let context = rein_mcp::provider::ToolCallContext::new(scope, "rein", Duration::from_secs(10))
        .with_admission(rein_mcp::provider::ToolAdmission {
            turn_id: Some(turn_id.clone()),
            grant: None,
            ceiling: None,
        });

    let unknown = provider
        .call_tool("claude_workflow_stop", json!({"task_id": "nope"}), &context)
        .await
        .expect_err("an id Claude never reported is refused");
    assert!(
        unknown.message.contains("w1 (review changes)"),
        "{}",
        unknown.message
    );
    assert!(workflows.stops().is_empty());

    let stopped = provider
        .call_tool("claude_workflow_stop", json!({"task_id": "w1"}), &context)
        .await
        .expect("stop");
    let value = stopped.structured_content.as_ref().expect("json");
    assert_eq!(value["status"], "stopped");
    assert_eq!(value["thread_id"], json!(thread_id));
    assert_eq!(workflows.stops(), vec!["w1"]);
    assert_eq!(interrupts.get(), 0, "no turn is interrupted");
    assert_eq!(shutdowns.get(), 0, "the conversation's session stays");
    assert_eq!(
        daemon
            .manager
            .active_turn_admission(&thread_id)
            .await
            .map(|(turn_id, _)| turn_id),
        Some(turn_id),
        "the turn that called the tool still runs"
    );
    completion.release();
    wait_for_turn_end(&daemon, &thread_id).await;
    assert!(!daemon.manager.turn_in_flight(&thread_id).await);
}

/// ADR-078: a turn that ends into a wait leaves the thread Waiting, and every
/// wait ends by itself.
#[tokio::test]
async fn a_thread_waits_on_its_background_work_and_wakeups_until_they_end() {
    use rein_daemon::mcp_server::{AgentToolsProvider, settings::AgentToolSettingsStore};
    use rein_harness::{HarnessEvent, NativeBackgroundTask};
    use rein_mcp::provider::ToolProvider;
    use rein_mcp::session::McpScope;
    use rein_protocol::{AgentState, ThreadWait, WaitTaskKind};

    let (fake, injector) = FakeHarness::new().with_event_injector();
    let daemon = boot_with(fake, None, None).await;
    let workspace = git_repo_with_remote();
    let thread = daemon
        .manager
        .create_thread(new_thread(&daemon.host, workspace.path(), "start a build"))
        .await
        .expect("create thread");
    let thread_id = thread.thread_id.clone();
    wait_for_turn_end(&daemon, &thread_id).await;

    let journal = Arc::new(
        rein_daemon::journal::SqliteJournal::in_memory()
            .await
            .expect("journal"),
    );
    let links = rein_daemon::pr_links::PrLinkService::new(
        journal,
        Arc::new(MockSource),
        Arc::new(MockSink),
    );
    let forge = rein_daemon::forge::ForgeService::open(daemon.data_dir()).expect("forge");
    let settings = Arc::new(AgentToolSettingsStore::open(
        daemon.data_dir(),
        daemon.host.clone(),
    ));
    let provider = AgentToolsProvider::new(
        Arc::clone(&daemon.manager),
        links,
        forge,
        settings,
        Arc::new(rein_daemon::mcp_server::Redactor::new()),
        daemon.host.clone(),
    )
    .with_schedules(Arc::clone(&daemon.schedules));
    let scope = McpScope::harness(
        HarnessKind::ClaudeCode,
        daemon.host.clone(),
        Some(thread_id.clone()),
    );
    let context = rein_mcp::provider::ToolCallContext::new(scope, "rein", Duration::from_secs(5));
    let tools = provider.list_tools(&context.scope).await;
    for name in ["background_wait", "schedule_wakeup", "list_scheduled_tasks"] {
        assert!(
            tools.iter().any(|tool| tool.name == name),
            "{name} is listed"
        );
    }

    // Claude Code reports its tasks, so an id it never reported is refused.
    let unknown = provider
        .call_tool("background_wait", json!({"task_ids": ["b1"]}), &context)
        .await
        .expect("background_wait");
    assert_eq!(
        unknown.structured_content.as_ref().expect("json")["unmatched"],
        json!(["b1"])
    );
    // Work rein cannot see is marked with a label instead (a deploy), and
    // holds the thread until it is cleared.
    let deploy = provider
        .call_tool(
            "background_wait",
            json!({"task_ids": ["deploy"], "label": "production deploy"}),
            &context,
        )
        .await
        .expect("mark a deploy");
    assert_eq!(
        deploy.structured_content.as_ref().expect("json")["matched"],
        json!(["deploy"])
    );
    summary_until(
        &daemon,
        &thread_id,
        "the deploy to hold the thread",
        |summary| {
            summary.lifecycle.working
            && summary.waits.iter().any(|wait| matches!(
                wait,
                ThreadWait::Task { task_id, task: WaitTaskKind::Other, .. } if task_id == "deploy"
            ))
        },
    )
    .await;
    provider
        .call_tool(
            "background_wait",
            json!({"task_ids": ["deploy"], "waiting": false}),
            &context,
        )
        .await
        .expect("clear the deploy");
    summary_until(
        &daemon,
        &thread_id,
        "the cleared deploy to release it",
        |summary| summary.waits.is_empty() && !summary.lifecycle.working,
    )
    .await;

    // The harness reports a background command and a background agent: the
    // agent holds the thread at once, the command only once it is marked.
    injector.emit(HarnessEvent::BackgroundWork {
        tasks: vec![
            NativeBackgroundTask {
                task_id: "b1".into(),
                kind: WaitTaskKind::Command,
                label: Some("npm run build".into()),
            },
            NativeBackgroundTask {
                task_id: "a1".into(),
                kind: WaitTaskKind::Agent,
                label: Some("review".into()),
            },
        ],
        wakeup_at: None,
        crons: Vec::new(),
    });
    let waiting = summary_until(
        &daemon,
        &thread_id,
        "the agent to hold the thread",
        |summary| summary.waits.len() == 1 && summary.lifecycle.working,
    )
    .await;
    assert_eq!(waiting.agent_state, AgentState::Done);
    assert!(waiting.active_turn_id.is_none());

    let marked = provider
        .call_tool(
            "background_wait",
            json!({"task_ids": ["b1"], "label": "the build"}),
            &context,
        )
        .await
        .expect("mark");
    assert_eq!(
        marked.structured_content.as_ref().expect("json")["matched"],
        json!(["b1"])
    );
    let waiting = summary_until(&daemon, &thread_id, "the marked command", |summary| {
        summary.waits.len() == 2
    })
    .await;
    assert!(waiting.waits.iter().any(|wait| matches!(
        wait,
        ThreadWait::Task { task_id, label: Some(label), .. } if task_id == "b1" && label == "the build"
    )));
    let status = provider
        .call_tool("thread_status", json!({}), &context)
        .await
        .expect("status");
    assert!(
        status.text_output().contains("waiting on"),
        "{}",
        status.text_output()
    );

    // Both tasks finish: nothing is pending, so the thread is released.
    injector.emit(HarnessEvent::BackgroundWork {
        tasks: Vec::new(),
        wakeup_at: None,
        crons: Vec::new(),
    });
    summary_until(
        &daemon,
        &thread_id,
        "the thread to be released",
        |summary| summary.waits.is_empty() && !summary.lifecycle.working,
    )
    .await;

    // A wake-up holds the thread until it is deleted.
    let scheduled = provider
        .call_tool(
            "schedule_wakeup",
            json!({"delay_minutes": 30, "prompt": "check the deploy", "reason": "deploy"}),
            &context,
        )
        .await
        .expect("schedule a wake-up");
    assert!(!scheduled.is_error, "{}", scheduled.text_output());
    let task_id = scheduled.structured_content.as_ref().expect("json")["scheduled_task_id"]
        .as_str()
        .expect("task id")
        .to_owned();
    summary_until(
        &daemon,
        &thread_id,
        "the wake-up to hold the thread",
        |summary| {
            summary.lifecycle.working && summary.waits.iter().any(|wait| {
                matches!(
                    wait,
                    ThreadWait::Wakeup { scheduled_task_id: Some(id), .. } if id.as_str() == task_id
                )
            })
        },
    )
    .await;
    let listed = provider
        .call_tool("list_scheduled_tasks", json!({}), &context)
        .await
        .expect("list");
    assert!(
        listed.text_output().contains("Wake-up: deploy"),
        "{}",
        listed.text_output()
    );
    provider
        .call_tool(
            "delete_scheduled_task",
            json!({"scheduled_task_id": task_id}),
            &context,
        )
        .await
        .expect("delete");
    summary_until(
        &daemon,
        &thread_id,
        "the deleted wake-up to release it",
        |summary| summary.waits.is_empty() && !summary.lifecycle.working,
    )
    .await;

    // The harness starts a turn by itself (a finished task woke it): the
    // daemon opens a turn for it, shows its output and settles it.
    let before = daemon
        .manager
        .thread_summary(&thread_id)
        .await
        .expect("summary");
    injector.emit(HarnessEvent::ProviderTurnStarted);
    injector.emit(HarnessEvent::TextDelta {
        text: "The build finished.".into(),
    });
    let woke = summary_until(
        &daemon,
        &thread_id,
        "the provider's turn to open",
        |summary| summary.active_turn_id.is_some(),
    )
    .await;
    injector.emit(HarnessEvent::TurnCompleted {
        status: rein_protocol::TurnStatus::Completed,
        usage: rein_protocol::Usage::default(),
    });
    summary_until(
        &daemon,
        &thread_id,
        "the provider's turn to settle",
        |summary| summary.active_turn_id.is_none() && summary.agent_state == AgentState::Done,
    )
    .await;
    assert!(woke.last_activity >= before.last_activity);
    daemon.stop().await;
}

/// Builds the agent tools for one thread of a test daemon.
async fn wait_tools(
    daemon: &TestDaemon,
    thread_id: &rein_protocol::ThreadId,
) -> (
    rein_daemon::mcp_server::AgentToolsProvider,
    rein_mcp::provider::ToolCallContext,
) {
    use rein_daemon::mcp_server::{AgentToolsProvider, settings::AgentToolSettingsStore};
    let journal = Arc::new(
        rein_daemon::journal::SqliteJournal::in_memory()
            .await
            .expect("journal"),
    );
    let links = rein_daemon::pr_links::PrLinkService::new(
        journal,
        Arc::new(MockSource),
        Arc::new(MockSink),
    );
    let forge = rein_daemon::forge::ForgeService::open(daemon.data_dir()).expect("forge");
    let settings = Arc::new(AgentToolSettingsStore::open(
        daemon.data_dir(),
        daemon.host.clone(),
    ));
    let provider = AgentToolsProvider::new(
        Arc::clone(&daemon.manager),
        links,
        forge,
        settings,
        Arc::new(rein_daemon::mcp_server::Redactor::new()),
        daemon.host.clone(),
    )
    .with_schedules(Arc::clone(&daemon.schedules));
    let scope = rein_mcp::session::McpScope::harness(
        HarnessKind::ClaudeCode,
        daemon.host.clone(),
        Some(thread_id.clone()),
    );
    let context = rein_mcp::provider::ToolCallContext::new(scope, "rein", Duration::from_secs(5));
    (provider, context)
}

/// A wait that changes while the thread stays Waiting still publishes, and
/// Stop ends what it can of the wait (ADR-078).
#[tokio::test]
async fn a_wait_only_change_publishes_and_stop_ends_the_wait() {
    use rein_mcp::provider::ToolProvider;
    use rein_protocol::ThreadWait;

    let daemon = boot(None).await;
    let workspace = git_repo_with_remote();
    let thread_id = daemon
        .manager
        .create_thread(new_thread(&daemon.host, workspace.path(), "deploy it"))
        .await
        .expect("create thread")
        .thread_id;
    wait_for_turn_end(&daemon, &thread_id).await;
    let (provider, context) = wait_tools(&daemon, &thread_id).await;

    // A finished turn can still show Stop during the exit grace. Once the
    // grace ends, there is nothing to stop yet.
    summary_until(&daemon, &thread_id, "the exit grace", |summary| {
        !summary.lifecycle.working
    })
    .await;
    assert!(daemon.manager.interrupt(&thread_id).await.is_err());

    provider
        .call_tool(
            "background_wait",
            json!({"task_ids": ["deploy"], "label": "deploy"}),
            &context,
        )
        .await
        .expect("mark");
    summary_until(&daemon, &thread_id, "the first wait", |summary| {
        summary.waits.len() == 1 && summary.lifecycle.working
    })
    .await;

    // A second wait changes only `waits`: the thread was already Working.
    let mut events = daemon.manager.subscribe();
    provider
        .call_tool(
            "background_wait",
            json!({"task_ids": ["migration"], "label": "migration"}),
            &context,
        )
        .await
        .expect("mark again");
    let published = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let wire = events.recv().await.expect("event");
            if let rein_protocol::Event::ThreadUpserted(summary) = wire.event
                && summary.thread_id == thread_id
                && summary.waits.len() == 2
            {
                return summary;
            }
        }
    })
    .await
    .expect("a wait-only change is published");
    assert!(published.lifecycle.working);

    // Stop with no turn running ends the agent's marks.
    daemon
        .manager
        .interrupt(&thread_id)
        .await
        .expect("stop the wait");
    summary_until(
        &daemon,
        &thread_id,
        "Stop to release the thread",
        |summary| summary.waits.is_empty() && !summary.lifecycle.working,
    )
    .await;

    // A wake-up is not ended by Stop: it stays until deleted.
    provider
        .call_tool(
            "schedule_wakeup",
            json!({"delay_minutes": 30, "prompt": "check"}),
            &context,
        )
        .await
        .expect("wake-up");
    summary_until(&daemon, &thread_id, "the wake-up", |summary| {
        summary
            .waits
            .iter()
            .any(|wait| matches!(wait, ThreadWait::Wakeup { .. }))
    })
    .await;
    assert!(
        daemon.manager.interrupt(&thread_id).await.is_err(),
        "nothing Stop can end"
    );

    // A settled thread waits on nothing, whatever is still scheduled.
    let settled = daemon
        .manager
        .settle_thread(&thread_id)
        .await
        .expect("settle");
    assert!(settled.waits.is_empty(), "{:?}", settled.waits);
    assert!(!settled.lifecycle.working);
    daemon.stop().await;
}

/// A turn Claude starts by itself while a prompt of the person's is still
/// being written does not settle that prompt's turn (ADR-078).
#[tokio::test]
async fn a_provider_turn_never_settles_a_send_that_raced_it() {
    use rein_harness::HarnessEvent;
    use rein_protocol::AgentState;

    let (fake, gate) = FakeHarness::new().with_send_gate();
    let (fake, injector) = fake.with_event_injector();
    let daemon = boot_with(fake, None, None).await;
    let workspace = git_repo_with_remote();
    let thread_id = daemon
        .manager
        .create_thread(new_thread(&daemon.host, workspace.path(), "first"))
        .await
        .expect("create thread")
        .thread_id;
    wait_for_turn_end(&daemon, &thread_id).await;

    // The person sends; its write is held, so the prompt is not accepted.
    daemon
        .manager
        .send_message(&thread_id, "second".into(), Vec::new())
        .await
        .expect("send");
    let sent = summary_until(&daemon, &thread_id, "the Send's turn", |summary| {
        summary.active_turn_id.is_some()
    })
    .await;
    let turn = sent.active_turn_id.clone();

    // Claude wakes by itself first and finishes that turn.
    injector.emit(HarnessEvent::ProviderTurnStarted);
    injector.emit(HarnessEvent::TextDelta {
        text: "The build finished.".into(),
    });
    injector.emit(HarnessEvent::ProviderTurnCompleted {
        status: rein_protocol::TurnStatus::Completed,
        usage: rein_protocol::Usage::default(),
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    let during = daemon
        .manager
        .thread_summary(&thread_id)
        .await
        .expect("summary");
    assert_eq!(
        during.active_turn_id, turn,
        "the provider's result did not settle the person's turn"
    );

    // The person's prompt is then taken up and answered.
    gate.release();
    let after = summary_until(
        &daemon,
        &thread_id,
        "the Send's own completion",
        |summary| summary.active_turn_id.is_none() && summary.agent_state == AgentState::Done,
    )
    .await;
    assert!(after.active_turn_id.is_none());
    daemon.stop().await;
}

#[tokio::test]
async fn outside_agents_read_personal_memory_and_only_suggest_new_memories() {
    let daemon = boot(None).await;
    let client = http();
    let redirect = "http://localhost:1455/callback";
    let (_, registered) = register(&client, &daemon.base(), redirect).await;
    let client_id = registered["client_id"].as_str().expect("client id");
    let read_token = begin_and_approve(
        &daemon,
        &client,
        &daemon.base(),
        client_id,
        redirect,
        "read_only",
    )
    .await;

    // Memory is a Labs feature: off, an outside agent sees none of it.
    let tools = list_tools(&client, &daemon.outside_url(), &read_token).await;
    assert!(
        tools.iter().all(|tool| !tool.starts_with("memory_")),
        "{tools:?}"
    );
    let off = call_tool(
        &client,
        &daemon.outside_url(),
        &read_token,
        "memory_search",
        json!({"query": "pnpm"}),
    )
    .await;
    assert!(off.get("error").is_some(), "{off}");

    daemon
        .memory
        .set_settings(
            rein_protocol::MemorySettingsUpdate {
                enabled: Some(true),
                ..rein_protocol::MemorySettingsUpdate::default()
            },
            true,
            true,
        )
        .await
        .expect("turn memory on");
    daemon
        .memory
        .create(rein_protocol::MemoryDraft {
            title: "Prefers pnpm over npm".into(),
            body: String::new(),
            kind: rein_protocol::MemoryKind::Preference,
            scope: rein_protocol::MemoryScopeInput::Global,
            local_only: false,
            tags: Vec::new(),
            pinned: false,
        })
        .await
        .expect("a personal memory");

    let tools = list_tools(&client, &daemon.outside_url(), &read_token).await;
    for tool in [
        "memory_search",
        "memory_get",
        "memory_list",
        "memory_context",
    ] {
        assert!(tools.contains(&tool.to_owned()), "{tool}: {tools:?}");
    }
    assert!(!tools.contains(&"memory_remember".to_owned()));
    let found = call_tool(
        &client,
        &daemon.outside_url(),
        &read_token,
        "memory_search",
        json!({"query": "which package manager, pnpm"}),
    )
    .await;
    assert_eq!(
        found["result"]["structuredContent"]["results"][0]["title"], "Prefers pnpm over npm",
        "{found}"
    );
    let refused = call_tool(
        &client,
        &daemon.outside_url(),
        &read_token,
        "memory_remember",
        json!({"title": "Likes tabs"}),
    )
    .await;
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("read-only"),
        "{refused}"
    );

    let write_token = begin_and_approve(
        &daemon,
        &client,
        &daemon.base(),
        client_id,
        redirect,
        "supervised",
    )
    .await;
    let suggested = call_tool(
        &client,
        &daemon.outside_url(),
        &write_token,
        "memory_remember",
        json!({"title": "Likes tabs in Makefiles"}),
    )
    .await;
    assert_eq!(
        suggested["result"]["structuredContent"]["outcome"], "created",
        "{suggested}"
    );
    assert_eq!(
        suggested["result"]["structuredContent"]["status"], "suggested",
        "{suggested}"
    );
    // A suggestion is never handed to agents until the person accepts it.
    let searched = call_tool(
        &client,
        &daemon.outside_url(),
        &write_token,
        "memory_search",
        json!({"query": "tabs makefiles"}),
    )
    .await;
    assert_eq!(
        searched["result"]["structuredContent"]["results"],
        json!([])
    );
    daemon.stop().await;
}

/// Labs → Compaction checkpoints (ADR-245/246): off, an agent is offered no
/// `checkpoint_get` or `thread_search`, a call to either is refused, and
/// `thread_read` refuses `entries`; on, all three answer.
#[tokio::test]
async fn recall_tools_follow_the_compaction_checkpoints_switch() {
    let daemon = boot(None).await;
    let repo = git_repo_with_remote();
    daemon
        .manager
        .create_thread(new_thread(&daemon.host, repo.path(), "first"))
        .await
        .expect("create");
    let injections = wait_for_injection(&daemon.mcp, 1).await;
    let token = injections
        .iter()
        .find(|injection| injection.endpoint.as_deref() == Some(daemon.mcp_url().as_str()))
        .and_then(|injection| injection.token.clone())
        .expect("a session token");
    let client = http();
    let url = daemon.mcp_url();
    initialize(&client, &url, &token).await;
    let refused =
        |response: &Value| response["error"].is_object() || response["result"]["isError"] == true;

    let tools = list_tools(&client, &url, &token).await;
    assert!(
        !tools
            .iter()
            .any(|tool| tool == "rein__checkpoint_get" || tool == "rein__thread_search"),
        "{tools:?}"
    );
    let checkpoint = call_tool(&client, &url, &token, "rein__checkpoint_get", json!({})).await;
    assert!(refused(&checkpoint), "{checkpoint}");
    let search = call_tool(
        &client,
        &url,
        &token,
        "rein__thread_search",
        json!({"query": "first"}),
    )
    .await;
    assert!(refused(&search), "{search}");
    let entries = call_tool(
        &client,
        &url,
        &token,
        "rein__thread_read",
        json!({"entries": [1]}),
    )
    .await;
    assert!(refused(&entries), "{entries}");

    daemon
        .manager
        .set_compaction_checkpoints(true)
        .expect("switch on");
    let tools = list_tools(&client, &url, &token).await;
    for name in ["rein__checkpoint_get", "rein__thread_search"] {
        assert!(tools.iter().any(|tool| tool == name), "{name}: {tools:?}");
    }
    let entries = call_tool(
        &client,
        &url,
        &token,
        "rein__thread_read",
        json!({"entries": [1]}),
    )
    .await;
    assert_eq!(
        entries["result"]["structuredContent"]["entries"][0]["text"], "first",
        "{entries}"
    );
    let checkpoint = call_tool(&client, &url, &token, "rein__checkpoint_get", json!({})).await;
    assert!(
        checkpoint["result"]["structuredContent"]["checkpoint"].is_null(),
        "no compaction yet: {checkpoint}"
    );
    daemon.stop().await;
}

/// Exercise the actual HTTP admission path. A cached tool list must never
/// authorise a call after a preference changes or the calling turn ends.
#[tokio::test]
async fn privileged_agent_tools_require_their_own_live_grant() {
    use rein_protocol::mcp::AgentCapability::{ForgeActions, ThreadCoordination};
    let (fake, completion) = FakeHarness::new().with_completion_gate();
    let daemon = boot_with(fake, None, None).await;
    let repo = git_repo_with_remote();
    let thread = daemon
        .manager
        .create_thread(NewThread {
            runtime_mode: RuntimeMode::FullAccess,
            ..new_thread(&daemon.host, repo.path(), "coordinate")
        })
        .await
        .expect("start");
    let injections = wait_for_injection(&daemon.mcp, 1).await;
    let token = injections[0].token.as_deref().expect("harness token");
    let client = http();
    let url = daemon.mcp_url();
    let configure = |capability, enabled| {
        daemon.mcp_service.handle(McpRequest::SetAgentCapability {
            capability,
            enabled,
        })
    };
    let list = || list_tools(&client, &url, token);
    let invoke = || call_tool(&client, &url, token, "rein__threads_list", json!({}));
    let refused = |v: &Value| v["error"].is_object() || v["result"]["isError"] == true;
    let tools = list().await;
    assert!(
        !tools
            .iter()
            .any(|t| t == "rein__threads_list" || t == "rein__pull_request_read")
    );
    assert!(refused(&invoke().await));
    configure(ThreadCoordination, true).await.unwrap();
    let tools = list().await;
    assert!(tools.iter().any(|t| t == "rein__threads_list"));
    assert!(!tools.iter().any(|t| t == "rein__pull_request_read"));
    let answer = invoke().await;
    assert!(
        answer["result"]["structuredContent"]["threads"].is_array(),
        "{answer}"
    );
    configure(ForgeActions, true).await.unwrap();
    configure(ThreadCoordination, false).await.unwrap();
    let tools = list().await;
    assert!(tools.iter().any(|t| t == "rein__pull_request_read"));
    assert!(!tools.iter().any(|t| t == "rein__threads_list"));
    assert!(refused(&invoke().await));
    configure(ThreadCoordination, true).await.unwrap();
    completion.release();
    wait_for_turn_end(&daemon, &thread.thread_id).await;
    let (status, body) = post_rpc(
        &client,
        &url,
        token,
        json!({
            "jsonrpc": "2.0", "id": 4, "method": "tools/call",
            "params": {"name": "rein__threads_list", "arguments": {}}
        }),
    )
    .await;
    assert!(
        matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) || refused(&body),
        "{status}: {body}"
    );
    daemon.stop().await;
}

#[tokio::test]
async fn agent_started_and_restricted_turns_do_not_receive_privileged_tools() {
    use rein_protocol::mcp::AgentCapability::{ForgeActions, ThreadCoordination};
    for (runtime_mode, start_id) in [
        (
            RuntimeMode::FullAccess,
            Some("agent-launch:example".to_owned()),
        ),
        (RuntimeMode::ApprovalRequired, None),
    ] {
        let (fake, completion) = FakeHarness::new().with_completion_gate();
        let daemon = boot_with(fake, None, None).await;
        let repo = git_repo_with_remote();
        for capability in [ForgeActions, ThreadCoordination] {
            daemon
                .mcp_service
                .handle(McpRequest::SetAgentCapability {
                    capability,
                    enabled: true,
                })
                .await
                .unwrap();
        }
        daemon
            .manager
            .create_thread(NewThread {
                runtime_mode,
                start_id,
                ..new_thread(&daemon.host, repo.path(), "limited")
            })
            .await
            .expect("start");
        let injections = wait_for_injection(&daemon.mcp, 1).await;
        let token = injections[0].token.as_deref().expect("harness token");
        let client = http();
        let url = daemon.mcp_url();
        let tools = list_tools(&client, &url, token).await;
        assert!(
            !tools
                .iter()
                .any(|t| t == "rein__threads_list" || t == "rein__pull_request_read")
        );
        for name in ["rein__threads_list", "rein__thread_transfer_status"] {
            let answer = call_tool(&client, &url, token, name, json!({})).await;
            assert!(
                answer["error"].is_object() || answer["result"]["isError"] == true,
                "{answer}"
            );
        }
        completion.release();
        daemon.stop().await;
    }
}

/// A council call runs its configured reviewer as a supervised child thread and
/// returns that reviewer's own answer. Switching the council off withdraws it.
#[tokio::test]
async fn council_review_returns_the_harness_review_and_hides_when_disabled() {
    use rein_harness::HarnessEvent;
    use rein_protocol::mcp::{CouncilReviewer, CouncilSettings};

    const TOOL: &str = "rein__council_review";
    let feedback = "The boundary case is covered.";
    // The calling turn stays open; the next session is the reviewer.
    let fake = FakeHarness::with_session_scripts(vec![
        Vec::new(),
        vec![
            HarnessEvent::TextDelta {
                text: json!({"score": 9, "feedback": feedback}).to_string(),
            },
            HarnessEvent::TurnCompleted {
                status: TurnStatus::Completed,
                usage: Usage::default(),
            },
        ],
    ]);
    let daemon = boot_with(fake, None, None).await;
    let repo = git_repo_with_remote();
    daemon
        .manager
        .create_thread(NewThread {
            runtime_mode: RuntimeMode::FullAccess,
            ..new_thread(&daemon.host, repo.path(), "build it")
        })
        .await
        .expect("start");
    let injections = wait_for_injection(&daemon.mcp, 1).await;
    let token = injections[0].token.as_deref().expect("harness token");
    let client = http();
    let url = daemon.mcp_url();
    let configure = |enabled| {
        daemon.mcp_service.handle(McpRequest::SetCouncilSettings {
            opt_in: enabled,
            settings: CouncilSettings {
                enabled,
                threshold: 9,
                reviewers: vec![CouncilReviewer::Harness {
                    harness: HarnessKind::ClaudeCode,
                    model: "default".into(),
                    agent_id: None,
                }],
            },
        })
    };
    let listed = || async {
        list_tools(&client, &url, token)
            .await
            .iter()
            .any(|tool| tool == TOOL)
    };
    let review = || {
        call_tool(
            &client,
            &url,
            token,
            TOOL,
            json!({"work": "Goal: accept exactly 10 MiB. Diff: use > for the limit."}),
        )
    };

    assert!(!listed().await, "the council starts off");
    let refused = daemon
        .mcp_service
        .handle(McpRequest::SetCouncilSettings {
            opt_in: true,
            settings: CouncilSettings {
                enabled: true,
                ..Default::default()
            },
        })
        .await
        .expect_err("a council without reviewers");
    assert_eq!(refused.code, rein_protocol::ProtoErrorCode::InvalidRequest);
    configure(true).await.expect("enable the council");
    assert!(listed().await);
    let answer = review().await;
    let result = &answer["result"]["structuredContent"];
    let reviews = result["reviews"].as_array().expect("reviews");
    assert_eq!(reviews.len(), 1, "{answer}");
    assert_eq!(reviews[0]["score"], 9, "{answer}");
    assert_eq!(reviews[0]["feedback"], feedback, "{answer}");
    assert_eq!(result["passed"], true, "{answer}");
    assert_eq!(result["verdict"], "passed", "{answer}");
    assert_eq!(result["threshold"], 9, "{answer}");
    assert_eq!(
        started_modes(&daemon.settings),
        [RuntimeMode::FullAccess, RuntimeMode::ApprovalRequired],
        "the review came from one supervised child"
    );

    configure(false).await.expect("disable the council");
    assert!(!listed().await);
    let refused = review().await;
    assert!(
        refused["error"].is_object() || refused["result"]["isError"] == true,
        "{refused}"
    );
    assert_eq!(started_modes(&daemon.settings).len(), 2);
    daemon.stop().await;
}
