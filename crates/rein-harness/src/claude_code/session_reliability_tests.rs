//! Session-level reliability: stray stdout lines, the resumed start's MCP
//! wait, and where the MCP config with its bearer token lives.

use super::*;

fn spec(workspace: &Path, resume_id: Option<&str>) -> SessionSpec {
    SessionSpec {
        foreign: false,
        session_instructions: None,
        stable_instructions: None,
        prompt_suggestions: None,
        effort_named: false,
        workspace: workspace.to_path_buf(),
        model: "claude-sonnet-5-5".into(),
        runtime_mode: RuntimeMode::FullAccess,
        reasoning_effort: None,
        fast: false,
        resume_id: resume_id.map(str::to_owned),
        native_fork: false,
        native_fork_turn: None,
        mcp_endpoint: None,
        env_overrides: BTreeMap::new(),
        attachments: Vec::new(),
        agent_id: None,
        rewind: None,
    }
}

// ---------------------------------------------------------------------------
// MCP_CONNECTION_NONBLOCKING on resumed starts (t3code #34822)
// ---------------------------------------------------------------------------

#[test]
fn a_resumed_start_waits_for_rein_s_mcp_server() {
    let workspace = std::env::temp_dir();
    assert_eq!(
        resume_env(&spec(&workspace, Some("sess-1")), |_| false),
        Some((ENV_MCP_NONBLOCKING, "0"))
    );
}

#[test]
fn a_fresh_start_keeps_the_cli_default() {
    let workspace = std::env::temp_dir();
    assert_eq!(resume_env(&spec(&workspace, None), |_| false), None);
    assert_eq!(resume_env(&spec(&workspace, Some("")), |_| false), None);
}

#[test]
fn a_person_s_own_setting_wins() {
    let workspace = std::env::temp_dir();
    let mut overridden = spec(&workspace, Some("sess-1"));
    overridden
        .env_overrides
        .insert(ENV_MCP_NONBLOCKING.into(), "1".into());
    assert_eq!(resume_env(&overridden, |_| false), None);
    assert_eq!(
        resume_env(&spec(&workspace, Some("sess-1")), |name| name
            == ENV_MCP_NONBLOCKING),
        None,
        "set in the daemon's own environment"
    );
}

// ---------------------------------------------------------------------------
// Stray stdout lines (t3code #52479, mirrored from the Codex rule)
// ---------------------------------------------------------------------------

#[cfg(unix)]
fn stray_cli(directory: &Path, body: &str) -> HarnessInstall {
    let path = directory.join("claude");
    crate::test_scripts::write_script(&path, &format!("#!/bin/sh\n{body}\n"));
    HarnessInstall {
        path,
        version: "2.1.352".into(),
    }
}

/// Every event until the stream ends; panics if it is still open after
/// 20 seconds.
#[cfg(unix)]
async fn drain(session: &mut Box<dyn HarnessSession>) -> Vec<HarnessEvent> {
    let mut events = session.events();
    let mut seen = Vec::new();
    let collect = async {
        while let Some(event) = events.next().await {
            seen.push(event);
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(20), collect)
        .await
        .expect("the event stream ends once the CLI is gone");
    seen
}

/// A hundred lines in a row that are not the protocol end the session with
/// one error, instead of a failure row per line or a session that never ends.
#[cfg(unix)]
#[tokio::test]
async fn a_hundred_stray_lines_in_a_row_close_the_session() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let install = stray_cli(
        workspace.path(),
        r#"i=0
while [ $i -lt 100 ]; do echo "shim says hello $i"; i=$((i+1)); done
sleep 30"#,
    );
    let harness = ClaudeCodeHarness::with_install(install);
    let mut session = harness
        .start_session(spec(workspace.path(), None))
        .await
        .expect("start");
    let started = std::time::Instant::now();
    let events = drain(&mut session).await;
    assert!(
        started.elapsed() < std::time::Duration::from_secs(15),
        "the session ended instead of waiting out the CLI's 30 s sleep"
    );
    let errors: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            HarnessEvent::TransportClosed {
                message,
                retryable,
                kind: crate::TransportCloseKind::Read,
                ..
            } => Some((message.clone(), *retryable)),
            _ => None,
        })
        .collect();
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, HarnessEvent::Error { .. }))
    );
    assert_eq!(errors.len(), 1, "{events:?}");
    assert!(errors[0].0.contains("100 lines"), "{errors:?}");
    assert!(!errors[0].0.contains("hello"), "no payload in the row");
    assert!(!errors[0].1);
    assert!(
        events.iter().any(|event| matches!(
            event,
            HarnessEvent::TransportClosed {
                kind: TransportCloseKind::Exit,
                ..
            }
        )),
        "the supervisor still reports the failed exit after a read failure: {events:?}"
    );
    session.shutdown().await.expect("shutdown");
}

