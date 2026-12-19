//! Tests for reading agy's conversation log (ADR-213).
//!
//! The log fixtures use agy 1.6.1's own `steps` schema. The error payloads are
//! the ones t3code's `AntigravityTurnOutcome.test.ts` trimmed from real agy
//! 1.4/1.5 failures; they are built at runtime.

use super::*;

const USER_INPUT: i64 = 14;
const TOOL: i64 = 132;

/// agy 1.6.1's `steps` table, as `sqlite_master` shows it.
const AGY_161_STEPS: &str = "CREATE TABLE `steps` (`idx` integer,`step_type` integer NOT NULL \
     DEFAULT 0,`status` integer NOT NULL DEFAULT 0,`has_subtrajectory` numeric NOT NULL DEFAULT \
     false,`metadata` blob,`error_details` blob,`permissions` blob,`task_details` blob,\
     `render_info` blob,`step_payload` blob,`step_format` integer NOT NULL DEFAULT 0,PRIMARY KEY \
     (`idx`))";

/// An error step recorded from agy 1.6.1 itself: a prompt against an endpoint
/// that refuses connections. agy retried eight times, wrote one error step per
/// attempt, then answered `end_turn` with no reply. This is the eighth; ids are
/// zeroed, lengths kept.
const AGY_161_CONNECTION_REFUSED: &[u8] = b"\x08\x11 \x03*\xcd\x01\x0a\x0c\x08\xd9\xf9\x99\xd9\x06\x10\xfe\x82\xb8\xc7\x01\x18\x05B\x0c\x08\xd9\xf9\x99\xd9\x06\x10\xfe\x82\xb8\xc7\x01b$00000000-0000-4000-8000-000000000001\xa2\x01N\x0a$00000000-0000-4000-8000-000000000002\x10\x08\"$00000000-0000-4000-8000-000000000003\xd2\x01\x12\x0a\x10\x08\x03\x12\x0c\x08\xd9\xf9\x99\xd9\x06\x10\xd4\x8b\xbb\xc7\x01\x9a\x02 00000000000000000000000000000000\xc2\x01\xfa\x01\x1a\xf5\x01\x12\xc8\x01API error (attempt 8): doRequest: error sending request: Post \"http://127.0.0.1:9/v1beta/models/gemini-3.1-pro-preview:streamGenerateContent?alt=sse\": dial tcp 127.0.0.1:9: connect: connection refused2&00000000-0000-4000-8000-000000000004-88\x020\x04";

fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(0, 0).expect("epoch")
}

fn at(seconds: i64) -> Option<DateTime<Utc>> {
    DateTime::from_timestamp(seconds, 0)
}

/// An agy 1.4 error step: a short protobuf header, the summary, then the
/// executor error twice and the start of a Go stack trace.
fn error_payload(error: &str) -> Vec<u8> {
    let mut bytes = vec![0x0a, 0x24];
    bytes.extend_from_slice(
        format!(
            "Agent execution terminated due to error.\u{12}agent executor error: {error}: \
             {error}\n(1) attached stack trace\n  -- stack trace:"
        )
        .as_bytes(),
    );
    bytes
}

fn error_text(error: &str) -> String {
    String::from_utf8_lossy(&error_payload(error)).into_owned()
}

fn failed(message: &str, retryable: bool) -> LoggedOutcome {
    LoggedOutcome::Failed {
        message: message.into(),
        retryable,
        history_rejected: false,
    }
}

fn classify_text(text: &str, reached_model: bool) -> LoggedOutcome {
    classify_error(text, reached_model, now())
}

