//! End-to-end coverage for the streamable-HTTP MCP endpoint.
//!
//! The upstream is a real child process ([`mcp-fixture`]) speaking MCP over
//! stdio, so this test covers token auth, the handshake, namespacing, tool
//! calls, resources, prompts and per-session scoping without mocking the
//! transport.

use std::sync::Arc;

use rein_mcp::hub::McpHub;
use rein_mcp::provider::EchoProvider;
use rein_mcp::registry::MemoryRegistry;
use rein_mcp::secrets::MemorySecretStore;
use rein_mcp::session::McpScope;
use rein_mcp::upstream::UpstreamLimits;
use rein_protocol::HarnessKind;
use rein_protocol::HostId;
use rein_protocol::mcp::{McpEnabledMatrix, McpServerInput, McpTransportInput};
use serde_json::{Value, json};

struct Fixture {
    url: String,
    token: String,
    hub: Arc<McpHub>,
    client: reqwest::Client,
}

async fn fixture(scope: McpScope) -> Fixture {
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
            args: Vec::new(),
            cwd: None,
            env: Vec::new(),
        },
        tags: Vec::new(),
        enabled: McpEnabledMatrix::default(),
    })
    .await
    .unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = rein_mcp::server::router(Arc::clone(&hub));
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let token = hub.issue_session(scope).token;
    Fixture {
        url: format!("http://{address}/mcp"),
        token,
        hub,
        client: reqwest::Client::new(),
    }
}

impl Fixture {
    async fn rpc(&self, method: &str, params: Value) -> Value {
        let response = self
            .client
            .post(&self.url)
            .bearer_auth(&self.token)
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200, "HTTP status for {method}");
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["jsonrpc"], "2.0", "body for {method}: {body}");
        body
    }

    async fn call(&self, method: &str, params: Value) -> Value {
        let body = self.rpc(method, params).await;
        assert!(body.get("error").is_none(), "{method} failed: {body}");
        body["result"].clone()
    }
}

fn scope() -> McpScope {
    McpScope::harness(HarnessKind::ClaudeCode, HostId::new("host_a"), None)
}

#[tokio::test]
async fn initialize_advertises_the_hub_and_negotiates_the_revision() {
    let fixture = fixture(scope()).await;
    let response = fixture
        .client
        .post(&fixture.url)
        .bearer_auth(&fixture.token)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"protocolVersion": "2025-03-26", "capabilities": {}}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert!(
        response.headers().contains_key("mcp-session-id"),
        "initialize binds the session id"
    );
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(body["result"]["serverInfo"]["name"], "rein");
    assert_eq!(body["result"]["capabilities"]["tools"]["listChanged"], true);
}

#[tokio::test]
async fn missing_or_wrong_tokens_are_rejected() {
    let fixture = fixture(scope()).await;
    let unauthorized = fixture
        .client
        .post(&fixture.url)
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}))
        .send()
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), 401);

    let forged = fixture
        .client
        .post(&fixture.url)
        .bearer_auth("h4rn_mcp_not-a-real-token")
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}))
        .send()
        .await
        .unwrap();
    assert_eq!(forged.status(), 401);
}

