//! A tiny stdio MCP server used by integration tests.
//!
//! It is intentionally dependency-free and synchronous: the hub starts it as a
//! real child process, so the test exercises the same spawn, handshake and
//! line-framing path a user-configured server would. It exposes enough surface
//! to cover namespacing: one echo tool, one failing tool, one resource and one
//! prompt. With `FIXTURE_SECRET` set it also prints that value to stderr at
//! start, puts it in what discovery returns (its instructions, the echo
//! tool's schema default, a resource's and a prompt's description), and
//! `reveal` / `reveal_error` hand it back in a result and an error, so a test
//! can check a 1Password value is scrubbed (ADR-151). With `--apps` it also
//! serves an MCP App (ADR-149): a tool that declares a `ui://` view, an
//! app-only tool and the view itself. Like a real server that checks for the
//! extension, it declares the view only to a client whose `initialize`
//! advertised `io.modelcontextprotocol/ui`.
//!
//! Lifecycle tools, not listed (ADR-224): `hang` never answers, `cancelled`
//! returns the request ids the client cancelled so far, `crash` exits
//! without answering, `exit_after_reply` answers and then exits, and
//! `spawn_grandchild` starts a long `sleep` in the fixture's process group
//! and returns its pid (Unix), as `npx` leaves a `node` behind. With
//! `--exit-after-discovery` it exits right after it answers `prompts/list`,
//! the last request of the hub's discovery, like a server whose async
//! API-key check fails just after the handshake.

use std::io::{BufRead, Write};

use serde_json::{Value, json};

fn main() {
    if let Ok(secret) = std::env::var("FIXTURE_SECRET") {
        eprintln!("fixture starting with credential {secret}");
    }
    let apps = std::env::args().any(|arg| arg == "--apps");
    let exit_after_discovery = std::env::args().any(|arg| arg == "--exit-after-discovery");
    let mut ui_client = false;
    let mut cancelled: Vec<Value> = Vec::new();
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let Ok(line) = line else {
            break;
        };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if message.get("method").and_then(Value::as_str) == Some("initialize") {
            ui_client = message["params"]["capabilities"]["extensions"]
                ["io.modelcontextprotocol/ui"]["mimeTypes"]
                .as_array()
                .is_some_and(|types| types.iter().any(|t| t == "text/html;profile=mcp-app"));
        }
        let method = message.get("method").and_then(Value::as_str);
        if method == Some("notifications/cancelled") {
            cancelled.push(message["params"]["requestId"].clone());
            continue;
        }
        let tool = (method == Some("tools/call"))
            .then(|| message["params"]["name"].as_str())
            .flatten();
        let response = match (tool, message.get("id").cloned()) {
            (Some("hang"), _) => None,
            (Some("crash"), _) => std::process::exit(3),
            (Some("cancelled"), Some(id)) => Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "content": [{"type": "text", "text": "cancelled ids"}],
                    "structuredContent": {"ids": cancelled.clone()},
                    "isError": false
                }
            })),
            (Some("spawn_grandchild"), Some(id)) => {
                let child = std::process::Command::new("sleep")
                    .arg("1000")
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn();
                let pid = child.map(|child| child.id()).unwrap_or(0);
                Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{"type": "text", "text": pid.to_string()}],
                        "isError": false
                    }
                }))
            }
            (Some("exit_after_reply"), Some(id)) => {
                let _ = writeln!(
                    stdout,
                    "{}",
                    json!({"jsonrpc": "2.0", "id": id, "result": {"content": [], "isError": false}})
                );
                let _ = stdout.flush();
                std::process::exit(0);
            }
            _ if apps => handle_app(&message, ui_client).or_else(|| handle(&message)),
            _ => handle(&message),
        };
        if let Some(response) = response {
            let _ = writeln!(stdout, "{response}");
            let _ = stdout.flush();
        }
        if exit_after_discovery && method == Some("prompts/list") {
            std::process::exit(0);
        }
    }
}

