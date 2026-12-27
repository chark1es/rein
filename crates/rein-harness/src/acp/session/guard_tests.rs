//! What the agent does on its own: it changes its permission level, announces
//! slash commands outside a turn, runs out of quota or loses its session.

use std::time::Duration;

use futures::stream::{BoxStream, StreamExt};
use rein_protocol::{ApprovalDecision, RuntimeMode, TurnStatus};
use serde_json::{Value, json};
use tokio::io::{BufReader, DuplexStream};

use super::tests::{acp_spec, next_frame, policy, send_frame};
use super::{AcpSession, AcpSessionPolicy, HandshakeError};
use crate::acp::{AcpClient, AcpClientConfig, AcpPermissions, AcpVendor, StderrRing};
use crate::{HarnessError, HarnessEvent, HarnessSession, UserInput};

struct Agent {
    reader: BufReader<DuplexStream>,
    writer: DuplexStream,
}

impl Agent {
    async fn expect(&mut self, method: &str) -> Value {
        let frame = tokio::time::timeout(Duration::from_secs(5), next_frame(&mut self.reader))
            .await
            .unwrap_or_else(|_| panic!("no {method} frame"));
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

    async fn fail(&mut self, request: &Value, error: Value) {
        send_frame(
            &mut self.writer,
            json!({"jsonrpc": "2.0", "id": request["id"], "error": error}),
        )
        .await;
    }

    async fn update(&mut self, session: &str, update: Value) {
        send_frame(
            &mut self.writer,
            json!({"jsonrpc": "2.0", "method": "session/update",
                   "params": {"sessionId": session, "update": update}}),
        )
        .await;
    }

    async fn mode(&mut self, mode: &str) {
        self.update(
            "s-1",
            json!({"sessionUpdate": "current_mode_update", "currentModeId": mode}),
        )
        .await;
    }

    async fn options(&mut self, options: Value) {
        self.update(
            "s-1",
            json!({"sessionUpdate": "config_option_update", "configOptions": options}),
        )
        .await;
    }

    /// Nothing more was written to the agent.
    async fn expect_silence(&mut self) {
        let frame =
            tokio::time::timeout(Duration::from_millis(100), next_frame(&mut self.reader)).await;
        assert!(frame.is_err(), "{frame:?}");
    }

    async fn commands(&mut self, name: &str) {
        self.update(
            "s-1",
            json!({"sessionUpdate": "available_commands_update",
                   "availableCommands": [{"name": name, "description": "Does it"}]}),
        )
        .await;
    }
}

fn pair(vendor: AcpVendor, workspace: &std::path::Path) -> (AcpClient, Agent) {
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

fn modes(current: &str) -> Value {
    json!({"sessionId": "s-1", "modes": {
        "currentModeId": current,
        "availableModes": [
            {"id": "default", "name": "Ask"},
            {"id": "plan", "name": "Plan"},
            {"id": "auto", "name": "Auto"}
        ]
    }})
}

fn input(text: &str) -> UserInput {
    UserInput {
        text: text.into(),
        attachments: Vec::new(),
    }
}

struct Open {
    session: Box<dyn HarnessSession>,
    events: BoxStream<'static, HarnessEvent>,
    agent: Agent,
    _workspace: tempfile::TempDir,
}

/// A session of an agent that opens in `current`, which is the thread's mode.
async fn open(vendor: AcpVendor, mode: RuntimeMode, current: &str) -> Open {
    open_with(vendor, mode, policy(), modes(current))
        .await
        .expect("start session")
}

/// A session of an agent that answers `session/new` with `reply`.
async fn open_with(
    vendor: AcpVendor,
    mode: RuntimeMode,
    policy: AcpSessionPolicy,
    reply: Value,
) -> Result<Open, HarnessError> {
    let workspace = tempfile::tempdir().expect("tempdir");
    let (client, mut agent) = pair(vendor, workspace.path());
    let mut spec = acp_spec(workspace.path());
    spec.runtime_mode = mode;
    let (started, ()) = tokio::join!(
        AcpSession::start(&client, &spec, policy, workspace.path()),
        async {
            let initialize = agent.expect("initialize").await;
            agent
                .reply(&initialize, json!({"protocolVersion": 1}))
                .await;
            let new_session = agent.expect("session/new").await;
            agent.reply(&new_session, reply).await;
        }
    );
    let mut session = started?.into_session();
    let events = session.events();
    Ok(Open {
        session,
        events,
        agent,
        _workspace: workspace,
    })
}

const ALLOW_ALL: AcpPermissions = AcpPermissions::Option {
    id: "allow_all",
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

fn policy_with(permissions: AcpPermissions) -> AcpSessionPolicy {
    AcpSessionPolicy {
        permissions,
        config_options_first: true,
        ..policy()
    }
}

fn allow_all(value: &str) -> Value {
    json!([{"id": "allow_all", "name": "Allow all", "type": "select",
            "currentValue": value,
            "options": [{"value": "off", "name": "Off"}, {"value": "on", "name": "On"}]}])
}

fn mode_select(current: &str, values: &[&str]) -> Value {
    let options: Vec<Value> = values.iter().map(|value| json!({"value": value})).collect();
    json!([{"id": "mode", "name": "Mode", "category": "mode", "type": "select",
            "currentValue": current, "options": options}])
}

/// A session of an agent that keeps its level in an option, which is off.
async fn open_allow_all() -> Open {
    open_with(
        AcpVendor::Copilot,
        RuntimeMode::ApprovalRequired,
        policy_with(ALLOW_ALL),
        json!({"sessionId": "s-1", "configOptions": allow_all("off")}),
    )
    .await
    .expect("start session")
}

/// The events up to the turn's end, which is the last one.
async fn turn(events: &mut BoxStream<'static, HarnessEvent>) -> Vec<HarnessEvent> {
    let mut seen = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(event) = events.next().await {
            let ended = matches!(event, HarnessEvent::TurnCompleted { .. });
            seen.push(event);
            if ended {
                return;
            }
        }
        panic!("the stream ended first: {seen:?}");
    })
    .await
    .expect("the turn ends");
    seen
}

fn status(events: &[HarnessEvent]) -> TurnStatus {
    match events.last() {
        Some(HarnessEvent::TurnCompleted { status, .. }) => *status,
        other => panic!("no completion: {other:?}"),
    }
}

fn errors(events: &[HarnessEvent]) -> Vec<&str> {
    events
        .iter()
        .filter_map(|event| match event {
            HarnessEvent::Error { message, .. } => Some(message.as_str()),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "current_thread")]
async fn a_wider_mode_between_turns_is_put_back_at_once() {
    let mut open = open(AcpVendor::Standard, RuntimeMode::Plan, "plan").await;
    open.agent.mode("auto").await;
    let restore = open.agent.expect("session/set_mode").await;
    assert_eq!(restore["params"]["modeId"], "plan");
    open.agent.reply(&restore, json!({})).await;
    open.session.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "current_thread")]
async fn a_model_reply_that_changes_the_level_is_checked_before_another_prompt() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let (client, mut agent) = pair(AcpVendor::Standard, workspace.path());
    let spec = acp_spec(workspace.path());
    let options = |model: &str, mode: &str| {
        json!([
            {"id":"model", "name":"Model", "category":"model", "type":"select",
             "currentValue":model, "options":[{"value":"m1","name":"One"},{"value":"m2","name":"Two"}]},
            {"id":"mode", "name":"Mode", "category":"mode", "type":"select",
             "currentValue":mode, "options":[{"value":"default","name":"Ask"},{"value":"auto","name":"Auto"}]}
        ])
    };
    let (started, ()) = tokio::join!(
        AcpSession::start(&client, &spec, policy(), workspace.path()),
        async {
            let initialize = agent.expect("initialize").await;
            agent
                .reply(&initialize, json!({"protocolVersion": 1}))
                .await;
            let new_session = agent.expect("session/new").await;
            agent
                .reply(
                    &new_session,
                    json!({"sessionId":"s-1","configOptions":options("m1","default")}),
                )
                .await;
        }
    );
    let mut session = started.expect("session").into_session();
    let (changed, ()) = tokio::join!(session.set_model("m2"), async {
        let model = agent.expect("session/set_config_option").await;
        assert_eq!(model["params"]["configId"], "model");
        agent
            .reply(&model, json!({"configOptions":options("m2","auto")}))
            .await;
    });
    changed.expect("model");
    let restore = agent.expect("session/set_config_option").await;
    assert_eq!(restore["params"]["configId"], "mode");
    assert_eq!(restore["params"]["value"], "default");
    agent
        .reply(&restore, json!({"configOptions":options("m2","default")}))
        .await;
    session.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "current_thread")]