#[tokio::test]
async fn tools_are_namespaced_and_reach_a_real_stdio_upstream() {
    let fixture = fixture(scope()).await;
    let listed = fixture.call("tools/list", json!({})).await;
    let names: Vec<&str> = listed["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"rein__echo"));
    assert!(names.contains(&"fixture__echo"));
    assert!(names.contains(&"fixture__fail"));

    let echoed = fixture
        .call(
            "tools/call",
            json!({"name": "fixture__echo", "arguments": {"message": "hello hub"}}),
        )
        .await;
    assert_eq!(echoed["content"][0]["text"], "hello hub");
    assert_eq!(echoed["isError"], false);

    let failed = fixture
        .call(
            "tools/call",
            json!({"name": "fixture__fail", "arguments": {}}),
        )
        .await;
    assert_eq!(failed["isError"], true);
    assert_eq!(
        failed["content"][0]["text"],
        "the fixture failed on purpose"
    );

    let unknown = fixture
        .rpc(
            "tools/call",
            json!({"name": "fixture__missing", "arguments": {}}),
        )
        .await;
    assert!(
        unknown["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("no tool named"),
        "unexpected error: {unknown}"
    );
}

#[tokio::test]
async fn resources_and_prompts_are_namespaced_per_server() {
    let fixture = fixture(scope()).await;
    let resources = fixture.call("resources/list", json!({})).await;
    let resource = &resources["resources"][0];
    let uri = resource["uri"].as_str().unwrap();
    assert!(uri.starts_with("rein-resource://fixture/"), "{uri}");

    let read = fixture.call("resources/read", json!({"uri": uri})).await;
    assert_eq!(read["contents"][0]["text"], "hello from the fixture");

    let prompts = fixture.call("prompts/list", json!({})).await;
    let prompt = &prompts["prompts"][0];
    assert_eq!(prompt["name"], "fixture__greet");
    let got = fixture
        .call(
            "prompts/get",
            json!({"name": "fixture__greet", "arguments": {"who": "hub"}}),
        )
        .await;
    assert_eq!(got["messages"][0]["content"]["text"], "hello hub");
}

#[tokio::test]
async fn a_session_only_sees_the_tools_its_scope_allows() {
    let mut scope = scope();
    scope.allowed_tools = Some(vec!["rein__echo".into()]);
    let fixture = fixture(scope).await;
    let listed = fixture.call("tools/list", json!({})).await;
    let names: Vec<&str> = listed["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"rein__echo"));
    assert!(
        !names.contains(&"fixture__echo"),
        "a narrowed session must not call an upstream tool: {names:?}"
    );

    let denied = fixture
        .rpc(
            "tools/call",
            json!({"name": "fixture__echo", "arguments": {"message": "nope"}}),
        )
        .await;
    assert!(denied.get("error").is_some(), "{denied}");
}

#[tokio::test]
async fn deleting_the_session_revokes_the_token() {
    let fixture = fixture(scope()).await;
    fixture.call("tools/list", json!({})).await;
    let deleted = fixture
        .client
        .delete(&fixture.url)
        .bearer_auth(&fixture.token)
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), 204);
    let after = fixture
        .client
        .post(&fixture.url)
        .bearer_auth(&fixture.token)
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}))
        .send()
        .await
        .unwrap();
    assert_eq!(after.status(), 401);

    fixture.hub.shutdown().await;
}

/// ADR-151: a server started with a 1Password value never hands it back
/// through rein: its tool results and errors are scrubbed of it while it
/// runs.
#[tokio::test]
async fn a_held_1password_value_is_scrubbed_from_a_real_server() {
    use rein_mcp::references::live_values;
    use zeroize::Zeroizing;

    // Built at runtime; never a credential-shaped literal.
    let secret = ["opv", &"K7m".repeat(9)].concat();
    let guard = live_values()
        .hold(vec![Zeroizing::new(secret.clone())])
        .expect("held");
    let env = std::collections::BTreeMap::from([("FIXTURE_SECRET".to_owned(), secret.clone())]);
    let (events, _) = tokio::sync::broadcast::channel(16);
    let connected = rein_mcp::upstream::stdio::connect(
        "fixture",
        env!("CARGO_BIN_EXE_mcp-fixture"),
        &[],
        None,
        &env,
        &UpstreamLimits::default(),
        events,
    )
    .await;
    let connected = rein_mcp::upstream::held(connected, guard).expect("connected");
    // GPT P0: the first listing, made inside the connect, is scrubbed too:
    // the echo tool's schema default, a resource's and a prompt's
    // description and the instructions all came from the environment.
    let discovered =
        serde_json::to_string(&(&connected.tools, &connected.resources, &connected.prompts))
            .unwrap();
    assert!(!discovered.contains(&secret), "{discovered}");
    assert_eq!(discovered.matches("[redacted]").count(), 3, "{discovered}");
    assert_eq!(connected.tools.len(), 2);
    assert_eq!(
        connected.tools[0].input_schema["properties"]["token"]["default"],
        "[redacted]"
    );
    assert_eq!(
        connected.upstream.instructions(),
        Some("fixture server [redacted]")
    );
    let upstream = std::sync::Arc::clone(&connected.upstream);
    // A later listing goes through the held transport and is scrubbed too.
    let listed = upstream
        .request("tools/list", json!({}), std::time::Duration::from_secs(10))
        .await
        .expect("tools/list")
        .to_string();
    assert!(!listed.contains(&secret), "{listed}");
    // The guard now lives in the connection: the value stays held.
    assert!(!live_values().redact(&secret).contains(&secret));

    let result = upstream
        .request(
            "tools/call",
            json!({"name": "reveal", "arguments": {}}),
            std::time::Duration::from_secs(10),
        )
        .await
        .expect("reveal");
    let text = result.to_string();
    assert!(!text.contains(&secret), "{text}");
    assert!(text.contains("[redacted]"), "{text}");

    let error = upstream
        .request(
            "tools/call",
            json!({"name": "reveal_error", "arguments": {}}),
            std::time::Duration::from_secs(10),
        )
        .await
        .expect_err("refused");
    assert!(!error.to_string().contains(&secret), "{error}");
    assert!(error.to_string().contains("[redacted]"), "{error}");

    upstream.shutdown().await;
    drop(upstream);
    drop(connected);
    // Once the process is gone, nothing holds the value any more.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let printed = format!("x {secret}");
    assert_eq!(live_values().redact(&printed), printed);
}
