//! A thread's permission level reaches an agent that keeps it somewhere other
//! than its session modes.

use rein_protocol::RuntimeMode;
use serde_json::{Value, json};

use super::tests::{acp_pair, acp_spec, next_frame, policy, send_frame};
use super::{AcpSession, AcpSessionPolicy};
use crate::acp::AcpPermissions;
use crate::{HarnessError, HarnessSession};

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

fn options(autopilot: &str) -> Value {
    json!([
        {"type": "select", "id": "mode", "category": "mode", "currentValue": "vibe",
         "options": [{"value": "vibe", "name": "Default"}, {"value": "plan", "name": "Plan"}]},
        {"type": "select", "id": "autopilot", "currentValue": autopilot,
         "options": [{"value": "on", "name": "Autopilot"}, {"value": "off", "name": "Supervised"}]}
    ])
}

/// Starts a session on an agent that answers `session/new` with `session`,
/// then acknowledges each option it is sent. Returns the start's answer and
/// the options, in order.
async fn start(
    permissions: AcpPermissions,
    mode: RuntimeMode,
    session: Value,
) -> (Result<Box<dyn HarnessSession>, HarnessError>, Vec<Value>) {
    let workspace = tempfile::tempdir().expect("tempdir");
    let (client, mut reader, mut writer) = acp_pair(workspace.path());
    let (sent, mut set) = tokio::sync::mpsc::unbounded_channel();
    // It stays open for the session the caller goes on to use.
    tokio::spawn(async move {
        let initialize = next_frame(&mut reader).await;
        send_frame(
            &mut writer,
            json!({"jsonrpc": "2.0", "id": initialize["id"], "result": {"protocolVersion": 1}}),
        )
        .await;
        let new_session = next_frame(&mut reader).await;
        send_frame(
            &mut writer,
            json!({"jsonrpc": "2.0", "id": new_session["id"], "result": session}),
        )
        .await;
        loop {
            let frame = next_frame(&mut reader).await;
            // Recorded first: the start goes on as soon as it is answered.
            if sent.send(frame["params"].clone()).is_err() {
                return;
            }
            let value = frame["params"]["value"].as_str().unwrap_or_default();
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": frame["id"],
                       "result": {"configOptions": options(value)}}),
            )
            .await;
        }
    });
    let mut spec = acp_spec(workspace.path());
    spec.runtime_mode = mode;
    let policy = AcpSessionPolicy {
        permissions,
        config_options_first: true,
        ..policy()
    };
    let started = AcpSession::start(&client, &spec, policy, workspace.path())
        .await
        .map(super::StartedAcpSession::into_session);
    let mut options = Vec::new();
    while let Ok(option) = set.try_recv() {
        options.push(option);
    }
    (started, options)
}

#[tokio::test(flavor = "current_thread")]
async fn a_supervised_thread_turns_autopilot_off_before_its_first_prompt() {
    let reply = json!({"sessionId": "s-1", "configOptions": options("on")});
    let (session, set) = start(AUTOPILOT, RuntimeMode::ApprovalRequired, reply).await;
    let session = session.expect("start session");
    assert_eq!(set.len(), 1);
    assert_eq!(set[0]["configId"], "autopilot");
    assert_eq!(set[0]["value"], "off");
    assert_eq!(
        session.controls().expect("controls").modes,
        [RuntimeMode::FullAccess, RuntimeMode::ApprovalRequired]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn an_agent_without_its_permission_option_does_not_start_supervised() {
    // An older version: no `autopilot`, and no way to know what it asks about.
    let (session, set) = start(
        AUTOPILOT,
        RuntimeMode::ApprovalRequired,
        json!({"sessionId": "s-1"}),
    )
    .await;
    assert!(matches!(
        session.err(),
        Some(HarnessError::Unsupported { feature, .. }) if feature.contains("Approval required")
    ));
    assert!(set.is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn a_level_set_at_launch_is_never_written_in_the_session() {
    let reply = |mode: &str| {
        json!({"sessionId": "s-1", "modes": {
            "availableModes": [
                {"id": "ask", "name": "Ask"},
                {"id": "auto", "name": "Auto"},
                {"id": "full-access", "name": "Full access"}
            ],
            "currentModeId": mode
        }})
    };
    let (session, set) = start(LAUNCH, RuntimeMode::ApprovalRequired, reply("ask")).await;
    let mut session = session.expect("start session");
    assert!(set.is_empty());
    session
        .set_runtime_mode(RuntimeMode::ApprovalRequired)
        .await
        .expect("already in it");
    assert!(matches!(
        session.set_runtime_mode(RuntimeMode::FullAccess).await,
        Err(HarnessError::Deferred { .. })
    ));

    // The agent did not take the flag: it runs in a level nobody chose.
    let (session, _) = start(LAUNCH, RuntimeMode::ApprovalRequired, reply("full-access")).await;
    assert!(matches!(
        session.err(),
        Some(HarnessError::Unsupported { .. })
    ));
}