/// Stray lines with protocol frames between them never add up, and never
/// raise a row.
#[cfg(unix)]
#[tokio::test]
async fn stray_lines_between_frames_are_only_logged() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let install = stray_cli(
        workspace.path(),
        r#"for round in 1 2; do
  i=0
  while [ $i -lt 99 ]; do echo "shim says hello $i"; i=$((i+1)); done
  echo '{"type":"system","subtype":"status","status":null}'
done
exit 0"#,
    );
    let harness = ClaudeCodeHarness::with_install(install);
    let mut session = harness
        .start_session(spec(workspace.path(), None))
        .await
        .expect("start");
    let events = drain(&mut session).await;
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, HarnessEvent::Error { .. })),
        "{events:?}"
    );
    session.shutdown().await.expect("shutdown");
}

// ---------------------------------------------------------------------------
// The MCP config (bearer token inside) lives in a private folder
// ---------------------------------------------------------------------------

#[test]
fn the_mcp_config_is_written_to_rein_s_private_folder() {
    let token = format!("tok-{}", std::process::id());
    let file = write_mcp_config("http://127.0.0.1:1/mcp", Some(&token)).expect("config");
    let folder = file.path().parent().expect("parent").to_path_buf();
    let temp = std::env::temp_dir();
    assert_eq!(
        folder,
        private_files::private_dir_in(&temp).unwrap_or_else(|| temp.clone())
    );
    #[cfg(windows)]
    if folder == temp {
        return;
    }
    assert!(
        folder
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("rein-claude")),
        "{folder:?}"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&folder)
            .expect("folder")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700, "only its owner can list it");
        let mode = std::fs::metadata(file.path())
            .expect("file")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn clean_exit_after_init_ends_the_stream_without_a_failure() {
    let workspace = tempfile::tempdir().unwrap();
    let install = stray_cli(
        workspace.path(),
        r#"echo '{"type":"system","subtype":"init","session_id":"s"}'
exit 0"#,
    );
    let mut session = ClaudeCodeHarness::with_install(install)
        .start_session(spec(workspace.path(), None))
        .await
        .unwrap();
    let events = drain(&mut session).await;
    assert!(
        matches!(events.as_slice(), [HarnessEvent::SessionStarted { .. }]),
        "{events:?}"
    );
    session.shutdown().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn failed_exit_reports_one_transport_death() {
    let workspace = tempfile::tempdir().unwrap();
    let install = stray_cli(workspace.path(), "exit 7");
    let mut session = ClaudeCodeHarness::with_install(install)
        .start_session(spec(workspace.path(), None))
        .await
        .unwrap();
    let events = drain(&mut session).await;
    assert!(
        matches!(events.as_slice(), [HarnessEvent::TransportClosed { kind: crate::TransportCloseKind::Exit, message, retryable:false, .. }] if message.contains("exit status: 7")),
        "{events:?}"
    );
    session.shutdown().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_full_queue_waits_for_the_writer_or_fails_the_session() {
    let (sender, mut receiver) = mpsc::channel(1);
    let stdin = sender.downgrade();
    let reply = json!({"type":"control_response","response":{"request_id":"req-1","response":{"action":"cancel"}}});
    sender.try_send(Vec::new()).unwrap();
    let send = send_auto_answer(&stdin, &reply);
    tokio::pin!(send);
    assert!(futures::poll!(&mut send).is_pending());
    assert_eq!(receiver.recv().await, Some(Vec::new()));
    assert!(send.await);
    assert_eq!(receiver.recv().await, Some(encode_frame(&reply).unwrap()));

    sender.try_send(Vec::new()).unwrap();
    let start = tokio::time::Instant::now();
    assert!(!send_auto_answer(&stdin, &reply).await);
    assert!(start.elapsed() >= CONTROL_TIMEOUT);
    drop(receiver);
    assert!(!send_auto_answer(&stdin, &reply).await);
}

#[cfg(unix)]
#[tokio::test]
async fn an_undeliverable_control_reply_preserves_parsed_events_before_close() {
    let (tx, mut rx) = mpsc::channel(2);
    let (stdin, reader) = mpsc::channel(1);
    drop(reader);
    let close = SessionClose {
        pid: 0,
        shutting_down: Arc::new(AtomicBool::new(false)),
    };
    let mut parser = ClaudeStreamParser::new();
    let mut events = parser.push_line(r#"{"type":"system","subtype":"init","session_id":"s"}"#);
    parser.push_line(
        r#"{"type":"control_request","request_id":"q","request":{"subtype":"elicitation"}}"#,
    );
    assert!(
        !close
            .answer_controls(
                &stdin.downgrade(),
                parser.take_auto_answers(),
                &tx,
                &mut events
            )
            .await
    );
    assert!(matches!(
        rx.try_recv(),
        Ok(HarnessEvent::SessionStarted { .. })
    ));
    assert!(matches!(
        rx.try_recv(),
        Ok(HarnessEvent::TransportClosed {
            kind: TransportCloseKind::Write,
            ..
        })
    ));
}

// ---------------------------------------------------------------------------
// A conversation gone on resume (t3code #37610, #19637; ADR-200)
// ---------------------------------------------------------------------------

/// The CLI's own answer to a dead `--resume`, on stderr before any output, is
/// reported as gone ahead of the exit, so the daemon can continue the turn on
/// a fresh session.
#[cfg(unix)]
#[tokio::test]
async fn a_dead_resume_on_stderr_reports_the_conversation_gone() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let install = stray_cli(
        workspace.path(),
        r#"echo "No conversation found with session ID: sess-dead" >&2
exit 1"#,
    );
    let harness = ClaudeCodeHarness::with_install(install);
    let mut session = harness
        .start_session(spec(workspace.path(), Some("sess-dead")))
        .await
        .expect("the CLI is spawned");
    let events = drain(&mut session).await;
    let gone = events
        .iter()
        .position(|event| matches!(event, HarnessEvent::ResumeGone { .. }))
        .unwrap_or_else(|| panic!("no ResumeGone in {events:?}"));
    let exit = events
        .iter()
        .position(|event| {
            matches!(
                event,
                HarnessEvent::TransportClosed {
                    kind: TransportCloseKind::Exit,
                    ..
                }
            )
        })
        .expect("the exit is still reported");
    assert!(gone < exit, "the cause comes before the death: {events:?}");
    session.shutdown().await.expect("shutdown");
}

/// The same text after the CLI already spoke on stdout, or any other failed
/// exit, says nothing certain about the conversation.
#[cfg(unix)]
#[tokio::test]
async fn other_failed_exits_keep_the_conversation() {
    for body in [
        r#"echo '{"type":"system","subtype":"init","session_id":"sess-1"}'
echo "No conversation found with session ID: sess-1" >&2
exit 1"#,
        r#"echo "API Error: 500" >&2
exit 1"#,
    ] {
        let workspace = tempfile::tempdir().expect("tempdir");
        let harness = ClaudeCodeHarness::with_install(stray_cli(workspace.path(), body));
        let mut session = harness
            .start_session(spec(workspace.path(), Some("sess-1")))
            .await
            .expect("the CLI is spawned");
        let events = drain(&mut session).await;
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, HarnessEvent::ResumeGone { .. })),
            "{events:?}"
        );
        session.shutdown().await.expect("shutdown");
    }
}

