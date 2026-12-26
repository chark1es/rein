//! Kiro and fx sessions, against the frames recorded from Kiro CLI 2.32 and
//! fx 0.0.13 to 0.0.16 (`docs/providers/kiro-fx.md`).

use std::path::Path;
use std::time::Duration;

use futures::stream::{BoxStream, StreamExt};
use rein_protocol::{
    ApprovalKind, CompactionStatus, NativeSubagentStatus, RuntimeMode, ToolCallStatus, TurnStatus,
};
use serde_json::{Value, json};
use tokio::io::{BufReader, DuplexStream};

use super::tests::{acp_spec, next_frame, policy, send_frame};
use super::{AcpSession, AcpSessionPolicy};
use crate::acp::{AcpClient, AcpClientConfig, AcpPermissions, AcpVendor};
use crate::{HarnessError, HarnessEvent, HarnessSession, SessionSpec, SteerWrite, UserInput};

const AUTOPILOT: AcpPermissions = AcpPermissions::Option {
    id: "autopilot",
    values: &[
        ("off", RuntimeMode::ApprovalRequired),
        ("on", RuntimeMode::FullAccess),
    ],
};
const LAUNCH: AcpPermissions = AcpPermissions::Launch {
    flag: "--permission-mode",
    values: &[
        ("ask", RuntimeMode::ApprovalRequired),
        ("full-access", RuntimeMode::FullAccess),
    ],
};

/// The agent's end of the pipe.
struct Agent {
    reader: BufReader<DuplexStream>,
    writer: DuplexStream,
}

impl Agent {
    async fn expect(&mut self, method: &str) -> Value {
        let frame = next_frame(&mut self.reader).await;
        assert_eq!(frame["method"], method, "{frame}");
        frame
    }

    async fn reply(&mut self, request: &Value, result: Value) {
        send_frame(
            &mut self.writer,
            json!({"jsonrpc": "2.0", "id": request["id"], "result": result}),
        )
        .await;
    }

    async fn fail(&mut self, request: &Value, code: i64, message: &str, data: Value) {
        send_frame(
            &mut self.writer,
            json!({"jsonrpc": "2.0", "id": request["id"],
                   "error": {"code": code, "message": message, "data": data}}),
        )
        .await;
    }

    async fn update(&mut self, update: Value) {
        send_frame(
            &mut self.writer,
            json!({"jsonrpc": "2.0", "method": "session/update",
                   "params": {"sessionId": "s-1", "update": update}}),
        )
        .await;
    }

    async fn kiro_info(&mut self, kiro: Value) {
        self.update(json!({"sessionUpdate": "session_info_update", "_meta": {"kiro": kiro}}))
            .await;
    }

    async fn say(&mut self, text: &str) {
        self.update(json!({"sessionUpdate": "agent_message_chunk",
                           "content": {"type": "text", "text": text}}))
            .await;
    }

    async fn end_turn(&mut self, prompt: &Value) {
        self.reply(prompt, json!({"stopReason": "end_turn"})).await;
    }
}

fn pair(vendor: AcpVendor, workspace: &Path) -> (AcpClient, Agent) {
    let (client_write, agent_read) = tokio::io::duplex(64 * 1024);
    let (agent_write, client_read) = tokio::io::duplex(64 * 1024);
    let mut config = AcpClientConfig::new("/usr/local/bin/fake-acp", workspace);
    config.vendor = vendor;
    let client = AcpClient::start_for_test(config, client_read, client_write);
    let agent = Agent {
        reader: BufReader::new(agent_read),
        writer: agent_write,
    };
    (client, agent)
}

fn vendor_policy(permissions: AcpPermissions) -> AcpSessionPolicy {
    AcpSessionPolicy {
        permissions,
        config_options_first: true,
        ..policy()
    }
}

fn kiro_options(autopilot: &str, model: Option<&str>) -> Value {
    let mut options = vec![json!(
        {"type": "select", "id": "autopilot", "currentValue": autopilot,
         "options": [{"value": "on", "name": "Autopilot"}, {"value": "off", "name": "Supervised"}]}
    )];
    if let Some(model) = model {
        options.push(json!({"type": "select", "id": "model", "category": "model",
            "currentValue": model, "options": [
                {"value": "auto", "name": "Auto"},
                {"value": "claude-opus-5.5", "name": "Claude Opus 5.5"}]}));
        if model != "auto" {
            options.push(json!({"type": "select", "id": "effortLevel",
                "category": "thought_level", "currentValue": "medium",
                "options": [{"value": "medium"}, {"value": "high"}]}));
        }
    }
    Value::Array(options)
}

