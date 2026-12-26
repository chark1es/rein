//! Tolerant parsing of OpenCode provider errors for capacity limits.
//!
//! OpenCode reports a failed execution as a `Session.StructuredError`:
//! `{ type, message, status?, response?.body?, retryAfterMs? }`. A provider
//! that is out of capacity usually surfaces as a 429 (or as prose such as
//! "too many requests" / "rate limit"), with the reset clock in one of three
//! places: `retryAfterMs`, a `Retry-After`-style value inside the response
//! body, or prose in the message. The structured value is authoritative, and
//! the prose parser is shared with the Claude Code adapter so all adapters
//! agree on what pauses a thread (ADR-004).

use chrono::{DateTime, TimeZone, Utc};
use serde_json::Value;

use crate::parse_reset_time as parse_text_reset_time;

/// A provider limit detected in an OpenCode error payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LimitSignal {
    /// When the provider says capacity returns, when it says so.
    pub reset_at: Option<DateTime<Utc>>,
    /// The provider's explanation, truncated for an error surface.
    pub message: String,
}

/// Provider error types and codes that say the service failed, whatever HTTP
/// status a gateway in front of it answered with.
const SERVER_FAULTS: &[&str] = &["server_error", "overloaded_error", "server_is_overloaded"];

/// Detects a capacity limit in an OpenCode `Session.StructuredError`.
///
/// OpenCode's own `type` and the status decide first; a message without them
/// is read tolerantly. An empty balance (HTTP 402) never comes back by
/// waiting, and an overloaded service is not the account's limit even when a
/// gateway answers it with 429 (t3code #65001).
pub fn detect_limit(error: &Value, now: DateTime<Utc>) -> Option<LimitSignal> {
    let status = error["status"].as_u64();
    let message = error_message(error);
    if status == Some(402) || is_server_fault(error) {
        return None;
    }

    let typed = matches!(
        error["type"].as_str(),
        Some("provider.quota" | "provider.rate-limit")
    );
    if !typed && status != Some(429) && !names_limit(&message) {
        return None;
    }

    let reset_at = retry_after_reset(error, now)
        .or_else(|| structured_reset(error, now))
        .or_else(|| parse_text_reset_time(&message, now));

    Some(LimitSignal {
        reset_at,
        message: truncate(message.trim(), 240),
    })
}

/// Whether prose says the account is out of capacity.
fn names_limit(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("too many requests")
        || lower.contains("rate limit")
        || lower.contains("rate-limit")
        || lower.contains("usage limit")
        || (lower.contains("quota")
            && ["exceed", "exhaust", "insufficient", "reached"]
                .iter()
                .any(|cue| lower.contains(cue)))
        // As a word: `4290` in a diagnostic is not a status.
        || lower
            .split(|c: char| !c.is_alphanumeric())
            .any(|word| word == "429")
}

/// Whether the provider's own error body reports a fault of the service. A
/// body that also names a limit or a quota is still a limit.
fn is_server_fault(error: &Value) -> bool {
    let Some(body) = error["response"]["body"]
        .as_str()
        .and_then(|body| serde_json::from_str::<Value>(body).ok())
    else {
        return false;
    };
    let reasons: Vec<&str> = [&body, &body["error"]]
        .into_iter()
        .flat_map(|part| [part["type"].as_str(), part["code"].as_str()])
        .flatten()
        .collect();
    reasons.iter().any(|reason| SERVER_FAULTS.contains(reason))
        && !reasons
            .iter()
            .any(|reason| reason.contains("limit") || reason.contains("quota"))
}

/// The reset time from `error.retryAfterMs`.
///
/// Both a number of milliseconds and a numeric string are accepted because
/// the field has appeared as both shapes in provider bridges.
pub fn retry_after_reset(error: &Value, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    after_milliseconds(&error["retryAfterMs"], now)
}

/// `now` plus a wait in milliseconds.
fn after_milliseconds(value: &Value, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let milliseconds = value
        .as_u64()
        .or_else(|| value.as_f64().map(|value| value as u64))
        .or_else(|| {
            value
                .as_str()
                .and_then(|value| value.trim().parse::<u64>().ok())
        })?;
    now.checked_add_signed(chrono::Duration::try_milliseconds(
        i64::try_from(milliseconds).ok()?,
    )?)
}

/// Parses an epoch-millisecond event clock (`session.retry.scheduled.at`,
/// `session.status.next`) into a reset time.
pub fn event_clock(value: &Value) -> Option<DateTime<Utc>> {
    let milliseconds = value
        .as_i64()
        .or_else(|| value.as_f64().map(|value| value as i64))?;
    if milliseconds.abs() > 100_000_000_000 {
        Utc.timestamp_millis_opt(milliseconds).single()
    } else {
        Utc.timestamp_opt(milliseconds, 0).single()
    }
}

fn structured_reset(error: &Value, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    for key in ["resetsAt", "resetAt", "reset_at", "resets_at"] {
        if let Some(reset) = parse_reset_value(&error[key], now) {
            return Some(reset);
        }
    }

    let body = error["response"]["body"].as_str()?;
    if let Ok(parsed) = serde_json::from_str::<Value>(body) {
        // The fields sit at the top or under `error` (ChatGPT's
        // `{"error": {"resets_at": …}}`).
        for part in [&parsed, &parsed["error"]] {
            for key in ["retry_after_ms", "retryAfterMs"] {
                if let Some(reset) = after_milliseconds(&part[key], now) {
                    return Some(reset);
                }
            }
            for key in [
                "retry_after",
                "retryAfter",
                "resetsAt",
                "resetAt",
                "reset_at",
                "resets_at",
            ] {
                if let Some(reset) = parse_reset_value(&part[key], now) {
                    return Some(reset);
                }
            }
        }
    }
    parse_text_reset_time(body, now)
}