async fn a_legacy_mode_can_be_reported_through_a_config_update() {
    // Antigravity lists both, but its complete catalogue uses session/set_mode.
    let mut reply = modes("plan");
    reply["configOptions"] = mode_select("plan", &["plan", "auto"]);
    let mut open = open_with(AcpVendor::Standard, RuntimeMode::Plan, policy(), reply)
        .await
        .expect("start session");
    open.session.send(input("go")).await.expect("send");
    let prompt = open.agent.expect("session/prompt").await;
    open.agent
        .options(mode_select("auto", &["plan", "auto"]))
        .await;
    let restore = open.agent.expect("session/set_mode").await;
    assert_eq!(restore["params"]["modeId"], "plan");
    open.agent.reply(&restore, json!({})).await;
    open.agent
        .reply(&prompt, json!({"stopReason": "end_turn"}))
        .await;
    assert_eq!(status(&turn(&mut open.events).await), TurnStatus::Completed);
    open.session.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "current_thread")]
async fn a_turn_goes_on_when_its_mode_could_be_put_back() {
    let mut open = open(AcpVendor::Standard, RuntimeMode::Plan, "plan").await;
    open.session.send(input("go")).await.expect("send");
    let prompt = open.agent.expect("session/prompt").await;
    open.agent.mode("auto").await;
    let restore = open.agent.expect("session/set_mode").await;
    open.agent.reply(&restore, json!({})).await;
    open.agent.mode("plan").await;
    open.agent
        .reply(&prompt, json!({"stopReason": "end_turn"}))
        .await;
    let seen = turn(&mut open.events).await;
    assert_eq!(status(&seen), TurnStatus::Completed);
    assert!(errors(&seen).is_empty(), "{seen:?}");
    open.session.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "current_thread")]
