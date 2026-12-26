//! MCP Apps through the hub (ADR-149), against a real stdio upstream.
//!
//! The fixture runs with `--apps`: a `chart` tool that declares
//! `ui://fixture/chart.html`, an app-only `refresh` tool and a model-only
//! tool. These tests cover what the hub forwards to a harness, what it
//! remembers for the thread, the app document in parts, and which tools an
//! app may call.

use std::sync::Arc;

use rein_mcp::hub::{HubError, McpHub};
use rein_mcp::provider::{EchoProvider, ToolCallContext};
use rein_mcp::registry::MemoryRegistry;
use rein_mcp::secrets::MemorySecretStore;
use rein_mcp::session::McpScope;
use rein_mcp::upstream::{DEFAULT_TOOL_TIMEOUT, UpstreamLimits};
use rein_protocol::mcp::{McpEnabledMatrix, McpServerInput, McpTransportInput};
use rein_protocol::{HarnessKind, HostId, McpAppRef, ThreadId};
use serde_json::{Value, json};

async fn hub() -> Arc<McpHub> {
    hub_with_registry().await.0
}

fn fixture_input(cwd: Option<String>) -> McpServerInput {
    McpServerInput {
        name: "fixture".into(),
        transport: McpTransportInput::Stdio {
            command: env!("CARGO_BIN_EXE_mcp-fixture").into(),
            args: vec!["--apps".into()],
            cwd,
            env: Vec::new(),
        },
        tags: Vec::new(),
        enabled: McpEnabledMatrix::default(),
    }
}

async fn hub_with_registry() -> (Arc<McpHub>, Arc<MemoryRegistry>) {
    let registry = Arc::new(MemoryRegistry::new());
    let hub = Arc::new(
        McpHub::open(
            HostId::new("host_a"),
            Arc::clone(&registry) as Arc<dyn rein_mcp::registry::RegistryStore>,
            Arc::new(MemorySecretStore::new()),
            UpstreamLimits::default(),
        )
        .await
        .unwrap(),
    );
    hub.register_provider(Arc::new(EchoProvider::new("test")));
    hub.start();
    hub.upsert(fixture_input(None)).await.unwrap();
    (hub, registry)
}

fn is_gone(result: Result<impl std::fmt::Debug, HubError>) -> bool {
    matches!(result, Err(HubError::AppGone(_)))
}

/// The app a `fixture` tool call rendered, as the daemon journals it.
async fn app(hub: &McpHub, tool: &str, uri: &str) -> McpAppRef {
    McpAppRef {
        server: "fixture".into(),
        server_id: hub.server_identity("fixture").await,
        tool: tool.into(),
        resource_uri: uri.into(),
        arguments: json!({}),
        result: json!({}),
    }
}

fn thread_scope(thread: &str) -> McpScope {
    McpScope::harness(
        HarnessKind::ClaudeCode,
        HostId::new("host_a"),
        Some(ThreadId::new(thread)),
    )
}

async fn call(
    hub: &McpHub,
    scope: &McpScope,
    name: &str,
    arguments: Value,
) -> Result<Value, HubError> {
    let context = ToolCallContext::new(scope.clone(), "fixture", DEFAULT_TOOL_TIMEOUT);
    hub.call_tool(scope, name, arguments, &context)
        .await
        .map(|result| serde_json::to_value(result).unwrap())
}

#[tokio::test]
async fn the_harness_sees_the_view_but_not_app_only_tools() {
    let hub = hub().await;
    let scope = thread_scope("thr_list");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = rein_mcp::server::router(Arc::clone(&hub));
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let token = hub.issue_session(scope.clone()).token;
    let body: Value = reqwest::Client::new()
        .post(format!("http://{address}/mcp"))
        .bearer_auth(&token)
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let tools = body["result"]["tools"].as_array().unwrap();
    let chart = tools
        .iter()
        .find(|tool| tool["name"] == "fixture__chart")
        .unwrap();
    assert_eq!(
        chart["_meta"]["ui"]["resourceUri"], "ui://fixture/chart.html",
        "_meta is passed through"
    );
    assert!(
        tools
            .iter()
            .any(|tool| tool["name"] == "fixture__model_only")
    );
    assert!(
        !tools.iter().any(|tool| tool["name"] == "fixture__refresh"),
        "an app-only tool is not listed to the model"
    );
    // The model may not call the app-only tool by name.
    let refused = call(&hub, &scope, "fixture__refresh", json!({})).await;
    assert!(matches!(refused, Err(HubError::Invalid(message)) if message.contains("MCP App")));
    // Its other tools run as before.
    let echoed = call(&hub, &scope, "fixture__echo", json!({"message": "hi"}))
        .await
        .unwrap();
    assert_eq!(echoed["content"][0]["text"], "hi");
}