fn parse_reset_value(value: &Value, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    match value {
        Value::Number(number) => {
            let number = number
                .as_i64()
                .or_else(|| number.as_f64().map(|value| value as i64))?;
            if number.abs() > 100_000_000_000 {
                Utc.timestamp_millis_opt(number).single()
            } else if number > 1_000_000_000 {
                Utc.timestamp_opt(number, 0).single()
            } else {
                // A small number is a relative duration in seconds.
                Some(now + chrono::Duration::seconds(number.max(0)))
            }
        }
        Value::String(text) => {
            let text = text.trim();
            if text.is_empty() {
                return None;
            }
            if let Ok(number) = text.parse::<i64>() {
                return parse_reset_value(&Value::from(number), now);
            }
            if let Ok(parsed) = DateTime::parse_from_rfc3339(text) {
                return Some(parsed.with_timezone(&Utc));
            }
            parse_text_reset_time(text, now)
        }
        _ => None,
    }
}

fn error_message(error: &Value) -> String {
    if let Some(message) = error["message"]
        .as_str()
        .filter(|text| !text.trim().is_empty())
    {
        return message.to_string();
    }
    if let Some(body) = error["response"]["body"]
        .as_str()
        .filter(|text| !text.trim().is_empty())
    {
        return body.to_string();
    }
    error.as_str().map(str::to_string).unwrap_or_default()
}

fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut truncated: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    truncated.push('…');
    truncated
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_429_with_retry_after_becomes_a_limit_with_a_clock() {
        let now = Utc::now();
        let error = json!({
            "type": "provider",
            "message": "provider returned an error",
            "status": 429,
            "retryAfterMs": 90_000
        });
        let signal = detect_limit(&error, now).expect("limit");
        assert_eq!(signal.reset_at, Some(now + chrono::Duration::seconds(90)));
    }

    #[test]
    fn prose_rate_limits_are_detected_without_a_status() {
        let now = Utc::now();
        let error = json!({
            "type": "provider",
            "message": "Rate limit exceeded. Please try again later."
        });
        let signal = detect_limit(&error, now).expect("limit");
        assert_eq!(signal.reset_at, None);
        assert!(signal.message.contains("Rate limit"));
    }

    #[test]
    fn a_structured_body_supplies_the_retry_after() {
        let now = Utc::now();
        let error = json!({
            "type": "provider",
            "message": "too many requests",
            "status": 429,
            "response": { "body": "{\"retry_after\":120}" }
        });
        let signal = detect_limit(&error, now).expect("limit");
        assert_eq!(signal.reset_at, Some(now + chrono::Duration::seconds(120)));
    }

    /// A wait in milliseconds is not read as seconds: 90000 ms is 90 s, not
    /// 25 hours.
    #[test]
    fn a_body_wait_in_milliseconds_is_read_as_milliseconds() {
        let now = Utc::now();
        for body in [
            json!({ "retry_after_ms": 90_000 }),
            json!({ "retryAfterMs": "90000" }),
            json!({ "error": { "retry_after_ms": 90_000 } }),
        ] {
            let error = json!({
                "type": "provider.rate-limit",
                "message": "slow down",
                "response": { "body": body.to_string() }
            });
            let signal = detect_limit(&error, now).expect("limit");
            assert_eq!(
                signal.reset_at,
                Some(now + chrono::Duration::seconds(90)),
                "{body}"
            );
        }
    }

    #[test]
    fn a_nested_reset_clock_is_read_from_the_body() {
        let error = json!({
            "type": "provider.quota",
            "message": "The usage limit has been reached",
            "status": 429,
            "response": { "body": "{\"error\":{\"type\":\"usage_limit_reached\",\"resets_at\":1794805200}}" }
        });
        let signal = detect_limit(&error, Utc::now()).expect("limit");
        assert_eq!(
            signal.reset_at.map(|at| at.timestamp()),
            Some(1_794_805_200)
        );
    }

    #[test]
    fn ordinary_errors_are_not_limits() {
        for error in [
            json!({ "type": "provider", "message": "model not found", "status": 404 }),
            // An empty balance never resets.
            json!({ "type": "provider.quota", "message": "Insufficient balance: quota exceeded", "status": 402 }),
            // A gateway that answers an overload with 429.
            json!({
                "type": "provider.rate-limit", "message": "overloaded", "status": 429,
                "response": { "body": "{\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\"}}" }
            }),
            json!({
                "type": "provider.rate-limit", "message": "busy", "status": 429,
                "response": { "body": "{\"error\":{\"code\":\"server_is_overloaded\"}}" }
            }),
            json!({ "type": "provider", "message": "bad token at offset 4290" }),
            json!({ "type": "provider", "message": "could not read the quota file" }),
        ] {
            assert_eq!(detect_limit(&error, Utc::now()), None, "{error}");
        }
    }

    #[test]
    fn a_fault_code_beside_a_limit_is_still_a_limit() {
        let error = json!({
            "type": "provider.rate-limit", "message": "slow down", "status": 429,
            "response": { "body": "{\"error\":{\"type\":\"server_error\",\"code\":\"rate_limit_exceeded\"}}" }
        });
        assert!(detect_limit(&error, Utc::now()).is_some());
    }

    #[test]
    fn event_clocks_accept_epoch_milliseconds() {
        let value = json!(1_794_549_886_137_i64);
        let parsed = event_clock(&value).expect("clock");
        assert_eq!(parsed.timestamp_millis(), 1_794_549_886_137);
    }
}
