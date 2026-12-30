//! Records are written as Pi's `docs/json.md` and `docs/rpc-commands.md` show
//! them. No test starts Pi: a shell script stands in for it.

use rein_protocol::{CompactionStatus, ToolCallStatus, ToolStats, TurnStatus, Usage};
use serde_json::{Value, json};

use super::events::{Projection, TOO_OLD};
use super::*;

fn opened(id: &str) -> Projection {
    let mut turns = Projection::default();
    assert!(turns.begin(id, false));
    turns
}

fn accepted(id: &str, disposition: &str) -> Value {
    json!({"id": id, "type": "response", "command": "prompt", "success": true,
           "data": {"disposition": disposition}})
}

fn settled(aborted: bool) -> Value {
    json!({"type": "agent_settled", "aborted": aborted})
}

fn reply(stop: &str, extra: Value) -> Value {
    let mut message = json!({
        "role": "assistant", "content": [], "provider": "anthropic", "model": "opus",
        "stopReason": stop,
        "usage": {"input": 100, "output": 20, "cacheRead": 30, "cacheWrite": 5,
                  "reasoning": 9, "totalTokens": 155, "cost": {"total": 0.0125}},
    });
    for (key, value) in extra.as_object().into_iter().flatten() {
        message[key.as_str()] = value.clone();
    }
    json!({"type": "message_end", "message": message})
}

/// Feeds every record and returns all events and all replies.
fn feed(turns: &mut Projection, records: &[Value]) -> (Vec<HarnessEvent>, Vec<Value>) {
    let mut events = Vec::new();
    let mut replies = Vec::new();
    for record in records {
        let step = turns.record(record);
        events.extend(step.events);
        replies.extend(step.replies);
    }
    (events, replies)
}

fn completions(events: &[HarnessEvent]) -> Vec<(TurnStatus, Usage)> {
    events
        .iter()
        .filter_map(|event| match event {
            HarnessEvent::TurnCompleted { status, usage } => Some((*status, usage.clone())),
            _ => None,
        })
        .collect()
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

#[test]
fn a_turn_ends_when_pi_settles_with_the_usage_of_every_request() {
    let mut turns = opened("p1");
    turns.set_windows(HashMap::from([("anthropic/opus".to_owned(), 200_000)]));
    let (events, replies) = feed(
        &mut turns,
        &[
            accepted("p1", "started"),
            json!({"type": "agent_start"}),
            json!({"type": "message_update",
                   "assistantMessageEvent": {"type": "text_delta", "contentIndex": 0, "delta": "Hi"}}),
            reply("toolUse", json!({})),
            // A low-level run ends, and Pi goes on by itself.
            json!({"type": "agent_end", "messages": [], "willRetry": true}),
            json!({"type": "agent_start"}),
            reply("stop", json!({})),
        ],
    );
    assert!(replies.is_empty());
    assert!(completions(&events).is_empty(), "{events:?}");
    assert!(events.contains(&HarnessEvent::TextDelta { text: "Hi".into() }));
    assert!(events.contains(&HarnessEvent::ContextUsage {
        used_tokens: 155,
        window: Some(200_000),
        source: crate::ContextSource::Request,
    }));

    let (events, _) = feed(&mut turns, &[settled(false)]);
    let done = completions(&events);
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].0, TurnStatus::Completed);
    // Cached input is part of rein's input; reasoning is already output.
    assert_eq!(done[0].1.input_tokens, 270);
    assert_eq!(done[0].1.output_tokens, 40);
    assert_eq!(done[0].1.cached_input_tokens, 60);
    assert_eq!(done[0].1.cache_write_tokens, 10);
    assert_eq!(done[0].1.cost_micros, 25_000);
}

#[test]
fn the_newest_reply_decides_how_a_turn_ended() {
    let end = |stop: &str, extra: Value| {
        let mut turns = opened("p1");
        feed(
            &mut turns,
            &[
                accepted("p1", "started"),
                json!({"type": "agent_start"}),
                reply(stop, extra),
                settled(false),
            ],
        )
        .0
    };
    let failed = end("error", json!({"errorMessage": "529 overloaded"}));
    assert_eq!(completions(&failed)[0].0, TurnStatus::Failed);
    assert_eq!(errors(&failed), ["529 overloaded"]);
    assert_eq!(
        completions(&end("length", json!({})))[0].0,
        TurnStatus::TokenLimit
    );
    assert_eq!(
        completions(&end("aborted", json!({})))[0].0,
        TurnStatus::Interrupted
    );

    // A retry that worked leaves no failure behind.
    let mut turns = opened("p1");
    let (events, _) = feed(
        &mut turns,
        &[
            accepted("p1", "started"),
            json!({"type": "agent_start"}),
            reply("error", json!({"errorMessage": "529 overloaded"})),
            json!({"type": "auto_retry_start", "attempt": 1, "maxAttempts": 3,
                   "delayMs": 2000, "errorMessage": "529 overloaded"}),
            reply("stop", json!({})),
            settled(false),
        ],
    );
    assert!(errors(&events).is_empty());
    assert!(events.iter().any(|event| matches!(
        event,
        HarnessEvent::ProviderRetry {
            attempt: Some(1),
            max_attempts: Some(3),
            ..
        }
    )));
    assert_eq!(completions(&events)[0].0, TurnStatus::Completed);
}

