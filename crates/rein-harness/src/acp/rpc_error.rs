//! What rein reads from an agent's JSON-RPC error beside its message.
//!
//! `data` is the agent's own and can hold a whole request, a configuration or
//! a credential, so it is never shown as it is. Only a plain-text reason is
//! taken from it, cut short and with secrets removed, and only the typed quota
//! code means a usage limit: rein never guesses one from the text.

use chrono::{DateTime, Utc};
use serde_json::Value;

use super::AcpError;
use crate::LimitSignal;

/// "Authentication required".
pub(super) const AUTH_REQUIRED: i64 = -32_000;
/// "Quota exceeded", from ACP's unstable schema.
const QUOTA_EXCEEDED: i64 = -32_003;
/// How many lines of a reason are shown. Each is cut short as well.
const REASON_LINES: usize = 2;

/// Whether `code` is ACP's typed quota refusal.
pub(super) fn is_quota(code: i64) -> bool {
    code == QUOTA_EXCEEDED
}

/// The reason in `data`, when it is plain text that `message` does not already
/// say. `hide` takes out the values rein knows to be secret.
pub(super) fn reason(
    message: &str,
    data: Option<&Value>,
    hide: impl Fn(&str) -> String,
) -> Option<String> {
    let data = data?;
    let text = data
        .as_str()
        .or_else(|| data.get("details").and_then(Value::as_str))?
        .trim();
    if text.is_empty() || is_payload(text) || message.contains(text) {
        return None;
    }
    // The whole text at once: a credential can span lines.
    let text = hide(text);
    let mut lines = Vec::new();
    for line in text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(REASON_LINES)
    {
        if is_payload(line) {
            break;
        }
        // Prose can lead into an object, which is as private as a bare one.
        let prose = line.split('{').next().unwrap_or_default();
        let (shown, cut) = without_secrets(prose);
        lines.push(shown);
        // What was cut can go on in the next line.
        if cut || prose.len() < line.len() {
            break;
        }
    }
    crate::models::stderr_summary(&lines.join("\n")).filter(|reason| !message.contains(reason))
}

/// Whether `text` is a serialized object, a list or a page, not a reason.
fn is_payload(text: &str) -> bool {
    text.starts_with(['{', '<']) || (text.starts_with('[') && !text.starts_with("[redacted]"))
}

/// Takes out what a reason can quote and the shared redaction does not cover:
/// the sign-in and query of an address, and all that follows a secret's name,
/// since a value can hold spaces. Also says whether the line was cut there.
fn without_secrets(line: &str) -> (String, bool) {
    let line = rein_forge::redact(line)
        .split_whitespace()
        .map(plain_address)
        .collect::<Vec<_>>()
        .join(" ");
    match secret_start(&line) {
        Some(at) => (format!("{}[redacted]", &line[..at]), true),
        None => (line, false),
    }
}