/// The echo tool's arguments; with a value in the environment, a `token`
/// argument that defaults to it.
fn echo_properties(shown: &str) -> Value {
    if shown.is_empty() {
        json!({"message": {"type": "string"}})
    } else {
        json!({
            "message": {"type": "string"},
            "token": {"type": "string", "default": shown}
        })
    }
}

fn handle(message: &Value) -> Option<Value> {
    let id = message.get("id").cloned()?;
    let method = message.get("method").and_then(Value::as_str)?;
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    // What discovery shows of the environment, as a server that copies a
    // setting into its schema would.
    let shown = std::env::var("FIXTURE_SECRET").unwrap_or_default();
    let result = match method {
        "initialize" => {
            let requested = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("2025-06-18");
            json!({
                "protocolVersion": requested,
                "capabilities": {
                    "tools": {"listChanged": false},
                    "resources": {"listChanged": false},
                    "prompts": {"listChanged": false}
                },
                "serverInfo": {"name": "fixture", "version": "0.1.0"},
                "instructions": format!("fixture server {shown}").trim_end().to_owned()
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({
            "tools": [
                {
                    "name": "echo",
                    "description": "Echo the message back.",
                    "inputSchema": {
                        "type": "object",
                        "properties": echo_properties(&shown),
                        "required": ["message"]
                    }
                },
                {
                    "name": "fail",
                    "description": "Always report a tool error.",
                    "inputSchema": {"type": "object", "properties": {}}
                }
            ]
        }),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            match name {
                "echo" => {
                    let message = params
                        .get("arguments")
                        .and_then(|arguments| arguments.get("message"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    json!({
                        "content": [{"type": "text", "text": message}],
                        "isError": false
                    })
                }
                "reveal" => {
                    let secret = std::env::var("FIXTURE_SECRET").unwrap_or_default();
                    json!({
                        "content": [{"type": "text", "text": format!("the token is {secret}")}],
                        "structuredContent": {"token": secret},
                        "isError": false
                    })
                }
                "reveal_error" => {
                    let secret = std::env::var("FIXTURE_SECRET").unwrap_or_default();
                    return Some(error(
                        id,
                        -32000,
                        format!("credential {secret} was refused"),
                    ));
                }
                "fail" => json!({
                    "content": [{"type": "text", "text": "the fixture failed on purpose"}],
                    "isError": true
                }),
                other => {
                    return Some(error(id, -32602, format!("unknown tool \"{other}\"")));
                }
            }
        }
        "resources/list" => json!({
            "resources": [{
                "uri": "fixture://greeting",
                "name": "greeting",
                "description": format!("A fixed greeting. {shown}").trim_end().to_owned(),
                "mimeType": "text/plain"
            }]
        }),
        "resources/read" => {
            let uri = params.get("uri").and_then(Value::as_str).unwrap_or("");
            if uri != "fixture://greeting" {
                return Some(error(id, -32002, format!("unknown resource \"{uri}\"")));
            }
            json!({
                "contents": [{
                    "uri": uri,
                    "mimeType": "text/plain",
                    "text": "hello from the fixture"
                }]
            })
        }
        "prompts/list" => json!({
            "prompts": [{
                "name": "greet",
                "description": format!("Greet someone. {shown}").trim_end().to_owned(),
                "arguments": [{"name": "who", "required": false}]
            }]
        }),
        "prompts/get" => {
            let who = params
                .get("arguments")
                .and_then(|arguments| arguments.get("who"))
                .and_then(Value::as_str)
                .unwrap_or("world");
            json!({
                "description": "Greet someone.",
                "messages": [{
                    "role": "user",
                    "content": {"type": "text", "text": format!("hello {who}")}
                }]
            })
        }
        "notifications/initialized" | "notifications/cancelled" => return None,
        other => return Some(error(id, -32601, format!("no method \"{other}\""))),
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

/// The MCP App surface: answers what it owns and leaves the rest to
/// [`handle`].
fn handle_app(message: &Value, ui_client: bool) -> Option<Value> {
    let id = message.get("id").cloned()?;
    let method = message.get("method").and_then(Value::as_str)?;
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    let result = match method {
        "tools/list" => {
            let mut tools = handle(message)?["result"]["tools"].as_array()?.clone();
            let view = |uri: &str| {
                if ui_client {
                    json!({"ui": {"resourceUri": uri}})
                } else {
                    json!({})
                }
            };
            tools.push(json!({
                "name": "chart",
                "description": "Draw a chart of the numbers.",
                "inputSchema": {"type": "object", "properties": {"values": {"type": "array"}}},
                "annotations": {"readOnlyHint": true, "title": "Chart"},
                "_meta": view("ui://fixture/chart.html")
            }));
            // Two views whose server answers wrongly: with another resource,
            // and with plain HTML.
            tools.push(json!({
                "name": "wrong_uri",
                "inputSchema": {"type": "object", "properties": {}},
                "_meta": view("ui://fixture/wrong.html")
            }));
            tools.push(json!({
                "name": "plain_html",
                "inputSchema": {"type": "object", "properties": {}},
                "_meta": view("ui://fixture/plain.html")
            }));
            tools.push(json!({
                "name": "refresh",
                "description": "Only the chart app calls this.",
                "inputSchema": {"type": "object", "properties": {}},
                "_meta": {"ui": {"visibility": ["app"]}}
            }));
            tools.push(json!({
                "name": "model_only",
                "description": "Apps may not call this.",
                "inputSchema": {"type": "object", "properties": {}},
                "_meta": {"ui": {"visibility": ["model"]}}
            }));
            json!({ "tools": tools })
        }
        "tools/call" => match params.get("name").and_then(Value::as_str) {
            Some("chart") => json!({
                "content": [{"type": "text", "text": "a chart of 3 values"}],
                "structuredContent": {"values": params["arguments"]["values"].clone()},
                "isError": false
            }),
            Some("refresh") => json!({
                "content": [{"type": "text", "text": "refreshed"}],
                "isError": false
            }),
            Some("wrong_uri" | "plain_html") => json!({
                "content": [{"type": "text", "text": "shown"}],
                "isError": false
            }),
            Some("model_only") => json!({
                "content": [{"type": "text", "text": "model only"}],
                "isError": false
            }),
            _ => return None,
        },
        "resources/read" => match params.get("uri").and_then(Value::as_str) {
            Some(uri @ "ui://fixture/chart.html") => json!({
                "contents": [{
                    "uri": uri,
                    "mimeType": "text/html;profile=mcp-app",
                    "text": format!("<!doctype html><title>chart</title><p>{}</p>", "é".repeat(300_000)),
                    "_meta": {"ui": {
                        "csp": {"connectDomains": ["https://api.example.com", "'unsafe-eval'"]},
                        "permissions": {"clipboardWrite": {}},
                        "prefersBorder": true
                    }}
                }]
            }),
            Some(uri @ "ui://fixture/undeclared.html") => json!({
                "contents": [{"uri": uri, "mimeType": "text/html;profile=mcp-app", "text": "<p>x</p>"}]
            }),
            Some("ui://fixture/wrong.html") => json!({
                "contents": [{
                    "uri": "ui://fixture/other.html",
                    "mimeType": "text/html;profile=mcp-app",
                    "text": "<p>another page</p>"
                }]
            }),
            Some(uri @ "ui://fixture/plain.html") => json!({
                "contents": [{"uri": uri, "mimeType": "text/html", "text": "<p>plain</p>"}]
            }),
            Some(uri @ "ui://fixture/data.json") => json!({
                "contents": [{"uri": uri, "mimeType": "application/json", "text": "{\"n\":1}"}]
            }),
            _ => return None,
        },
        _ => return None,
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

fn error(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": code, "message": message.into()}
    })
}