#[test]
fn a_refused_prompt_fails_with_pis_reason() {
    let mut turns = opened("p1");
    let (events, _) = feed(
        &mut turns,
        &[
            json!({"id": "p1", "type": "response", "command": "prompt", "success": false,
                 "error": "No API key found for anthropic"}),
        ],
    );
    assert_eq!(errors(&events), ["No API key found for anthropic"]);
    assert_eq!(completions(&events)[0].0, TurnStatus::Failed);
    assert!(turns.begin("p2", false), "the next message can be sent");
}

#[test]
fn a_handled_prompt_ends_without_a_run() {
    let mut turns = opened("p1");
    let (events, _) = feed(&mut turns, &[accepted("p1", "handled")]);
    assert_eq!(completions(&events)[0].0, TurnStatus::Completed);

    // The command started a run before it returned: that run is the turn.
    let mut turns = opened("p1");
    let (events, _) = feed(
        &mut turns,
        &[json!({"type": "agent_start"}), accepted("p1", "handled")],
    );
    assert!(completions(&events).is_empty());
    let (events, _) = feed(&mut turns, &[reply("stop", json!({})), settled(false)]);
    assert_eq!(completions(&events).len(), 1);
}

#[test]
fn a_pi_that_does_not_say_what_it_did_is_stopped() {
    let mut turns = opened("p1");
    let (events, replies) = feed(
        &mut turns,
        &[json!({"id": "p1", "type": "response", "command": "prompt", "success": true})],
    );
    assert_eq!(errors(&events), [TOO_OLD]);
    assert_eq!(replies, [json!({"type": "abort"})]);
    assert!(refuse_old(Some("0.98.7")).is_err());
    assert!(refuse_old(Some("0.99.0")).is_ok());
    assert!(refuse_old(Some("1.12.0")).is_ok());
    assert!(refuse_old(None).is_ok());
}

#[test]
fn a_stop_before_the_run_exists_is_sent_again() {
    let mut turns = opened("p1");
    assert!(turns.interrupt());
    let (_, replies) = feed(&mut turns, &[accepted("p1", "started")]);
    assert_eq!(replies, [json!({"type": "abort"})]);
    // An older Pi settles without saying it was aborted.
    let (events, _) = feed(
        &mut turns,
        &[
            json!({"type": "agent_start"}),
            reply("aborted", json!({"errorMessage": "Request was aborted"})),
            json!({"type": "agent_settled"}),
        ],
    );
    assert_eq!(completions(&events)[0].0, TurnStatus::Interrupted);
    assert!(errors(&events).is_empty());
    assert!(!turns.interrupt(), "nothing runs any more");
}

#[test]
fn a_run_an_extension_starts_is_its_own_turn() {
    let mut turns = Projection::default();
    let (events, _) = feed(
        &mut turns,
        &[json!({"type": "agent_start"}), reply("stop", json!({}))],
    );
    assert_eq!(events.first(), Some(&HarnessEvent::ProviderTurnStarted));

    // A prompt sent meanwhile waits in Pi's queue. Its own message is where
    // the extension's run ends and the answer begins.
    assert!(turns.begin("p1", false));
    let (events, _) = feed(
        &mut turns,
        &[
            accepted("p1", "queued"),
            json!({"type": "message_start", "message": {"role": "user", "content": "hi"}}),
        ],
    );
    assert!(matches!(
        events[..],
        [HarnessEvent::ProviderTurnCompleted {
            status: TurnStatus::Completed,
            ..
        }]
    ));
    let (events, _) = feed(&mut turns, &[reply("stop", json!({})), settled(false)]);
    let done = completions(&events);
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].1.output_tokens, 20, "only its own request");
}