#[test]
fn a_quota_error_is_a_limit_with_the_quota_reset() {
    // An unparsable timestamp must not hide the reset delay, nor a retry
    // delay outrank it.
    let text = error_text(
        "Error 429, Message: Quota exhausted for test model., Status: RESOURCE_EXHAUSTED, \
         Details: [map[@type:type.googleapis.com/google.rpc.RetryInfo retryDelay:42s] \
         map[@type:type.googleapis.com/google.rpc.ErrorInfo domain:googleapis.com \
         metadata:map[quotaResetDelay:3600s quotaResetTimeStamp:soon] reason:QUOTA_EXHAUSTED]]",
    );
    assert_eq!(
        classify_text(&text, false),
        LoggedOutcome::Limited {
            message: QUOTA_MESSAGE.into(),
            reset_at: at(3600),
        }
    );
    let stamped = error_text(
        "Error 429, Message: Quota exhausted for test model., Status: RESOURCE_EXHAUSTED, \
         Details: [map[@type:type.googleapis.com/google.rpc.ErrorInfo domain:googleapis.com \
         metadata:map[quotaResetDelay:3600s quotaResetTimeStamp:2026-11-09T01:05:00Z] \
         reason:QUOTA_EXHAUSTED]]",
    );
    assert_eq!(
        classify_text(&stamped, false),
        LoggedOutcome::Limited {
            message: QUOTA_MESSAGE.into(),
            reset_at: Some("2026-11-09T01:05:00Z".parse().expect("timestamp")),
        }
    );
}

#[test]
fn a_quota_error_in_agy_15_wording_reads_resets_in() {
    let mut bytes = vec![0x12, 0x6e];
    bytes.extend_from_slice(
        b"RESOURCE_EXHAUSTED (code 429): Individual quota reached. Please upgrade your \
          subscription to increase your limits. Resets in 4m42s.",
    );
    let text = String::from_utf8_lossy(&bytes);
    match classify_text(&text, false) {
        LoggedOutcome::Limited { message, reset_at } => {
            assert!(message.contains("Individual quota reached"), "{message}");
            assert_eq!(reset_at, at(4 * 60 + 42));
        }
        other => panic!("expected a limit, got {other:?}"),
    }
}

#[test]
fn a_quota_error_as_an_http_json_body_reads_its_reset() {
    for pretty in [false, true] {
        let body = |metadata: serde_json::Value| {
            let response = serde_json::json!({"error": {
                "code": 429,
                "details": [
                    {"@type": "type.googleapis.com/google.rpc.ErrorInfo",
                     "domain": "cloudcode-pa.googleapis.com",
                     "metadata": metadata, "reason": "QUOTA_EXHAUSTED"},
                    {"@type": "type.googleapis.com/google.rpc.RetryInfo", "retryDelay": "42s"}
                ],
                "message": "Quota exhausted for test model.",
                "status": "RESOURCE_EXHAUSTED"
            }});
            let body = if pretty {
                serde_json::to_string_pretty(&response).expect("json")
            } else {
                response.to_string()
            };
            error_text(&format!(
                "RESOURCE_EXHAUSTED (code 429): Quota exhausted for test model.\u{1a}HTTP 429 \
                 Too Many Requests\n\n{body}\n"
            ))
        };
        let reset = |text: String| match classify_text(&text, false) {
            LoggedOutcome::Limited { reset_at, .. } => reset_at,
            other => panic!("expected a limit, got {other:?}"),
        };
        assert_eq!(
            reset(body(serde_json::json!({"quotaResetDelay": "3600s",
                "quotaResetTimeStamp": "2026-11-09T01:05:00Z"}))),
            Some("2026-11-09T01:05:00Z".parse().expect("timestamp")),
            "pretty={pretty}"
        );
        assert_eq!(
            reset(body(serde_json::json!({"quotaResetDelay": "3600s"}))),
            at(3600),
            "the quota reset delay outranks the retry delay (pretty={pretty})"
        );
        assert_eq!(
            reset(body(serde_json::json!({}))),
            at(42),
            "pretty={pretty}"
        );
    }
}

#[test]
fn a_plain_rate_limit_is_a_limit_with_its_retry_delay() {
    let text = error_text(
        "Error 429, Message: Resource has been exhausted (e.g. check quota)., Status: \
         RESOURCE_EXHAUSTED, Details: [map[@type:type.googleapis.com/google.rpc.ErrorInfo \
         domain:cloudcode-pa.googleapis.com reason:RATE_LIMIT_EXCEEDED] \
         map[@type:type.googleapis.com/google.rpc.RetryInfo retryDelay:42s]]",
    );
    assert_eq!(
        classify_text(&text, false),
        LoggedOutcome::Limited {
            message:
                "Antigravity stopped the turn: Resource has been exhausted (e.g. check quota)."
                    .into(),
            reset_at: at(42),
        }
    );
}