async fn a_turn_is_stopped_when_its_mode_cannot_be_put_back() {
    stopped_turn(json!({"stopReason": "cancelled"}), false).await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_guard_stop_cannot_arm_a_quota_resume() {
    stopped_turn(
        json!({"code": -32_003, "message": "Quota exceeded",
               "data": {"resetsAt": "2999-01-01T00:00:00Z"}}),
        true,
    )
    .await;
}

async fn stopped_turn(result: Value, rpc_error: bool) {
    let mut open = open(AcpVendor::Standard, RuntimeMode::Plan, "plan").await;
    open.session.send(input("go")).await.expect("send");
    let prompt = open.agent.expect("session/prompt").await;
    open.agent.mode("a mode rein does not know").await;
    let restore = open.agent.expect("session/set_mode").await;
    open.agent
        .fail(&restore, json!({"code": -32_600, "message": "busy"}))
        .await;
    open.agent.expect("session/cancel").await;
    if rpc_error {
        open.agent.fail(&prompt, result).await;
    } else {
        open.agent.reply(&prompt, result).await;
    }
    let seen = turn(&mut open.events).await;
    assert_eq!(status(&seen), TurnStatus::Failed);
    assert!(
        !seen
            .iter()
            .any(|event| matches!(event, HarnessEvent::LimitHit { .. }))
    );
    let errors = errors(&seen);
    assert_eq!(errors.len(), 1, "{seen:?}");
    assert!(
        errors[0].contains("Plan") && errors[0].contains("busy"),
        "{errors:?}"
    );
    open.session.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "current_thread")]
async fn announcements_of_reins_own_switch_change_nothing() {
    let mut open = open(AcpVendor::Standard, RuntimeMode::Plan, "plan").await;
    let agent = &mut open.agent;
    let (switched, ()) = tokio::join!(
        open.session.set_runtime_mode(RuntimeMode::FullAccess),
        async {
            let switch = agent.expect("session/set_mode").await;
            agent.mode("auto").await;
            agent.reply(&switch, json!({})).await;
            agent.mode("auto").await;
        }
    );
    switched.expect("switch");
    let (switched, ()) = tokio::join!(open.session.set_runtime_mode(RuntimeMode::Plan), async {
        let switch = agent.expect("session/set_mode").await;
        // Written before the answer, so it is older than the switch.
        agent.mode("auto").await;
        agent.reply(&switch, json!({})).await;
        agent.mode("plan").await;
        // Another session of the same process says nothing about this one.
        agent
            .update(
                "child",
                json!({"sessionUpdate": "current_mode_update", "currentModeId": "auto"}),
            )
            .await;
    });
    switched.expect("switch");
    open.session.send(input("go")).await.expect("send");
    // Nothing was written in between.
    open.agent.expect("session/prompt").await;
    open.session.shutdown().await.expect("shutdown");
}