/// Answers a Kiro session's start. A model write is answered without the
/// model, which follows in an update, as Kiro does it.
async fn open_kiro(agent: &mut Agent, writes: usize) -> Vec<(String, String)> {
    let initialize = agent.expect("initialize").await;
    assert_eq!(
        initialize["params"]["clientCapabilities"]["_meta"]["kiro"]["hooks"],
        json!({"enabled": true, "v2": true})
    );
    agent
        .reply(
            &initialize,
            json!({"protocolVersion": 1, "agentCapabilities": {
                "loadSession": true,
                "_meta": {"kiro": {"extensionMethods": ["_kiro/session/compact"]}}}}),
        )
        .await;
    let opened = agent.expect("session/new").await;
    assert_eq!(opened["params"].get("_meta"), None);
    agent
        .reply(
            &opened,
            json!({"sessionId": "s-1", "configOptions": kiro_options("on", None)}),
        )
        .await;
    let (mut autopilot, mut model) = ("on".to_owned(), None);
    let mut written = Vec::new();
    for _ in 0..writes {
        let write = agent.expect("session/set_config_option").await;
        let id = write["params"]["configId"].as_str().expect("id").to_owned();
        let value = write["params"]["value"].as_str().expect("value").to_owned();
        if id == "model" {
            let before = kiro_options(&autopilot, model.as_deref());
            model = Some(value.clone());
            agent.reply(&write, json!({"configOptions": before})).await;
            agent
                .update(json!({"sessionUpdate": "config_option_update",
                    "configOptions": kiro_options(&autopilot, model.as_deref())}))
                .await;
        } else {
            if id == "autopilot" {
                autopilot = value.clone();
            }
            let now = kiro_options(&autopilot, model.as_deref());
            agent.reply(&write, json!({"configOptions": now})).await;
        }
        written.push((id, value));
    }
    written
}

/// A Kiro session with its first prompt sent, and that prompt's frame.
async fn kiro_turn(
    mode: RuntimeMode,
    text: &str,
    method: &str,
) -> (
    Box<dyn HarnessSession>,
    BoxStream<'static, HarnessEvent>,
    Agent,
    Value,
) {
    let workspace = tempfile::tempdir().expect("tempdir");
    let (client, mut agent) = pair(AcpVendor::Kiro, workspace.path());
    let mut spec = acp_spec(workspace.path());
    spec.runtime_mode = mode;
    let writes = usize::from(mode == RuntimeMode::ApprovalRequired);
    let (started, _) = tokio::join!(
        AcpSession::start(&client, &spec, vendor_policy(AUTOPILOT), workspace.path()),
        open_kiro(&mut agent, writes)
    );
    let mut session = started.expect("start session").into_session();
    let events = session.events();
    session.send(input(text)).await.expect("send");
    let prompt = agent.expect(method).await;
    (session, events, agent, prompt)
}

fn input(text: &str) -> UserInput {
    UserInput {
        text: text.into(),
        attachments: Vec::new(),
    }
}

/// The turn's events, its completion included.
async fn turn(events: &mut BoxStream<'static, HarnessEvent>) -> Vec<HarnessEvent> {
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut seen = Vec::new();
        while let Some(event) = events.next().await {
            let over = matches!(event, HarnessEvent::TurnCompleted { .. });
            seen.push(event);
            if over {
                break;
            }
        }
        seen
    })
    .await
    .expect("the turn never ended")
}

