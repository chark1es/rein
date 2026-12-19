//! Notifications a harness sends to the hub that the hub has no use for.
//!
//! Antigravity's MCP client (the Go MCP SDK) sends
//! `notifications/roots/list_changed` to every server it connects to, with no
//! session id and no request metadata, and drops the connection when the
//! server answers anything but `202` (t3code #36439). The hub must accept any
//! notification quietly and keep serving the session afterwards.

use std::sync::Arc;

use rein_mcp::hub::McpHub;
use rein_mcp::provider::EchoProvider;
use rein_mcp::registry::MemoryRegistry;
use rein_mcp::secrets::MemorySecretStore;
use rein_mcp::session::McpScope;
use rein_mcp::upstream::UpstreamLimits;
use rein_protocol::{HarnessKind, HostId, ThreadId};
use serde_json::{Value, json};

async fn serve() -> (String, String) {
    let hub = Arc::new(
        McpHub::open(
            HostId::new("host_a"),
            Arc::new(MemoryRegistry::new()) as Arc<dyn rein_mcp::registry::RegistryStore>,
            Arc::new(MemorySecretStore::new()),
            UpstreamLimits::default(),
        )
        .await
        .unwrap(),
    );
    hub.register_provider(Arc::new(EchoProvider::new("test")));
    hub.start();
    let scope = McpScope::harness(
        HarnessKind::Antigravity,
        HostId::new("host_a"),
        Some(ThreadId::new("thr_roots")),
    );
    let token = hub.issue_session(scope).token;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = rein_mcp::server::router(Arc::clone(&hub));
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (format!("http://{address}/mcp"), token)
}

#[tokio::test]
async fn a_roots_notification_is_accepted_and_the_session_keeps_working() {
    let (url, token) = serve().await;
    let client = reqwest::Client::new();
    for (body, protocol) in [
        (
            json!({"jsonrpc": "2.0", "method": "notifications/roots/list_changed", "params": {}}),
            "2026-07-28",
        ),
        (
            json!({"jsonrpc": "2.0", "method": "notifications/roots/list_changed"}),
            "2025-06-18",
        ),
    ] {
        let response = client
            .post(&url)
            .bearer_auth(&token)
            .header("accept", "application/json, text/event-stream")
            .header("mcp-method", "notifications/roots/list_changed")
            .header("mcp-protocol-version", protocol)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::ACCEPTED, "{body}");
        assert_eq!(response.text().await.unwrap(), "");
    }

    let listed: Value = client
        .post(&url)
        .bearer_auth(&token)
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        listed["result"]["tools"].is_array(),
        "the session still answers after the notification: {listed}"
    );

    // A notification still needs the session's token.
    let refused = client
        .post(&url)
        .json(&json!({"jsonrpc": "2.0", "method": "notifications/roots/list_changed"}))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), reqwest::StatusCode::UNAUTHORIZED);
}