/// Where the first named secret's value starts: after `name:`, `name =`,
/// `"name":` or `Bearer`, wherever in a word the name is.
fn secret_start(line: &str) -> Option<usize> {
    const SCHEME: &str = "bearer ";
    let named = line
        .match_indices([':', '='])
        .find(|(at, _)| {
            let name = line[..*at]
                .trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`'))
                .rsplit(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '-')))
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase();
            // `Unauthorized: sign in again` and `max_tokens: 8192` are reasons.
            let reason = name.starts_with("unauth")
                || (name.ends_with("tokens") && starts_with_a_count(&line[at + 1..]));
            names_a_secret(&name) && !reason
        })
        .map(|(at, _)| at + 1);
    let scheme = line
        .to_ascii_lowercase()
        .find(SCHEME)
        .map(|at| at + SCHEME.len());
    named.into_iter().chain(scheme).min()
}

fn starts_with_a_count(value: &str) -> bool {
    value
        .split_whitespace()
        .next()
        .map(|word| word.trim_end_matches([',', '.', ';', ')']))
        .is_some_and(|word| {
            (1..10).contains(&word.len()) && word.bytes().all(|byte| byte.is_ascii_digit())
        })
}

/// Whether a variable or field with this name holds a credential.
pub(super) fn names_a_secret(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [
        "key",
        "token",
        "secret",
        "password",
        "passwd",
        "credential",
        "auth",
        "cookie",
    ]
    .iter()
    .any(|secret| name.contains(secret))
}

/// An address without its user info, query and fragment.
fn plain_address(word: &str) -> String {
    let Some((scheme, rest)) = word.split_once("://") else {
        return word.to_owned();
    };
    let host_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let rest = match rest[..host_end].rfind('@') {
        Some(at) => &rest[at + 1..],
        None => rest,
    };
    let rest = rest.split(['?', '#']).next().unwrap_or_default();
    format!("{scheme}://{rest}")
}

/// The reason as it follows the message, for [`AcpError`]'s own text.
pub(super) fn after_message(reason: &Option<String>) -> String {
    reason
        .as_deref()
        .map(|reason| format!(": {reason}"))
        .unwrap_or_default()
}

/// The usage limit an agent reported with ACP's typed code.
///
/// The reset is taken only when it is a full date and time with an offset that
/// is still ahead. Without one the limit is real, but nothing resumes by
/// itself.
pub(super) fn quota_limit(error: &AcpError) -> Option<LimitSignal> {
    let AcpError::Rpc { code, data, .. } = error else {
        return None;
    };
    if !is_quota(*code) {
        return None;
    }
    let reset_at = data
        .as_ref()
        .and_then(|data| data.get("resetsAt"))
        .and_then(Value::as_str)
        .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
        .map(|reset| reset.with_timezone(&Utc))
        .filter(|reset| *reset > Utc::now());
    Some(LimitSignal {
        reset_at,
        message: error.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn shown(message: &str, data: Value) -> Option<String> {
        reason(message, Some(&data), str::to_owned)
    }

    fn rpc(code: i64, data: Option<Value>) -> AcpError {
        AcpError::Rpc {
            code,
            message: "Quota reached".into(),
            reason: None,
            data,
        }
    }

    #[test]
    fn a_plain_reason_is_shown_once() {
        assert_eq!(
            shown("Internal error", json!({"details": "Model is offline"})).as_deref(),
            Some("Model is offline")
        );
        assert_eq!(
            shown("Internal error", json!("Model is offline")).as_deref(),
            Some("Model is offline")
        );
        assert_eq!(
            shown(
                "Internal error: Model is offline",
                json!("Model is offline")
            ),
            None
        );
        assert_eq!(reason("Internal error", None, str::to_owned), None);
    }

    #[test]
    fn the_rest_of_the_data_is_never_shown() {
        for data in [
            json!({"config": {"home": "/private"}, "stack": "at main"}),
            json!({"details": {"env": "private"}}),
            json!({"details": "{\"env\": \"private\"}"}),
            json!("<html>private</html>"),
            json!(["private"]),
            json!(7),
            json!("  "),
            json!("{\"env\": \"private\"}\nprivate"),
        ] {
            assert_eq!(shown("Internal error", data.clone()), None, "{data}");
        }
    }

    #[test]
    fn a_payload_after_the_reason_is_left_out() {
        for text in [
            "Request failed: {\"env\": \"private\"}",
            "Request failed:\n{\"env\": \"private\"}",
            "Request failed: {\nprivate",
        ] {
            assert_eq!(
                shown("Internal error", json!(text)).as_deref(),
                Some("Request failed:"),
                "{text}"
            );
        }
    }

    #[test]
    fn a_reason_that_only_sounds_secret_is_kept() {
        for text in [
            "Unauthorized: sign in again",
            "max_tokens: 8192 is over the limit of 4096",
        ] {
            assert_eq!(shown("Internal error", json!(text)).as_deref(), Some(text));
        }
    }

    #[test]
    fn a_reason_is_short_and_holds_no_secret() {
        let long = format!("{}\nsecond\nthird", "word ".repeat(400));
        let text = shown("Internal error", json!(long)).expect("a reason");
        assert!(text.chars().count() < 450, "{}", text.len());
        assert!(!text.contains("third"));

        for (line, secret) in [
            ("apiKey: hunter2 was refused", "hunter2"),
            ("sent \"password\": \"hunter2\"", "hunter2"),
            ("Authorization: Bearer hunter2", "hunter2"),
            ("GET https://me:hunter2@host/a failed", "hunter2"),
            ("GET https://host/a?sig=hunter2 failed", "hunter2"),
            ("GET https://host?to=me@hunter2 failed", "hunter2"),
            ("Authorization:Bearer hunter2", "hunter2"),
            ("Authorization: \"Bearer hunter2\"", "hunter2"),
            ("Authorization: Token hunter2", "hunter2"),
            ("sent \"Bearer hunter2\"", "hunter2"),
            ("api_key = hunter2", "hunter2"),
            ("password: \"my hunter2\"", "hunter2"),
            ("password:\nhunter2", "hunter2"),
            ("sent model=x,token=hunter2", "hunter2"),
            ("GET /v1/a?x=1&token=hunter2 failed", "hunter2"),
            ("refused glpat-hunter2hunter2", "hunter2"),
        ] {
            let text = shown("Internal error", json!(line)).expect("a reason");
            assert!(!text.contains(secret), "{text}");
        }
        let hidden = reason("Internal error", Some(&json!("used hunter2")), |text| {
            text.replace("hunter2", "[redacted]")
        });
        assert_eq!(hidden.as_deref(), Some("used [redacted]"));
        let hidden = reason("Internal error", Some(&json!("used hunter\ntwo")), |text| {
            text.replace("hunter\ntwo", "[redacted]")
        });
        assert_eq!(hidden.as_deref(), Some("used [redacted]"));
    }

    #[test]
    fn only_the_typed_code_is_a_limit() {
        let reset = json!({"resetsAt": "2999-01-01T00:00:00Z"});
        assert!(quota_limit(&rpc(-32_603, Some(reset))).is_none());
        let limit = quota_limit(&rpc(
            -32_003,
            Some(json!({"resetsAt": "2999-01-01T02:00:00+02:00"})),
        ))
        .expect("a limit");
        assert_eq!(
            limit.reset_at.map(|reset| reset.to_rfc3339()).as_deref(),
            Some("2999-01-01T00:00:00+00:00")
        );
    }

    #[test]
    fn a_reset_that_cannot_be_trusted_is_left_out() {
        for data in [
            None,
            Some(json!({"resetsAt": "2999-01-01T00:00:00"})),
            Some(json!({"resetsAt": "2999-02-30T00:00:00Z"})),
            Some(json!({"resetsAt": "2001-01-01T00:00:00Z"})),
            Some(json!({"resetsAt": 32_472_144_000_i64})),
            Some(json!({"resetsAt": "tomorrow"})),
        ] {
            let limit = quota_limit(&rpc(-32_003, data.clone())).expect("a limit");
            assert_eq!(limit.reset_at, None, "{data:?}");
        }
    }
}