fn reply_text(events: &[HarnessEvent]) -> String {
    events
        .iter()
        .filter_map(|event| match event {
            HarnessEvent::TextDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

fn receipts(events: &[HarnessEvent]) -> Vec<(&str, bool)> {
    events
        .iter()
        .filter_map(|event| match event {
            HarnessEvent::SteerReceipt { steer_id, accepted } => {
                Some((steer_id.as_str(), *accepted))
            }
            _ => None,
        })
        .collect()
}

async fn start_kiro_with(
    change: impl FnOnce(&mut SessionSpec),
    writes: usize,
) -> (
    Result<Box<dyn HarnessSession>, HarnessError>,
    Vec<(String, String)>,
) {
    let workspace = tempfile::tempdir().expect("tempdir");
    let (client, mut agent) = pair(AcpVendor::Kiro, workspace.path());
    let mut spec = acp_spec(workspace.path());
    spec.runtime_mode = RuntimeMode::FullAccess;
    change(&mut spec);
    let (started, written) = tokio::join!(
        AcpSession::start(&client, &spec, vendor_policy(AUTOPILOT), workspace.path()),
        open_kiro(&mut agent, writes)
    );
    (started.map(super::StartedAcpSession::into_session), written)
}

fn written(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(id, value)| ((*id).to_owned(), (*value).to_owned()))
        .collect()
}

#[tokio::test]
async fn kiro_shows_its_models_only_after_one_was_written() {
    let (session, set) = start_kiro_with(
        |spec| {
            spec.model = "claude-opus-5.5".into();
            spec.reasoning_effort = Some("high".into());
        },
        3,
    )
    .await;
    let session = session.expect("start session");
    assert_eq!(
        set,
        written(&[
            ("model", "auto"),
            ("model", "claude-opus-5.5"),
            ("effortLevel", "high"),
        ])
    );
    let controls = session.controls().expect("controls");
    assert_eq!(controls.current_model.as_deref(), Some("claude-opus-5.5"));
    assert_eq!(controls.efforts, ["medium", "high"]);
}

#[tokio::test]
async fn a_model_kiro_does_not_list_is_refused_before_a_prompt() {
    let (session, _) = start_kiro_with(|spec| spec.model = "not-a-kiro-model".into(), 1).await;
    assert!(matches!(
        session.err(),
        Some(HarnessError::Unsupported { feature, .. }) if feature.contains("claude-opus-5.5")
    ));
}

#[tokio::test]
async fn changing_kiros_default_never_probes_auto_on_the_live_session() {
    let (mut session, mut events, mut agent, prompt) =
        kiro_turn(RuntimeMode::FullAccess, "first", "session/prompt").await;
    assert!(matches!(
        session.set_model("unknown").await,
        Err(HarnessError::Deferred { .. })
    ));
    agent.say("Still running.").await;
    agent.end_turn(&prompt).await;
    assert_eq!(reply_text(&turn(&mut events).await), "Still running.");
    assert!(matches!(
        session.set_model("unknown").await,
        Err(HarnessError::Deferred { .. })
    ));
    assert!(!session.is_closed());
    session.send(input("second")).await.expect("still usable");
    agent.expect("session/prompt").await;
}

#[tokio::test]
async fn a_sub_agents_words_are_not_the_reply() {
    let (_session, mut events, mut agent, prompt) =
        kiro_turn(RuntimeMode::FullAccess, "go", "session/prompt").await;
    let launch = json!({"kiro": {"kind": "agent-subtask", "agentSubtaskId": "child"}});
    let child = json!({"kiro": {"agentSubtaskId": "child"}});
    agent
        .update(
            json!({"sessionUpdate": "tool_call", "toolCallId": "cloud", "status": "in_progress",
            "title": "Fetching your cloud config", "_meta": {"kiro": {"toolId": "fetch_cloud_config"}}}),
        )
        .await;
    // Kiro names the call only in its first frame.
    agent
        .update(
            json!({"sessionUpdate": "tool_call_update", "toolCallId": "cloud",
                       "status": "completed"}),
        )
        .await;
    agent.say("Delegating. ").await;
    agent
        .update(
            json!({"sessionUpdate": "tool_call", "toolCallId": "launch", "kind": "other",
            "title": "Sub-agent: reader", "status": "pending", "_meta": launch,
            "rawInput": {"name": "reader", "prompt": "Read it"}}),
        )
        .await;
    agent
        .update(
            json!({"sessionUpdate": "agent_message_chunk", "_meta": child,
                       "content": {"type": "text", "text": "child words"}}),
        )
        .await;
    agent
        .update(
            json!({"sessionUpdate": "tool_call", "toolCallId": "read", "kind": "read",
                       "title": "Read File", "status": "pending", "_meta": child}),
        )
        .await;
    agent
        .update(
            json!({"sessionUpdate": "tool_call_update", "toolCallId": "launch",
            "status": "completed", "rawOutput": "It is empty.", "_meta": launch,
            "rawInput": {"name": "reader", "prompt": "Read it"}}),
        )
        .await;
    agent.say("Done.").await;
    agent.end_turn(&prompt).await;

    let seen = turn(&mut events).await;
    assert_eq!(reply_text(&seen), "Delegating. Done.");
    let calls: Vec<&str> = seen
        .iter()
        .filter_map(|event| match event {
            HarnessEvent::ToolCall { tool_call } => Some(tool_call.tool_call_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(calls, ["launch", "launch"]);
    let last = seen
        .iter()
        .rev()
        .find_map(|event| match event {
            HarnessEvent::NativeSubagent { subagent } => Some(subagent),
            _ => None,
        })
        .expect("a subagent");
    assert_eq!(last.status, NativeSubagentStatus::Completed);
    assert_eq!(last.tool_uses, 1);
    assert_eq!(last.summary.as_deref(), Some("It is empty."));
}

fn write_request(id: u64) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "session/request_permission", "params": {
        "sessionId": "s-1",
        "toolCall": {"toolCallId": "write", "status": "pending", "title": "Write File"},
        "options": [
            {"optionId": "accept", "name": "Allow", "kind": "allow_once"},
            {"optionId": "always-accept", "name": "Always allow", "kind": "allow_always"},
            {"optionId": "reject", "name": "Deny", "kind": "reject_once"},
            {"optionId": "always-reject", "name": "Always deny", "kind": "reject_always"}],
        "_meta": {"kiro": {"toolId": "fs_write", "consent": {
            "capability": "fs_write", "resource": "probe.txt"}}}}})
}

#[tokio::test]
async fn full_access_answers_kiro_once_and_a_supervised_thread_is_asked() {
    let (_session, mut events, mut agent, prompt) =
        kiro_turn(RuntimeMode::FullAccess, "write", "session/prompt").await;
    send_frame(&mut agent.writer, write_request(70)).await;
    let answer = next_frame(&mut agent.reader).await;
    assert_eq!(answer["id"], 70);
    assert_eq!(answer["result"]["outcome"]["optionId"], "accept");
    agent.end_turn(&prompt).await;
    let seen = turn(&mut events).await;
    assert!(
        !seen
            .iter()
            .any(|event| matches!(event, HarnessEvent::ApprovalRequested { .. }))
    );

    let (_session, mut events, mut agent, _prompt) =
        kiro_turn(RuntimeMode::ApprovalRequired, "write", "session/prompt").await;
    send_frame(&mut agent.writer, write_request(71)).await;
    let asked = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let HarnessEvent::ApprovalRequested {
                kind,
                prompt,
                options,
                ..
            } = events.next().await.expect("an event")
            {
                return (kind, prompt, options);
            }
        }
    })
    .await
    .expect("a card");
    assert_eq!(asked.0, ApprovalKind::FileChange);
    assert_eq!(asked.1, "Allow `fs_write` to change probe.txt?");
    let ids: Vec<&str> = asked.2.iter().map(|option| option.id.as_str()).collect();
    assert_eq!(ids, ["accept", "reject"]);
}