#[test]
fn a_bad_gateway_fails_retryably_with_the_providers_words() {
    let mut text = error_text(
        "Error 502, Message: Bad Gateway: Failed to connect to backend API, Status: 502 Bad \
         Gateway, Details: []",
    );
    text.push_str("\nThe model is currently unreachable.");
    assert_eq!(
        classify_text(&text, true),
        failed(
            "Antigravity stopped the turn: Bad Gateway: Failed to connect to backend API",
            true
        )
    );
}

#[test]
fn an_invalid_argument_fails_without_a_retry() {
    let text = error_text(
        "Error 400, Message: Request contains an invalid argument., Status: INVALID_ARGUMENT, \
         Details: []",
    );
    assert_eq!(
        classify_text(&text, true),
        failed(
            "Antigravity stopped the turn: Request contains an invalid argument.",
            false
        )
    );
}

#[test]
fn a_not_found_is_retryable_only_after_the_model_answered() {
    let text = error_text(
        "Error 404, Message: Requested entity was not found., Status: NOT_FOUND, Details: []",
    );
    let message = "Antigravity stopped the turn: Requested entity was not found.";
    assert_eq!(classify_text(&text, false), failed(message, false));
    assert_eq!(classify_text(&text, true), failed(message, true));
    // agy 1.5's "STATUS (code NNN)" form says the same.
    let mut bytes = vec![0x12, 0x37];
    bytes.extend_from_slice(
        b"NOT_FOUND (code 404): Requested entity was not found.\x1a\x80\x01HTTP 404 Not Found\n\n\
          {\"error\":{\"code\":404,\"message\":\"Requested entity was not found.\",\"status\":\
          \"NOT_FOUND\"}}",
    );
    let text = String::from_utf8_lossy(&bytes);
    assert_eq!(classify_text(&text, true), failed(message, true));
    assert_eq!(classify_text(&text, false), failed(message, false));
}

#[test]
fn a_rejected_thinking_signature_retires_the_saved_conversation() {
    for error in [
        "Error 400, Message: {\"type\":\"error\",\"error\":{\"type\":\"invalid_request_error\",\
         \"message\":\"messages.1.content.0.thinking.signature: Field required\"},\
         \"request_id\":\"req_vrtx_test\"}, Status: INVALID_ARGUMENT, Details: []",
        "Error 400, Message: {\"type\":\"error\",\"error\":{\"type\":\"invalid_request_error\",\
         \"message\":\"messages.3.content.0: Invalid `signature` in `thinking` block\"}}, \
         Status: INVALID_ARGUMENT, Details: []",
    ] {
        assert_eq!(
            classify_text(&error_text(error), true),
            LoggedOutcome::Failed {
                message: HISTORY_REJECTED_MESSAGE.into(),
                retryable: true,
                history_rejected: true,
            }
        );
    }
}

#[test]
fn a_verification_request_asks_the_person_to_verify() {
    for pretty in [false, true] {
        let response = serde_json::json!({"error": {
            "code": 403,
            "details": [
                {"@type": "type.googleapis.com/google.rpc.Help", "links": []},
                {"@type": "type.googleapis.com/google.rpc.ErrorInfo",
                 "domain": "cloudcode-pa.googleapis.com",
                 "metadata": {"validation_url": "https://accounts.example.test/verify"},
                 "reason": "VALIDATION_REQUIRED"}
            ],
            "message": "Verify your account to continue.",
            "status": "PERMISSION_DENIED"
        }});
        let body = if pretty {
            serde_json::to_string_pretty(&response).expect("json")
        } else {
            response.to_string()
        };
        let text = error_text(&format!(
            "Verification Required\u{12}PERMISSION_DENIED (code 403): Verify your account to \
             continue.\u{1a}HTTP 403 Forbidden\n\n{body}\n"
        ));
        assert_eq!(
            classify_text(&text, false),
            failed(VERIFICATION_MESSAGE, false),
            "pretty={pretty}"
        );
    }
}

