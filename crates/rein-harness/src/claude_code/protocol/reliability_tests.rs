//! What the parser does with the frames gateways and older or newer CLIs
//! really send: counters that are `null` or floats, strings cut in the middle
//! of a surrogate pair, lines that are not the protocol at all, control
//! requests other than permission prompts, and typed API errors.

use super::*;

fn statuses(events: &[HarnessEvent]) -> Vec<TurnStatus> {
    events
        .iter()
        .filter_map(|event| match event {
            HarnessEvent::TurnCompleted { status, .. } => Some(*status),
            _ => None,
        })
        .collect()
}

fn errors(events: &[HarnessEvent]) -> Vec<(&str, bool)> {
    events
        .iter()
        .filter_map(|event| match event {
            HarnessEvent::Error { message, retryable } => Some((message.as_str(), *retryable)),
            _ => None,
        })
        .collect()
}

fn limits(events: &[HarnessEvent]) -> Vec<Option<DateTime<Utc>>> {
    events
        .iter()
        .filter_map(|event| match event {
            HarnessEvent::LimitHit { reset_at, .. } => Some(*reset_at),
            _ => None,
        })
        .collect()
}

fn turn_parser() -> ClaudeStreamParser {
    let mut parser = ClaudeStreamParser::new();
    parser.note_prompt_sent();
    parser
}

// ---------------------------------------------------------------------------
// Lenient decoding (t3code #40804, #40075)
// ---------------------------------------------------------------------------

/// A gateway's result with `null`, float and string counters still settles
/// the turn, with the counters it could read.
#[test]
fn null_float_and_string_counters_still_settle_the_turn() {
    let mut parser = turn_parser();
    let events = parser.push_line(
        r#"{"type":"result","subtype":"success","is_error":null,"duration_ms":null,"duration_api_ms":12.7,"num_turns":1.0,"total_cost_usd":null,"result":"done","usage":{"input_tokens":null,"output_tokens":12.0,"cache_read_input_tokens":"5","cache_creation_input_tokens":-3}}"#,
    );
    assert_eq!(statuses(&events), [TurnStatus::Completed], "{events:?}");
    let usage = events
        .iter()
        .find_map(|event| match event {
            HarnessEvent::TurnCompleted { usage, .. } => Some(usage.clone()),
            _ => None,
        })
        .expect("completion");
    assert_eq!(usage.output_tokens, 12);
    assert_eq!(usage.cached_input_tokens, 5);
    assert_eq!(usage.cache_write_tokens, 0, "a negative counter reads as 0");
    assert_eq!(usage.input_tokens, 5);
    let report = parser.last_turn().expect("report");
    assert_eq!(report.num_turns, 1);
    assert_eq!(report.duration_api_ms, 13);
    assert_eq!(report.duration_ms, 0);
}

/// An empty usage object or a `null` one is no usage, not a failure.
#[test]
fn empty_or_null_usage_objects_settle_the_turn() {
    for usage in ["{}", "null"] {
        let mut parser = turn_parser();
        let events = parser.push_line(&format!(
            r#"{{"type":"result","subtype":"success","is_error":false,"result":"ok","usage":{usage}}}"#
        ));
        assert_eq!(
            statuses(&events),
            [TurnStatus::Completed],
            "{usage}: {events:?}"
        );
        assert!(errors(&events).is_empty(), "{events:?}");
    }
}

/// A stream usage frame whose counters are floats still moves the meter.
#[test]
fn float_stream_counters_are_read() {
    let mut parser = turn_parser();
    let events = parser.push_line(
        r#"{"type":"stream_event","event":{"type":"message_start","message":{"id":"m1","usage":{"input_tokens":100.0,"output_tokens":1,"cache_read_input_tokens":null}}},"parent_tool_use_id":null}"#,
    );
    assert!(
        events.iter().any(|event| matches!(
            event,
            HarnessEvent::Usage { usage } if usage.input_tokens == 100 && usage.output_tokens == 1
        )),
        "{events:?}"
    );
}