#[tokio::test]
async fn a_stop_waits_for_kiro_to_start_the_prompt() {
    let (mut session, mut events, mut agent, prompt) =
        kiro_turn(RuntimeMode::FullAccess, "go", "session/prompt").await;
    let stop = session.interrupt();
    let agent_side = async {
        // Nothing may reach Kiro before it says the prompt started.
        let early =
            tokio::time::timeout(Duration::from_millis(200), next_frame(&mut agent.reader)).await;
        assert!(early.is_err(), "{early:?}");
        agent
            .kiro_info(json!({"kind": "turn_start", "turnStart": true}))
            .await;
        agent.expect("session/cancel").await;
        agent
            .reply(&prompt, json!({"stopReason": "cancelled"}))
            .await;
    };
    let (stopped, ()) = tokio::join!(stop, agent_side);
    stopped.expect("stop");
    assert!(matches!(
        turn(&mut events).await.last(),
        Some(HarnessEvent::TurnCompleted {
            status: TurnStatus::Interrupted,
            ..
        })
    ));
}

#[tokio::test]
async fn a_kiro_steer_is_accepted_when_kiro_reads_it_and_returned_when_it_does_not() {
    let (mut session, mut events, mut agent, prompt) =
        kiro_turn(RuntimeMode::FullAccess, "go", "session/prompt").await;
    agent.kiro_info(json!({"kind": "turn_start"})).await;
    for (tag, native) in [("tag-1", "steer-1"), ("tag-2", "steer-2")] {
        let agent_side = async {
            let steer = agent.expect("_session/steer").await;
            assert_eq!(steer["params"]["message"], "change course");
            agent
                .reply(&steer, json!({"queued": true, "messageId": native}))
                .await;
        };
        let (written, ()) = tokio::join!(
            session.steer_tagged(input("change course"), tag),
            agent_side
        );
        assert_eq!(written.expect("steer"), SteerWrite::Pending);
    }
    agent
        .kiro_info(json!({"kind": "steering_injected", "messageId": "steer-1"}))
        .await;
    agent.say("On it.\n\n[").await;
    agent.say("STEERING steer-1: Updated the plan.]").await;
    agent.end_turn(&prompt).await;
    let seen = turn(&mut events).await;
    assert_eq!(receipts(&seen), [("tag-1", true), ("tag-2", false)]);
    assert_eq!(reply_text(&seen).trim_end(), "On it.");
}