#[test]
fn transport_drops_fail_retryably() {
    // Trimmed from agy 1.5.27 when a network switch broke the stream; a
    // protobuf tag ('2') follows the text directly.
    for text in [
        "There was a network issue connecting to the server, please try again.\u{12}agent \
         executor error: generating and executing: request failed: Post \
         \"https://daily-cloudcode-pa.googleapis.com/v1internal:streamGenerateContent?alt=sse\": \
         EOF",
        "API error (attempt 1): request failed: Post \
         \"https://daily-cloudcode-pa.googleapis.com/v1internal:streamGenerateContent?alt=sse\": \
         EOF2&419c72e6-5854-4d01-8691-a181bc37a8e0-1",
        "API error (attempt 1): stream reading error: unexpected \
         EOF2'778b0295-6b4e-4b03-b65f-932f3d10dc43-72",
    ] {
        assert_eq!(
            classify_text(text, true),
            failed(NETWORK_MESSAGE, true),
            "{text}"
        );
    }
    assert_eq!(
        classify_text(
            "API error (attempt 1): request failed: stream idle timeout (5m0s): context deadline \
             exceeded2(5a73b415-4a99-488e-8134-6f9bbc556d6f-213",
            true
        ),
        failed(IDLE_TIMEOUT_MESSAGE, true)
    );
    // "EOF" inside a word is not a transport drop.
    assert_eq!(
        classify_text(
            "request failed: Post \"https://example.test/x\": GEOFENCE rejected",
            true
        ),
        failed(GENERIC_MESSAGE, true)
    );
}

#[test]
fn agy_161s_own_connection_refused_step_is_a_network_failure() {
    let text = String::from_utf8_lossy(AGY_161_CONNECTION_REFUSED);
    assert_eq!(classify_text(&text, false), failed(NETWORK_MESSAGE, true));
}

#[test]
fn an_unknown_error_still_fails_the_turn() {
    assert_eq!(
        classify_text(&error_text("unexpected planner state transition"), true),
        failed(GENERIC_MESSAGE, true)
    );
}

#[test]
fn go_durations_parse() {
    assert_eq!(go_duration("42s"), Some(Duration::from_secs(42)));
    assert_eq!(go_duration("1h2m3s"), Some(Duration::from_secs(3723)));
    assert_eq!(go_duration("1.5s"), Some(Duration::from_millis(1500)));
    assert_eq!(go_duration("250ms"), Some(Duration::from_millis(250)));
    assert_eq!(go_duration("5"), None);
    assert_eq!(go_duration(""), None);
    assert_eq!(go_duration("soon"), None);
}

#[test]
fn the_log_lives_in_the_profile_agy_is_launched_with() {
    let home = Some(PathBuf::from("/home/someone"));
    let mut env = BTreeMap::new();
    let path = |env: &BTreeMap<String, String>| {
        ConversationLog::locate(env, home.clone(), "s-1").map(|log| log.app_data)
    };
    assert_eq!(
        path(&env),
        Some(PathBuf::from("/home/someone/.gemini/antigravity-cli"))
    );
    env.insert(ENV_APP_DATA_DIR.into(), "antigravity-acp".into());
    assert_eq!(
        path(&env),
        Some(PathBuf::from("/home/someone/.gemini/antigravity-acp"))
    );
    let gemini = std::env::temp_dir().join("gemini-profile");
    env.insert(ENV_GEMINI_DIR.into(), gemini.display().to_string());
    assert_eq!(path(&env), Some(gemini.join("antigravity-acp")));
    let app_data = std::env::temp_dir().join("agy-profile");
    env.insert(ENV_APP_DATA_DIR.into(), app_data.display().to_string());
    assert_eq!(path(&env), Some(app_data));
    // A session id is never a path.
    assert!(ConversationLog::locate(&env, home.clone(), "../other").is_none());
    assert!(ConversationLog::locate(&env, home.clone(), "").is_none());
    assert!(ConversationLog::locate(&BTreeMap::new(), None, "s-1").is_none());
}

/// A profile folder holding agy-shaped logs.
struct Profile {
    dir: tempfile::TempDir,
}