/// `null` where a flag or a list belongs reads as its default.
#[test]
fn null_flags_and_lists_read_as_defaults() {
    let mut parser = turn_parser();
    let events = parser.push_line(
        r#"{"type":"assistant","message":{"id":"m1","model":"claude","content":null},"parent_tool_use_id":null}"#,
    );
    assert!(errors(&events).is_empty(), "{events:?}");
    let events = parser.push_line(
        r#"{"type":"user","message":{"content":[{"type":"text","text":"hi"}]},"isReplay":null,"isSynthetic":null}"#,
    );
    assert!(errors(&events).is_empty(), "{events:?}");
    let events =
        parser.push_line(r#"{"type":"system","subtype":"init","session_id":"s","tools":null}"#);
    assert!(
        matches!(events.as_slice(), [HarnessEvent::SessionStarted { .. }]),
        "{events:?}"
    );
}

/// A string the CLI cut in the middle of a surrogate pair is read with
/// U+FFFD in place of the lone half; a whole pair and an escaped backslash
/// stay as they are.
#[test]
fn lone_surrogate_escapes_become_replacement_characters() {
    let mut parser = turn_parser();
    let events = parser.push_line(
        r#"{"type":"assistant","message":{"id":"m1","model":"claude","content":[{"type":"text","text":"cut \ud83d|low \ude00|pair \ud83d\ude00|kept \\ud83d"}]},"parent_tool_use_id":null}"#,
    );
    let text = events
        .iter()
        .find_map(|event| match event {
            HarnessEvent::TextDelta { text } => Some(text.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("text: {events:?}"));
    assert_eq!(
        text,
        "cut \u{fffd}|low \u{fffd}|pair \u{1f600}|kept \\ud83d"
    );
}

/// A failed result whose text was cut mid-pair still names its reason and
/// settles the turn.
#[test]
fn a_result_cut_mid_surrogate_still_fails_the_turn_with_its_text() {
    let mut parser = turn_parser();
    let events = parser.push_line(
        r#"{"type":"result","subtype":"success","is_error":true,"result":"API Error: 500 boom \ud83d"}"#,
    );
    assert_eq!(statuses(&events), [TurnStatus::Failed], "{events:?}");
    assert_eq!(errors(&events), [("API Error: 500 boom \u{fffd}", true)]);
}

/// A result line rein still cannot read settles the turn as failed instead of
/// leaving it Working forever.
#[test]
fn an_unreadable_result_line_still_settles_the_turn() {
    for line in [
        // Cut off by a gateway.
        r#"{"type":"result","subtype":"success","is_error":false,"result":"half"#,
        // A field of a type rein does not expect.
        r#"{"type":"result","subtype":"success","is_error":false,"result":{"text":"odd"}}"#,
    ] {
        let mut parser = turn_parser();
        let events = parser.push_line(line);
        assert_eq!(
            statuses(&events),
            [TurnStatus::Failed],
            "{line}: {events:?}"
        );
        let reported = errors(&events);
        assert_eq!(reported.len(), 1, "{events:?}");
        assert!(
            reported[0].0.contains("could not be read"),
            "the row says what happened: {reported:?}"
        );
        assert!(
            !reported[0].0.contains("half") && !reported[0].0.contains("odd"),
            "the payload is not echoed: {reported:?}"
        );
    }
}

/// A line that is not the protocol (a shim's warning on stdout) is logged and
/// counted, never a failure row; the count resets on the next frame.
#[test]
fn stray_lines_are_counted_not_reported() {
    let mut parser = turn_parser();
    assert!(
        parser
            .push_line("npm WARN config global `--global` is deprecated")
            .is_empty()
    );
    assert!(
        parser
            .push_line("Debugger listening on ws://127.0.0.1")
            .is_empty()
    );
    assert_eq!(parser.stray_lines_in_a_row(), 2);
    assert!(parser.push_line("").is_empty(), "blank lines are not stray");
    assert_eq!(parser.stray_lines_in_a_row(), 2);
    parser.push_line(r#"{"type":"system","subtype":"status","status":"requesting"}"#);
    assert_eq!(parser.stray_lines_in_a_row(), 0);
}

/// A known frame that does not decode (a required field missing) is dropped
/// with a log, not raised as a failure.
#[test]
fn an_undecodable_known_frame_is_not_a_failure() {
    let mut parser = turn_parser();
    let events = parser.push_line(r#"{"type":"assistant","message":"not an object"}"#);
    assert!(errors(&events).is_empty(), "{events:?}");
    assert_eq!(parser.stray_lines_in_a_row(), 0, "it is JSON, so not stray");
}

// ---------------------------------------------------------------------------
// Every control request is answered (t3code #33575)
// ---------------------------------------------------------------------------

/// An MCP elicitation rein cannot show is cancelled at once, so the asking
/// tool does not wait forever.
#[test]
fn an_elicitation_is_cancelled() {
    let mut parser = turn_parser();
    let events = parser.push_line(
        r#"{"type":"control_request","request_id":"req-el","request":{"subtype":"elicitation","mcp_server_name":"github","message":"Pick a repository","requested_schema":{"type":"object","properties":{}}}}"#,
    );
    assert!(events.is_empty(), "{events:?}");
    assert_eq!(
        parser.take_auto_answers(),
        [serde_json::json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": "req-el",
                "response": { "action": "cancel" },
            },
        })]
    );
}

/// A control request rein does not know is refused with an error answer, as
/// the SDK does, never left unanswered.
#[test]
fn an_unknown_control_request_is_refused() {
    let mut parser = turn_parser();
    let events = parser.push_line(
        r#"{"type":"control_request","request_id":"req-h","request":{"subtype":"hook_callback","callback_id":"cb1","input":{}}}"#,
    );
    assert!(events.is_empty(), "{events:?}");
    let answers = parser.take_auto_answers();
    assert_eq!(answers.len(), 1, "{answers:?}");
    assert_eq!(answers[0]["type"], "control_response");
    assert_eq!(answers[0]["response"]["subtype"], "error");
    assert_eq!(answers[0]["response"]["request_id"], "req-h");
    assert!(
        answers[0]["response"]["error"]
            .as_str()
            .is_some_and(|message| message.contains("hook_callback")),
        "{answers:?}"
    );
}

// ---------------------------------------------------------------------------
// Typed API errors (t3code #10321, #25438, #19543)
// ---------------------------------------------------------------------------

const NOT_SIGNED_IN: &str = r#"{"type":"assistant","session_id":"s","uuid":"a-auth","parent_tool_use_id":null,"error":"authentication_failed","is_api_error_message":true,"message":{"id":"m-auth","model":"<synthetic>","content":[{"type":"text","text":"Not logged in · Please run /login"}]}}"#;

/// An expired login says so, once, with where to sign in, and is not offered
/// as a retry; the success-tagged `api_error` result that follows fails the
/// turn.
#[test]
fn an_expired_login_names_the_sign_in_and_fails_the_turn() {
    let mut parser = turn_parser();
    let mut events = parser.push_line(NOT_SIGNED_IN);
    events.extend(parser.push_line(
        r#"{"type":"result","subtype":"success","is_error":false,"terminal_reason":"api_error","errors":[],"session_id":"s"}"#,
    ));
    let reported = errors(&events);
    assert_eq!(reported.len(), 1, "{events:?}");
    assert!(
        reported[0].0.contains("Sign in to Claude on this computer"),
        "{reported:?}"
    );
    assert!(!reported[0].1, "signing in is not a retry");
    assert_eq!(statuses(&events), [TurnStatus::Failed]);
    assert!(limits(&events).is_empty());
}

/// A subagent's login failure is the subagent's report, not the thread's.
#[test]
fn a_subagent_login_failure_is_not_the_threads() {
    let mut parser = turn_parser();
    let line = NOT_SIGNED_IN.replace(
        r#""parent_tool_use_id":null"#,
        r#""parent_tool_use_id":"toolu_parent""#,
    );
    assert!(errors(&parser.push_line(&line)).is_empty());
}

/// A failed result with only `errors[]` shows the first real entry, never a
/// CLI diagnostic.
#[test]
fn an_errors_only_result_shows_its_first_real_error() {
    let mut parser = turn_parser();
    let events = parser.push_line(
        r#"{"type":"result","subtype":"error_during_execution","is_error":true,"errors":["[ede_diagnostic] stack 1","Tool execution failed: EACCES"]}"#,
    );
    assert_eq!(errors(&events), [("Tool execution failed: EACCES", true)]);
    assert_eq!(statuses(&events), [TurnStatus::Failed]);
}

/// A result naming a gone `--resume` conversation is reported as gone ahead
/// of the failure, so the daemon can continue on a fresh session (ADR-200).
#[test]
fn a_result_for_a_gone_conversation_reports_it_first() {
    let mut parser = turn_parser();
    parser.resume_cost_from(None);
    let events = parser.push_line(
        r#"{"type":"result","subtype":"error_during_execution","is_error":true,"errors":["No conversation found with session ID: 3f1c-dead"]}"#,
    );
    match events.first() {
        Some(HarnessEvent::ResumeGone { message }) => {
            assert!(message.contains("3f1c-dead"), "{message}")
        }
        other => panic!("expected ResumeGone first, got {other:?}"),
    }
    assert_eq!(statuses(&events), [TurnStatus::Failed]);
}

const GONE_RESULT: &str = r#"{"type":"result","subtype":"error_during_execution","is_error":true,"errors":["No conversation found with session ID: 3f1c-dead"]}"#;

fn gone(events: &[HarnessEvent]) -> bool {
    events
        .iter()
        .any(|event| matches!(event, HarnessEvent::ResumeGone { .. }))
}

/// Only a dead `--resume` is refused that way: the same words from a process
/// that did not resume, or from a resumed one that already answered a turn
/// or streamed a reply, never send a turn again on a fresh session.
#[test]
fn a_gone_conversation_is_only_read_at_the_start_of_a_resume() {
    let mut fresh = turn_parser();
    assert!(!gone(&fresh.push_line(GONE_RESULT)), "not a resume");

    let mut after_turn = turn_parser();
    after_turn.resume_cost_from(None);
    after_turn.push_line(r#"{"type":"result","subtype":"success","is_error":false,"result":"ok"}"#);
    after_turn.note_prompt_sent();
    assert!(
        !gone(&after_turn.push_line(GONE_RESULT)),
        "a turn completed"
    );

    let mut streamed = turn_parser();
    streamed.resume_cost_from(None);
    streamed.push_line(
        r#"{"type":"stream_event","event":{"type":"message_start"},"session_id":"s","parent_tool_use_id":null}"#,
    );
    let delta = streamed.push_line(
        r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Looking."}},"session_id":"s","parent_tool_use_id":null}"#,
    );
    assert!(
        delta
            .iter()
            .any(|event| matches!(event, HarnessEvent::TextDelta { .. })),
        "{delta:?}"
    );
    assert!(!gone(&streamed.push_line(GONE_RESULT)), "a reply streamed");

    let mut replied = turn_parser();
    replied.resume_cost_from(None);
    replied.push_line(
        r#"{"type":"assistant","message":{"id":"m1","model":"claude","content":[{"type":"text","text":"hi"}]},"parent_tool_use_id":null}"#,
    );
    assert!(!gone(&replied.push_line(GONE_RESULT)), "a reply arrived");
}

/// Any other failed result says nothing about the conversation.
#[test]
fn an_unrelated_failed_result_keeps_the_conversation() {
    let mut parser = turn_parser();
    let events = parser.push_line(
        r#"{"type":"result","subtype":"error_during_execution","is_error":true,"errors":["Tool execution failed: No conversation found with session ID"]}"#,
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, HarnessEvent::ResumeGone { .. })),
        "{events:?}"
    );
}

/// An `api_error` result with nothing else to say still fails, with a reason.
#[test]
fn a_bare_api_error_result_fails_with_a_reason() {
    let mut parser = turn_parser();
    let events = parser.push_line(
        r#"{"type":"result","subtype":"success","is_error":false,"terminal_reason":"api_error","errors":[]}"#,
    );
    assert_eq!(statuses(&events), [TurnStatus::Failed], "{events:?}");
    let reported = errors(&events);
    assert_eq!(reported.len(), 1, "{events:?}");
    assert!(
        reported[0].0.contains("repeated API errors"),
        "{reported:?}"
    );
    assert!(reported[0].1);
}

/// An overloaded API (529) says so.
#[test]
fn an_overloaded_result_says_so() {
    let mut parser = turn_parser();
    let events = parser.push_line(
        r#"{"type":"result","subtype":"success","is_error":true,"terminal_reason":"api_error","api_error_status":529,"errors":[]}"#,
    );
    assert_eq!(statuses(&events), [TurnStatus::Failed]);
    let reported = errors(&events);
    assert!(
        reported.len() == 1 && reported[0].0.contains("overloaded (529)"),
        "{reported:?}"
    );
}

/// CLIProxyAPI's cooldown is a limit with its reset, although the text never
/// says "limit" (the frames from t3code #25438).
#[test]
fn a_gateway_cooldown_429_is_a_limit_with_its_reset() {
    for (cooldown, seconds) in [
        (" (reset after 1h2m3s)", Some(3723)),
        (" (reset after 4m 6s) (last error: rate limited)", Some(246)),
        ("", None),
    ] {
        let mut parser = turn_parser();
        let before = Utc::now();
        let result = format!(
            "API Error: Request rejected (429) · All credentials for model claude-opus-5-5 are cooling down{cooldown}"
        );
        let assistant = serde_json::json!({
            "type": "assistant",
            "uuid": "00000000-0000-4000-8000-000000000654",
            "error": "rate_limit",
            "is_api_error_message": true,
            "parent_tool_use_id": null,
            "message": {"id": "m", "model": "<synthetic>", "content": [{"type": "text", "text": result}]},
        });
        let frame = serde_json::json!({
            "type": "result",
            "uuid": "00000000-0000-4000-8000-000000000655",
            "subtype": "success",
            "is_error": true,
            "terminal_reason": "api_error",
            "api_error_status": 429,
            "result": result,
        });
        let mut events = parser.push_line(&assistant.to_string());
        events.extend(parser.push_line(&frame.to_string()));
        let after = Utc::now();
        let hits = limits(&events);
        assert_eq!(hits.len(), 1, "{cooldown}: {events:?}");
        match (hits[0], seconds) {
            (Some(reset), Some(seconds)) => {
                assert!(
                    reset >= before + chrono::Duration::seconds(seconds)
                        && reset <= after + chrono::Duration::seconds(seconds),
                    "{cooldown}: {reset}"
                );
            }
            (None, None) => {}
            other => panic!("{cooldown}: {other:?}"),
        }
        assert!(
            errors(&events).is_empty(),
            "a limit is not an error row: {events:?}"
        );
        assert_eq!(statuses(&events), [TurnStatus::Failed]);
    }
}

/// An older CLI that sends no assistant frame: the result's 429 alone is a
/// limit.
#[test]
fn a_429_result_alone_is_a_limit() {
    let mut parser = turn_parser();
    let events = parser.push_line(
        r#"{"type":"result","subtype":"success","is_error":true,"api_error_status":429,"result":"API Error: Request rejected (429)"}"#,
    );
    assert_eq!(limits(&events), [None], "{events:?}");
    assert_eq!(statuses(&events), [TurnStatus::Failed]);
}

// ---------------------------------------------------------------------------
// Overage (t3code #10321 / #18616)
// ---------------------------------------------------------------------------

/// A plan window rejected while extra usage pays for the turn is not a limit:
/// the turn keeps answering. Each of the CLI's three spellings counts.
#[test]
fn a_rejected_window_on_overage_is_not_a_limit() {
    for overage in [
        r#""overageStatus":"allowed""#,
        r#""overageStatus":"allowed_warning""#,
        r#""isUsingOverage":true"#,
        r#""overageInUse":true"#,
    ] {
        let mut parser = turn_parser();
        let mut events = parser.push_line(&format!(
            r#"{{"type":"rate_limit_event","rate_limit_info":{{"status":"rejected","rateLimitType":"five_hour","resetsAt":4102444800,{overage}}}}}"#
        ));
        events.extend(parser.push_line(
            r#"{"type":"result","subtype":"success","is_error":false,"result":"done"}"#,
        ));
        assert!(limits(&events).is_empty(), "{overage}: {events:?}");
        assert_eq!(statuses(&events), [TurnStatus::Completed], "{overage}");
    }
}

/// Without overage, a rejected window is still a limit.
#[test]
fn a_rejected_window_without_overage_is_a_limit() {
    let mut parser = turn_parser();
    let events = parser.push_line(
        r#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","rateLimitType":"five_hour","resetsAt":4102444800,"overageStatus":"rejected","isUsingOverage":false}}"#,
    );
    assert_eq!(limits(&events).len(), 1, "{events:?}");
}

// ---------------------------------------------------------------------------
// `system/api_retry` is a provider retry, never a failure row (ADR-201)
// ---------------------------------------------------------------------------

#[test]
fn an_api_retry_is_recorded_and_reported_as_a_provider_retry() {
    let mut parser = turn_parser();
    let events = parser.push_line(
        r#"{"type":"system","subtype":"api_retry","attempt":3,"max_retries":10,"retry_delay_ms":2400,"error_status":529,"error":"server_error","session_id":"s","uuid":"u"}"#,
    );
    assert_eq!(
        events,
        vec![HarnessEvent::ProviderRetry {
            message: "Claude is retrying a failed request: HTTP 529, server_error".into(),
            attempt: Some(3),
            max_attempts: Some(10),
            delay_ms: Some(2400),
        }]
    );
    assert_eq!(
        parser.last_api_retry(),
        Some(&ApiRetry {
            attempt: 3,
            max_retries: 10,
            retry_delay_ms: 2400,
            error_status: Some(529),
            error: Some("server_error".into()),
        })
    );
    // A connection error has no HTTP status.
    let events = parser.push_line(
        r#"{"type":"system","subtype":"api_retry","attempt":4,"max_retries":10,"retry_delay_ms":4800.0,"error_status":null,"error":"unknown"}"#,
    );
    assert!(
        matches!(
            events.as_slice(),
            [HarnessEvent::ProviderRetry { message, attempt: Some(4), .. }]
                if message.ends_with("connection error, unknown")
        ),
        "{events:?}"
    );
    let retry = parser.last_api_retry().expect("retry");
    assert_eq!((retry.attempt, retry.error_status), (4, None));
    assert_eq!(retry.retry_delay_ms, 4800);
    // The turn's result ends the retries.
    parser.push_line(r#"{"type":"result","subtype":"success","is_error":false,"result":"ok"}"#);
    assert_eq!(parser.last_api_retry(), None);
}

/// Claude Agent SDK 0.2.111 (t3code message_steering/claude_transcript.ndjson).
/// InterruptCarry owns the final status; the parser must not publish a failure row.
#[test]
fn aborted_turns_do_not_publish_errors() {
    for line in [
        r#"{"type":"result","subtype":"error_during_execution","is_error":true,"terminal_reason":"aborted_streaming","result":null,"errors":["[ede_diagnostic] result_type=user …","Error: Request was aborted.\n    at vn8 (/…/cli.js:5550:1432)\n …"]}"#,
        r#"{"type":"result","subtype":"error_during_execution","terminal_reason":"aborted_tools","errors":["tool stopped"]}"#,
        r#"{"type":"result","is_error":true,"errors":["Error: Operation cancelled by user"]}"#,
        r#"{"type":"result","is_error":true,"errors":["Request interrupted"]}"#,
        r#"{"type":"result","is_error":true,"result":"[Request interrupted by user]"}"#,
    ] {
        let events = turn_parser().push_line(line);
        assert_eq!(statuses(&events), [TurnStatus::Failed]);
        assert!(errors(&events).is_empty(), "{events:?}");
    }
    let events = turn_parser()
        .push_line(r#"{"type":"result","is_error":true,"errors":["Failed to cancel task"]}"#);
    assert_eq!(errors(&events), [("Failed to cancel task", true)]);
}

#[test]
fn a_truncated_result_needs_a_top_level_tag() {
    let fixture = include_str!("../../../tests/fixtures/claude/basic.ndjson");
    let tag = r#""type": "result","#;
    let (prefix, _) = fixture.lines().nth(9).unwrap().split_once(tag).unwrap();
    for line in [format!("{prefix}{tag}"), r#"{ "type" : "result" ,"#.into()] {
        let events = turn_parser().push_line(&line);
        assert_eq!(statuses(&events), [TurnStatus::Failed]);
        assert_eq!(errors(&events), [(UNREADABLE_RESULT, true)]);
    }
    for line in [
        r#"{"message":{"type":"result"},"#,
        r#"{"type":"assistant","content":[{"type":"result"}],"#,
    ] {
        let mut parser = turn_parser();
        assert!(parser.push_line(line).is_empty());
        assert_eq!(parser.stray_lines_in_a_row(), 1);
    }
}

#[test]
fn oversized_cooldowns_fail_without_a_reset() {
    for text in [
        "Retry-After: 9223372036854775807",
        "Retry-After: 10000000000000",
        "reset after 9223372036854775807s",
        "resets in 10000000000000s",
        "resets 4294967295pm",
    ] {
        let events = turn_parser().push_line(
            &serde_json::json!({"type":"result","api_error_status":429,"result":text}).to_string(),
        );
        assert_eq!(limits(&events), [None], "{text}");
        assert_eq!(statuses(&events), [TurnStatus::Failed]);
    }
    let events = turn_parser().push_line(r#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":-9223372036854775808}}"#);
    assert_eq!(limits(&events), [None]);
}

#[test]
fn a_later_reset_can_supply_or_extend_but_never_shorten_the_wait() {
    for initial in [None, Some(Utc::now().timestamp() + 5)] {
        let mut parser = turn_parser();
        let first = parser.push_line(&serde_json::json!({"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":initial}}).to_string());
        assert_eq!(limits(&first).len(), 1);
        let before = Utc::now();
        let events = parser.push_line(r#"{"type":"result","api_error_status":429,"result":"(reset after 1m)","errors":["Too many requests"]}"#);
        assert!(events.iter().any(|e| matches!(e, HarnessEvent::LimitHit {reset_at: Some(at), auto_resume:true} if *at >= before + chrono::Duration::minutes(1))), "{events:?}");
    }
    let mut parser = turn_parser();
    parser.push_line(r#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":4102444800}}"#);
    let events =
        parser.push_line(r#"{"type":"result","api_error_status":429,"result":"(reset after 1m)"}"#);
    assert!(limits(&events).is_empty());
    assert_eq!(
        limits(&parser.push_line(r#"{"type":"result","api_error_status":429}"#)),
        [None]
    );
}

#[test]
fn a_status_only_assistant_error_preserves_the_reply_boundary() {
    for status in [429, 500] {
        let mut parser = turn_parser();
        parser.push_line(
            r#"{"type":"assistant","uuid":"real","message":{"model":"claude","content":[]}}"#,
        );
        let events = parser.push_line(&serde_json::json!({"type":"assistant","uuid":"error","api_error_status":status,"message":{"model":"claude","content":[{"type":"text","text":"request failed"}]}}).to_string());
        assert_eq!(parser.last_assistant_uuid(), Some("real"));
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, HarnessEvent::TextDelta { .. }))
        );
        if status == 429 {
            assert!(limits(&events).is_empty());
            let end = parser.push_line(r#"{"type":"result","terminal_reason":"api_error"}"#);
            assert_eq!(limits(&end), [None]);
        } else {
            assert_eq!(errors(&events), [("request failed", true)]);
        }
    }
}

#[test]
fn a_mixed_api_failure_shows_the_first_actionable_line() {
    let events = turn_parser().push_line(r#"{"type":"result","subtype":"success","is_error":false,"terminal_reason":"api_error","api_error_status":400,"result":"API Error: 400 Bad Request","errors":["[ede_diagnostic] result_type=user","Tool execution failed: EACCES\n    at vn8 (/private/cli.js:5550:1432)","later"]}"#);
    assert_eq!(errors(&events), [("Tool execution failed: EACCES", true)]);
    assert_eq!(statuses(&events), [TurnStatus::Failed]);
}

#[test]
fn an_assistant_window_paid_by_overage_does_not_pause_the_turn() {
    for info in [
        r#"{"overageStatus":"allowed"}"#,
        r#"{"isUsingOverage":true}"#,
        r#"{"overageInUse":true}"#,
    ] {
        let events = turn_parser().push_line(&format!(r#"{{"type":"assistant","error":"rate_limit","api_error_params":{{"rate_limit_info":{info}}},"message":{{"model":"<synthetic>","content":[{{"type":"text","text":"Limit reached"}}]}}}}"#));
        assert!(events.is_empty(), "{events:?}");
    }
}

// t3code ClaudeAdapter.test.ts, "parent limit" and "parent limit then parent response".
#[test]
fn a_retried_parent_limit_only_explains_an_unrecovered_api_failure() {
    for recovered in [false, true] {
        let mut parser = turn_parser();
        let early = parser.push_line(r#"{"type":"assistant","parent_tool_use_id":null,"error":"rate_limit","api_error_params":{"rate_limit_info":{"status":"rejected","rateLimitType":"five_hour","resetsAt":1790298600}},"message":{"model":"claude","content":[{"type":"text","text":"Claude could not complete this request."}]}}"#);
        assert!(limits(&early).is_empty(), "{early:?}");
        parser.push_line(r#"{"type":"assistant","parent_tool_use_id":"child","message":{"model":"claude","content":[]}}"#);
        if recovered {
            parser.push_line(r#"{"type":"assistant","parent_tool_use_id":null,"message":{"model":"claude","content":[{"type":"text","text":"ok"}]}}"#);
        }
        let end = parser.push_line(r#"{"type":"result","result":"API Error","is_error":true,"terminal_reason":"api_error"}"#);
        assert_eq!(statuses(&end), [TurnStatus::Failed]);
        if recovered {
            assert!(limits(&end).is_empty());
            assert_eq!(errors(&end), [("API Error", true)]);
        } else {
            assert_eq!(limits(&end), [DateTime::from_timestamp(1790298600, 0)]);
            assert!(errors(&end).is_empty());
        }
    }
}

#[test]
fn pending_limits_keep_the_longest_reset_and_end_with_the_turn() {
    for (text, result, expected) in [
        ("reset at 2035-01-01T00:00:00Z", "API Error", 2051222400),
        ("", "API Error|2100000000", 2100000000),
    ] {
        let mut parser = turn_parser();
        let assistant = serde_json::json!({"type":"assistant","error":"rate_limit","api_error_params":{"rate_limit_info":{"status":"rejected","resetsAt":1790298600}},"message":{"content":[{"type":"text","text":text}]}});
        let end =
            serde_json::json!({"type":"result","terminal_reason":"api_error","result":result});
        let early = parser.push_line(&assistant.to_string());
        assert!(limits(&early).is_empty());
        assert_eq!(
            limits(&parser.push_line(&end.to_string())),
            [DateTime::from_timestamp(expected, 0)]
        );
        parser.push_line(&assistant.to_string());
        assert!(limits(&parser.push_line(r#"{"type":"result","subtype":"success"}"#)).is_empty());
        assert!(limits(&parser.push_line(&end.to_string())).is_empty());
    }
}

#[test]
fn cancellation_words_do_not_hide_typed_api_failures() {
    for marker in [
        r#""terminal_reason":"api_error""#,
        r#""api_error_status":403"#,
        r#""api_error_status":503"#,
    ] {
        let events = turn_parser().push_line(&format!(r#"{{"type":"result","is_error":true,{marker},"errors":["Upstream cancelled the request"]}}"#));
        assert_eq!(errors(&events), [("Upstream cancelled the request", true)]);
    }
}

/// Thinking is not shown, but it is the model working: it keeps the turn's
/// request window open with a throttled proof of life (ADR-201).
#[test]
fn thinking_is_reported_as_progress_at_most_once_per_interval() {
    let mut parser = turn_parser();
    let thinking = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"hmm"}}}"#;
    let first = parser.push_line(thinking);
    assert_eq!(first, vec![HarnessEvent::Progress]);
    let second = parser.push_line(thinking);
    assert!(second.is_empty(), "throttled: {second:?}");
}

/// Frames of a request at work that rein shows nothing for still keep the
/// turn's request window open, and a subagent's report does not (ADR-201).
#[test]
fn status_and_thinking_token_reports_are_progress_but_task_reports_are_not() {
    let mut parser = turn_parser();
    let task = parser.push_line(
        r#"{"type":"system","subtype":"task_progress","task_id":"a5cf","tool_use_id":"toolu_A","description":"Working","session_id":"s","uuid":"u"}"#,
    );
    assert!(!task.contains(&HarnessEvent::Progress), "{task:?}");
    let tokens = parser.push_line(
        r#"{"type":"system","subtype":"thinking_tokens","tokens":5120,"session_id":"s","uuid":"u1"}"#,
    );
    assert_eq!(tokens, vec![HarnessEvent::Progress]);
    let mut parser = turn_parser();
    let status = parser.push_line(
        r#"{"type":"system","subtype":"status","status":"requesting","session_id":"s","uuid":"u2"}"#,
    );
    assert_eq!(status, vec![HarnessEvent::Progress]);
}

/// Omitted and redacted thinking stream nothing but a signature at the end,
/// so the block holds the turn's request window from its start to its stop
/// (ADR-201); the frames in between are throttled proof of life.
#[test]
fn a_hidden_thinking_block_holds_the_window_from_start_to_stop() {
    for block in [
        r#"{"type":"redacted_thinking","data":"EmwKAhgBEgy3va3pzix/LafPsn4aDFIT"}"#,
        r#"{"type":"thinking","thinking":"","signature":""}"#,
    ] {
        let mut parser = turn_parser();
        let frame = |event: &str| {
            format!(
                r#"{{"type":"stream_event","event":{event},"session_id":"s","parent_tool_use_id":null}}"#
            )
        };
        parser.push_line(&frame(
            r#"{"type":"message_start","message":{"id":"msg_1","model":"claude"}}"#,
        ));
        let start = parser.push_line(&frame(&format!(
            r#"{{"type":"content_block_start","index":0,"content_block":{block}}}"#
        )));
        assert_eq!(
            start,
            vec![HarnessEvent::Reasoning { open: true }],
            "{block}"
        );
        // A block that is not the thinking one ending closes nothing.
        let other = parser.push_line(&frame(r#"{"type":"content_block_stop","index":3}"#));
        assert!(!other.contains(&HarnessEvent::Reasoning { open: false }));
        parser.push_line(&frame(
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"EqQBCgIYAhIM"}}"#,
        ));
        let stop = parser.push_line(&frame(r#"{"type":"content_block_stop","index":0}"#));
        assert_eq!(
            stop,
            vec![HarnessEvent::Reasoning { open: false }],
            "{block}"
        );
    }
}

/// The signature of a thinking block, with nothing else in the line, is
/// proof of life by itself.
#[test]
fn a_signature_delta_is_progress() {
    let mut parser = turn_parser();
    let events = parser.push_line(
        r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"EqQBCgIYAhIM"}},"session_id":"s","parent_tool_use_id":null}"#,
    );
    assert_eq!(events, vec![HarnessEvent::Progress]);
}

/// A thinking block the stream never stopped is closed by the next request.
#[test]
fn a_new_request_closes_an_unstopped_thinking_block() {
    let mut parser = turn_parser();
    let frame = |event: &str| {
        format!(
            r#"{{"type":"stream_event","event":{event},"session_id":"s","parent_tool_use_id":null}}"#
        )
    };
    parser.push_line(&frame(
        r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}"#,
    ));
    let next = parser.push_line(&frame(
        r#"{"type":"message_start","message":{"id":"msg_2","model":"claude"}}"#,
    ));
    assert!(
        next.contains(&HarnessEvent::Reasoning { open: false }),
        "{next:?}"
    );
}

/// A compaction is a request whose stream the CLI keeps to itself: it holds
/// the window until the status moves on.
#[test]
fn a_compaction_holds_the_window_until_the_status_moves_on() {
    let mut parser = turn_parser();
    let compacting = parser.push_line(
        r#"{"type":"system","subtype":"status","status":"compacting","session_id":"s","uuid":"u1"}"#,
    );
    // The hold opens, and the running compaction is reported (ADR-245).
    assert_eq!(compacting[0], HarnessEvent::Reasoning { open: true });
    assert!(
        matches!(
            &compacting[1..],
            [HarnessEvent::Compaction {
                phase: rein_protocol::CompactionStatus::Running,
                ..
            }]
        ),
        "{compacting:?}"
    );
    let done = parser.push_line(
        r#"{"type":"system","subtype":"status","status":null,"session_id":"s","uuid":"u2"}"#,
    );
    assert_eq!(done, vec![HarnessEvent::Reasoning { open: false }]);
}

/// A retry notice means the request in flight died: a thinking block or a
/// compaction it had open ends with it, ahead of the retry, so a retried
/// request that hangs before its stream starts is not held (ADR-201).
#[test]
fn an_api_retry_ends_the_reasoning_hold() {
    let retry_line = r#"{"type":"system","subtype":"api_retry","attempt":1,"max_retries":10,"retry_delay_ms":500,"error_status":529,"error":"overloaded","session_id":"s","uuid":"u"}"#;
    let mut parser = turn_parser();
    parser.push_line(
        r#"{"type":"stream_event","event":{"type":"message_start","message":{"id":"msg_1","model":"claude"}},"session_id":"s","parent_tool_use_id":null}"#,
    );
    let start = parser.push_line(
        r#"{"type":"stream_event","event":{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}},"session_id":"s","parent_tool_use_id":null}"#,
    );
    assert_eq!(start, vec![HarnessEvent::Reasoning { open: true }]);
    let retry = parser.push_line(retry_line);
    assert!(
        matches!(
            &retry[..],
            [
                HarnessEvent::Reasoning { open: false },
                HarnessEvent::ProviderRetry { .. }
            ]
        ),
        "{retry:?}"
    );

    let mut parser = turn_parser();
    parser.push_line(
        r#"{"type":"system","subtype":"status","status":"compacting","session_id":"s","uuid":"u1"}"#,
    );
    let retry = parser.push_line(retry_line);
    assert!(
        matches!(
            &retry[..],
            [
                HarnessEvent::Reasoning { open: false },
                HarnessEvent::ProviderRetry { .. }
            ]
        ),
        "{retry:?}"
    );
}

/// The turn's end sends the edge of a hold it clears: a provider-started turn
/// can end inside rein's turn (ADR-078).
#[test]
fn a_result_ends_an_open_reasoning_hold_and_says_so() {
    let mut parser = turn_parser();
    parser.push_line(
        r#"{"type":"stream_event","event":{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}},"session_id":"s","parent_tool_use_id":null}"#,
    );
    let done = parser.push_line(
        r#"{"type":"result","subtype":"success","is_error":false,"duration_ms":10,"num_turns":1,"result":"ok","session_id":"s"}"#,
    );
    assert_eq!(
        done.first(),
        Some(&HarnessEvent::Reasoning { open: false }),
        "{done:?}"
    );
    assert!(
        matches!(done.last(), Some(HarnessEvent::TurnCompleted { .. })),
        "{done:?}"
    );
}

#[test]
fn late_task_frames_leave_both_the_resumed_card_and_roster_running() {
    let mut parser = ClaudeStreamParser::new();
    let task = |kind: &str, run: &str| {
        serde_json::json!({
            "type":"system","subtype":kind,"task_id":"t","run_id":run,
            "task_type":"local_agent","is_backgrounded":true,"description":run,
            "status":"completed","patch":{"status":"completed"},"summary":run
        })
        .to_string()
    };
    parser.push_line(r#"{"type":"system","subtype":"init","session_id":"one"}"#);
    parser.push_line(&task("task_started", "01"));
    parser.push_line(&task("task_notification", "01"));
    parser.push_line(&task("task_started", "02"));
    parser.push_line(r#"{"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"t","run_id":"99","task_type":"local_agent"}]}"#);
    for kind in [
        "task_started",
        "task_progress",
        "task_updated",
        "task_notification",
    ] {
        assert!(parser.push_line(&task(kind, "01")).is_empty(), "{kind}");
    }
    let events = parser.push_line(&task("task_notification", "02"));
    assert!(events.iter().any(
        |event| matches!(event, HarnessEvent::BackgroundWork { tasks, .. } if tasks.is_empty())
    ));
    assert!(events.iter().any(|event| matches!(event, HarnessEvent::NativeSubagent { subagent } if subagent.summary.as_deref() == Some("02"))));
    parser.push_line(r#"{"type":"system","subtype":"init","session_id":"two"}"#);
    assert!(!parser.push_line(&task("task_started", "01")).is_empty());
    assert!(!parser.push_line(r#"{"type":"system","subtype":"task_notification","task_id":"t","status":"completed"}"#).is_empty());
}

#[test]
fn only_a_new_root_init_changes_the_resume_id() {
    let mut parser = ClaudeStreamParser::new();
    let init = |id: &str| {
        serde_json::json!({"type":"system","subtype":"init","session_id":id}).to_string()
    };
    assert!(matches!(
        parser.push_line(&init("one")).as_slice(),
        [HarnessEvent::SessionStarted { .. }]
    ));
    assert!(
        matches!(parser.push_line(&init("two")).as_slice(), [HarnessEvent::SessionChanged { session_id }] if session_id == "two")
    );
    for line in [
        init("two"),
        init("one"),
        init("../bad"),
        init("--help"),
        r#"{"type":"system","subtype":"status","session_id":"one"}"#.to_owned(),
        r#"{"type":"system","subtype":"init","session_id":"child","agent_id":"child"}"#.to_owned(),
        r#"{"type":"system","subtype":"init","session_id":"child","parent_tool_use_id":"tool"}"#
            .to_owned(),
    ] {
        assert!(
            parser
                .push_line(&line)
                .iter()
                .all(|event| matches!(event, HarnessEvent::Progress)),
            "{line}"
        );
        assert_eq!(parser.session_id(), Some("two"));
    }
}

#[test]
fn only_explicitly_replaced_runs_are_stale() {
    let mut parser = ClaudeStreamParser::new();
    let frame = |kind: &str, run: &str| {
        serde_json::json!({
            "type":"system","subtype":kind,"task_id":"t","run_id":run,
            "task_type":"local_agent","status":"completed","summary":run
        })
        .to_string()
    };
    for (before, current, result) in [
        ("9", "10", "10"),
        ("z", "a", "a"),
        ("older", "live", "unknown"),
    ] {
        parser.push_line(&frame("task_started", before));
        parser.push_line(&frame("task_started", current));
        parser.push_line(&frame("task_progress", "unconfirmed"));
        assert!(
            parser
                .push_line(&frame("task_notification", before))
                .is_empty()
        );
        let events = parser.push_line(&frame("task_notification", result));
        assert!(events.iter().any(|event| matches!(event, HarnessEvent::NativeSubagent { subagent } if subagent.summary.as_deref() == Some(result))));
    }
}

#[test]
fn a_switched_session_still_settles_the_original_sessions_tasks() {
    let mut parser = ClaudeStreamParser::new();
    let task = |session: &str, id: &str, subtype: &str| {
        serde_json::json!({
            "type":"system","session_id":session,"subtype":subtype,"task_id":id,
            "task_type":"local_agent","is_backgrounded":true,"status":"completed"
        })
        .to_string()
    };
    parser.push_line(r#"{"type":"system","subtype":"init","session_id":"one"}"#);
    parser.push_line(&task("one", "old", "task_started"));
    parser.push_line(&task("one", "reused", "task_started"));
    parser.push_line(r#"{"type":"system","subtype":"init","session_id":"two"}"#);
    parser.push_line(&task("two", "reused", "task_started"));
    assert!(
        parser
            .push_line(&task("one", "reused", "task_notification"))
            .is_empty()
    );
    let events = parser.push_line(&task("one", "old", "task_notification"));
    assert!(events.iter().any(|event| matches!(event, HarnessEvent::BackgroundWork { tasks, .. } if tasks.len() == 1 && tasks[0].task_id == "reused")));
    assert!(events.iter().any(|event| matches!(event, HarnessEvent::NativeSubagent { subagent } if subagent.status.is_terminal() && subagent.session_id.as_deref() == Some("one"))));
    let events = parser.push_line(&task("two", "reused", "task_notification"));
    assert!(events.iter().any(
        |event| matches!(event, HarnessEvent::BackgroundWork { tasks, .. } if tasks.is_empty())
    ));
}

#[test]
fn each_sessions_inventory_can_retire_only_its_own_commands() {
    let mut parser = ClaudeStreamParser::new();
    let inventory = |session: &str, ids: &[&str]| {
        let tasks: Vec<_> = ids
            .iter()
            .map(|id| serde_json::json!({"task_type":"local_bash","task_id":id}))
            .collect();
        serde_json::json!({"type":"system","subtype":"background_tasks_changed","session_id":session,"tasks":tasks}).to_string()
    };
    parser.push_line(r#"{"type":"system","subtype":"init","session_id":"one"}"#);
    parser.push_line(&inventory("one", &["old", "reused"]));
    parser.push_line(r#"{"type":"system","subtype":"init","session_id":"two"}"#);
    parser.push_line(r#"{"type":"system","subtype":"task_started","session_id":"two","task_type":"local_bash","task_id":"reused"}"#);
    let events = parser.push_line(&inventory("two", &["new", "reused"]));
    assert!(events.iter().any(
        |event| matches!(event, HarnessEvent::BackgroundWork { tasks, .. } if tasks.len() == 3)
    ));
    let events = parser.push_line(&inventory("one", &[]));
    assert!(events.iter().any(|event| matches!(event, HarnessEvent::BackgroundWork { tasks, .. } if tasks.len() == 2 && tasks.iter().all(|task| task.task_id != "old"))));
    assert!(parser.push_line(&inventory("one", &["old"])).is_empty());
    let events = parser.push_line(&inventory("two", &[]));
    assert!(events.iter().any(
        |event| matches!(event, HarnessEvent::BackgroundWork { tasks, .. } if tasks.is_empty())
    ));
}