/// A transcript that holds no message cannot be resumed: the start refuses
/// before it spawns anything.
#[cfg(unix)]
#[tokio::test]
async fn an_empty_transcript_is_gone_before_the_spawn() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let config = tempfile::tempdir().expect("config");
    let project = config.path().join("projects").join("-somewhere");
    std::fs::create_dir_all(&project).expect("project");
    std::fs::write(project.join("sess-empty.jsonl"), "{\"type\":\"summary\"}\n").expect("file");
    let marker = workspace.path().join("spawned");
    let install = stray_cli(
        workspace.path(),
        &format!("touch '{}'\nexit 1", marker.display()),
    );
    let harness = ClaudeCodeHarness::with_install(install);
    let mut resumed = spec(workspace.path(), Some("sess-empty"));
    resumed.env_overrides.insert(
        "CLAUDE_CONFIG_DIR".into(),
        config.path().display().to_string(),
    );
    match harness.start_session(resumed).await {
        Err(HarnessError::ResumeGone { message, .. }) => {
            assert!(message.contains("sess-empty"), "{message}")
        }
        Err(other) => panic!("expected ResumeGone, got {other:?}"),
        Ok(_) => panic!("an empty transcript was resumed"),
    }
    assert!(!marker.exists(), "nothing was spawned");
}
