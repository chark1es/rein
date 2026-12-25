//! Tolerant parsing of Codex rate-limit notifications and error messages.
//!
//! Codex reports capacity in two places. `account/rateLimits/updated` carries
//! structured windows with `resetsAt` as Unix epoch seconds, and a failed turn
//! carries a free-form `error.message` that may mention a reset in prose. The
//! structured value is authoritative, but real servers have shipped the same
//! field as a number, a numeric string and an RFC 3339 string, so the parser
//! accepts all three and falls back to the prose parser for wallet-clock text.

use chrono::{DateTime, TimeZone, Utc};
use serde_json::Value;

use crate::{LimitSignal, parse_reset_time as parse_text_reset_time};

pub(super) fn has_word(text: &str, word: &str) -> bool {
    text.split(|c: char| !c.is_alphanumeric() && c != '_')
        .any(|part| part == word)
}

/// A terminal provider error can identify quota exhaustion even if the
/// message says only that retries ran out. A number in prose cannot.
pub(super) fn detect_limit(text: &str, info: &Value, now: DateTime<Utc>) -> Option<LimitSignal> {
    // Unknown codes still need evidence in the provider's message.
    let structured = info == "usageLimitExceeded"
        || info["responseTooManyFailedAttempts"]["httpStatusCode"] == 429;
    let lower = text.to_ascii_lowercase();
    let too_many = lower.contains("too many requests") && has_word(&lower, "429");
    // The shared prose parser treats any 429 substring as a hard stop.
    // Still recognize explicit quota wording, and parse dates from the original.
    if !structured && !too_many && crate::detect_limit(&lower.replace("429", " "), now).is_none() {
        return None;
    }
    Some(LimitSignal {
        reset_at: parse_text_reset_time(text, now),
        message: truncate(text.trim(), 240),
    })
}

/// Extracts a reset time from a Codex `resetsAt` value.
///
/// Accepted shapes, in order: epoch seconds or milliseconds as a JSON number,
/// the same as a string, an RFC 3339 timestamp, and any prose the shared parser
/// understands (`resets at 3pm`, `resets in 2h`, ...).
pub fn parse_reset_time(value: &Value, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    match value {
        Value::Number(number) => {
            let epoch = number
                .as_i64()
                .or_else(|| number.as_f64().map(|value| value as i64))?;
            epoch_to_utc(epoch)
        }
        Value::String(text) => {
            let text = text.trim();
            if text.is_empty() {
                return None;
            }
            if let Ok(epoch) = text.parse::<i64>() {
                return epoch_to_utc(epoch);
            }
            if let Ok(parsed) = DateTime::parse_from_rfc3339(text) {
                return Some(parsed.with_timezone(&Utc));
            }
            parse_text_reset_time(text, now)
        }
        _ => None,
    }
}

/// A limit a snapshot said was reached, until one says that it no longer is.
#[derive(Debug)]
pub(super) struct Reached {
    /// The snapshot's `limitId`; an account can have several limits.
    pub limit: Value,
    pub reset_at: Option<DateTime<Utc>>,
}

/// Whether a snapshot that hit no limit shows room in a window. One without
/// any window says nothing.
pub(super) fn rate_limit_free(params: &Value) -> bool {
    ["primary", "secondary"]
        .iter()
        .any(|key| params["rateLimits"][*key]["usedPercent"].is_number())
}

/// Returns the reset time when a rate-limit snapshot says the account is out.
///
/// `None` means the snapshot is an ordinary utilisation update and must not
/// pause the thread. `Some(None)` means the account is out but the server did
/// not publish a reset clock, which the daemon represents as a limit without
/// auto-resume (ADR-004).
pub fn rate_limit_hit(params: &Value, now: DateTime<Utc>) -> Option<Option<DateTime<Utc>>> {
    let limits = &params["rateLimits"];
    let reached = limits["rateLimitReachedType"].as_str().is_some()
        || limits["spendControlReached"].as_bool() == Some(true)
        || window_used_percent(&limits["primary"]) >= 100
        || window_used_percent(&limits["secondary"]) >= 100;

    if !reached {
        return None;
    }

    let reset = ["primary", "secondary"]
        .iter()
        .find_map(|key| {
            let window = &limits[*key];
            if window_used_percent(window) >= 100 {
                parse_reset_time(&window["resetsAt"], now)
            } else {
                None
            }
        })
        .or_else(|| parse_reset_time(&limits["primary"]["resetsAt"], now))
        .or_else(|| parse_reset_time(&limits["secondary"]["resetsAt"], now));

    Some(reset)
}

fn window_used_percent(window: &Value) -> u64 {
    window["usedPercent"]
        .as_u64()
        .or_else(|| window["usedPercent"].as_f64().map(|value| value as u64))
        .unwrap_or(0)
}

fn epoch_to_utc(epoch: i64) -> Option<DateTime<Utc>> {
    if epoch.abs() > 100_000_000_000 {
        Utc.timestamp_millis_opt(epoch).single()
    } else {
        Utc.timestamp_opt(epoch, 0).single()
    }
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
    use super::*;
    use serde_json::json;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 12, 12, 0, 0).unwrap()
    }

    #[test]
    fn parses_epoch_seconds_and_milliseconds() {
        assert_eq!(
            parse_reset_time(&json!(1_794_805_200), now())
                .expect("seconds")
                .timestamp(),
            1_794_805_200
        );
        assert_eq!(
            parse_reset_time(&json!(1_794_805_200_000i64), now())
                .expect("millis")
                .timestamp_millis(),
            1_794_805_200_000
        );
    }

    #[test]
    fn parses_numeric_and_iso_strings() {
        assert_eq!(
            parse_reset_time(&json!("1794805200"), now())
                .expect("numeric string")
                .timestamp(),
            1_794_805_200
        );
        assert_eq!(
            parse_reset_time(&json!("2026-11-13T15:00:00Z"), now())
                .expect("iso")
                .timestamp(),
            1_794_582_000
        );
    }

    #[test]
    fn falls_back_to_prose_reset_times() {
        use chrono::Local;

        let reset = parse_reset_time(&json!("resets at 2026-11-13 15:00"), now()).expect("prose");
        let expected = Local
            .with_ymd_and_hms(2026, 11, 13, 15, 0, 0)
            .single()
            .expect("local time")
            .with_timezone(&Utc);
        assert_eq!(reset, expected);
    }

    #[test]
    fn only_reports_a_limit_when_the_account_is_out() {
        let ordinary = json!({
            "rateLimits": {
                "primary": {"usedPercent": 20, "resetsAt": 1_794_805_200},
                "secondary": {"usedPercent": 38, "resetsAt": 1_795_071_423},
                "rateLimitReachedType": null,
                "spendControlReached": null
            }
        });
        assert_eq!(rate_limit_hit(&ordinary, now()), None);

        let exhausted = json!({
            "rateLimits": {
                "primary": {"usedPercent": 100, "resetsAt": 1_794_805_200},
                "secondary": null,
                "rateLimitReachedType": null,
                "spendControlReached": null
            }
        });
        assert_eq!(
            rate_limit_hit(&exhausted, now())
                .expect("limit")
                .map(|at| at.timestamp()),
            Some(1_794_805_200)
        );
    }

    #[test]
    fn recognizes_429_transport_errors() {
        let signal = detect_limit("stream error: 429 Too Many Requests", &Value::Null, now())
            .expect("limit");
        assert!(signal.reset_at.is_none());
    }
}