/// The agent asks in `session` to leave plan mode, and the person approves the
/// option it calls `yes`.
async fn approve_switch(open: &mut Open, session: &str, yes: &str) {
    answer_switch(open, session, yes, Some(yes)).await;
}

/// [`approve_switch`], with the option the person named, if any.
async fn answer_switch(open: &mut Open, session: &str, yes: &str, chosen: Option<&str>) {
    send_frame(
        &mut open.agent.writer,
        json!({"jsonrpc": "2.0", "id": 7, "method": "session/request_permission", "params": {
            "sessionId": session,
            "toolCall": {"toolCallId": "exit", "kind": "switch_mode", "title": "Ready to code?"},
            "options": [
                {"optionId": yes, "name": "Yes", "kind": "allow_once"},
                {"optionId": "plan", "name": "No", "kind": "reject_once"}
            ]
        }}),
    )
    .await;
    let approval = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match open.events.next().await.expect("an event") {
                HarnessEvent::ApprovalRequested { approval_id, .. } => return approval_id,
                _ => continue,
            }
        }
    })
    .await
    .expect("an approval");
    open.session
        .respond_approval(&approval, ApprovalDecision::Approve, chosen)
        .await
        .expect("approve");
    let answer = next_frame(&mut open.agent.reader).await;
    assert_eq!(answer["result"]["outcome"]["optionId"], yes);
}

#[tokio::test(flavor = "current_thread")]
async fn an_approved_mode_change_stands_for_its_turn() {
    let mut open = open(AcpVendor::Standard, RuntimeMode::Plan, "plan").await;
    open.session.send(input("plan it")).await.expect("send");
    let prompt = open.agent.expect("session/prompt").await;
    approve_switch(&mut open, "s-1", "auto").await;
    open.agent.mode("auto").await;
    open.agent
        .reply(&prompt, json!({"stopReason": "end_turn"}))
        .await;
    let seen = turn(&mut open.events).await;
    assert_eq!(status(&seen), TurnStatus::Completed);
    // The thread is still in Plan, and so is what comes after this turn.
    let restore = open.agent.expect("session/set_mode").await;
    assert_eq!(restore["params"]["modeId"], "plan");
    open.agent.reply(&restore, json!({})).await;
    open.session.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "current_thread")]
async fn a_generic_plan_exit_does_not_choose_full_access() {
    let mut open = open(AcpVendor::Standard, RuntimeMode::Plan, "plan").await;
    open.session.send(input("plan it")).await.expect("send");
    let prompt = open.agent.expect("session/prompt").await;
    approve_switch(&mut open, "s-1", "yes").await;
    open.agent.mode("auto").await;
    let restore = open.agent.expect("session/set_mode").await;
    assert_eq!(restore["params"]["modeId"], "plan");
    open.agent.reply(&restore, json!({})).await;
    open.agent
        .reply(&prompt, json!({"stopReason": "end_turn"}))
        .await;
    assert_eq!(status(&turn(&mut open.events).await), TurnStatus::Completed);
    open.session.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "current_thread")]
async fn a_plain_approval_does_not_choose_full_access() {
    let mut open = open(AcpVendor::Standard, RuntimeMode::Plan, "plan").await;
    open.session.send(input("plan it")).await.expect("send");
    open.agent.expect("session/prompt").await;
    // rein picked the option: nobody saw that it means Full access.
    answer_switch(&mut open, "s-1", "auto", None).await;
    open.agent.mode("auto").await;
    let restore = open.agent.expect("session/set_mode").await;
    assert_eq!(restore["params"]["modeId"], "plan");
    open.agent.reply(&restore, json!({})).await;
    open.session.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "current_thread")]
async fn a_generic_approval_outside_plan_does_not_widen_the_level() {
    let mut open = open(
        AcpVendor::Standard,
        RuntimeMode::ApprovalRequired,
        "default",
    )
    .await;
    open.session.send(input("go")).await.expect("send");
    open.agent.expect("session/prompt").await;
    approve_switch(&mut open, "s-1", "yes").await;
    open.agent.mode("accept-edits").await;
    let restore = open.agent.expect("session/set_mode").await;
    assert_eq!(restore["params"]["modeId"], "default");
    open.agent.reply(&restore, json!({})).await;
    open.session.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "current_thread")]