#[test]
fn a_tool_call_keeps_its_arguments_and_counts_its_patch() {
    let mut turns = opened("p1");
    let (events, _) = feed(
        &mut turns,
        &[
            accepted("p1", "started"),
            json!({"type": "agent_start"}),
            json!({"type": "tool_execution_start", "toolCallId": "c1", "toolName": "edit",
                   "args": {"path": "src/a.rs", "edits": [{"oldText": "a", "newText": "b"}]}}),
            json!({"type": "tool_execution_end", "toolCallId": "c1", "toolName": "edit",
                   "result": {"content": [{"type": "text", "text": "Edited"}],
                              "details": {"diff": "-1 a\n+1 b", "patch":
                                  "--- src/a.rs\n+++ src/a.rs\n@@ -1 +1,2 @@\n-a\n+b\n+c\n"}},
                   "isError": false}),
            json!({"type": "tool_execution_start", "toolCallId": "c2", "toolName": "bash",
                   "args": {"command": "false"}}),
            json!({"type": "tool_execution_end", "toolCallId": "c2", "toolName": "bash",
                   "result": {"content": [{"type": "text", "text": "exit 1"}]}, "isError": true}),
        ],
    );
    let calls: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            HarnessEvent::ToolCall { tool_call } => Some(tool_call),
            _ => None,
        })
        .collect();
    assert_eq!(calls.len(), 4);
    assert_eq!(calls[0].status, ToolCallStatus::Running);
    assert_eq!(calls[1].status, ToolCallStatus::Completed);
    assert_eq!(calls[1].summary, "src/a.rs");
    assert_eq!(calls[1].output.as_deref(), Some("Edited"));
    assert_eq!(
        calls[1].stats,
        Some(ToolStats::Diff {
            added: 2,
            removed: 1
        })
    );
    assert_eq!(calls[3].status, ToolCallStatus::Failed);
    assert_eq!(calls[3].is_command, Some(true));
    assert_eq!(turns.touched(), ["src/a.rs"]);
}

#[test]
fn an_extensions_question_is_dismissed_and_said() {
    let mut turns = opened("p1");
    let (events, replies) = feed(
        &mut turns,
        &[
            json!({"type": "extension_ui_request", "id": "u1", "method": "confirm",
                   "title": "Run rm -rf?", "message": "Sure?"}),
            json!({"type": "extension_ui_request", "id": "u2", "method": "setStatus",
                   "statusKey": "k", "statusText": "busy"}),
        ],
    );
    assert_eq!(
        replies,
        [json!({"type": "extension_ui_response", "id": "u1", "cancelled": true})]
    );
    assert!(
        matches!(&events[..], [HarnessEvent::Notice { message }] if message.contains("Run rm -rf?")),
        "{events:?}"
    );
}

#[test]
fn a_compact_command_ends_with_its_own_answer() {
    let mut turns = Projection::default();
    assert!(turns.begin("c1", true));
    let (events, _) = feed(
        &mut turns,
        &[
            json!({"type": "compaction_start", "reason": "manual"}),
            json!({"type": "compaction_end", "reason": "manual", "aborted": false,
                   "willRetry": false,
                   "result": {"summary": "…", "tokensBefore": 150_000,
                              "estimatedTokensAfter": 32_000,
                              "usage": {"input": 10, "output": 5}}}),
            json!({"id": "c1", "type": "response", "command": "compact", "success": true,
                   "data": {}}),
        ],
    );
    assert!(events.iter().any(|event| matches!(
        event,
        HarnessEvent::Compaction {
            phase: CompactionStatus::Completed,
            pre_tokens: Some(150_000),
            post_tokens: Some(32_000),
            ..
        }
    )));
    let done = completions(&events);
    assert_eq!(done[0].0, TurnStatus::Completed);
    assert_eq!(done[0].1.output_tokens, 5);
}

#[test]
fn a_dead_process_fails_the_turn_it_was_running() {
    let mut turns = opened("p1");
    let events = turns.close();
    assert_eq!(completions(&events)[0].0, TurnStatus::Failed);
    assert!(turns.close().is_empty(), "it fails once");
}

#[test]
fn reins_options_go_before_the_mode_and_the_session_is_not_the_persons() {
    let args = |args: &[&str]| -> Vec<String> { args.iter().map(|arg| (*arg).into()).collect() };
    assert_eq!(
        launch_args(
            &args(&["cli.js", "--mode", "rpc"]),
            &["--session-id", "abc"]
        ),
        Ok(args(&["cli.js", "--session-id", "abc", "--mode", "rpc"]))
    );
    let refused = launch_args(&args(&["--mode", "rpc", "--continue"]), &[]);
    assert!(refused.is_err_and(|message| message.contains("--continue")));
    let assigned = args(&["--mode", "rpc", "--session-id=private-value"]);
    let error = launch_args(&assigned, &[]).unwrap_err();
    assert!(error.contains("--session-id"));
    assert!(!error.contains("private-value"));
    for invalid in [
        args(&["--", "--mode", "rpc"]),
        args(&["--mode", "rpc", "--mode", "text"]),
        args(&["--mode", "rpc", "--mode=text"]),
    ] {
        assert!(launch_args(&invalid, &["--no-session"]).is_err());
    }
}