#[tokio::test]
async fn compact_uses_kiros_own_request() {
    let (_session, mut events, mut agent, request) =
        kiro_turn(RuntimeMode::FullAccess, "/compact", "_kiro/session/compact").await;
    assert_eq!(request["params"], json!({"sessionId": "s-1"}));
    agent
        .kiro_info(json!({"kind": "summarization_completed",
                          "summarization": {"status": "success"}}))
        .await;
    agent.reply(&request, json!({"success": true})).await;
    let seen = turn(&mut events).await;
    assert!(seen.iter().any(|event| matches!(
        event,
        HarnessEvent::Compaction {
            phase: CompactionStatus::Completed,
            ..
        }
    )));
    assert!(matches!(
        seen.last(),
        Some(HarnessEvent::TurnCompleted {
            status: TurnStatus::Completed,
            ..
        })
    ));
}

#[tokio::test]
async fn a_prompt_kiro_refuses_fails_with_kiros_words() {
    let (_session, mut events, mut agent, prompt) =
        kiro_turn(RuntimeMode::FullAccess, "go", "session/prompt").await;
    agent
        .fail(
            &prompt,
            -32_000,
            "The model 'x' is not available.",
            json!({"errorType": "InvalidModelError", "retryErrorType": "CLIENT_ERROR"}),
        )
        .await;
    assert!(turn(&mut events).await.iter().any(|event| matches!(
        event,
        HarnessEvent::Error { message, retryable: false }
            if message == "The model 'x' is not available."
    )));
}

fn fx_options(provider: &str, model: &str) -> Value {
    let models = if provider == "codex" {
        json!([{"value": "gpt"}])
    } else {
        json!([{"value": "openai/gpt"}, {"value": "anthropic/claude"}])
    };
    json!([
        {"id": "provider", "category": "model", "type": "select", "currentValue": provider,
         "options": [{"value": "gateway", "name": "Gateway"}, {"value": "codex", "name": "Codex"}]},
        {"id": "model", "category": "model", "type": "select", "currentValue": model,
         "options": models},
        {"id": "mode", "category": "mode", "type": "select", "currentValue": "ask",
         "options": [{"value": "auto"}, {"value": "ask"}]}
    ])
}

async fn open_fx(agent: &mut Agent) {
    let initialize = agent.expect("initialize").await;
    agent
        .reply(
            &initialize,
            json!({"protocolVersion": 1, "agentCapabilities": {
                "loadSession": true,
                "sessionCapabilities": {"resume": {}, "close": {}},
                "_meta": {"fx": {"steering": true}}}}),
        )
        .await;
    let opened = agent.expect("session/new").await;
    assert_eq!(
        opened["params"]["_meta"],
        json!({"fx": {"profileMcpServers": true}})
    );
    agent
        .reply(
            &opened,
            json!({"sessionId": "s-1", "configOptions": fx_options("gateway", "openai/gpt")}),
        )
        .await;
}

async fn fx_session(workspace: &Path) -> (Box<dyn HarnessSession>, Agent) {
    let (client, mut agent) = pair(AcpVendor::Fx, workspace);
    let spec = acp_spec(workspace);
    let (started, ()) = tokio::join!(
        AcpSession::start(&client, &spec, vendor_policy(LAUNCH), workspace),
        open_fx(&mut agent)
    );
    (started.expect("start session").into_session(), agent)
}