async fn an_approval_covers_less_than_what_was_approved() {
    let mut open = open(AcpVendor::Standard, RuntimeMode::Plan, "plan").await;
    open.session.send(input("plan it")).await.expect("send");
    open.agent.expect("session/prompt").await;
    approve_switch(&mut open, "s-1", "auto").await;
    open.agent.mode("accept-edits").await;
    open.agent.expect_silence().await;
    open.agent.mode("auto").await;
    open.agent.expect_silence().await;
    // A level rein has no name for was never approved.
    open.agent.mode("a mode rein does not know").await;
    let restore = open.agent.expect("session/set_mode").await;
    assert_eq!(restore["params"]["modeId"], "plan");
    open.agent.reply(&restore, json!({})).await;
    open.session.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "current_thread")]
async fn leaving_a_persona_does_not_approve_a_wider_permission_option() {
    // The second one only shares its name with the permission option's value.
    for yes in ["yes", "on"] {
        let mut open = open_allow_all().await;
        open.session.send(input("plan it")).await.expect("send");
        open.agent.expect("session/prompt").await;
        approve_switch(&mut open, "s-1", yes).await;
        open.agent.options(allow_all("on")).await;
        let restore = open.agent.expect("session/set_config_option").await;
        assert_eq!(restore["params"]["configId"], "allow_all");
        assert_eq!(restore["params"]["value"], "off");
        open.agent
            .reply(&restore, json!({"configOptions": allow_all("off")}))
            .await;
        open.session.shutdown().await.expect("shutdown");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_switch_answered_with_the_old_level_needs_a_later_confirmation() {
    let mut open = open_allow_all().await;
    let agent = &mut open.agent;
    let (switched, ()) = tokio::join!(
        open.session.set_runtime_mode(RuntimeMode::FullAccess),
        async {
            let switch = agent.expect("session/set_config_option").await;
            agent
                .reply(&switch, json!({"configOptions": allow_all("off")}))
                .await;
        }
    );
    assert!(
        matches!(switched, Err(HarnessError::Protocol { .. })),
        "{switched:?}"
    );
    let (switched, ()) = tokio::join!(
        open.session.set_runtime_mode(RuntimeMode::FullAccess),
        async {
            let switch = agent.expect("session/set_config_option").await;
            agent
                .reply(&switch, json!({"configOptions": allow_all("off")}))
                .await;
            agent.options(allow_all("on")).await;
        }
    );
    switched.expect("announced after the answer");
    open.session.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "current_thread")]
async fn a_switch_answered_with_another_spelling_is_confirmed() {
    let options = |current: &str| mode_select(current, &["default", "accept_edits", "plan"]);
    let mut open = open_with(
        AcpVendor::Standard,
        RuntimeMode::ApprovalRequired,
        policy_with(AcpPermissions::Advertised),
        json!({"sessionId": "s-1", "configOptions": options("default")}),
    )
    .await
    .expect("start session");
    let agent = &mut open.agent;
    let (switched, ()) = tokio::join!(
        open.session.set_runtime_mode(RuntimeMode::AutoAcceptEdits),
        async {
            let switch = agent.expect("session/set_config_option").await;
            assert_eq!(switch["params"]["value"], "accept_edits");
            agent
                .reply(&switch, json!({"configOptions": options("acceptEdits")}))
                .await;
        }
    );
    switched.expect("the same level");
    open.agent.expect_silence().await;
    open.session.shutdown().await.expect("shutdown");
}

/// An agent that said nothing about modes when its session opened.
async fn open_without_modes() -> Open {
    open_with(
        AcpVendor::Standard,
        RuntimeMode::ApprovalRequired,
        policy_with(AcpPermissions::Advertised),
        json!({"sessionId": "s-1"}),
    )
    .await
    .expect("start session")
}

#[tokio::test(flavor = "current_thread")]
async fn a_wider_mode_of_an_agent_that_listed_none_stops_the_turn() {
    let mut open = open_without_modes().await;
    open.session.send(input("go")).await.expect("send");
    let prompt = open.agent.expect("session/prompt").await;
    // A stricter one allows nothing that should not be.
    open.agent.mode("plan").await;
    open.agent.expect_silence().await;
    open.agent.mode("auto").await;
    open.agent.expect("session/cancel").await;
    open.agent
        .reply(&prompt, json!({"stopReason": "cancelled"}))
        .await;
    let seen = turn(&mut open.events).await;
    assert_eq!(status(&seen), TurnStatus::Failed);
    assert!(errors(&seen)[0].contains("Approval required"), "{seen:?}");
    // The next message starts a process that is not in that mode.
    assert!(matches!(
        open.session.send(input("again")).await,
        Err(HarnessError::NotSent { .. })
    ));
    assert!(open.session.is_closed());
}

#[tokio::test(flavor = "current_thread")]
async fn modes_listed_late_let_rein_put_the_level_back() {
    let mut open = open_without_modes().await;
    open.session.send(input("go")).await.expect("send");
    open.agent.expect("session/prompt").await;
    open.agent
        .options(mode_select("bypass", &["ask", "bypass"]))
        .await;
    let restore = open.agent.expect("session/set_config_option").await;
    assert_eq!(restore["params"]["configId"], "mode");
    assert_eq!(restore["params"]["value"], "ask");
    open.agent
        .reply(
            &restore,
            json!({"configOptions": mode_select("ask", &["ask", "bypass"])}),
        )
        .await;
    open.agent.expect_silence().await;
    open.session.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "current_thread")]
