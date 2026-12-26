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

/// Set in the copy of the test binary that
/// `a_launching_session_does_not_reach_the_child_but_what_rein_names_does`
/// starts, which runs the real check.
#[cfg(unix)]
const CHILD_MARKER: &str = "REIN_TEST_PARENT_SESSION_CHILD";

/// rein started from inside a Claude Code session: its variables are in rein's
/// own environment. None reaches the Claude child, and the variables rein
/// itself names for the session still apply.
///
/// The test process cannot set its own environment safely while other tests
/// run, so it starts a copy of the test binary with that environment, running
/// only this test, and the copy does the check.
#[cfg(unix)]
#[tokio::test]
async fn a_launching_session_does_not_reach_the_child_but_what_rein_names_does() {
    if std::env::var_os(CHILD_MARKER).is_some() {
        check_the_child_environment().await;
        return;
    }
    let name = "claude_code::env_tests::\
                a_launching_session_does_not_reach_the_child_but_what_rein_names_does";
    let mut command = std::process::Command::new(std::env::current_exe().expect("test binary"));
    command
        .args(["--exact", name, "--nocapture", "--test-threads=1"])
        .env(CHILD_MARKER, "1");
    for variable in PARENT_SESSION {
        command.env(variable, "from-the-parent-session");
    }
    let output = tokio::task::spawn_blocking(move || command.output())
        .await
        .expect("join")
        .expect("run the test binary");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    // The copy ran the check rather than filtering every test out.
    assert!(stdout.contains("1 passed"), "{stdout}\n{stderr}");
}

#[cfg(unix)]
async fn check_the_child_environment() {
    for variable in PARENT_SESSION {
        assert_eq!(
            std::env::var(variable).as_deref(),
            Ok("from-the-parent-session"),
            "the parent session's {variable} is in rein's environment"
        );
    }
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
    // The daemon's switch for Claude's own auto-memory (DL-20) reaches the CLI.
    spec.env_overrides
        .insert(ENV_DISABLE_AUTO_MEMORY.into(), "1".into());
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
    // What the session names wins over what was inherited.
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
    assert!(!env.contains("from-the-parent-session"), "{env}");
    assert!(
        env.lines()
            .any(|line| line == "CLAUDE_CODE_DISABLE_AUTO_MEMORY=1"),
        "{env}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_session_runs_the_pinned_program_with_its_arguments_and_environment() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let path = workspace.path().join("claude");
    let dump = workspace.path().join("dump.txt");
    crate::test_scripts::write_script(
        &path,
        &format!(
            "#!/bin/sh\ncase \"$*\" in *--version*) echo 2.1.352; exit 0;; esac\n\
             printf '%s\\n' \"$@\" > '{dump}'\nenv >> '{dump}'\nexit 0\n",
            dump = dump.display()
        ),
    );
    let program = HarnessProgram::managed(
        HarnessKind::ClaudeCode,
        &path,
        vec!["--settings=$HOME/acme.json".into()],
        BTreeMap::from([(
            ENV_ANTHROPIC_BASE_URL.to_owned(),
            "https://gateway.example".to_owned(),
        )]),
    )
    .expect("a valid pin");
    let harness = ClaudeCodeHarness::with_managed_program(program);
    let mut spec = super::cost_session_tests::spec(workspace.path(), None);
    spec.env_overrides
        .insert(ENV_ANTHROPIC_BASE_URL.into(), "http://127.0.0.1:1".into());
    let mut session = harness.start_session(spec).await.expect("start");
    let mut events = session.events();
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        while futures::StreamExt::next(&mut events).await.is_some() {}
    })
    .await
    .expect("the stream ends once the CLI exits");
    drop(events);
    session.shutdown().await.expect("shutdown");
    let dump = std::fs::read_to_string(&dump).expect("dump");
    let mut lines = dump.lines();
    assert_eq!(lines.next(), Some("--settings=$HOME/acme.json"), "{dump}");
    assert_eq!(lines.next(), Some("-p"), "{dump}");
    assert!(
        dump.lines()
            .any(|line| line == "ANTHROPIC_BASE_URL=https://gateway.example"),
        "{dump}"
    );
}

#[test]
fn the_auto_memory_switch_is_passed_to_the_cli_not_kept_by_rein() {
    assert_eq!(ENV_DISABLE_AUTO_MEMORY, "CLAUDE_CODE_DISABLE_AUTO_MEMORY");
    assert!(!REIN_ONLY_ENV.contains(&ENV_DISABLE_AUTO_MEMORY));
    assert!(!SCRUBBED_ENV.contains(&ENV_DISABLE_AUTO_MEMORY));
}
