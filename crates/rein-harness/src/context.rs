//! Provider refusals that a new context can resolve. Output-token limits,
//! quota errors and oversized HTTP bodies are different failures.

use serde_json::Value;

/// Recognises provider error codes and their text equivalents. Call only for
/// a failed prompt, never for assistant text, tool output, or transport logs.
pub fn is_context_overflow(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    if lower.starts_with("unparseable ") {
        return false;
    }
    [
        "context_length_exceeded",
        "context_window_exceeded",
        "contextwindowexceeded",
        "contextoverflow",
        "context_overflow",
        "context window exceeded",
        "context length exceeded",
        "context limit exceeded",
        "context window is full",
        "context window full",
        "ran out of room in the model's context window",
        "exceeds the context window",
        "exceeds the model's context window",
        "exceeded the context window",
        "exceeds the maximum context length",
        "prompt is too long",
        "prompt too long",
        "prompt_too_long",
        "input exceeds the context window",
        "input is too long for this model",
    ]
    .iter()
    .any(|phrase| lower.contains(phrase))
        || (lower.contains("maximum context length")
            && (lower.contains("requested") || lower.contains("exceed")))
}

/// Some bridges put the meaningful discriminator only in error metadata.
/// Keep those errors recognisable without forwarding the raw response.
pub(crate) fn provider_error(error: &Value, fallback: &str) -> String {
    let message = error["message"]
        .as_str()
        .or_else(|| error.as_str())
        .unwrap_or(fallback);
    if !is_context_overflow(message)
        && [error, &error["data"], &error["error"]].iter().any(|part| {
            ["code", "type", "name", "codexErrorInfo", "message"]
                .iter()
                .any(|key| part[*key].as_str().is_some_and(is_context_overflow))
        })
    {
        return "Context window exceeded".into();
    }
    message.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn provider_frames_keep_the_context_signal_and_ignore_reasoning() {
        let mut codex = crate::CodexParser::new();
        // Reasoning text never leaves the adapter: at most a content-free
        // proof of life (ADR-201).
        assert_eq!(
            codex.push_value(
                &json!({"method":"item/reasoning/textDelta","params":{"delta":"private"}})
            ),
            vec![crate::HarnessEvent::Progress]
        );
        let error = json!({"codexErrorInfo":"contextWindowExceeded","message":"bad input"});
        // A retry Codex runs by itself is a retry notice, not a failure.
        let retry =
            codex.push_value(&json!({"method":"error","params":{"error":error,"willRetry":true}}));
        assert!(
            matches!(&retry[..], [crate::HarnessEvent::ProviderRetry { .. }]),
            "{retry:?}"
        );
        for events in [
            codex.push_value(&json!({"method":"turn/completed","params":{"turn":{"status":"failed","error":error}}})),
            crate::ClaudeStreamParser::new().push_line(r#"{"type":"result","is_error":true,"subtype":"error_during_execution","result":"Prompt is too long"}"#),
            crate::OpenCodeParser::new().push_value(&json!({"type":"session.execution.failed","data":{"error":{"type":"ContextOverflowError","message":"bad request"}}})),
        ] {
            assert!(events.iter().any(|event|matches!(event,crate::HarnessEvent::Error {message,..} if is_context_overflow(message))),"{events:?}");
            assert!(events.iter().any(|event|matches!(event,crate::HarnessEvent::TurnCompleted {status:rein_protocol::TurnStatus::Failed,..})), "{events:?}");
        }
    }

    #[test]
    fn recognises_provider_context_failures_only() {
        for error in [
            json!({"message":"Prompt is too long: 200010 tokens > 200000 maximum"}),
            json!({"codexErrorInfo":"contextWindowExceeded","message":"bad input"}),
            json!({"name":"ContextOverflowError","data":{"message":"Request rejected"}}),
            json!({"code":-32603,"message":"ACP agent error","data":{"code":"context_length_exceeded"}}),
            json!({"message":"This model's maximum context length is 8192 tokens. You requested 9000."}),
        ] {
            assert!(
                is_context_overflow(&provider_error(&error, "unknown")),
                "{error}"
            );
        }
        for message in [
            "max_tokens",
            "max_turn_requests",
            "429 rate limit exceeded",
            "HTTP 413 payload too large",
            "unparseable codex output: prompt is too long",
            "tool output too long",
        ] {
            assert!(!is_context_overflow(message));
        }
    }

    #[test]
    fn claude_terminal_reasons_report_context_even_with_empty_results() {
        for reason in ["prompt_too_long", "blocking_limit"] {
            let mut parser = crate::ClaudeStreamParser::new();
            let events = parser.push_line(
                &json!({"type":"result","is_error":true,"terminal_reason":reason,"result":""})
                    .to_string(),
            );
            assert!(events.iter().any(|event| matches!(event,crate::HarnessEvent::Error {message,..} if is_context_overflow(message))), "{events:?}");
        }
        let mut parser = crate::ClaudeStreamParser::new();
        let rate = parser
            .push_line(r#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected"}}"#);
        assert!(
            rate.iter()
                .any(|event| matches!(event, crate::HarnessEvent::LimitHit { .. }))
        );
        let events = parser.push_line(
            r#"{"type":"result","is_error":true,"terminal_reason":"blocking_limit","result":""}"#,
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, crate::HarnessEvent::Error { .. }))
        );
    }
}
