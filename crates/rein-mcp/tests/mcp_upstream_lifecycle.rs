//! A stdio MCP server's lifecycle through the hub's upstream manager
//! (ADR-224): a server that crashes is started again, and a call the caller
//! stops is cancelled on the server too.
//!
//! The server is the real `mcp-fixture` child process, so these cover the
//! spawn, the pipes and the exit exactly as a user's `npx` server sees them.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use rein_mcp::provider::ToolCallContext;
use rein_mcp::session::McpScope;
use rein_mcp::upstream::{UpstreamConfig, UpstreamError, UpstreamLimits, UpstreamManager};
use rein_protocol::{HostId, McpServerStatusKind};
use serde_json::{Value, json};

fn fixture() -> UpstreamConfig {
    UpstreamConfig::Stdio {
        command: env!("CARGO_BIN_EXE_mcp-fixture").into(),
        args: Vec::new(),
        cwd: None,
        env: BTreeMap::new(),
    }
}

/// No restart delay, so a test never waits out a backoff.
fn limits() -> UpstreamLimits {
    UpstreamLimits {
        restart_base: Duration::ZERO,
        restart_max: Duration::ZERO,
        ..UpstreamLimits::default()
    }
}

fn context() -> ToolCallContext {
    ToolCallContext::new(
        McpScope::client(HostId::new("host_a")),
        "fixture",
        Duration::from_secs(30),
    )
}

async fn echo(manager: &UpstreamManager, message: &str) -> Result<String, UpstreamError> {
    let result = manager
        .call_tool("fixture", "echo", json!({"message": message}), &context())
        .await?;
    Ok(result.text_output())
}

/// Regression: a stdio server that crashed stayed "Ready" and every later
/// call failed with "could not write to the child: Broken pipe" until the
/// person changed its settings or restarted the daemon. Now the failed call
/// takes it out of service and the next call starts a new one.
#[tokio::test]
async fn a_server_that_crashes_mid_call_is_started_again() {
    let manager = UpstreamManager::with_factory(
        Arc::new(rein_mcp::upstream::DefaultUpstreamFactory),
        limits(),
    );
    manager.upsert("fixture", fixture()).await;
    assert_eq!(echo(&manager, "first").await.unwrap(), "first");

    let crashed = manager
        .call_tool("fixture", "crash", json!({}), &context())
        .await;
    assert!(
        matches!(crashed, Err(UpstreamError::Transport(_))),
        "the crash is a transport failure: {crashed:?}"
    );
    assert_eq!(
        manager.status("fixture").await.status,
        McpServerStatusKind::Error,
        "the dead server is no longer shown as ready"
    );

    assert_eq!(
        echo(&manager, "again").await.unwrap(),
        "again",
        "the next call runs on a new server"
    );
    assert_eq!(
        manager.status("fixture").await.status,
        McpServerStatusKind::Ready
    );
}

/// A server that exits between calls (killed, out of memory) is noticed
/// by the health check, which treats the broken pipe as unhealthy instead
/// of an answer, and is started again.
#[tokio::test]
async fn the_health_check_restarts_a_server_that_exited_between_calls() {
    let manager = UpstreamManager::with_factory(
        Arc::new(rein_mcp::upstream::DefaultUpstreamFactory),
        limits(),
    );
    manager.upsert("fixture", fixture()).await;
    manager
        .call_tool("fixture", "exit_after_reply", json!({}), &context())
        .await
        .expect("it answers before it exits");
    // Let the reader see the end of its output.
    tokio::time::sleep(Duration::from_millis(300)).await;

    manager.health_tick().await;
    assert_eq!(
        manager.status("fixture").await.status,
        McpServerStatusKind::Error,
        "a server that exited is unhealthy"
    );
    manager.health_tick().await;
    assert_eq!(
        manager.status("fixture").await.status,
        McpServerStatusKind::Ready,
        "the next tick starts it again"
    );
    assert_eq!(echo(&manager, "back").await.unwrap(), "back");
}

/// A use between the exit and the next health tick starts the server at
/// once instead of failing on the dead pipe.
#[tokio::test]
async fn a_call_after_the_server_exited_starts_a_new_one() {
    let manager = UpstreamManager::with_factory(
        Arc::new(rein_mcp::upstream::DefaultUpstreamFactory),
        UpstreamLimits::default(),
    );
    manager.upsert("fixture", fixture()).await;
    manager
        .call_tool("fixture", "exit_after_reply", json!({}), &context())
        .await
        .expect("it answers before it exits");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(echo(&manager, "fresh").await.unwrap(), "fresh");
}

fn cancelled_ids(result: &rein_mcp::types::CallToolResult) -> Vec<Value> {
    result
        .structured_content
        .as_ref()
        .and_then(|value| value.get("ids"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// Regression: a Stop dropped the hub's wait but never told the server, so
/// a long tool (a build, a browser run) kept going, and the waiter stayed
/// in the pending map. Now the server gets `notifications/cancelled`.
#[tokio::test]
async fn a_stopped_call_is_cancelled_on_the_server() {
    let manager = Arc::new(UpstreamManager::with_factory(
        Arc::new(rein_mcp::upstream::DefaultUpstreamFactory),
        UpstreamLimits::default(),
    ));
    manager.upsert("fixture", fixture()).await;
    let first = echo(&manager, "warm").await.unwrap();
    assert_eq!(first, "warm");

    let context = context();
    let cancel = context.cancel.clone();
    let call = {
        let manager = Arc::clone(&manager);
        tokio::spawn(async move {
            manager
                .call_tool("fixture", "hang", json!({}), &context)
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    cancel.cancel();
    let stopped = tokio::time::timeout(Duration::from_secs(5), call)
        .await
        .expect("a stopped call returns at once")
        .unwrap();
    assert!(matches!(stopped, Err(UpstreamError::Cancelled)));

    // The cancel is written from a spawned task; give it a moment.
    let mut ids = Vec::new();
    for _ in 0..50 {
        let result = manager
            .call_tool("fixture", "cancelled", json!({}), &self::context())
            .await
            .unwrap();
        ids = cancelled_ids(&result);
        if !ids.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(ids.len(), 1, "the server heard of the cancel once: {ids:?}");
    assert!(ids[0].is_i64(), "it names the request: {ids:?}");
}