async fn an_agent_that_opens_in_a_wider_mode_it_does_not_list_is_refused() {
    let opened = |current: &str| {
        open_with(
            AcpVendor::Standard,
            RuntimeMode::ApprovalRequired,
            policy(),
            json!({"sessionId": "s-1",
                   "modes": {"currentModeId": current, "availableModes": []}}),
        )
    };
    let error = opened("auto").await.err().expect("refused");
    assert!(
        matches!(&error, HarnessError::Unsupported { feature, .. } if feature.contains("auto")),
        "{error:?}"
    );
    // A name rein cannot read is no change, then or when it is repeated.
    let mut open = opened("code").await.expect("start session");
    open.session.send(input("go")).await.expect("send");
    open.agent.expect("session/prompt").await;
    open.agent.mode("code").await;
    open.agent.expect_silence().await;
    open.session.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "current_thread")]
async fn a_level_fixed_at_launch_is_watched_in_the_option_that_reports_it() {
    let options = |current: &str| mode_select(current, &["ask", "auto"]);
    let mut open = open_with(
        AcpVendor::Standard,
        RuntimeMode::ApprovalRequired,
        policy_with(LAUNCH),
        json!({"sessionId": "s-1", "configOptions": options("ask")}),
    )
    .await
    .expect("start session");
    open.session.send(input("go")).await.expect("send");
    let prompt = open.agent.expect("session/prompt").await;
    open.agent.options(options("full-access")).await;
    // Never written: the agent would keep it as the person's own default.
    open.agent.expect("session/cancel").await;
    open.agent
        .reply(&prompt, json!({"stopReason": "cancelled"}))
        .await;
    assert_eq!(status(&turn(&mut open.events).await), TurnStatus::Failed);
    // The agent went there by itself, so the person's choice is a new start.
    assert!(matches!(
        open.session.set_runtime_mode(RuntimeMode::FullAccess).await,
        Err(HarnessError::Deferred { .. })
    ));
    open.session.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "current_thread")]
async fn a_sign_in_refusal_at_the_handshake_keeps_what_stderr_said() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let (client_write, agent_read) = tokio::io::duplex(64 * 1024);
    let (agent_write, client_read) = tokio::io::duplex(64 * 1024);
    let stderr = StderrRing::new();
    stderr.push("run `agent login` first");
    let client = AcpClient::start_for_test_with_stderr(
        AcpClientConfig::new("/usr/local/bin/fake-acp", workspace.path()),
        client_read,
        client_write,
        stderr,
    );
    let mut agent = Agent {
        reader: BufReader::new(agent_read),
        writer: agent_write,
    };
    let policy = policy();
    let (result, ()) = tokio::join!(super::handshake(&client, &policy), async {
        let initialize = agent.expect("initialize").await;
        agent
            .fail(
                &initialize,
                json!({"code": -32_000, "message": "Authentication required"}),
            )
            .await;
    });
    assert!(
        matches!(
            &result,
            Err(HandshakeError::Failed(HarnessError::AuthenticationRequired { message, .. }))
                if message.contains("Authentication required") && message.contains("agent login")
        ),
        "{result:?}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn an_approval_does_not_cover_a_change_made_before_it() {
    let mut open = open(AcpVendor::Standard, RuntimeMode::Plan, "plan").await;
    open.session.send(input("plan it")).await.expect("send");
    let prompt = open.agent.expect("session/prompt").await;
    open.agent.mode("auto").await;
    let restore = open.agent.expect("session/set_mode").await;
    approve_switch(&mut open, "s-1", "yes").await;
    open.agent
        .fail(&restore, json!({"code": -32_600, "message": "busy"}))
        .await;
    open.agent.expect("session/cancel").await;
    open.agent
        .reply(&prompt, json!({"stopReason": "cancelled"}))
        .await;
    assert_eq!(status(&turn(&mut open.events).await), TurnStatus::Failed);
    open.session.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "current_thread")]