#[tokio::test]
async fn a_call_with_a_view_is_remembered_for_its_thread_once() {
    let hub = hub().await;
    let scope = thread_scope("thr_1");
    let arguments = json!({"values": [1, 2, 3]});
    call(&hub, &scope, "fixture__chart", arguments.clone())
        .await
        .unwrap();
    // A call without a view leaves nothing behind.
    call(&hub, &scope, "fixture__echo", json!({"message": "x"}))
        .await
        .unwrap();
    assert!(
        hub.take_app_call(&ThreadId::new("thr_1"), "mcp__rein__fixture__echo", None)
            .is_none()
    );

    assert!(
        hub.take_app_call(&ThreadId::new("thr_2"), "mcp__rein__fixture__chart", None)
            .is_none(),
        "another thread's call is not this thread's app"
    );
    let app = hub
        .take_app_call(
            &ThreadId::new("thr_1"),
            "mcp__rein__fixture__chart",
            Some(&arguments),
        )
        .expect("the call is remembered");
    assert_eq!(app.server, "fixture");
    assert_eq!(app.server_id, hub.server_identity("fixture").await);
    assert!(
        app.server_id
            .as_deref()
            .is_some_and(|id| id.starts_with("srv_"))
    );
    assert_eq!(app.tool, "chart");
    assert_eq!(app.resource_uri, "ui://fixture/chart.html");
    assert_eq!(app.arguments, arguments);
    assert_eq!(app.result["structuredContent"]["values"], json!([1, 2, 3]));
    assert!(
        hub.take_app_call(&ThreadId::new("thr_1"), "mcp__rein__fixture__chart", None)
            .is_none(),
        "handed out once"
    );

    // A local test call is nobody's thread.
    let client = McpScope::client(HostId::new("host_a"));
    call(&hub, &client, "fixture__chart", arguments.clone())
        .await
        .unwrap();
    assert!(
        hub.take_app_call(&ThreadId::new("thr_1"), "mcp__rein__fixture__chart", None)
            .is_none()
    );
}