#[tokio::test]
async fn an_fx_model_of_another_provider_switches_the_provider_first() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let (mut session, mut agent) = fx_session(workspace.path()).await;
    let agent_side = async {
        for (id, value, provider, model) in [
            ("provider", "codex", "codex", "other"),
            ("model", "gpt", "codex", "gpt"),
        ] {
            let write = agent.expect("session/set_config_option").await;
            assert_eq!(write["params"]["configId"], id);
            assert_eq!(write["params"]["value"], value);
            agent
                .reply(
                    &write,
                    json!({"configOptions": fx_options(provider, model)}),
                )
                .await;
        }
    };
    // The daemon must not reject another provider before set_model runs.
    assert!(session.controls().expect("controls").models.is_none());
    let (switched, ()) = tokio::join!(session.set_model("codex:gpt"), agent_side);
    switched.expect("switch");
    let controls = session.controls().expect("controls");
    assert_eq!(controls.current_model.as_deref(), Some("codex:gpt"));

    // A model the provider does not have leaves the session where it was.
    let agent_side = async {
        for (id, value, provider, model) in [
            ("provider", "gateway", "gateway", "openai/gpt"),
            ("provider", "codex", "codex", "gpt"),
        ] {
            let write = agent.expect("session/set_config_option").await;
            assert_eq!(write["params"]["configId"], id);
            assert_eq!(write["params"]["value"], value);
            agent
                .reply(
                    &write,
                    json!({"configOptions": fx_options(provider, model)}),
                )
                .await;
        }
    };
    let (refused, ()) = tokio::join!(session.set_model("gateway:nobody/none"), agent_side);
    assert!(matches!(refused, Err(HarnessError::Unsupported { .. })));
    let controls = session.controls().expect("controls");
    assert_eq!(controls.current_model.as_deref(), Some("codex:gpt"));
}

#[tokio::test]
async fn an_fx_steer_joins_the_turn_and_its_refusal_does_not_fail_it() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let (mut session, mut agent) = fx_session(workspace.path()).await;
    let mut events = session.events();
    session.send(input("go")).await.expect("send");
    let prompt = agent.expect("session/prompt").await;
    let mut steers = Vec::new();
    for tag in ["tag-1", "tag-2"] {
        let written = session
            .steer_tagged(input("change course"), tag)
            .await
            .expect("steer");
        assert_eq!(written, SteerWrite::Pending);
        let steer = agent.expect("session/prompt").await;
        assert_eq!(steer["params"]["_meta"], json!({"fx": {"steer": true}}));
        steers.push(steer);
    }
    agent
        .update(json!({"sessionUpdate": "user_message_chunk",
            "content": {"type": "text", "text": "change course"},
            "_meta": {"fx": {"steering": {"requestId": steers[0]["id"]}}}}))
        .await;
    agent.say("Changed.").await;
    agent.end_turn(&prompt).await;
    agent
        .reply(
            &steers[0],
            json!({"stopReason": "end_turn", "_meta": {"fx": {"steering": "absorbed"}}}),
        )
        .await;
    agent
        .fail(&steers[1], -32_600, "No active prompt", Value::Null)
        .await;
    let seen = turn(&mut events).await;
    assert_eq!(receipts(&seen), [("tag-1", true), ("tag-2", false)]);
    assert_eq!(reply_text(&seen), "Changed.");
    assert!(matches!(
        seen.last(),
        Some(HarnessEvent::TurnCompleted {
            status: TurnStatus::Completed,
            ..
        })
    ));
}

#[tokio::test]
async fn an_absorbed_steer_does_not_hide_the_fx_token_limit() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let (mut session, mut agent) = fx_session(workspace.path()).await;
    let mut events = session.events();
    session.send(input("go")).await.expect("send");
    let prompt = agent.expect("session/prompt").await;
    session
        .steer_tagged(input("more"), "tag")
        .await
        .expect("steer");
    let steer = agent.expect("session/prompt").await;
    agent
        .reply(&prompt, json!({"stopReason": "max_tokens"}))
        .await;
    agent
        .reply(
            &steer,
            json!({
                "stopReason": "end_turn", "_meta": {"fx": {"steering": "absorbed"}}
            }),
        )
        .await;
    let seen = turn(&mut events).await;
    assert_eq!(receipts(&seen), [("tag", true)]);
    assert!(matches!(
        seen.last(),
        Some(HarnessEvent::TurnCompleted {
            status: TurnStatus::TokenLimit,
            ..
        })
    ));
}

