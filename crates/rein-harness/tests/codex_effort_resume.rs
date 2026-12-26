//! An untouched reasoning level stays the person's Codex config across a
//! resumed conversation, through real session startup, and an untouched model
//! is reported as what Codex's config resolved.
//!
//! A small script stands in for `codex app-server`: its config says
//! `model_reasoning_effort = "high"` while `model/list` says the model
//! defaults to `low`, and it records every `turn/start`.

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::path::{Path, PathBuf};

#[cfg(unix)]
use rein_harness::{CodexHarness, Harness, HarnessInstall, SessionSpec, UserInput};
#[cfg(unix)]
use rein_protocol::RuntimeMode;

#[cfg(unix)]
fn install_script(log: &Path) -> PathBuf {
    let path = log.with_file_name("fake-codex");
    let body = format!(
        r#"#!/usr/bin/env python3
import json, sys
log = open({log:?}, "a")
for line in sys.stdin:
    try:
        request = json.loads(line)
    except Exception:
        continue
    method = request.get("method")
    ident = request.get("id")
    params = request.get("params") or {{}}
    if ident is None:
        continue
    if method in ("thread/resume", "thread/start"):
        result = {{"thread": {{"id": "thread-1", "turns": []}}, "model": "gpt-test"}}
    elif method == "config/read":
        result = {{"config": {{"model": None, "model_reasoning_effort": "high"}}}}
    elif method == "model/list":
        result = {{"data": [{{"model": "gpt-test", "isDefault": True,
            "defaultReasoningEffort": "low",
            "supportedReasoningEfforts": [{{"reasoningEffort": "low"}}, {{"reasoningEffort": "high"}}]}}]}}
    elif method == "turn/start":
        log.write(json.dumps(params) + "\n")
        log.flush()
        result = {{"turn": {{"id": "turn-1"}}}}
    else:
        result = {{}}
    print(json.dumps({{"id": ident, "result": result}}), flush=True)
"#
    );
    std::fs::write(&path, body).expect("script");
    let mut permissions = std::fs::metadata(&path).expect("metadata").permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&path, permissions).expect("chmod");
    path
}

#[cfg(unix)]
fn resumed(workspace: PathBuf, effort_named: bool) -> SessionSpec {
    std::fs::create_dir_all(&workspace).expect("workspace");
    SessionSpec {
        foreign: false,
        session_instructions: None,
        stable_instructions: None,
        prompt_suggestions: None,
        workspace,
        model: "default".into(),
        runtime_mode: RuntimeMode::FullAccess,
        reasoning_effort: None,
        fast: false,
        resume_id: Some("thread-1".into()),
        native_fork: false,
        native_fork_turn: None,
        mcp_endpoint: None,
        env_overrides: Default::default(),
        attachments: Vec::new(),
        agent_id: None,
        rewind: None,
        effort_named,
    }
}

/// Starts a resumed session, sends one prompt and returns its `turn/start`.
#[cfg(unix)]
async fn first_turn(effort_named: bool) -> serde_json::Value {
    let directory = tempfile::tempdir().expect("tempdir");
    let log = directory.path().join("turns.jsonl");
    let harness = CodexHarness::with_install(HarnessInstall {
        path: install_script(&log),
        version: "test".into(),
    });
    let mut session = harness
        .start_session(resumed(directory.path().join("workspace"), effort_named))
        .await
        .expect("start");
    session
        .send(UserInput {
            text: "again".into(),
            attachments: Vec::new(),
        })
        .await
        .expect("sent");
    session.shutdown().await.expect("shutdown");
    let text = std::fs::read_to_string(&log).expect("log");
    serde_json::from_str(text.lines().next().expect("a turn")).expect("turn json")
}

#[cfg(unix)]
#[tokio::test]
async fn a_resumed_untouched_thread_names_no_level() {
    // rein never named a level on this conversation (the daemon keeps that
    // with the thread across restarts): Codex applies its config.
    let turn = first_turn(false).await;
    assert!(turn.get("effort").is_none(), "{turn}");
}

#[cfg(unix)]
#[tokio::test]
async fn a_resumed_thread_rein_named_a_level_on_restores_the_configured_one() {
    // The conversation may still carry a level rein named earlier, so the
    // untouched thread is put back on the configured `high`, not model/list's
    // `low`.
    let turn = first_turn(true).await;
    assert_eq!(turn["effort"], "high", "{turn}");
}

/// Starts a session on `model` and returns the model its controls report.
#[cfg(unix)]
async fn reported_model(model: &str) -> Option<String> {
    let directory = tempfile::tempdir().expect("tempdir");
    let log = directory.path().join("turns.jsonl");
    let harness = CodexHarness::with_install(HarnessInstall {
        path: install_script(&log),
        version: "test".into(),
    });
    let mut spec = resumed(directory.path().join("workspace"), false);
    spec.model = model.into();
    let mut session = harness.start_session(spec).await.expect("start");
    let reported = session
        .controls()
        .and_then(|controls| controls.current_model);
    session.shutdown().await.expect("shutdown");
    reported
}

#[cfg(unix)]
#[tokio::test]
async fn an_untouched_model_reports_what_codex_resolved() {
    // The startup reply names the model Codex's config chose (`gpt-test`):
    // that is what an untouched thread runs, so it is reported.
    assert_eq!(reported_model("default").await.as_deref(), Some("gpt-test"));
    // A model the person named is the thread's own; nothing is reported.
    assert_eq!(reported_model("gpt-test").await, None);
}