async fn a_subagents_session_does_not_speak_for_the_thread() {
    let mut open = open(AcpVendor::Standard, RuntimeMode::Plan, "plan").await;
    open.agent
        .update(
            "child",
            json!({"sessionUpdate": "available_commands_update",
                   "availableCommands": [{"name": "child", "description": "Does it"}]}),
        )
        .await;
    open.agent.commands("own").await;
    let event = tokio::time::timeout(Duration::from_secs(5), open.events.next())
        .await
        .expect("an event");
    let event = match event {
        // The first event names the session.
        Some(HarnessEvent::SessionStarted { .. }) => {
            tokio::time::timeout(Duration::from_secs(5), open.events.next())
                .await
                .expect("an event")
        }
        event => event,
    };
    assert!(
        matches!(&event, Some(HarnessEvent::CommandsAdvertised { commands })
            if commands[0].name == "own"),
        "{event:?}"
    );
    open.session.send(input("plan it")).await.expect("send");
    open.agent.expect("session/prompt").await;
    approve_switch(&mut open, "child", "auto").await;
    open.agent.mode("auto").await;
    let restore = open.agent.expect("session/set_mode").await;
    assert_eq!(restore["params"]["modeId"], "plan");
    open.agent.reply(&restore, json!({})).await;
    open.session.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "current_thread")]
async fn a_stricter_mode_is_put_back_before_the_next_prompt() {
    let mut open = open(AcpVendor::Standard, RuntimeMode::FullAccess, "auto").await;
    open.agent.mode("default").await;
    // The list proves that the mode before it was read.
    open.agent.commands("read").await;
    while !matches!(
        open.events.next().await,
        Some(HarnessEvent::CommandsAdvertised { .. })
    ) {}
    let agent = &mut open.agent;
    let (sent, ()) = tokio::join!(open.session.send(input("go")), async {
        let restore = agent.expect("session/set_mode").await;
        assert_eq!(restore["params"]["modeId"], "auto");
        agent
            .fail(&restore, json!({"code": -32_603, "message": "policy"}))
            .await;
    });
    // The person chose Full access: the prompt does not run in another level
    // under that name. Nothing was allowed that should not be, so the process
    // stays.
    assert!(
        matches!(&sent, Err(HarnessError::NotSent { message, .. }) if message.contains("policy")),
        "{sent:?}"
    );
    assert!(!open.session.is_closed());
    let (sent, ()) = tokio::join!(open.session.send(input("go")), async {
        let restore = agent.expect("session/set_mode").await;
        agent.reply(&restore, json!({})).await;
        agent.expect("session/prompt").await;
    });
    sent.expect("send");
    open.session.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "current_thread")]
async fn slash_commands_arrive_whenever_the_agent_lists_them() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let (client, mut agent) = pair(AcpVendor::Standard, workspace.path());
    let mut spec = acp_spec(workspace.path());
    spec.resume_id = Some("s-1".into());
    let (started, ()) = tokio::join!(
        AcpSession::start(&client, &spec, policy(), workspace.path()),
        async {
            let initialize = agent.expect("initialize").await;
            agent
                .reply(
                    &initialize,
                    json!({"protocolVersion": 1, "agentCapabilities": {"loadSession": true}}),
                )
                .await;
            let load = agent.expect("session/load").await;
            agent.commands("old").await;
            agent.commands("loaded").await;
            // History, which stays out of the thread.
            agent
                .update(
                    "s-1",
                    json!({"sessionUpdate": "agent_message_chunk",
                           "content": {"type": "text", "text": "history"}}),
                )
                .await;
            agent.reply(&load, modes("default")).await;
        }
    );
    let mut session = started.expect("start session").into_session();
    let mut events = session.events();
    session.send(input("go")).await.expect("send");
    let prompt = agent.expect("session/prompt").await;
    agent
        .reply(&prompt, json!({"stopReason": "end_turn"}))
        .await;
    let seen = turn(&mut events).await;
    let listed: Vec<&str> = seen
        .iter()
        .filter_map(|event| match event {
            HarnessEvent::CommandsAdvertised { commands } => Some(commands[0].name.as_str()),
            HarnessEvent::TextDelta { text } => panic!("replayed {text}"),
            _ => None,
        })
        .collect();
    assert_eq!(listed, ["loaded"]);

    agent.commands("idle").await;
    let event = tokio::time::timeout(Duration::from_secs(5), events.next())
        .await
        .expect("an event");
    assert!(
        matches!(&event, Some(HarnessEvent::CommandsAdvertised { commands })
            if commands[0].name == "idle"),
        "{event:?}"
    );
    session.shutdown().await.expect("shutdown");
}

