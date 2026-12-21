//! ACP instruction channels (ADR-244) against fake agents.
//!
//! The Antigravity and OpenCode agents answer `initialize` with the
//! capabilities they reported live (VT-6, `tests/fixtures/acp/`): agy 1.6.1
//! advertises `_meta.antigravity.systemPrompt.append`, `opencode acp` 2.6.4
//! advertises no system prompt. No installed agent advertises the ACP
//! `sessionCapabilities.systemPrompt`, so that one is a hand-made agent.

use std::path::Path;

use futures::StreamExt;
use serde_json::{Value, json};

use super::tests::{acp_pair, acp_spec, next_frame, policy, send_frame};
use super::{AcpSession, AcpSessionPolicy};
use rein_protocol::HarnessKind;

use crate::{HarnessEvent, InstructionsVia, SessionSpec, StableInstructions};

fn fixture_capabilities(name: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/acp")
        .join(name);
    let line = std::fs::read_to_string(&path).expect("fixture");
    let frame: Value = serde_json::from_str(line.trim()).expect("fixture json");
    frame["result"].clone()
}

fn block() -> StableInstructions {
    StableInstructions {
        text: "<rein_core>x</rein_core>".into(),
        fp: "fp-acp".into(),
    }
}

struct Opened {
    /// The `session/new`, `session/load` or `session/resume` frame.
    open: Value,
    applied: bool,
    replaces: bool,
    delivered: Vec<(String, InstructionsVia)>,
}

/// Starts a session against an agent whose `initialize` answers `init`, and
/// returns the frame that opened the session.
async fn open(init: Value, spec: SessionSpec, policy: AcpSessionPolicy) -> Opened {
    let workspace = tempfile::tempdir().expect("tempdir");
    let (client, mut reader, mut writer) = acp_pair(workspace.path());
    let agent = tokio::spawn(async move {
        let initialize = next_frame(&mut reader).await;
        assert_eq!(initialize["method"], "initialize");
        send_frame(
            &mut writer,
            json!({"jsonrpc": "2.0", "id": initialize["id"], "result": init}),
        )
        .await;
        let open = next_frame(&mut reader).await;
        let session_id = open["params"]["sessionId"].as_str().unwrap_or("s-new");
        send_frame(
            &mut writer,
            json!({
                "jsonrpc": "2.0",
                "id": open["id"],
                "result": {
                    "sessionId": session_id,
                    "modes": {
                        "currentModeId": "default",
                        "availableModes": [{"id": "default", "name": "Default"}]
                    }
                }
            }),
        )
        .await;
        (open, reader, writer)
    });
    let mut spec = spec;
    spec.workspace = workspace.path().to_path_buf();
    let mut session = AcpSession::start(&client, &spec, policy, workspace.path())
        .await
        .expect("start session")
        .into_session();
    let (open, _reader, _writer) = agent.await.expect("agent");
    let applied = session.instruction_channel_applied();
    let replaces = session.instruction_channel_replaces();
    let mut events = session.events();
    let mut delivered = Vec::new();
    while let Ok(Some(event)) =
        tokio::time::timeout(std::time::Duration::from_millis(200), events.next()).await
    {
        if let HarnessEvent::InstructionsDelivered { fp, via } = event {
            delivered.push((fp, via));
        }
    }
    drop(events);
    let _ = session.shutdown().await;
    Opened {
        open,
        applied,
        replaces,
        delivered,
    }
}

fn antigravity() -> AcpSessionPolicy {
    AcpSessionPolicy {
        harness: HarnessKind::Antigravity,
        fresh_without_load: false,
        ..policy()
    }
}

fn spec(block: Option<StableInstructions>, resume: Option<&str>) -> SessionSpec {
    let mut spec = acp_spec(Path::new("/tmp"));
    spec.stable_instructions = block;
    spec.resume_id = resume.map(str::to_owned);
    spec
}

#[tokio::test(flavor = "current_thread")]
async fn antigravity_takes_the_block_as_its_meta_append_on_new() {
    let init = fixture_capabilities("antigravity-1.6.1-initialize.jsonl");
    let opened = open(init, spec(Some(block()), None), antigravity()).await;
    assert_eq!(opened.open["method"], "session/new");
    assert_eq!(
        opened.open["params"]["_meta"]["antigravity"]["systemPrompt"]["append"],
        "<rein_core>x</rein_core>"
    );
    assert!(
        opened.open["params"].get("systemPrompt").is_none(),
        "agy ignores the ACP field (VT-6)"
    );
    assert!(opened.applied && opened.replaces);
    assert_eq!(
        opened.delivered,
        [("fp-acp".to_owned(), InstructionsVia::Channel)]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn antigravity_resumes_with_the_append_instead_of_loading() {
    let init = fixture_capabilities("antigravity-1.6.1-initialize.jsonl");
    let opened = open(init, spec(Some(block()), Some("s-old")), antigravity()).await;
    assert_eq!(opened.open["method"], "session/resume");
    assert_eq!(opened.open["params"]["sessionId"], "s-old");
    assert_eq!(
        opened.open["params"]["_meta"]["antigravity"]["systemPrompt"]["append"],
        "<rein_core>x</rein_core>"
    );
    assert!(opened.applied);
    assert_eq!(opened.delivered.len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn without_a_block_antigravity_opens_and_loads_as_before() {
    let init = fixture_capabilities("antigravity-1.6.1-initialize.jsonl");
    let fresh = open(init.clone(), spec(None, None), antigravity()).await;
    assert_eq!(fresh.open["method"], "session/new");
    assert!(fresh.open["params"].get("_meta").is_none());
    assert!(!fresh.applied);
    assert!(fresh.delivered.is_empty());

    let resumed = open(init, spec(None, Some("s-old")), antigravity()).await;
    assert_eq!(resumed.open["method"], "session/load");
    assert!(resumed.open["params"].get("_meta").is_none());
    assert!(!resumed.applied);
}

#[tokio::test(flavor = "current_thread")]
async fn opencode_acp_advertises_no_system_prompt_so_the_block_stays_out() {
    let init = fixture_capabilities("opencode-2.6.4-initialize.jsonl");
    let opened = open(init, spec(Some(block()), None), policy()).await;
    assert_eq!(opened.open["method"], "session/new");
    assert!(opened.open["params"].get("systemPrompt").is_none());
    assert!(opened.open["params"].get("_meta").is_none());
    assert!(!opened.applied);
    assert!(opened.delivered.is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn a_generic_agent_that_advertises_a_system_prompt_gets_it() {
    let init = json!({
        "protocolVersion": 1,
        "agentCapabilities": {"sessionCapabilities": {"systemPrompt": {}, "resume": {}}}
    });
    let fresh = open(init.clone(), spec(Some(block()), None), policy()).await;
    assert_eq!(fresh.open["method"], "session/new");
    assert_eq!(
        fresh.open["params"]["systemPrompt"],
        json!({"mode": "append", "content": [{"type": "text", "text": "<rein_core>x</rein_core>"}]})
    );
    assert!(fresh.applied);
    assert_eq!(fresh.delivered.len(), 1);

    let resumed = open(init.clone(), spec(Some(block()), Some("s-old")), policy()).await;
    assert_eq!(resumed.open["method"], "session/resume");
    assert!(resumed.open["params"]["systemPrompt"].is_object());

    let none = open(init, spec(None, None), policy()).await;
    assert!(none.open["params"].get("systemPrompt").is_none());
    assert!(!none.applied);
}