#[tokio::test]
async fn the_document_comes_in_parts_with_its_declared_policy() {
    let hub = hub().await;
    let scope = thread_scope("thr_doc");
    let chart = app(&hub, "chart", "ui://fixture/chart.html").await;
    let first = hub
        .read_app_document(&scope, &chart, 0, None)
        .await
        .unwrap();
    assert!(
        first.next_offset.is_some(),
        "a 600 KB document needs more than one part"
    );
    assert_eq!(first.csp.connect_domains, vec!["https://api.example.com"]);
    assert!(first.csp.resource_domains.is_empty());
    assert!(first.permissions.clipboard_write && !first.permissions.camera);
    assert_eq!(first.prefers_border, Some(true));
    // The first part names the full tool for the app's `toolInfo`, as the
    // MCP Apps SDK requires (a name and an inputSchema).
    let tool = first
        .tool
        .as_ref()
        .expect("the rendering tool's definition");
    assert_eq!(tool["name"], "chart");
    assert_eq!(tool["inputSchema"]["type"], "object");
    let mut html = first.html.clone();
    let mut next = first.next_offset;
    while let Some(offset) = next {
        let part = hub
            .read_app_document(&scope, &chart, offset, Some(&first.digest))
            .await
            .unwrap();
        assert!(part.tool.is_none(), "only the first part names the tool");
        assert!(
            serde_json::to_vec(&part).unwrap().len() < 512 * 1024,
            "one frame"
        );
        html.push_str(&part.html);
        next = part.next_offset;
    }
    assert_eq!(html.len() as u64, first.total_bytes);
    assert!(html.starts_with("<!doctype html><title>chart</title>"));

    let stale = hub
        .read_app_document(
            &scope,
            &chart,
            first.next_offset.unwrap(),
            Some("not-the-digest"),
        )
        .await;
    assert!(stale.is_err(), "a part of another version is refused");

    let undeclared = app(&hub, "chart", "ui://fixture/undeclared.html").await;
    assert!(
        hub.read_app_document(&scope, &undeclared, 0, None)
            .await
            .is_err(),
        "only a resource a tool declares is an app"
    );
    let other = app(&hub, "chart", "fixture://greeting").await;
    assert!(
        hub.read_app_document(&scope, &other, 0, None)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn only_the_asked_resource_in_the_app_profile_is_an_app() {
    let hub = hub().await;
    let scope = thread_scope("thr_mime");
    // The server answers with a different resource: never fall back to it.
    let wrong = app(&hub, "wrong_uri", "ui://fixture/wrong.html").await;
    let refused = hub.read_app_document(&scope, &wrong, 0, None).await;
    assert!(
        matches!(&refused, Err(HubError::Invalid(message)) if message.contains("did not return")),
        "{refused:?}"
    );
    // The right resource, but plain HTML rather than the mcp-app profile.
    let plain = app(&hub, "plain_html", "ui://fixture/plain.html").await;
    let refused = hub.read_app_document(&scope, &plain, 0, None).await;
    assert!(
        matches!(&refused, Err(HubError::Invalid(message)) if message.contains("not an MCP App")),
        "{refused:?}"
    );
}

#[tokio::test]
async fn an_app_is_bound_to_the_server_that_showed_it() {
    let hub = hub().await;
    let scope = thread_scope("thr_bound");
    let chart = app(&hub, "chart", "ui://fixture/chart.html").await;
    assert!(hub.read_app_document(&scope, &chart, 0, None).await.is_ok());

    // No identity (or a made-up one) reaches nothing.
    let mut unbound = chart.clone();
    unbound.server_id = None;
    assert!(
        hub.read_app_document(&scope, &unbound, 0, None)
            .await
            .is_err()
    );
    let mut forged = chart.clone();
    forged.server_id = Some("srv_someone_else".into());
    assert!(
        hub.call_app_tool(&scope, &forged, "refresh", json!({}))
            .await
            .is_err()
    );
    let mut renamed = chart.clone();
    renamed.server = "other".into();
    assert!(
        hub.read_app_document(&scope, &renamed, 0, None)
            .await
            .is_ok(),
        "the identity, not the name, picks the server"
    );

    // Removed and added again under the same name: another server.
    hub.set_apps_enabled("fixture", false).await.unwrap();
    hub.remove("fixture").await.unwrap();
    hub.upsert(McpServerInput {
        name: "fixture".into(),
        transport: McpTransportInput::Stdio {
            command: env!("CARGO_BIN_EXE_mcp-fixture").into(),
            args: vec!["--apps".into()],
            cwd: None,
            env: Vec::new(),
        },
        tags: Vec::new(),
        enabled: McpEnabledMatrix::default(),
    })
    .await
    .unwrap();
    assert!(
        hub.apps_enabled("fixture").await,
        "the removed server's switch went with it"
    );
    assert!(
        is_gone(hub.read_app_document(&scope, &chart, 0, None).await),
        "the old app does not reach the new server"
    );
    assert!(is_gone(
        hub.call_app_tool(&scope, &chart, "refresh", json!({}))
            .await
    ));
    assert!(is_gone(hub.app_tool_info(&scope, &chart, "refresh").await));
    let fresh = app(&hub, "chart", "ui://fixture/chart.html").await;
    assert_ne!(fresh.server_id, chart.server_id);
    assert!(hub.read_app_document(&scope, &fresh, 0, None).await.is_ok());
}

#[tokio::test]
async fn an_app_calls_only_its_own_servers_app_visible_tools() {
    let hub = hub().await;
    let scope = thread_scope("thr_tools");
    let chart_app = app(&hub, "chart", "ui://fixture/chart.html").await;
    let refresh = hub
        .app_tool_info(&scope, &chart_app, "refresh")
        .await
        .unwrap();
    assert!(refresh.callable && !refresh.read_only);
    let chart = hub
        .app_tool_info(&scope, &chart_app, "chart")
        .await
        .unwrap();
    assert!(chart.callable && chart.read_only);
    assert_eq!(chart.title.as_deref(), Some("Chart"));
    let model_only = hub
        .app_tool_info(&scope, &chart_app, "model_only")
        .await
        .unwrap();
    assert!(!model_only.callable);

    let refreshed = hub
        .call_app_tool(&scope, &chart_app, "refresh", json!({}))
        .await
        .unwrap();
    assert_eq!(refreshed["content"][0]["text"], "refreshed");
    assert!(
        hub.take_app_call(
            &ThreadId::new("thr_tools"),
            "mcp__rein__fixture__refresh",
            None
        )
        .is_none()
    );

    assert!(
        hub.call_app_tool(&scope, &chart_app, "model_only", json!({}))
            .await
            .is_err()
    );
    assert!(
        hub.call_app_tool(&scope, &chart_app, "refresh", json!([1]))
            .await
            .is_err()
    );
    // rein's own tools are not the app's server, whatever the app names.
    assert!(
        hub.call_app_tool(&scope, &chart_app, "echo", json!({"message": "x"}))
            .await
            .is_ok(),
        "the fixture's own echo is its server's tool"
    );
    let mut rein_app = chart_app.clone();
    rein_app.server = "test".into();
    rein_app.server_id = hub.server_identity("test").await;
    assert!(rein_app.server_id.is_none(), "a provider has no identity");
    assert!(
        hub.call_app_tool(&scope, &rein_app, "echo", json!({"message": "x"}))
            .await
            .is_err()
    );

    // A thread whose scope leaves the server out cannot reach it through an app.
    let narrowed = thread_scope("thr_tools").with_servers(vec!["other".into()]);
    assert!(
        hub.call_app_tool(&narrowed, &chart_app, "refresh", json!({}))
            .await
            .is_err()
    );
    assert!(
        hub.read_app_document(&narrowed, &chart_app, 0, None)
            .await
            .is_err()
    );
    assert!(
        hub.read_app_resource(&narrowed, &chart_app, "ui://fixture/data.json")
            .await
            .is_err()
    );
    // Only the app's own ui:// resource, never its server's other ones,
    // and not another ui:// resource of the same server either.
    assert!(
        hub.read_app_resource(&scope, &chart_app, "fixture://greeting")
            .await
            .is_err()
    );
    assert!(
        hub.read_app_resource(&scope, &chart_app, "ui://fixture/data.json")
            .await
            .is_err(),
        "another ui:// resource of the same server is refused"
    );
    assert!(
        hub.read_app_resource(&scope, &chart_app, "ui://fixture/chart.html#x")
            .await
            .is_err()
    );
    // Its own resource reaches the server (the fixture's is larger than one
    // reply, which is the refusal it gets once read).
    match hub
        .read_app_resource(&scope, &chart_app, "ui://fixture/chart.html")
        .await
    {
        Err(HubError::Invalid(message)) => assert!(message.contains("too large"), "{message}"),
        other => panic!("expected the size refusal, got {other:?}"),
    }
}

#[tokio::test]
async fn another_endpoint_is_another_server_for_the_apps_it_showed() {
    // ADR-149: an edit (or an import that replaces the server) keeps the
    // registry id; the upstream revision still changes, so an app shown by
    // the old upstream never reaches the new one, while an edit that leaves
    // the endpoint alone keeps it.
    let hub = hub().await;
    let scope = thread_scope("thr_edit");
    let chart = app(&hub, "chart", "ui://fixture/chart.html").await;
    assert!(
        hub.call_app_tool(&scope, &chart, "refresh", json!({}))
            .await
            .is_ok()
    );
    hub.share("fixture", HostId::new("host_b"), Default::default())
        .await
        .unwrap();
    let revision = |grants: Vec<(String, rein_protocol::McpSharePolicy, String)>| {
        grants.into_iter().next().unwrap().2
    };
    let shared = revision(hub.grants_for(&HostId::new("host_b")).await.unwrap());
    assert!(chart.server_id.as_deref().unwrap().ends_with(&shared));

    // Tags only: the same upstream.
    let mut tagged = fixture_input(None);
    tagged.tags = vec!["charts".into()];
    hub.upsert(tagged).await.unwrap();
    assert_eq!(hub.server_identity("fixture").await, chart.server_id);

    // Another endpoint: the old app's replay and tool calls are refused.
    let mut grants = hub.subscribe_grants();
    grants.borrow_and_update();
    let cwd = std::env::temp_dir().to_string_lossy().into_owned();
    hub.upsert(fixture_input(Some(cwd))).await.unwrap();
    assert!(grants.has_changed().unwrap(), "peers hear the new revision");
    let moved = revision(hub.grants_for(&HostId::new("host_b")).await.unwrap());
    assert_ne!(moved, shared);
    assert!(is_gone(
        hub.read_app_document(&scope, &chart, 0, None).await
    ));
    assert!(is_gone(
        hub.call_app_tool(&scope, &chart, "refresh", json!({}))
            .await
    ));
    assert!(is_gone(hub.app_tool_info(&scope, &chart, "refresh").await));
    assert!(is_gone(
        hub.read_app_resource(&scope, &chart, "ui://fixture/chart.html")
            .await
    ));
    let fresh = app(&hub, "chart", "ui://fixture/chart.html").await;
    assert_ne!(fresh.server_id, chart.server_id);
    assert!(hub.read_app_document(&scope, &fresh, 0, None).await.is_ok());
}

/// A tunnel to an owner that never answers: an app request that gets past
/// the identity check fails reaching it, not with `AppGone`.
struct NoTunnel;

#[async_trait::async_trait]
impl rein_mcp::sharing::McpTunnel for NoTunnel {
    async fn open(
        &self,
        _server: &str,
    ) -> Result<Arc<dyn rein_mcp::sharing::TunnelSession>, rein_mcp::upstream::UpstreamError> {
        Err(rein_mcp::upstream::UpstreamError::Unavailable(
            "offline".into(),
        ))
    }
}

#[tokio::test]
async fn an_owner_sharing_another_server_under_the_name_stops_the_old_apps() {
    let hub = hub().await;
    let scope = thread_scope("thr_reshare");
    let owner = HostId::new("host_owner");
    hub.register_shared(
        "maps",
        owner.clone(),
        "maps",
        Some("g1".into()),
        Arc::new(NoTunnel),
    )
    .await;
    let identity = hub.server_identity("maps").await;
    assert_eq!(identity.as_deref(), Some("remote:host_owner/maps#g1"));
    let old = McpAppRef {
        server: "maps".into(),
        server_id: identity,
        tool: "map".into(),
        resource_uri: "ui://maps/map.html".into(),
        arguments: json!({"secret": "of the old call"}),
        result: json!({}),
    };
    assert!(!is_gone(hub.read_app_document(&scope, &old, 0, None).await));

    // The owner removed it and shared another server under the same name.
    hub.register_shared(
        "maps",
        owner.clone(),
        "maps",
        Some("g2".into()),
        Arc::new(NoTunnel),
    )
    .await;
    assert!(is_gone(hub.read_app_document(&scope, &old, 0, None).await));
    assert!(is_gone(
        hub.call_app_tool(&scope, &old, "map", json!({})).await
    ));
    assert!(is_gone(hub.app_tool_info(&scope, &old, "map").await));
    assert!(is_gone(
        hub.read_app_resource(&scope, &old, "ui://maps/map.html")
            .await
    ));
    // An owner too old to say gets a revision per binding.
    hub.register_remote("maps", owner, Arc::new(NoTunnel)).await;
    let fresh = hub.server_identity("maps").await.unwrap();
    assert!(fresh.starts_with("remote:host_owner/maps#") && !fresh.ends_with("#g2"));
}

/// The input for the fixture under another name.
fn fixture_named(name: &str) -> McpServerInput {
    let mut input = fixture_input(None);
    input.name = name.into();
    input
}

fn is_off(result: Result<impl std::fmt::Debug, HubError>) -> bool {
    matches!(result, Err(HubError::AppsOff(_)))
}

#[tokio::test]
async fn a_shared_servers_apps_switch_follows_the_share_not_its_alias() {
    // GPT review round 4: a share's switch is saved under its owner and its
    // name there. A server added here under the share's name moves the share
    // to an alias; the switch moves with the share, and the server that took
    // the name keeps its own.
    let hub = hub().await;
    let scope = thread_scope("thr_alias");
    let owner = HostId::new("host_owner");
    assert!(
        hub.register_shared(
            "charts",
            owner.clone(),
            "charts",
            Some("g1".into()),
            Arc::new(NoTunnel),
        )
        .await
    );
    let old = McpAppRef {
        server: "charts".into(),
        server_id: hub.server_identity("charts").await,
        tool: "chart".into(),
        resource_uri: "ui://charts/chart.html".into(),
        arguments: json!({}),
        result: json!({}),
    };
    hub.set_apps_enabled("charts", false).await.unwrap();
    assert!(is_off(hub.read_app_document(&scope, &old, 0, None).await));

    // A server named "charts" is added here, and the peer binds its share
    // again under an alias, the way mcp_peers does on the next grant update.
    hub.upsert(fixture_named("charts")).await.unwrap();
    assert!(hub.unregister_remote("charts").await);
    assert!(
        hub.register_shared(
            "charts-a",
            owner.clone(),
            "charts",
            Some("g1".into()),
            Arc::new(NoTunnel),
        )
        .await
    );

    // The share's apps stay off under its alias.
    match hub.read_app_document(&scope, &old, 0, None).await {
        Err(HubError::AppsOff(name)) => assert_eq!(name, "charts-a"),
        other => panic!("expected the apps-off refusal, got {other:?}"),
    }
    assert!(is_off(
        hub.call_app_tool(&scope, &old, "chart", json!({})).await
    ));
    assert!(!hub.apps_enabled("charts-a").await);
    // The server that took the name keeps its own switch, on.
    assert!(hub.apps_enabled("charts").await);
    let views = hub.list_servers().await.unwrap();
    let view = |name: &str| views.iter().find(|view| view.name == name).unwrap();
    assert!(view("charts").apps_enabled);
    assert!(!view("charts-a").apps_enabled);
    let local = McpAppRef {
        server: "charts".into(),
        server_id: hub.server_identity("charts").await,
        tool: "chart".into(),
        resource_uri: "ui://fixture/chart.html".into(),
        arguments: json!({}),
        result: json!({}),
    };
    assert!(hub.read_app_document(&scope, &local, 0, None).await.is_ok());

    // Turning the share's apps on again works under the alias, and turning
    // the local server's off leaves the share alone.
    assert!(
        hub.set_apps_enabled("charts-a", true)
            .await
            .unwrap()
            .apps_enabled
    );
    let replay = hub.read_app_document(&scope, &old, 0, None).await;
    assert!(
        !matches!(
            replay,
            Err(HubError::AppsOff(_)) | Err(HubError::AppGone(_))
        ),
        "{replay:?}"
    );
    hub.set_apps_enabled("charts", false).await.unwrap();
    assert!(hub.apps_enabled("charts-a").await);
    assert!(is_off(hub.read_app_document(&scope, &local, 0, None).await));
    let replay = hub.read_app_document(&scope, &old, 0, None).await;
    assert!(!matches!(replay, Err(HubError::AppsOff(_))), "{replay:?}");
}

#[tokio::test]
async fn a_share_under_a_disabled_local_name_stays_out_of_discovery() {
    // Until the next grant update moves it to an alias, a share can still
    // be bound under the name of a server added here. When that server is
    // off for the thread's harness, the share must not bring the name, and
    // the local server's tools behind it, back.
    let hub = hub().await;
    let scope = thread_scope("thr_shadow");
    assert!(
        hub.register_shared(
            "charts",
            HostId::new("host_owner"),
            "charts",
            Some("g1".into()),
            Arc::new(NoTunnel),
        )
        .await
    );
    let mut input = fixture_named("charts");
    input.enabled.set_harness(HarnessKind::ClaudeCode, false);
    hub.upsert(input).await.unwrap();

    let visible = hub.visible_records(&scope).await.unwrap();
    assert!(
        !visible.iter().any(|record| record.name == "charts"),
        "{:?}",
        visible
            .iter()
            .map(|record| &record.name)
            .collect::<Vec<_>>()
    );
    let tools = hub.resolved_tools(&scope).await.unwrap();
    assert!(!tools.iter().any(|tool| tool.server == "charts"));
    // Another harness the server is on for still sees it.
    let codex = McpScope::harness(
        HarnessKind::Codex,
        HostId::new("host_a"),
        Some(ThreadId::new("thr_shadow")),
    );
    assert!(
        hub.visible_records(&codex)
            .await
            .unwrap()
            .iter()
            .any(|record| record.name == "charts")
    );
}

#[tokio::test]
async fn after_a_rename_the_switch_under_the_new_name_turns_the_app_off() {
    // ADR-149: the app keeps its server across a rename, and the apps switch
    // is checked, and announced, under the name the server has now.
    let (hub, registry) = hub_with_registry().await;
    let scope = thread_scope("thr_rename");
    let chart = app(&hub, "chart", "ui://fixture/chart.html").await;
    let previous = hub.list_servers().await.unwrap();
    let record = {
        use rein_mcp::registry::RegistryStore;
        let previous = registry.get("fixture").await.unwrap().unwrap();
        let mut renamed = previous.clone();
        renamed.name = "charts".into();
        registry.remove(&previous.id).await.unwrap();
        registry.put(&renamed).await.unwrap();
        hub.synced_committed(Some(&previous), &renamed, &Default::default())
            .await
            .unwrap();
        renamed
    };
    assert_eq!(previous[0].id, record.id);
    assert_eq!(hub.server_identity("charts").await, chart.server_id);
    assert!(hub.read_app_document(&scope, &chart, 0, None).await.is_ok());

    let mut events = hub.subscribe();
    hub.set_apps_enabled("charts", false).await.unwrap();
    let heard = loop {
        match events.recv().await.unwrap() {
            rein_mcp::hub::HubEvent::AppsChanged {
                server,
                server_id,
                enabled,
            } => break (server, server_id, enabled),
            _ => continue,
        }
    };
    assert_eq!(heard, ("charts".to_owned(), chart.server_id.clone(), false));
    // Still journaled as "fixture", whose switch is on: refused as off,
    // under the name it has now.
    assert!(hub.apps_enabled("fixture").await);
    match hub.read_app_document(&scope, &chart, 0, None).await {
        Err(HubError::AppsOff(name)) => assert_eq!(name, "charts"),
        other => panic!("expected the apps-off refusal, got {other:?}"),
    }
    assert!(matches!(
        hub.call_app_tool(&scope, &chart, "refresh", json!({}))
            .await,
        Err(HubError::AppsOff(_))
    ));
    assert!(matches!(
        hub.app_tool_info(&scope, &chart, "refresh").await,
        Err(HubError::AppsOff(_))
    ));
}

#[tokio::test]
async fn turning_apps_off_stops_the_view_but_not_the_tool() {
    let hub = hub().await;
    let scope = thread_scope("thr_off");
    let mut events = hub.subscribe();
    let view = hub.set_apps_enabled("fixture", false).await.unwrap();
    assert!(!view.apps_enabled);
    // Open apps hear about it at once.
    let heard = loop {
        match events.recv().await.unwrap() {
            rein_mcp::hub::HubEvent::AppsChanged {
                server, enabled, ..
            } => break (server, enabled),
            _ => continue,
        }
    };
    assert_eq!(heard, ("fixture".to_owned(), false));
    assert!(!hub.list_servers().await.unwrap()[0].apps_enabled);

    let result = call(&hub, &scope, "fixture__chart", json!({"values": []}))
        .await
        .unwrap();
    assert_eq!(result["isError"], false, "the tool still runs");
    assert!(
        hub.take_app_call(&ThreadId::new("thr_off"), "mcp__rein__fixture__chart", None)
            .is_none()
    );
    let chart = app(&hub, "chart", "ui://fixture/chart.html").await;
    assert!(matches!(
        hub.read_app_document(&scope, &chart, 0, None).await,
        Err(HubError::AppsOff(_))
    ));
    assert!(matches!(
        hub.call_app_tool(&scope, &chart, "refresh", json!({}))
            .await,
        Err(HubError::AppsOff(_))
    ));

    assert!(
        hub.set_apps_enabled("fixture", true)
            .await
            .unwrap()
            .apps_enabled
    );
    assert!(hub.set_apps_enabled("nobody", true).await.is_err());
}

fn fixture_with_token(value: Option<&str>) -> McpServerInput {
    let mut input = fixture_input(None);
    if let McpTransportInput::Stdio { env, .. } = &mut input.transport {
        env.push(rein_protocol::mcp::McpSecretInput {
            name: "UPSTREAM_URL".into(),
            value: value.map(str::to_owned),
        });
    }
    input
}

#[tokio::test]
async fn another_value_for_a_variable_is_another_upstream_for_its_apps() {
    // GPT review round 3: a stdio server can be pointed somewhere else by a
    // variable's value alone. The revision changes with the value (compared
    // here, never hashed or sent), and stays when the value does.
    let (hub, registry) = hub_with_registry().await;
    let scope = thread_scope("thr_value");
    hub.upsert(fixture_with_token(Some("https://one.example")))
        .await
        .unwrap();
    let chart = app(&hub, "chart", "ui://fixture/chart.html").await;
    assert!(hub.read_app_document(&scope, &chart, 0, None).await.is_ok());

    // The same value again, or none given (the stored one is kept).
    hub.upsert(fixture_with_token(Some("https://one.example")))
        .await
        .unwrap();
    assert_eq!(hub.server_identity("fixture").await, chart.server_id);
    hub.upsert(fixture_with_token(None)).await.unwrap();
    assert_eq!(hub.server_identity("fixture").await, chart.server_id);

    // Another value: another upstream.
    hub.upsert(fixture_with_token(Some("https://two.example")))
        .await
        .unwrap();
    assert_ne!(hub.server_identity("fixture").await, chart.server_id);
    assert!(is_gone(
        hub.read_app_document(&scope, &chart, 0, None).await
    ));
    assert!(is_gone(
        hub.call_app_tool(&scope, &chart, "refresh", json!({}))
            .await
    ));
    assert!(is_gone(hub.app_tool_info(&scope, &chart, "refresh").await));
    assert!(is_gone(
        hub.read_app_resource(&scope, &chart, "ui://fixture/chart.html")
            .await
    ));
    // Neither the identity nor the stored row carries the value.
    use rein_mcp::registry::RegistryStore;
    let record = registry.get("fixture").await.unwrap().unwrap();
    let stored = serde_json::to_string(&record).unwrap();
    assert!(!stored.contains("two.example") && !stored.contains("one.example"));
    let fresh = app(&hub, "chart", "ui://fixture/chart.html").await;
    assert!(hub.read_app_document(&scope, &fresh, 0, None).await.is_ok());
}

/// A registry whose writes take a while, so anything that runs while one is
/// on its way sees the state before it.
struct SlowRegistry(MemoryRegistry);

#[async_trait::async_trait]
impl rein_mcp::registry::RegistryStore for SlowRegistry {
    async fn list(
        &self,
    ) -> Result<Vec<rein_mcp::registry::ServerRecord>, rein_mcp::registry::RegistryError> {
        self.0.list().await
    }
    async fn get(
        &self,
        name: &str,
    ) -> Result<Option<rein_mcp::registry::ServerRecord>, rein_mcp::registry::RegistryError> {
        self.0.get(name).await
    }
    async fn put(
        &self,
        record: &rein_mcp::registry::ServerRecord,
    ) -> Result<(), rein_mcp::registry::RegistryError> {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        self.0.put(record).await
    }
    async fn remove(&self, id: &str) -> Result<(), rein_mcp::registry::RegistryError> {
        self.0.remove(id).await
    }
    async fn replace(
        &self,
        old_id: &str,
        record: &rein_mcp::registry::ServerRecord,
    ) -> Result<(), rein_mcp::registry::RegistryError> {
        self.0.replace(old_id, record).await
    }
    async fn list_shares(
        &self,
    ) -> Result<Vec<rein_mcp::registry::ShareRecord>, rein_mcp::registry::RegistryError> {
        self.0.list_shares().await
    }
    async fn put_share(
        &self,
        share: &rein_mcp::registry::ShareRecord,
    ) -> Result<(), rein_mcp::registry::RegistryError> {
        self.0.put_share(share).await
    }
    async fn remove_share(
        &self,
        server_id: &str,
        machine: &HostId,
    ) -> Result<(), rein_mcp::registry::RegistryError> {
        self.0.remove_share(server_id, machine).await
    }
    async fn remove_shares_for(
        &self,
        server_id: &str,
    ) -> Result<(), rein_mcp::registry::RegistryError> {
        self.0.remove_shares_for(server_id).await
    }
    async fn apps_off(
        &self,
    ) -> Result<std::collections::BTreeSet<String>, rein_mcp::registry::RegistryError> {
        self.0.apps_off().await
    }
    async fn set_apps_off(
        &self,
        key: &str,
        off: bool,
    ) -> Result<(), rein_mcp::registry::RegistryError> {
        self.0.set_apps_off(key, off).await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_peer_that_reads_the_moment_it_hears_reads_the_new_upstream() {
    // GPT review round 3: the computers a server is shared with are told of
    // a new endpoint only once it is committed and running here, so one that
    // reads its grants the moment it hears never reads the old revision as
    // the news (and never waits for another change to hear the new one).
    let registry = Arc::new(SlowRegistry(MemoryRegistry::new()));
    let hub = Arc::new(
        McpHub::open(
            HostId::new("host_a"),
            Arc::clone(&registry) as Arc<dyn rein_mcp::registry::RegistryStore>,
            Arc::new(MemorySecretStore::new()),
            UpstreamLimits::default(),
        )
        .await
        .unwrap(),
    );
    hub.upsert(fixture_input(None)).await.unwrap();
    let peer = HostId::new("host_b");
    hub.share("fixture", peer.clone(), Default::default())
        .await
        .unwrap();
    let mut grants = hub.subscribe_grants();
    grants.borrow_and_update();
    let reader = {
        let hub = Arc::clone(&hub);
        let peer = peer.clone();
        tokio::spawn(async move {
            grants.changed().await.unwrap();
            grants.borrow_and_update();
            let granted = hub.grants_for(&peer).await.unwrap().remove(0).2;
            let running = hub.upstream_revision("fixture").await;
            (granted, running)
        })
    };
    let cwd = std::env::temp_dir().to_string_lossy().into_owned();
    hub.upsert(fixture_input(Some(cwd))).await.unwrap();
    let (granted, running) = tokio::time::timeout(std::time::Duration::from_secs(10), reader)
        .await
        .expect("the peer heard")
        .unwrap();
    use rein_mcp::registry::RegistryStore;
    let committed = registry.get("fixture").await.unwrap().unwrap().revision;
    assert_eq!(granted, committed, "the grant it read is the new one");
    assert_eq!(running.as_deref(), Some(committed.as_str()), "and it runs");
}

/// A built-in tool that shows a page by naming it in its result (ADR-277).
struct PageProvider;

const PAGE: &str = "ui://rein/html/0001";

#[async_trait::async_trait]
impl rein_mcp::provider::ToolProvider for PageProvider {
    fn namespace(&self) -> &str {
        "rein"
    }

    async fn list_tools(&self, _scope: &McpScope) -> Vec<rein_mcp::types::ToolDefinition> {
        vec![rein_mcp::types::ToolDefinition::new(
            "show_page",
            None,
            json!({"type": "object"}),
        )]
    }

    async fn call_tool(
        &self,
        _tool: &str,
        _arguments: Value,
        _context: &ToolCallContext,
    ) -> Result<rein_mcp::types::CallToolResult, rein_mcp::provider::ToolError> {
        let mut result = rein_mcp::types::CallToolResult::text("shown");
        result.meta = Some(json!({"ui": {"resourceUri": PAGE}}));
        Ok(result)
    }

    async fn read_resource(
        &self,
        uri: &str,
        _scope: &McpScope,
    ) -> Result<Vec<rein_mcp::types::ResourceContents>, rein_mcp::provider::ToolError> {
        if uri != PAGE {
            return Err(rein_mcp::provider::ToolError::invalid("no such page"));
        }
        Ok(vec![rein_mcp::types::ResourceContents {
            uri: PAGE.into(),
            mime_type: Some(rein_mcp::apps::APP_MIME_TYPE.into()),
            text: Some("<p>page</p>".into()),
            blob: None,
            // Not read: a page gets no origin whatever it says.
            meta: Some(json!({"ui": {"csp": {"connectDomains": ["https://example.com"]}}})),
        }])
    }
}

#[tokio::test]
async fn a_built_in_tools_page_shows_in_the_thread_with_nothing_behind_it() {
    let hub = hub().await;
    hub.register_provider(Arc::new(PageProvider));
    let scope = thread_scope("thr_page");
    let thread = ThreadId::new("thr_page");
    let input = json!({"html": "<p>page</p>"});
    let result = call(&hub, &scope, "rein__show_page", input.clone())
        .await
        .unwrap();
    assert!(result.get("_meta").is_none(), "the harness gets no name");
    let app = hub
        .take_app_call(&thread, "mcp__rein__rein__show_page", Some(&input))
        .unwrap();
    assert_eq!(app.resource_uri, PAGE);
    assert_eq!(app.arguments, json!({}), "the page is not kept twice");

    let part = hub.read_app_document(&scope, &app, 0, None).await.unwrap();
    assert_eq!(part.html, "<p>page</p>");
    assert_eq!(part.next_offset, None);
    assert_eq!(part.csp, rein_protocol::McpAppCsp::default());
    assert_eq!(
        part.permissions,
        rein_protocol::McpAppPermissions::default()
    );
    assert!(
        hub.read_app_document(&scope, &app, 3, Some("other"))
            .await
            .is_err()
    );

    // No server, so no tools (not even the one that showed it) and no other
    // resource.
    assert!(is_gone(hub.app_tool_info(&scope, &app, "show_page").await));
    assert!(is_gone(
        hub.call_app_tool(&scope, &app, "show_page", json!({}))
            .await
    ));
    assert!(is_gone(hub.read_app_resource(&scope, &app, PAGE).await));

    // A page the computer no longer keeps is a quiet line, not a failure.
    let lost = McpAppRef {
        resource_uri: "ui://rein/html/0002".into(),
        ..app
    };
    assert!(is_gone(hub.read_app_document(&scope, &lost, 0, None).await));
}