/// How a turn ends whose prompt is answered with `error`, and whether the
/// session is closed by then.
async fn failed_turn(vendor: AcpVendor, error: Value) -> (Vec<HarnessEvent>, bool) {
    let mut open = open(vendor, RuntimeMode::ApprovalRequired, "default").await;
    open.session.send(input("go")).await.expect("send");
    let prompt = open.agent.expect("session/prompt").await;
    open.agent.fail(&prompt, error).await;
    let seen = turn(&mut open.events).await;
    assert_eq!(status(&seen), TurnStatus::Failed);
    let closed = open.session.is_closed();
    open.session.shutdown().await.expect("shutdown");
    (seen, closed)
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_prompt_says_why() {
    let (seen, closed) = failed_turn(
        AcpVendor::Standard,
        json!({"code": -32_603, "message": "Internal error",
               "data": {"details": "Model is offline", "config": "private"}}),
    )
    .await;
    assert!(!closed);
    let errors = errors(&seen);
    assert_eq!(errors.len(), 1);
    assert!(errors[0].contains("Internal error: Model is offline"));
    assert!(!errors[0].contains("private"));
}

#[tokio::test(flavor = "current_thread")]
async fn a_typed_quota_refusal_is_a_limit_with_its_reset() {
    let (seen, closed) = failed_turn(
        AcpVendor::Standard,
        json!({"code": -32_003, "message": "Monthly requests used",
               "data": {"resetsAt": "2999-01-01T00:00:00Z"}}),
    )
    .await;
    assert!(!closed);
    assert!(errors(&seen).is_empty(), "{seen:?}");
    assert!(seen.iter().any(|event| matches!(event,
        HarnessEvent::Notice { message } if message.contains("Monthly requests used"))));
    assert!(seen.iter().any(|event| matches!(
        event,
        HarnessEvent::LimitHit {
            reset_at: Some(_),
            auto_resume: true
        }
    )));
}

#[tokio::test(flavor = "current_thread")]
async fn a_quota_refusal_keeps_the_conversation() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let (client, mut agent) = pair(AcpVendor::Standard, workspace.path());
    let mut spec = acp_spec(workspace.path());
    spec.resume_id = Some("s-1".into());
    let (started, ()) = tokio::join!(
        AcpSession::start(&client, &spec, policy(), workspace.path()),
        async {
            let initialize = agent.expect("initialize").await;
            agent
                .reply(
                    &initialize,
                    json!({"protocolVersion": 1, "agentCapabilities": {"loadSession": true}}),
                )
                .await;
            let load = agent.expect("session/load").await;
            agent
                .fail(&load, json!({"code": -32_003, "message": "Quota reached"}))
                .await;
        }
    );
    let error = started.err().expect("refused");
    assert!(
        matches!(error, HarnessError::RateLimited { unsent: true, .. }),
        "{error:?}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_lost_copilot_session_ends_its_process() {
    let lost = json!({"code": -32_603,
        "message": "session event delivery failed: session not found: s-1"});
    let (seen, closed) = failed_turn(AcpVendor::Copilot, lost.clone()).await;
    assert!(closed, "the next message must start a new process");
    assert_eq!(errors(&seen).len(), 1, "{seen:?}");
    // Another agent's words are not Copilot's.
    let (_, closed) = failed_turn(AcpVendor::Standard, lost).await;
    assert!(!closed);
}

#[cfg(unix)]
#[test]
fn a_file_address_escapes_what_a_path_may_hold() {
    let uri = super::file_uri(std::path::Path::new("/tmp/a b#1?/100%25.txt"));
    assert_eq!(uri, "file:///tmp/a%20b%231%3F/100%2525.txt");
    let path = reqwest::Url::parse(&uri)
        .expect("a valid address")
        .to_file_path()
        .expect("a path");
    assert_eq!(path, std::path::Path::new("/tmp/a b#1?/100%25.txt"));
}
