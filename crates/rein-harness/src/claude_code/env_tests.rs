//! A Claude Code session that launched rein does not leak into the agents
//! rein starts (t3code #29169).

use super::*;

/// What a Claude Code session exports to the processes it launches: t3code's
/// list, and what Claude Code 2.1.352 was seen exporting.
const PARENT_SESSION: &[&str] = &[
    "CLAUDECODE",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_HOST_SESSION_ID",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_EXECPATH",
    "CLAUDE_CODE_DESKTOP_APP_VERSION",
    "CLAUDE_CODE_TASK_LIST_ID",
    "CLAUDE_CODE_CHILD_NOTES_DIR",
    "CLAUDE_EFFORT",
    "CLAUDE_PID",
    "CLAUDE_AGENT_SDK_VERSION",
];

#[test]
fn claude_children_drop_every_variable_of_the_session_that_launched_rein() {
    for name in PARENT_SESSION {
        assert!(SCRUBBED_ENV.contains(name), "{name} reaches a Claude child");
    }
    assert!(SCRUBBED_ENV.contains(&"ELECTRON_RUN_AS_NODE"));
}

#[test]
fn acp_children_drop_them_too() {
    let config = crate::acp::AcpClientConfig::new("/bin/agent", "/tmp");
    for name in PARENT_SESSION {
        assert!(
            config.scrubbed_env.iter().any(|key| key == name),
            "{name} reaches an ACP child"
        );
    }
}

/// The variables rein itself names for a session still reach it: the scrub
/// only removes what was inherited.
#[cfg(unix)]
#[tokio::test]
async fn a_variable_the_session_names_itself_still_applies() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let path = workspace.path().join("claude");
    let dump = workspace.path().join("env.txt");
    crate::test_scripts::write_script(
        &path,
        &format!("#!/bin/sh\nenv > '{}'\nexit 0\n", dump.display()),
    );
    let harness = ClaudeCodeHarness::with_install(HarnessInstall {
        path,
        version: "2.1.352".into(),
    });
    let mut spec = super::cost_session_tests::spec(workspace.path(), None);
    spec.env_overrides
        .insert("CLAUDE_EFFORT".into(), "low".into());
    let mut session = harness.start_session(spec).await.expect("start");
    let mut events = session.events();
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        while futures::StreamExt::next(&mut events).await.is_some() {}
    })
    .await
    .expect("the stream ends once the CLI exits");
    drop(events);
    session.shutdown().await.expect("shutdown");
    let env = std::fs::read_to_string(&dump).expect("env dump");
    assert!(env.lines().any(|line| line == "CLAUDE_EFFORT=low"), "{env}");
    assert!(
        env.lines()
            .any(|line| line == "CLAUDE_CODE_ENTRYPOINT=rein")
    );
    for name in PARENT_SESSION
        .iter()
        .filter(|name| !matches!(**name, "CLAUDE_EFFORT"))
    {
        assert!(
            !env.lines()
                .any(|line| line.starts_with(&format!("{name}="))),
            "{name} reached the child"
        );
    }
}