impl Profile {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("conversations")).expect("conversations");
        Self { dir }
    }

    fn log(&self, session_id: &str) -> ConversationLog {
        let mut env = BTreeMap::new();
        env.insert(
            ENV_APP_DATA_DIR.to_owned(),
            self.dir.path().display().to_string(),
        );
        ConversationLog::locate(&env, None, session_id).expect("a log")
    }

    fn file(&self, session_id: &str) -> PathBuf {
        self.dir
            .path()
            .join("conversations")
            .join(format!("{session_id}.db"))
    }

    /// Appends steps the way agy does, in WAL mode with its 1.6.1 schema.
    async fn append(&self, session_id: &str, steps: &[(i64, i64, Vec<u8>)]) {
        let options = SqliteConnectOptions::from_str("sqlite:")
            .expect("options")
            .filename(self.file(session_id))
            .create_if_missing(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal);
        let mut connection = options.connect().await.expect("open");
        let exists = sqlx::query("SELECT 1 FROM sqlite_master WHERE name = 'steps'")
            .fetch_optional(&mut connection)
            .await
            .expect("schema")
            .is_some();
        if !exists {
            sqlx::query(AGY_161_STEPS)
                .execute(&mut connection)
                .await
                .expect("create");
        }
        let next: i64 = sqlx::query("SELECT coalesce(max(idx), -1) + 1 FROM steps")
            .fetch_one(&mut connection)
            .await
            .expect("next")
            .get(0);
        for (offset, (kind, status, payload)) in steps.iter().enumerate() {
            sqlx::query(
                "INSERT INTO steps (idx, step_type, status, step_payload) VALUES (?, ?, ?, ?)",
            )
            .bind(next + offset as i64)
            .bind(kind)
            .bind(status)
            .bind(payload)
            .execute(&mut connection)
            .await
            .expect("insert");
        }
        connection.close().await.expect("close");
    }
}

fn step(kind: i64, payload: &[u8]) -> (i64, i64, Vec<u8>) {
    (kind, DONE_STATUS, payload.to_vec())
}

#[tokio::test]
async fn a_turn_ending_in_an_error_step_reports_it_and_older_errors_do_not() {
    let profile = Profile::new();
    let log = profile.log("e6aba774-5472-4277-b6ee-27b2e05570a7");
    let id = "e6aba774-5472-4277-b6ee-27b2e05570a7";

    // The first prompt creates the log.
    let mark = log.mark().await.expect("a mark");
    assert_eq!(mark, -1);
    profile
        .append(
            id,
            &[
                step(USER_INPUT, b"Run the fixture."),
                step(15, b"FIXTURE_OK"),
            ],
        )
        .await;
    assert_eq!(log.outcome(mark).await, LoggedOutcome::Answered);

    // A turn that died upstream after the model started.
    let mark = log.mark().await.expect("a mark");
    assert_eq!(mark, 1);
    let bad_gateway = error_payload(
        "Error 502, Message: Bad Gateway: Failed to connect to backend API, Status: 502 Bad \
         Gateway, Details: []",
    );
    profile
        .append(
            id,
            &[
                step(USER_INPUT, b"Again."),
                step(15, b"Partial"),
                step(TOOL, b"tool"),
                step(ERROR_STEP, &bad_gateway),
            ],
        )
        .await;
    assert_eq!(
        log.outcome(mark).await,
        failed(
            "Antigravity stopped the turn: Bad Gateway: Failed to connect to backend API",
            true
        )
    );

    // The earlier error is outside the next turn, and a tool step after the
    // reply neither answers nor fails it.
    let mark = log.mark().await.expect("a mark");
    profile
        .append(
            id,
            &[
                step(USER_INPUT, b"Once more."),
                step(15, b"Done."),
                (TOOL, 6, b"tool".to_vec()),
            ],
        )
        .await;
    assert_eq!(log.outcome(mark).await, LoggedOutcome::Answered);

    // A turn that wrote nothing says nothing.
    let mark = log.mark().await.expect("a mark");
    assert_eq!(log.outcome(mark).await, LoggedOutcome::Unknown);

    // A reply that is not finished vouches for nothing.
    profile
        .append(id, &[step(USER_INPUT, b"x"), (15, 1, b"half".to_vec())])
        .await;
    assert_eq!(log.outcome(mark).await, LoggedOutcome::Unknown);
}