#[test]
fn a_model_is_found_by_provider_and_id() {
    let models: Vec<Model> = [
        json!({"provider": "openrouter", "id": "anthropic/opus", "name": "Opus", "input": ["text"]}),
        json!({"provider": "anthropic", "id": "opus", "name": "Opus", "input": ["text", "image"]}),
        json!({"provider": "bedrock", "id": "opus", "name": "Opus"}),
    ]
    .iter()
    .filter_map(Model::from_value)
    .collect();
    let provider = |wanted: &str| find_model(&models, wanted).map(|model| model.provider.as_str());
    assert_eq!(provider("anthropic/opus"), Some("anthropic"));
    assert_eq!(provider("openrouter/anthropic/opus"), Some("openrouter"));
    assert_eq!(provider("opus"), None, "two providers offer it");
    assert!(models[1].images && !models[2].images);
}

#[cfg(unix)]
mod process {
    use std::collections::BTreeMap;
    use std::path::Path;

    use rein_protocol::AcpWorkingDir;

    use super::*;

    /// Answers the startup commands, runs one prompt, and says which
    /// arguments it was started with.
    const FAKE_PI: &str = r#"#!/bin/sh
for arg in "$@"; do
  if [ "$arg" = --version ]; then echo 1.12.0; exit 0; fi
done
echo "$@" > args
session=fresh
if [ "$1" = --session-id ]; then session=$2; fi
model='{"provider":"anthropic","id":"opus","name":"Opus","input":["text"],"contextWindow":1000}'
while read -r line; do
  id=$(printf '%s' "$line" | sed 's/.*"id":"\([^"]*\)".*/\1/')
  ok() { printf '{"id":"%s","type":"response","success":true,"data":%s}\n' "$id" "$1"; }
  case "$line" in
    *'"get_state"'*)
      if [ "$session" = fail ]; then
        printf '{"id":"%s","type":"response","success":false}\n' "$id"
        continue
      fi
      ok "{\"sessionId\":\"$session\",\"model\":$model,\"thinkingLevel\":\"high\"}" ;;
    *'"get_available_models"'*) ok "{\"models\":[$model]}" ;;
    *'"get_available_thinking_levels"'*) ok '{"levels":["off","high"]}' ;;
    *'"get_session_stats"'*) ok "{\"userMessages\":MESSAGES,\"assistantMessages\":0}" ;;
    *'"get_commands"'*) ok '{"commands":[{"name":"skill:docs"}]}' ;;
    *'"prompt"'*)
      case "$line" in
        *switch-session*) session=new-id ;;
        *invalid-session*) session=../bad ;;
        *failed-state*) session=fail ;;
      esac
      ok '{"disposition":"started"}'
      echo '{"type":"agent_start"}'
      echo '{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"Hi"}}'
      echo '{"type":"agent_settled","aborted":false}' ;;
  esac
