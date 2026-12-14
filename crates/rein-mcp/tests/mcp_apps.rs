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
    let hub = Arc::new(
        McpHub::open(
            HostId::new("host_a"),
            Arc::new(MemoryRegistry::new()),
            Arc::new(MemorySecretStore::new()),
            UpstreamLimits::default(),
        )
        .await
        .unwrap(),
    );
    hub.register_provider(Arc::new(EchoProvider::new("test")));
    hub.start();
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
    hub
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
        hub.read_app_document(&scope, &chart, 0, None)
            .await
            .is_err(),
        "the old app does not reach the new server"
    );
    assert!(
        hub.call_app_tool(&scope, &chart, "refresh", json!({}))
            .await
            .is_err()
    );
    assert!(
        !hub.app_tool_info(&scope, &chart, "refresh")
            .await
            .unwrap()
            .callable
    );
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
    // Only the server's ui:// resources, never its other ones.
    assert!(
        hub.read_app_resource(&scope, &chart_app, "fixture://greeting")
            .await
            .is_err()
    );
    let contents = hub
        .read_app_resource(&scope, &chart_app, "ui://fixture/data.json")
        .await
        .unwrap();
    assert_eq!(contents[0]["text"], "{\"n\":1}");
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
            rein_mcp::hub::HubEvent::AppsChanged { server, enabled } => break (server, enabled),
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
    assert!(
        hub.read_app_document(&scope, &chart, 0, None)
            .await
            .is_err()
    );
    assert!(
        hub.call_app_tool(&scope, &chart, "refresh", json!({}))
            .await
            .is_err()
    );

    assert!(
        hub.set_apps_enabled("fixture", true)
            .await
            .unwrap()
            .apps_enabled
    );
    assert!(hub.set_apps_enabled("nobody", true).await.is_err());
}