#[tokio::test]
async fn a_404_counts_as_transient_only_once_the_model_answered_this_turn() {
    let profile = Profile::new();
    let id = "s-404";
    let log = profile.log(id);
    let not_found = error_payload(
        "Error 404, Message: Requested entity was not found., Status: NOT_FOUND, Details: []",
    );
    // An earlier turn's reply does not count for this one.
    profile
        .append(id, &[step(USER_INPUT, b"hi"), step(15, b"hello")])
        .await;
    let mark = log.mark().await.expect("a mark");
    profile
        .append(id, &[step(USER_INPUT, b"x"), step(ERROR_STEP, &not_found)])
        .await;
    assert!(matches!(
        log.outcome(mark).await,
        LoggedOutcome::Failed {
            retryable: false,
            ..
        }
    ));
    let mark = log.mark().await.expect("a mark");
    profile
        .append(
            id,
            &[
                step(USER_INPUT, b"x"),
                step(15, b"working"),
                step(ERROR_STEP, &not_found),
            ],
        )
        .await;
    assert!(matches!(
        log.outcome(mark).await,
        LoggedOutcome::Failed {
            retryable: true,
            ..
        }
    ));
}

#[tokio::test]
async fn an_unreadable_or_foreign_log_fails_open() {
    // No conversations folder at all.
    let empty = tempfile::tempdir().expect("tempdir");
    let mut env = BTreeMap::new();
    env.insert(
        ENV_APP_DATA_DIR.to_owned(),
        empty.path().display().to_string(),
    );
    let log = ConversationLog::locate(&env, None, "s-1").expect("a log");
    assert_eq!(log.mark().await, None);
    assert_eq!(log.outcome(-1).await, LoggedOutcome::Unknown);

    // Not a database.
    let profile = Profile::new();
    std::fs::write(profile.file("s-garbage"), b"not sqlite at all").expect("write");
    assert_eq!(profile.log("s-garbage").mark().await, None);
    assert_eq!(
        profile.log("s-garbage").outcome(-1).await,
        LoggedOutcome::Unknown
    );

    // A database of another shape.
    let other = profile.file("s-other");
    let options = SqliteConnectOptions::from_str("sqlite:")
        .expect("options")
        .filename(&other)
        .create_if_missing(true);
    let mut connection = options.connect().await.expect("open");
    sqlx::query("CREATE TABLE things (id integer)")
        .execute(&mut connection)
        .await
        .expect("create");
    connection.close().await.expect("close");
    assert_eq!(profile.log("s-other").mark().await, Some(-1));
    assert_eq!(
        profile.log("s-other").outcome(-1).await,
        LoggedOutcome::Unknown
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_linked_log_is_never_read() {
    let profile = Profile::new();
    profile
        .append(
            "s-real",
            &[
                step(USER_INPUT, b"x"),
                step(ERROR_STEP, &error_payload("boom")),
            ],
        )
        .await;
    std::os::unix::fs::symlink(profile.file("s-real"), profile.file("s-link")).expect("link");
    let log = profile.log("s-link");
    assert_eq!(log.mark().await, None);
    assert_eq!(log.outcome(-1).await, LoggedOutcome::Unknown);
}

/// The live turn: a fake agy answers `end_turn` after writing `steps` to its
/// log, and the session checks the log before it reports the turn.
mod live {
    use std::sync::Arc;
    use std::time::Duration;

    use futures::stream::StreamExt;
    use rein_protocol::{AgentState, TurnStatus};
    use serde_json::json;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

    use super::*;
    use crate::antigravity::antigravity_policy;
    use crate::antigravity::tests::{
        acp_pair, acp_spec, chunk, errors_of, handshake, next_frame, send_frame, status_of,
    };
    use crate::{HarnessEvent, UserInput};

    /// The session id the fake agent's `session/new` answers.
    const SESSION: &str = "s-1";

    async fn run_logged_turn(
        profile: Option<Arc<Profile>>,
        frames: Vec<String>,
        steps: Vec<(i64, i64, Vec<u8>)>,
    ) -> (Vec<HarnessEvent>, AgentState) {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());
        let agent_profile = profile.clone();
        let agent = tokio::spawn(async move {
            handshake(&mut reader, &mut writer).await;
            let prompt = next_frame(&mut reader).await;
            assert_eq!(prompt["method"], "session/prompt");
            if let Some(profile) = agent_profile {
                profile.append(SESSION, &steps).await;
            }
            for frame in frames {
                writer.write_all(frame.as_bytes()).await.expect("write");
                writer.write_all(b"\n").await.expect("write");
            }
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": prompt["id"], "result": {"stopReason": "end_turn"}}),
            )
            .await;
            let mut rest = String::new();
            let _ = reader.read_line(&mut rest).await;
        });
        let mut started = crate::acp::session_start(
            &client,
            &acp_spec(workspace.path()),
            antigravity_policy(),
            workspace.path(),
        )
        .await
        .expect("start session");
        assert_eq!(started.session_id(), SESSION);
        let log = match &profile {
            Some(profile) => profile.log(SESSION),
            // A profile with no conversations folder: the log cannot be read.
            None => {
                let mut env = BTreeMap::new();
                env.insert(
                    ENV_APP_DATA_DIR.to_owned(),
                    workspace.path().join("missing").display().to_string(),
                );
                ConversationLog::locate(&env, None, SESSION).expect("a log")
            }
        };
        started.watch_turn_outcome(Arc::new(log));
        let mut session = started.into_session();
        let mut events = session.events();
        session
            .send(UserInput {
                text: "fix the bug".into(),
                attachments: Vec::new(),
            })
            .await
            .expect("send");
        let mut seen = Vec::new();
        tokio::time::timeout(Duration::from_secs(10), async {
            while let Some(event) = events.next().await {
                let done = matches!(event, HarnessEvent::TurnCompleted { .. });
                seen.push(event);
                if done {
                    return;
                }
            }
            panic!("the event stream ended before the turn completed: {seen:?}");
        })
        .await
        .expect("the turn completes");
        let state = session.agent_state();
        if status_of(&seen) == TurnStatus::Failed {
            assert!(session.last_turn().is_some_and(|turn| turn.is_error));
        }
        let _ = session.shutdown().await;
        agent.abort();
        (seen, state)
    }

    fn bad_gateway() -> Vec<u8> {
        error_payload(
            "Error 502, Message: Bad Gateway: Failed to connect to backend API, Status: 502 Bad \
             Gateway, Details: []",
        )
    }

    /// The bug this fixes: agy streamed part of a reply, then the upstream
    /// call died and agy still said `end_turn`. The turn is a retryable
    /// failure with the provider's words, not "completed".
    #[tokio::test(flavor = "current_thread")]
    async fn a_reply_cut_off_upstream_fails_the_turn() {
        let profile = Arc::new(Profile::new());
        let (events, state) = run_logged_turn(
            Some(profile),
            vec![chunk("Let me look at")],
            vec![
                step(USER_INPUT, b"fix the bug"),
                step(15, b"Let me look at"),
                step(ERROR_STEP, &bad_gateway()),
            ],
        )
        .await;
        assert_eq!(status_of(&events), TurnStatus::Failed, "{events:?}");
        assert_eq!(
            errors_of(&events),
            vec![(
                "Antigravity stopped the turn: Bad Gateway: Failed to connect to backend API"
                    .to_owned(),
                true
            )]
        );
        assert_eq!(state, AgentState::Error);
    }

    /// An empty `end_turn` with an error step names the real error instead of
    /// the generic "ended the turn without a reply".
    #[tokio::test(flavor = "current_thread")]
    async fn an_empty_turn_names_the_logged_error() {
        let profile = Arc::new(Profile::new());
        let (events, _) = run_logged_turn(
            Some(profile),
            Vec::new(),
            vec![
                step(USER_INPUT, b"fix the bug"),
                step(
                    ERROR_STEP,
                    b"API error (attempt 1): stream reading error: unexpected EOF2'id",
                ),
            ],
        )
        .await;
        assert_eq!(status_of(&events), TurnStatus::Failed, "{events:?}");
        assert_eq!(errors_of(&events), vec![(NETWORK_MESSAGE.to_owned(), true)]);
    }

    /// What agy 1.6.1 really wrote when every retry was refused: the user
    /// input, then one error step per attempt, then a bare `end_turn`.
    #[tokio::test(flavor = "current_thread")]
    async fn agy_161s_retried_connection_failure_is_a_network_failure() {
        let profile = Arc::new(Profile::new());
        let mut steps = vec![step(USER_INPUT, b"Say hi.")];
        steps.extend((0..8).map(|_| step(ERROR_STEP, AGY_161_CONNECTION_REFUSED)));
        let (events, state) = run_logged_turn(Some(profile), Vec::new(), steps).await;
        assert_eq!(status_of(&events), TurnStatus::Failed, "{events:?}");
        assert_eq!(errors_of(&events), vec![(NETWORK_MESSAGE.to_owned(), true)]);
        assert_eq!(state, AgentState::Error);
    }

    /// A quota error is a limit with its reset, so the daemon can resume.
    #[tokio::test(flavor = "current_thread")]
    async fn a_logged_quota_error_is_a_limit_with_its_reset() {
        let profile = Arc::new(Profile::new());
        let before = Utc::now();
        let (events, state) = run_logged_turn(
            Some(profile),
            Vec::new(),
            vec![
                step(USER_INPUT, b"fix the bug"),
                step(
                    ERROR_STEP,
                    b"RESOURCE_EXHAUSTED (code 429): Individual quota reached. Resets in 1h.",
                ),
            ],
        )
        .await;
        let reset = events
            .iter()
            .find_map(|event| match event {
                HarnessEvent::LimitHit {
                    reset_at,
                    auto_resume,
                } => Some((*reset_at, *auto_resume)),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no limit in {events:?}"));
        let (reset_at, auto_resume) = reset;
        let reset_at = reset_at.expect("a reset time");
        assert!(auto_resume);
        assert!(
            reset_at >= before + chrono::Duration::minutes(59)
                && reset_at <= Utc::now() + chrono::Duration::minutes(61),
            "{reset_at}"
        );
        // The limit explains the turn; it is not also "without a reply".
        assert!(errors_of(&events).is_empty(), "{events:?}");
        assert_eq!(state, AgentState::RateLimited);
    }

    /// A rejected thinking signature retires the saved conversation (ADR-200)
    /// before the turn fails.
    #[tokio::test(flavor = "current_thread")]
    async fn a_rejected_signature_retires_the_native_conversation() {
        let profile = Arc::new(Profile::new());
        let error = error_payload(
            "Error 400, Message: {\"type\":\"error\",\"error\":{\"message\":\"messages.1.content.0.\
             thinking.signature: Field required\"}}, Status: INVALID_ARGUMENT, Details: []",
        );
        let (events, _) = run_logged_turn(
            Some(profile),
            Vec::new(),
            vec![step(USER_INPUT, b"fix the bug"), step(ERROR_STEP, &error)],
        )
        .await;
        let rejected = events
            .iter()
            .position(|event| matches!(event, HarnessEvent::NativeHistoryRejected { .. }))
            .unwrap_or_else(|| panic!("no history rejection in {events:?}"));
        let error = events
            .iter()
            .position(|event| matches!(event, HarnessEvent::Error { .. }))
            .expect("an error");
        assert!(rejected < error);
        assert_eq!(status_of(&events), TurnStatus::Failed);
    }

    /// The log shows the model answered and nothing failed: an empty stream
    /// is not a lost reply, so the turn completes.
    #[tokio::test(flavor = "current_thread")]
    async fn an_empty_stream_the_log_vouches_for_completes() {
        let profile = Arc::new(Profile::new());
        let (events, state) = run_logged_turn(
            Some(profile),
            Vec::new(),
            vec![
                step(USER_INPUT, b"fix the bug"),
                step(15, b"(thinking only)"),
            ],
        )
        .await;
        assert_eq!(status_of(&events), TurnStatus::Completed, "{events:?}");
        assert!(errors_of(&events).is_empty(), "{events:?}");
        assert_eq!(state, AgentState::Done);
    }

    /// A clean reply with a clean log stays completed.
    #[tokio::test(flavor = "current_thread")]
    async fn a_clean_turn_stays_completed() {
        let profile = Arc::new(Profile::new());
        let (events, _) = run_logged_turn(
            Some(profile),
            vec![chunk("Fixed.")],
            vec![step(USER_INPUT, b"fix the bug"), step(15, b"Fixed.")],
        )
        .await;
        assert_eq!(status_of(&events), TurnStatus::Completed, "{events:?}");
        assert!(errors_of(&events).is_empty(), "{events:?}");
    }

    /// When the log cannot be read, the empty-reply fallback (ADR-199) still
    /// fails an empty turn.
    #[tokio::test(flavor = "current_thread")]
    async fn an_unreadable_log_keeps_the_empty_reply_fallback() {
        let (events, _) = run_logged_turn(None, Vec::new(), Vec::new()).await;
        assert_eq!(status_of(&events), TurnStatus::Failed, "{events:?}");
        assert_eq!(
            errors_of(&events),
            vec![(
                "Antigravity ended the turn without a reply".to_owned(),
                true
            )]
        );
    }
}