done
"#;

    fn agent(command: &Path) -> AcpAgentSpec {
        AcpAgentSpec {
            id: "pi".into(),
            name: "Pi".into(),
            command: command.display().to_string(),
            args: vec!["--mode".into(), "rpc".into()],
            env: BTreeMap::new(),
            working_dir: AcpWorkingDir::ThreadWorkspace,
        }
    }

    fn session(workspace: &Path, mode: RuntimeMode, resume: Option<&str>) -> SessionSpec {
        SessionSpec {
            session_instructions: None,
            stable_instructions: None,
            prompt_suggestions: None,
            effort_named: false,
            workspace: workspace.to_path_buf(),
            foreign: false,
            model: "default".into(),
            runtime_mode: mode,
            reasoning_effort: None,
            fast: false,
            resume_id: resume.map(str::to_owned),
            native_fork: false,
            native_fork_turn: None,
            mcp_endpoint: None,
            env_overrides: BTreeMap::new(),
            attachments: Vec::new(),
            agent_id: Some("pi".into()),
            rewind: None,
        }
    }

    async fn started(
        folder: &Path,
        messages: u32,
        mode: RuntimeMode,
        resume: Option<&str>,
    ) -> Result<Box<dyn HarnessSession>, HarnessError> {
        let program = folder.join("pi");
        crate::test_scripts::write_script(
            &program,
            &FAKE_PI.replace("MESSAGES", &messages.to_string()),
        );
        let agent = agent(&program);
        assert!(runs(&agent));
        let config = AcpClientConfig::new(&program, folder).args(agent.args.clone());
        start(config, &agent, &session(folder, mode, resume)).await
    }

    #[tokio::test]
    async fn a_prompt_runs_in_a_new_session() {
        let folder = tempfile::tempdir().expect("folder");
        let mut session = started(folder.path(), 0, RuntimeMode::FullAccess, None)
            .await
            .expect("session");
        assert_eq!(session.session_id().as_deref(), Some("fresh"));
        let controls = session.controls().expect("controls");
        assert_eq!(controls.modes, [RuntimeMode::FullAccess]);
        assert_eq!(controls.current_model.as_deref(), Some("anthropic/opus"));
        assert_eq!(controls.efforts, ["off", "high"]);
        assert!(session.set_model("anthropic/none").await.is_err());
        assert!(
            session
                .set_runtime_mode(RuntimeMode::ApprovalRequired)
                .await
                .is_err()
        );

        let mut events = session.events();
        session
            .send(UserInput {
                text: "hello".into(),
                attachments: Vec::new(),
            })
            .await
            .expect("send");
        let mut seen = Vec::new();
        while let Some(event) = events.next().await {
            let done = matches!(event, HarnessEvent::TurnCompleted { .. });
            seen.push(event);
            if done {
                break;
            }
        }
        assert!(
            matches!(&seen[0], HarnessEvent::SessionStarted { session_id } if session_id == "fresh")
        );
        assert!(seen.contains(&HarnessEvent::TextDelta { text: "Hi".into() }));
        session.shutdown().await.expect("shutdown");
        assert!(session.is_closed());
        assert!(events.next().await.is_none(), "a shutdown is not a failure");
    }

    #[tokio::test]
    async fn the_live_id_precedes_settlement_and_is_used_on_restart() {
        let folder = tempfile::tempdir().unwrap();
        let mut session = started(folder.path(), 2, RuntimeMode::FullAccess, Some("old-id"))
            .await
            .unwrap();
        let mut events = session.events();
        for (text, changed) in [
            ("switch-session", true),
            ("invalid-session", false),
            ("failed-state", false),
        ] {
            session
                .send(UserInput {
                    text: text.into(),
                    attachments: Vec::new(),
                })
                .await
                .unwrap();
            let mut changes = Vec::new();
            loop {
                match events.next().await.unwrap() {
                    HarnessEvent::SessionChanged { session_id } => changes.push(session_id),
                    HarnessEvent::TurnCompleted { .. } => break,
                    _ => {}
                }
            }
            assert_eq!(changes.len(), usize::from(changed));
            assert_eq!(session.session_id().as_deref(), Some("new-id"));
        }
        let saved = session.session_id();
        session.shutdown().await.unwrap();
        let mut resumed = started(folder.path(), 2, RuntimeMode::FullAccess, saved.as_deref())
            .await
            .unwrap();
        let args = std::fs::read_to_string(folder.path().join("args")).unwrap();
        assert_eq!(args.trim(), "--session-id new-id --mode rpc");
        resumed.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn a_saved_session_continues_and_an_empty_one_is_gone() {
        let folder = tempfile::tempdir().expect("folder");
        let mut session = started(folder.path(), 2, RuntimeMode::FullAccess, Some("saved-1"))
            .await
            .expect("session");
        assert_eq!(session.session_id().as_deref(), Some("saved-1"));
        let args = std::fs::read_to_string(folder.path().join("args")).expect("args");
        assert_eq!(args.trim(), "--session-id saved-1 --mode rpc");
        session.shutdown().await.expect("shutdown");

        let folder = tempfile::tempdir().expect("folder");
        let gone = started(folder.path(), 0, RuntimeMode::FullAccess, Some("saved-1")).await;
        assert!(matches!(gone, Err(HarnessError::ResumeGone { .. })));
    }

    #[tokio::test]
    async fn any_level_but_full_access_starts_nothing() {
        let folder = tempfile::tempdir().expect("folder");
        for mode in [
            RuntimeMode::ApprovalRequired,
            RuntimeMode::AutoAcceptEdits,
            RuntimeMode::Plan,
        ] {
            let refused = started(folder.path(), 0, mode, None).await;
            assert!(matches!(refused, Err(HarnessError::Unsupported { .. })));
        }
        assert!(!folder.path().join("args").exists());
    }
}