#[tokio::test]
async fn a_stop_closes_fx_to_end_its_subagents_and_opens_it_again() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let (mut session, mut agent) = fx_session(workspace.path()).await;
    let mut events = session.events();
    session.send(input("go")).await.expect("send");
    let prompt = agent.expect("session/prompt").await;
    agent
        .update(
            json!({"sessionUpdate": "tool_call", "toolCallId": "call", "name": "subagent",
            "title": "Subagent", "kind": "other", "status": "pending",
            "rawInput": {"action": "run", "task": "Read it"}}),
        )
        .await;
    assert!(matches!(
        session.set_model("codex:gpt").await,
        Err(HarnessError::Deferred { .. })
    ));
    assert!(matches!(
        session.set_reasoning_effort(Some("high")).await,
        Err(HarnessError::Deferred { .. })
    ));
    // Don't drain the launch update before Stop.
    let agent_side = async {
        agent.expect("session/cancel").await;
        agent
            .reply(&prompt, json!({"stopReason": "cancelled"}))
            .await;
        let close = agent.expect("session/close").await;
        agent.reply(&close, json!({})).await;
        let resume = agent.expect("session/resume").await;
        assert_eq!(resume["params"]["sessionId"], "s-1");
        assert_eq!(
            resume["params"]["_meta"],
            json!({"fx": {"profileMcpServers": true}})
        );
        agent
            .reply(
                &resume,
                json!({"configOptions": fx_options("gateway", "openai/gpt")}),
            )
            .await;
    };
    let (stopped, ()) = tokio::join!(session.interrupt(), agent_side);
    stopped.expect("stop");
    let seen = turn(&mut events).await;
    assert!(seen.iter().any(|event| matches!(
        event,
        HarnessEvent::NativeSubagent { subagent }
            if subagent.status == NativeSubagentStatus::Stopped
    )));
    assert!(!session.is_closed());
    session.send(input("next")).await.expect("send again");
    agent.expect("session/prompt").await;
}

#[tokio::test]
async fn an_fx_resume_cannot_confirm_settings_from_before_close() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let (mut session, mut agent) = fx_session(workspace.path()).await;
    let mut events = session.events();
    session.send(input("go")).await.expect("send");
    let prompt = agent.expect("session/prompt").await;
    agent
        .update(json!({
            "sessionUpdate": "config_option_update",
            "configOptions": fx_options("gateway", "openai/gpt")
        }))
        .await;
    agent
        .update(json!({
            "sessionUpdate": "tool_call", "toolCallId": "child",
            "name": "subagent", "kind": "other", "status": "pending"
        }))
        .await;
    let agent_side = async {
        agent.expect("session/cancel").await;
        agent
            .reply(&prompt, json!({"stopReason": "cancelled"}))
            .await;
        let close = agent.expect("session/close").await;
        agent.reply(&close, json!({})).await;
        let resume = agent.expect("session/resume").await;
        agent.reply(&resume, json!({})).await;
    };
    let (stopped, ()) = tokio::join!(session.interrupt(), agent_side);
    stopped.expect("stop");
    let _ = turn(&mut events).await;
    assert!(session.is_closed());
}

#[tokio::test]
async fn a_call_the_person_refused_in_fx_is_denied() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let (mut session, mut agent) = fx_session(workspace.path()).await;
    let mut events = session.events();
    session.send(input("go")).await.expect("send");
    let prompt = agent.expect("session/prompt").await;
    agent
        .update(
            json!({"sessionUpdate": "tool_call", "toolCallId": "w", "name": "write_file",
            "title": "Writing", "kind": "edit", "status": "pending"}),
        )
        .await;
    agent
        .update(json!({"sessionUpdate": "tool_call_update", "toolCallId": "w",
            "status": "failed", "content": [{"type": "content", "content": {"type": "text",
            "text": "{\"error\":{\"type\":\"tool_permission_denied\",\"message\":\"Permission denied by user\"}}"}}]}))
        .await;
    agent.end_turn(&prompt).await;
    assert!(turn(&mut events).await.iter().any(|event| matches!(
        event,
        HarnessEvent::ToolCall { tool_call }
            if tool_call.status == ToolCallStatus::Denied
                && tool_call.output.as_deref() == Some("Permission denied by user")
    )));
}
