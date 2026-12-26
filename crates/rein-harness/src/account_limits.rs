//! How much is left on the account a harness CLI is signed in to (ADR-064).
//!
//! Each CLI answers in its own dialect, without a prompt and at no cost:
//!
//! - Codex's `app-server` answers `account/read` (who is signed in, and
//!   whether it is a ChatGPT plan or an API key) and `account/rateLimits/read`
//!   (the plan's windows, extra per-model limits and reset credits);
//! - Claude Code answers the SDK `initialize` control request with the
//!   signed-in `account`, and `get_usage` with the plan's `rate_limits`, or
//!   `rate_limits_available: false` when the account has none (an API key, a
//!   cloud provider or a gateway).
//!
//! The probes reuse the model probes' children ([`crate::models`]): their own
//! process group, a hard deadline, and a kill when they finish. They run with
//! the daemon's own environment, never a session's proxy overrides, so they
//! read the account the CLI itself is signed in to.
//!
//! What a probe reports is shown to every viewer, logged, and shared with
//! other machines through rein-connect, so its errors and details are fixed
//! words chosen here. Nothing the CLI wrote (an error message, stderr, a
//! provider reply, a path) is ever copied into them; stderr is only read to
//! spot a rejected flag.

use std::path::PathBuf;

use chrono::{DateTime, Utc};
use rein_protocol::{
    AccountLimit, AccountLimitDetailCode, AccountLimitState, HarnessKind, LimitWindow,
    LimitWindowKind,
};
use serde_json::{Value, json};

use crate::HarnessError;
use crate::managed_program::HarnessProgram;
use crate::models::{
    CLAUDE_PROBE_ARGS, CLAUDE_SAFE_MODE, PROBE_TIMEOUT, ProbeChild, codex_result,
    drop_rejected_flag, protocol, transport,
};

pub mod antigravity;
pub mod identity;
pub mod opencode_go;

/// The daemon user's home folder (`$HOME`, else `%USERPROFILE%`).
pub(crate) fn process_home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
}

const FIVE_HOURS: u32 = 5 * 60;
const ONE_DAY: u32 = 24 * 60;
const ONE_WEEK: u32 = 7 * ONE_DAY;
const ONE_MONTH: u32 = 30 * ONE_DAY;

/// The `limitId` of Codex's main allowance.
const CODEX_MAIN_LIMIT: &str = "codex";

/// The CLI could not be started. Neither its path nor the OS error is kept.
fn not_started(harness: HarnessKind) -> HarnessError {
    HarnessError::Spawn {
        harness,
        message: "the CLI could not be started".into(),
    }
}

/// A write to the CLI failed.
fn not_written(harness: HarnessKind) -> HarnessError {
    transport(harness, "could not write to the CLI")
}

/// One Codex JSON-RPC answer, its failure reduced to fixed words: the CLI's
/// own error message can quote a provider reply.
async fn codex_step(
    lines: &mut tokio::io::Lines<tokio::io::BufReader<tokio::process::ChildStdout>>,
    id: u64,
    what: &str,
) -> Result<Value, HarnessError> {
    let harness = HarnessKind::Codex;
    codex_result(harness, lines, id)
        .await
        .map_err(|error| match error {
            HarnessError::Protocol { .. } => protocol(harness, format!("the CLI refused {what}")),
            _ => transport(harness, format!("the CLI stopped answering {what}")),
        })
}

/// Runs `probe` under [`PROBE_TIMEOUT`].
async fn with_deadline<F>(harness: HarnessKind, probe: F) -> Result<AccountLimit, HarnessError>
where
    F: std::future::Future<Output = Result<AccountLimit, HarnessError>>,
{
    match tokio::time::timeout(PROBE_TIMEOUT, probe).await {
        Ok(result) => result,
        Err(_) => Err(transport(
            harness,
            format!(
                "the CLI did not report its limits within {}s",
                PROBE_TIMEOUT.as_secs()
            ),
        )),
    }
}

// ---------------------------------------------------------------------------
// Codex
// ---------------------------------------------------------------------------

/// Reads the signed-in Codex account's limits through `app-server`.
pub(crate) async fn probe_codex_limits(
    program: impl Into<HarnessProgram>,
    scrubbed: &[&str],
) -> Result<AccountLimit, HarnessError> {
    let harness = HarnessKind::Codex;
    let program: HarnessProgram = program.into();
    with_deadline(harness, async {
        let mut child = ProbeChild::spawn(&program, &["app-server"], scrubbed, &[])
            .map_err(|_| not_started(harness))?;
        codex_exchange(&mut child).await
    })
    .await
}

async fn codex_exchange(child: &mut ProbeChild) -> Result<AccountLimit, HarnessError> {
    let harness = HarnessKind::Codex;
    let mut lines = child
        .take_stdout()
        .ok_or_else(|| transport(harness, "the CLI has no stdout"))?;
    let write_error = |_: std::io::Error| not_written(harness);
    child
        .write_line(&json!({
            "method": "initialize",
            "id": 0,
            "params": {"clientInfo": {"name": "rein", "version": env!("CARGO_PKG_VERSION")}},
        }))
        .await
        .map_err(write_error)?;
    codex_step(&mut lines, 0, "to start").await?;
    child
        .write_line(&json!({"method": "initialized"}))
        .await
        .map_err(write_error)?;
    child
        .write_line(&json!({"method": "account/read", "id": 1, "params": {}}))
        .await
        .map_err(write_error)?;
    let account = codex_step(&mut lines, 1, "the account read").await?;
    if !codex_has_plan(&account) {
        return Ok(codex_limits(&account, None, Utc::now()));
    }
    child
        .write_line(&json!({"method": "account/rateLimits/read", "id": 2}))
        .await
        .map_err(write_error)?;
    let limits = codex_step(&mut lines, 2, "the limits read").await;
    Ok(match limits {
        Ok(limits) => codex_limits(&account, Some(&limits), Utc::now()),
        Err(_) => {
            let mut limit = codex_limits(&account, None, Utc::now());
            limit.state = AccountLimitState::Error;
            limit.detail = Some("Codex could not read the plan's limits".into());
            limit
        }
    })
}

/// Whether `account/read` names a ChatGPT sign-in, the only kind with plan
/// limits.
fn codex_has_plan(account: &Value) -> bool {
    account
        .get("account")
        .and_then(|account| text(account, "type"))
        .is_some_and(|kind| kind.eq_ignore_ascii_case("chatgpt"))
}

/// Builds the Codex account from `account/read` and, for a ChatGPT sign-in,
/// `account/rateLimits/read`.
///
/// No account is "signed out"; an API-key account has no plan limits.
/// `rateLimitsByLimitId.codex` (or `rateLimits`) is the main allowance; any
/// other limit id adds windows labelled with its `limitName`.
pub fn codex_limits(account: &Value, limits: Option<&Value>, now: DateTime<Utc>) -> AccountLimit {
    let signed_in = account.get("account").filter(|value| value.is_object());
    let mut limit = AccountLimit {
        id: HarnessKind::Codex.slug().to_owned(),
        provider: "codex".into(),
        harness: Some(HarnessKind::Codex),
        label: signed_in.and_then(|account| text(account, "email")),
        plan: signed_in
            .and_then(|account| text(account, "planType"))
            .map(|plan| title_case(&plan)),
        state: AccountLimitState::Ok,
        checked_at: now,
        ..AccountLimit::default()
    };
    let Some(signed_in) = signed_in else {
        limit.state = AccountLimitState::SignedOut;
        return limit;
    };
    // The ChatGPT account id names the workspace; two workspaces of one
    // email are two allowances.
    let workspace = limits.and_then(|limits| text(limits, "accountId"));
    limit.identity = limit
        .label
        .as_deref()
        .and_then(|email| identity::codex_identity(email, workspace.as_deref()));
    if !codex_has_plan(account) {
        limit.state = AccountLimitState::NoPlanLimits;
        limit.detail = text(signed_in, "type")
            .filter(|kind| is_name(kind))
            .map(|kind| format!("signed in with {kind}"));
        return limit;
    }
    let Some(limits) = limits else {
        return limit;
    };
    let by_id = limits.get("rateLimitsByLimitId").and_then(Value::as_object);
    let main = by_id
        .and_then(|by_id| by_id.get(CODEX_MAIN_LIMIT))
        .or_else(|| limits.get("rateLimits"));
    if let Some(main) = main {
        if limit.plan.is_none() {
            limit.plan = text(main, "planType").map(|plan| title_case(&plan));
        }
        limit.windows = codex_snapshot_windows(main, limit.plan.as_deref(), None, now);
    }
    for (limit_id, snapshot) in by_id.into_iter().flatten() {
        if limit_id == CODEX_MAIN_LIMIT {
            continue;
        }
        let label = text(snapshot, "limitName").unwrap_or_else(|| limit_id.clone());
        let extra = codex_snapshot_windows(snapshot, None, Some((limit_id, &label)), now);
        limit.windows.extend(extra);
    }
    limit.reset_credits = limits
        .get("rateLimitResetCredits")
        .and_then(|credits| credits.get("availableCount"))
        .and_then(Value::as_u64)
        .and_then(|count| u32::try_from(count).ok());
    limit
}

/// The windows of one Codex rate-limit snapshot.
///
/// `primary`/`secondary` are positions; a window without its length is
/// five hours and a week on paid plans, monthly on Free and Go. `scope`
/// names an extra limit (`limitId`, `limitName`) whose window ids it
/// prefixes and whose name it carries.
fn codex_snapshot_windows(
    snapshot: &Value,
    plan: Option<&str>,
    scope: Option<(&str, &str)>,
    now: DateTime<Utc>,
) -> Vec<LimitWindow> {
    let monthly = plan
        .map(str::to_ascii_lowercase)
        .or_else(|| text(snapshot, "planType").map(|plan| plan.to_ascii_lowercase()))
        .is_some_and(|plan| plan == "free" || plan == "go");
    let mut windows = Vec::new();
    for (position, fallback) in [
        ("primary", if monthly { ONE_MONTH } else { FIVE_HOURS }),
        ("secondary", ONE_WEEK),
    ] {
        let Some(window) = snapshot.get(position).filter(|window| window.is_object()) else {
            continue;
        };
        let Some(used) = number(window, "usedPercent") else {
            continue;
        };
        let minutes = number(window, "windowDurationMins")
            .map(|minutes| minutes.round() as u32)
            .filter(|minutes| *minutes > 0)
            .unwrap_or(fallback);
        let base = match minutes {
            FIVE_HOURS => "five_hour",
            ONE_WEEK => "seven_day",
            _ => position,
        };
        windows.push(LimitWindow {
            id: match scope {
                Some((limit_id, _)) => format!("{limit_id}:{base}"),
                None => base.to_owned(),
            },
            kind: kind_for_minutes(minutes),
            label: scope.map(|(_, label)| label.to_owned()),
            used_percent: Some(clamp_percent(used)),
            window_minutes: Some(minutes),
            resets_at: window
                .get("resetsAt")
                .and_then(|value| crate::codex::parse_codex_reset(value, now)),
            ..LimitWindow::default()
        });
    }
    if let Some(individual) = snapshot
        .get("individualLimit")
        .filter(|value| value.is_object())
        && let Some(remaining) = number(individual, "remainingPercent")
    {
        windows.push(LimitWindow {
            id: match scope {
                Some((limit_id, _)) => format!("{limit_id}:individual"),
                None => "individual".into(),
            },
            kind: LimitWindowKind::Monthly,
            label: scope.map(|(_, label)| label.to_owned()),
            used_percent: Some(clamp_percent(100.0 - remaining)),
            resets_at: individual
                .get("resetsAt")
                .and_then(|value| crate::codex::parse_codex_reset(value, now)),
            ..LimitWindow::default()
        });
    }
    windows
}

// ---------------------------------------------------------------------------
// Claude Code
// ---------------------------------------------------------------------------

const CLAUDE_INIT_ID: &str = "rein-limits-init";
const CLAUDE_USAGE_ID: &str = "rein-limits-usage";

/// Reads the signed-in Claude Code account's limits through the SDK
/// control protocol: `initialize`, then `get_usage`. Nothing is prompted.
///
/// Like the model probe, a CLI too old for an optional flag is retried
/// without it; any other early exit is reported.
pub(crate) async fn probe_claude_limits(
    program: impl Into<HarnessProgram>,
    scrubbed: &[&str],
) -> Result<AccountLimit, HarnessError> {
    let harness = HarnessKind::ClaudeCode;
    let program: HarnessProgram = program.into();
    with_deadline(harness, async {
        let mut args: Vec<&str> = CLAUDE_PROBE_ARGS.to_vec();
        args.push(CLAUDE_SAFE_MODE);
        loop {
            let mut child = ProbeChild::spawn(
                &program,
                &args,
                scrubbed,
                &[("CLAUDE_CODE_ENTRYPOINT", "rein")],
            )
            .map_err(|_| not_started(harness))?;
            match claude_exchange(&mut child).await {
                Ok(limit) => return Ok(limit),
                Err(Some(error)) => return Err(error),
                Err(None) => {
                    // stderr only tells a rejected flag apart; it is never kept.
                    let stderr = child.stderr().await;
                    if !drop_rejected_flag(&mut args, &stderr) {
                        return Err(transport(
                            harness,
                            "the CLI exited before it reported its limits",
                        ));
                    }
                }
            }
        }
    })
    .await
}

/// Sends both control requests and reads their replies. `Err(None)` is an
/// early exit.
async fn claude_exchange(child: &mut ProbeChild) -> Result<AccountLimit, Option<HarnessError>> {
    let harness = HarnessKind::ClaudeCode;
    let mut lines = child
        .take_stdout()
        .ok_or_else(|| Some(transport(harness, "the CLI has no stdout")))?;
    let mut written = child
        .write_line(&json!({
            "type": "control_request",
            "request_id": CLAUDE_INIT_ID,
            "request": {"subtype": "initialize"},
        }))
        .await;
    if written.is_ok() {
        // `skip_behaviors` skips the local transcript scan behind
        // `behaviors`, which can take longer than the deadline.
        written = child
            .write_line(&json!({
                "type": "control_request",
                "request_id": CLAUDE_USAGE_ID,
                "request": {"subtype": "get_usage", "skip_behaviors": true},
            }))
            .await;
    }
    let mut init: Option<Value> = None;
    loop {
        let line = lines
            .next_line()
            .await
            .map_err(|_| Some(transport(harness, "could not read the CLI")))?;
        let Some(line) = line else {
            return Err(None);
        };
        if written.is_err() {
            return Err(Some(not_written(harness)));
        }
        let Ok(value) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        match control_reply(&value) {
            Some((CLAUDE_INIT_ID, reply)) => {
                init = Some(reply.map_err(|_| {
                    Some(protocol(harness, "the CLI refused the initialize request"))
                })?);
            }
            Some((CLAUDE_USAGE_ID, reply)) => {
                let init = init.take().unwrap_or(Value::Null);
                return Ok(match reply {
                    Ok(usage) => claude_limits(&init, &usage, Utc::now()),
                    Err(message) => {
                        let mut limit = claude_limits(&init, &Value::Null, Utc::now());
                        limit.state = AccountLimitState::Error;
                        limit.detail = Some(claude_usage_failure(&message).into());
                        if claude_too_old(&message) {
                            // Only an upgrade fixes it: never retried.
                            limit.detail_code = Some(AccountLimitDetailCode::CliTooOld);
                        }
                        limit
                    }
                });
            }
            _ => {}
        }
    }
}

/// Fixed words for a refused `get_usage`: a CLI that predates it names the
/// subtype as unknown; anything else may quote a provider reply, so it is
/// never shown.
fn claude_usage_failure(message: &str) -> &'static str {
    if claude_too_old(message) {
        "this Claude Code is too old to report its limits"
    } else {
        "Claude Code could not read the plan's usage"
    }
}

/// Whether a refused `get_usage` names the subtype as unknown: the CLI
/// predates it.
fn claude_too_old(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    message.contains("unknown") && message.contains("subtype")
}

/// Whether `text` is a short identifier (`apiKey`, `ANTHROPIC_API_KEY`,
/// `bedrock`), the only CLI-reported words a detail line repeats.
fn is_name(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 40
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

/// The request id and payload (or error) of a control response.
fn control_reply(value: &Value) -> Option<(&str, Result<Value, String>)> {
    if value.get("type").and_then(Value::as_str) != Some("control_response") {
        return None;
    }
    let response = value.get("response")?;
    let id = response.get("request_id").and_then(Value::as_str)?;
    let id = [CLAUDE_INIT_ID, CLAUDE_USAGE_ID]
        .into_iter()
        .find(|known| *known == id)?;
    if response.get("subtype").and_then(Value::as_str) == Some("error") {
        let message = response
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("the control request failed");
        return Some((id, Err(message.to_owned())));
    }
    Some((
        id,
        Ok(response.get("response").cloned().unwrap_or(Value::Null)),
    ))
}

/// Builds the Claude Code account from the `initialize` and `get_usage`
/// replies.
///
/// `rate_limits_available: false` means the account has no plan limits (an
/// API key, Bedrock or Vertex, a gateway token), unless `initialize` names no
/// credential at all, which is a signed-out CLI. Utilizations are 0-100.
pub fn claude_limits(init: &Value, usage: &Value, now: DateTime<Utc>) -> AccountLimit {
    let account = init.get("account").filter(|value| value.is_object());
    let plan = text(usage, "subscription_type")
        .or_else(|| account.and_then(|account| text(account, "subscriptionType")));
    let mut limit = AccountLimit {
        id: HarnessKind::ClaudeCode.slug().to_owned(),
        provider: "claude".into(),
        harness: Some(HarnessKind::ClaudeCode),
        label: account.and_then(|account| text(account, "email")),
        plan: plan.map(|plan| title_case(&plan)),
        state: AccountLimitState::Ok,
        checked_at: now,
        ..AccountLimit::default()
    };
    limit.identity = limit
        .label
        .as_deref()
        .and_then(|email| identity::email_identity("claude", email));
    if usage.is_null() {
        return limit;
    }
    let available = usage.get("rate_limits_available").and_then(Value::as_bool) == Some(true);
    let rate_limits = usage.get("rate_limits").filter(|value| value.is_object());
    let Some(rate_limits) = rate_limits.filter(|_| available) else {
        if available {
            limit.state = AccountLimitState::Error;
            limit.detail = Some("Claude Code reported limits but sent none".into());
        } else if claude_signed_out(account) {
            limit.state = AccountLimitState::SignedOut;
        } else {
            limit.state = AccountLimitState::NoPlanLimits;
            limit.detail = account.and_then(claude_billing);
        }
        return limit;
    };
    for (id, kind, minutes) in [
        ("five_hour", LimitWindowKind::Session, FIVE_HOURS),
        ("seven_day", LimitWindowKind::Weekly, ONE_WEEK),
    ] {
        if let Some(window) = rate_limits.get(id)
            && let Some(used) = number(window, "utilization")
        {
            limit.windows.push(LimitWindow {
                id: id.into(),
                kind,
                used_percent: Some(clamp_percent(used)),
                window_minutes: Some(minutes),
                resets_at: window.get("resets_at").and_then(timestamp),
                ..LimitWindow::default()
            });
        }
    }
    for scoped in rate_limits
        .get("model_scoped")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let (Some(name), Some(used)) =
            (text(scoped, "display_name"), number(scoped, "utilization"))
        else {
            continue;
        };
        let id = format!("seven_day:{}", slug(&name));
        if limit.windows.iter().any(|window| window.id == id) {
            continue;
        }
        limit.windows.push(LimitWindow {
            id,
            kind: LimitWindowKind::Weekly,
            label: Some(name),
            used_percent: Some(clamp_percent(used)),
            window_minutes: Some(ONE_WEEK),
            resets_at: scoped.get("resets_at").and_then(timestamp),
            ..LimitWindow::default()
        });
    }
    if let Some(spend) = claude_spend(rate_limits) {
        limit.windows.push(spend);
    }
    limit
}

/// Whether `initialize` names no credential at all.
fn claude_signed_out(account: Option<&Value>) -> bool {
    let Some(account) = account else {
        return true;
    };
    ["email", "subscriptionType", "tokenSource", "apiKeySource"]
        .iter()
        .all(|key| text(account, key).is_none_or(|value| value.eq_ignore_ascii_case("none")))
        && text(account, "apiProvider")
            .is_none_or(|provider| provider.eq_ignore_ascii_case("firstParty"))
}

/// How a Claude Code account without plan limits is billed, for the detail
/// line: a cloud provider, an API key or a token.
fn claude_billing(account: &Value) -> Option<String> {
    if let Some(provider) = text(account, "apiProvider")
        .filter(|provider| !provider.eq_ignore_ascii_case("firstParty") && is_name(provider))
    {
        return Some(format!("billed through {provider}"));
    }
    text(account, "apiKeySource")
        .filter(|source| !source.eq_ignore_ascii_case("none"))
        .or_else(|| {
            text(account, "tokenSource").filter(|source| !source.eq_ignore_ascii_case("none"))
        })
        .filter(|source| is_name(source))
        .map(|source| format!("signed in with {source}"))
}

/// The monthly spend window: the spend budget when its currency and scale
/// match, else extra usage when it is on. Only the percentage is reported.
fn claude_spend(rate_limits: &Value) -> Option<LimitWindow> {
    let budget = rate_limits.get("spend").and_then(|spend| {
        if spend.get("enabled").and_then(Value::as_bool) != Some(true) {
            return None;
        }
        let used = spend.get("used")?;
        let limit = spend.get("limit")?;
        let same_unit = text(used, "currency").is_some()
            && text(used, "currency") == text(limit, "currency")
            && used.get("exponent") == limit.get("exponent");
        let (used, limit) = (
            number(used, "amount_minor")?,
            number(limit, "amount_minor")?,
        );
        (same_unit && limit > 0.0).then(|| used / limit * 100.0)
    });
    let extra = || {
        let extra = rate_limits.get("extra_usage")?;
        if extra.get("is_enabled").and_then(Value::as_bool) != Some(true) {
            return None;
        }
        match (
            number(extra, "used_credits"),
            number(extra, "monthly_limit"),
        ) {
            (Some(used), Some(limit)) if limit > 0.0 => Some(used / limit * 100.0),
            _ => number(extra, "utilization"),
        }
    };
    let used = budget.or_else(extra)?;
    Some(LimitWindow {
        id: "extra_usage".into(),
        kind: LimitWindowKind::Monthly,
        used_percent: Some(clamp_percent(used)),
        ..LimitWindow::default()
    })
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn kind_for_minutes(minutes: u32) -> LimitWindowKind {
    if minutes >= 28 * ONE_DAY {
        LimitWindowKind::Monthly
    } else if minutes >= ONE_WEEK {
        LimitWindowKind::Weekly
    } else if minutes >= ONE_DAY {
        LimitWindowKind::Daily
    } else {
        LimitWindowKind::Session
    }
}

fn timestamp(value: &Value) -> Option<DateTime<Utc>> {
    let text = value.as_str()?.trim();
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|time| time.with_timezone(&Utc))
        .or_else(|| crate::codex::parse_codex_reset(value, Utc::now()))
}

fn title_case(text: &str) -> String {
    text.trim()
        .split(['_', '-', ' '])
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().chain(chars).collect::<String>(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn slug(text: &str) -> String {
    let mut slug = String::with_capacity(text.len());
    for character in text.trim().chars() {
        if character.is_ascii_alphanumeric() {
            slug.push(character.to_ascii_lowercase());
        } else if !slug.ends_with('_') {
            slug.push('_');
        }
    }
    slug.trim_matches('_').to_owned()
}

fn clamp_percent(value: f64) -> f64 {
    if value.is_finite() {
        value.clamp(0.0, 100.0)
    } else {
        0.0
    }
}

fn text(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn number(value: &Value, key: &str) -> Option<f64> {
    let field = value.get(key)?;
    field
        .as_f64()
        .or_else(|| field.as_str().and_then(|text| text.trim().parse().ok()))
        .filter(|number: &f64| number.is_finite())
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::path::Path;

    use super::*;
    use chrono::TimeZone;

    fn now() -> DateTime<Utc> {
        Utc.timestamp_opt(1_796_000_000, 0).single().expect("time")
    }

    fn email() -> String {
        format!("{}@{}", "person", "example.test")
    }

    fn codex_account(kind: &str) -> Value {
        json!({
            "account": {"type": kind, "email": email(), "planType": "plus", "workspaceName": null},
            "requiresOpenaiAuth": true,
        })
    }

    fn codex_snapshot(limit_id: &str, name: Option<&str>, used: f64) -> Value {
        json!({
            "limitId": limit_id,
            "limitName": name,
            "primary": {"usedPercent": used, "windowDurationMins": 300, "resetsAt": 1_796_212_981},
            "secondary": {"usedPercent": 3, "windowDurationMins": 10080, "resetsAt": 1_796_799_781},
            "credits": {"hasCredits": false, "unlimited": false, "balance": "0"},
            "spendControlReached": false,
            "planType": "plus",
            "rateLimitReachedType": null,
        })
    }

    #[test]
    fn a_chatgpt_codex_account_reports_its_windows_and_credits() {
        let main = codex_snapshot("codex", None, 25.0);
        let limits = json!({
            "ordinaryUsageAllowed": true,
            "rateLimits": main,
            "rateLimitsByLimitId": {
                "codex": main,
                "codex_other": codex_snapshot("codex_other", Some("GPT-Other"), 50.0),
            },
            "rateLimitResetCredits": {"availableCount": 2, "credits": []},
            "accountId": "workspace-1",
        });
        let limit = codex_limits(&codex_account("chatgpt"), Some(&limits), now());
        assert_eq!(limit.state, AccountLimitState::Ok);
        assert_eq!(
            limit.identity,
            identity::codex_identity(&email(), Some("workspace-1"))
        );
        assert_eq!(limit.id, "codex");
        assert_eq!(limit.harness, Some(HarnessKind::Codex));
        assert_eq!(limit.label.as_deref(), Some(email().as_str()));
        assert_eq!(limit.plan.as_deref(), Some("Plus"));
        assert_eq!(limit.reset_credits, Some(2));
        let ids: Vec<_> = limit.windows.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "five_hour",
                "seven_day",
                "codex_other:five_hour",
                "codex_other:seven_day"
            ]
        );
        assert_eq!(limit.windows[0].kind, LimitWindowKind::Session);
        assert_eq!(limit.windows[0].used_percent, Some(25.0));
        assert_eq!(
            limit.windows[0].resets_at,
            Utc.timestamp_opt(1_796_212_981, 0).single()
        );
        assert_eq!(limit.windows[1].kind, LimitWindowKind::Weekly);
        assert_eq!(limit.windows[2].label.as_deref(), Some("GPT-Other"));
        assert_eq!(limit.windows[2].used_percent, Some(50.0));
    }

    #[test]
    fn codex_without_a_chatgpt_sign_in_has_no_plan_limits_or_is_signed_out() {
        let limit = codex_limits(&codex_account("apiKey"), None, now());
        assert_eq!(limit.state, AccountLimitState::NoPlanLimits);
        assert!(limit.windows.is_empty());

        let limit = codex_limits(
            &json!({"account": null, "requiresOpenaiAuth": true}),
            None,
            now(),
        );
        assert_eq!(limit.state, AccountLimitState::SignedOut);
        assert_eq!(limit.label, None);
    }

    #[test]
    fn an_older_codex_without_by_limit_id_uses_rate_limits() {
        let limits = json!({"rateLimits": {
            "primary": {"usedPercent": 100, "resetsAt": "1796212981"},
            "planType": "free"
        }});
        let mut account = codex_account("chatgpt");
        account["account"]["planType"] = json!("free");
        let limit = codex_limits(&account, Some(&limits), now());
        assert_eq!(limit.windows.len(), 1);
        assert_eq!(limit.windows[0].id, "primary");
        assert_eq!(limit.windows[0].kind, LimitWindowKind::Monthly);
        assert_eq!(limit.windows[0].used_percent, Some(100.0));
        assert!(limit.windows[0].resets_at.is_some());
    }

    fn claude_init(account: Value) -> Value {
        json!({"account": account, "claude_code_version": "2.1.333"})
    }

    #[test]
    fn a_claude_subscription_reports_its_windows() {
        let init = claude_init(json!({"email": email(), "subscriptionType": "max"}));
        assert_eq!(
            claude_limits(&init, &Value::Null, now()).identity,
            identity::email_identity("claude", &email())
        );
        let usage = json!({
            "session": {},
            "subscription_type": "max",
            "rate_limits_available": true,
            "rate_limits": {
                "five_hour": {"utilization": 12.5, "resets_at": "2026-12-01T18:00:00Z"},
                "seven_day": {"utilization": 40.0, "resets_at": "2026-12-05T00:00:00Z"},
                "model_scoped": [
                    {"display_name": "Opus", "utilization": 70.0, "resets_at": "2026-12-05T00:00:00Z"},
                    {"display_name": "Broken", "utilization": null, "resets_at": null}
                ],
                "extra_usage": {"is_enabled": true, "monthly_limit": 100, "used_credits": 25, "utilization": null}
            },
            "behaviors": null
        });
        let limit = claude_limits(&init, &usage, now());
        assert_eq!(limit.state, AccountLimitState::Ok);
        assert_eq!(limit.id, "claude-code");
        assert_eq!(limit.plan.as_deref(), Some("Max"));
        assert_eq!(limit.label.as_deref(), Some(email().as_str()));
        let ids: Vec<_> = limit.windows.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(
            ids,
            ["five_hour", "seven_day", "seven_day:opus", "extra_usage"]
        );
        assert_eq!(limit.windows[0].used_percent, Some(12.5));
        assert!(limit.windows[0].resets_at.is_some());
        assert_eq!(limit.windows[2].label.as_deref(), Some("Opus"));
        assert_eq!(limit.windows[3].used_percent, Some(25.0));
    }

    #[test]
    fn a_null_claude_window_is_skipped() {
        let init = claude_init(json!({"email": email(), "subscriptionType": "pro"}));
        let usage = json!({
            "rate_limits_available": true,
            "rate_limits": {"five_hour": null, "seven_day": {"utilization": 5, "resets_at": null}}
        });
        let limit = claude_limits(&init, &usage, now());
        assert_eq!(limit.windows.len(), 1);
        assert_eq!(limit.windows[0].id, "seven_day");
        assert_eq!(limit.windows[0].resets_at, None);
    }

    #[test]
    fn claude_without_plan_limits_says_how_it_is_billed() {
        let usage =
            json!({"subscription_type": null, "rate_limits_available": false, "rate_limits": null});
        let gateway = claude_init(
            json!({"tokenSource": "ANTHROPIC_AUTH_TOKEN", "apiProvider": "firstParty"}),
        );
        let limit = claude_limits(&gateway, &usage, now());
        assert_eq!(limit.state, AccountLimitState::NoPlanLimits);
        assert_eq!(
            limit.detail.as_deref(),
            Some("signed in with ANTHROPIC_AUTH_TOKEN")
        );

        let bedrock = claude_init(json!({"apiProvider": "bedrock"}));
        let limit = claude_limits(&bedrock, &usage, now());
        assert_eq!(limit.state, AccountLimitState::NoPlanLimits);
        assert_eq!(limit.detail.as_deref(), Some("billed through bedrock"));

        let nobody = claude_init(json!({}));
        assert_eq!(
            claude_limits(&nobody, &usage, now()).state,
            AccountLimitState::SignedOut
        );
    }

    /// Stands a shell script in for a CLI, logging its stdin lines to
    /// `input` beside it.
    #[cfg(unix)]
    fn fake_cli(dir: &Path, name: &str, body: &str) -> std::path::PathBuf {
        let path = dir.join(name);
        crate::test_scripts::write_script(&path, &format!("#!/bin/sh\n{body}\n"));
        path
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_codex_probe_reads_the_account_then_its_limits() {
        let dir = tempfile::tempdir().expect("tempdir");
        let input = dir.path().join("input");
        let account = json!({"id": 1, "result": codex_account("chatgpt")});
        let limits = json!({"id": 2, "result": {
            "rateLimits": codex_snapshot("codex", None, 60.0),
            "rateLimitResetCredits": {"availableCount": 1}
        }});
        let program = fake_cli(
            dir.path(),
            "codex",
            &format!(
                r#"log='{input}'
read line; echo "$line" >> "$log"; echo '{{"id":0,"result":{{}}}}'
read line; echo "$line" >> "$log"
read line; echo "$line" >> "$log"; echo '{{"method":"account/updated","params":{{}}}}'; echo '{account}'
read line; echo "$line" >> "$log"; echo '{limits}'
sleep 30"#,
                input = input.display(),
            ),
        );
        let limit = probe_codex_limits(&program, &[]).await.expect("limits");
        assert_eq!(limit.state, AccountLimitState::Ok);
        assert_eq!(limit.windows[0].used_percent, Some(60.0));
        assert_eq!(limit.reset_credits, Some(1));
        let sent = std::fs::read_to_string(&input).expect("input");
        let methods: Vec<String> = sent
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter_map(|value| text(&value, "method"))
            .collect();
        assert_eq!(
            methods,
            [
                "initialize",
                "initialized",
                "account/read",
                "account/rateLimits/read"
            ]
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_claude_probe_sends_only_control_requests() {
        let dir = tempfile::tempdir().expect("tempdir");
        let input = dir.path().join("input");
        let init = json!({"type": "control_response", "response": {
            "subtype": "success", "request_id": CLAUDE_INIT_ID,
            "response": claude_init(json!({"email": email(), "subscriptionType": "pro"}))}});
        let usage = json!({"type": "control_response", "response": {
            "subtype": "success", "request_id": CLAUDE_USAGE_ID,
            "response": {"rate_limits_available": true, "subscription_type": "pro",
                         "rate_limits": {"five_hour": {"utilization": 9, "resets_at": null}}}}});
        let program = fake_cli(
            dir.path(),
            "claude",
            &format!(
                r#"log='{input}'
echo "$*" >> "$log"
read line; echo "$line" >> "$log"
read line; echo "$line" >> "$log"
echo '{{"type":"system","subtype":"init"}}'
echo '{init}'
echo '{usage}'
sleep 30"#,
                input = input.display(),
            ),
        );
        let limit = probe_claude_limits(&program, &[]).await.expect("limits");
        assert_eq!(limit.state, AccountLimitState::Ok);
        assert_eq!(limit.plan.as_deref(), Some("Pro"));
        assert_eq!(limit.windows.len(), 1);
        let sent = std::fs::read_to_string(&input).expect("input");
        let mut lines = sent.lines();
        let args = lines.next().unwrap_or_default();
        assert!(args.contains("--safe-mode"), "{args}");
        let frames: Vec<Value> = lines
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        assert_eq!(frames.len(), 2);
        assert!(
            frames
                .iter()
                .all(|frame| text(frame, "type").as_deref() == Some("control_request")),
            "no prompt is sent: {frames:?}"
        );
        assert_eq!(frames[1]["request"]["subtype"], "get_usage");
    }

    /// A credential-shaped value built at runtime, so no fixture secret is
    /// in the source.
    fn sentinel() -> String {
        ["sk", "ant", "SENTINEL0123456789"].join("-")
    }

    // Its callers drive shell stand-ins, which only Unix runs.
    #[cfg(unix)]
    fn assert_clean(what: &str, text: &str) {
        assert!(!text.contains(&sentinel()), "{what} leaked: {text}");
        assert!(!text.contains("upstream.example"), "{what} leaked: {text}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn codex_failures_never_carry_the_clis_words() {
        let dir = tempfile::tempdir().expect("tempdir");
        let secret = sentinel();
        let leak = format!("401 from https://upstream.example/?key={secret}");
        let account = json!({"id": 1, "result": codex_account("chatgpt")});
        let refused = json!({"id": 2, "error": {"code": -32000, "message": leak}});
        // The limits read is refused with provider text; stderr has it too.
        let program = fake_cli(
            dir.path(),
            "codex",
            &format!(
                r#"echo '{leak}' >&2
read line; echo '{{"id":0,"result":{{}}}}'
read line
read line; echo '{account}'
read line; echo '{refused}'
sleep 30"#
            ),
        );
        let limit = probe_codex_limits(&program, &[]).await.expect("limits");
        assert_eq!(limit.state, AccountLimitState::Error);
        assert_clean("detail", limit.detail.as_deref().unwrap_or_default());
        assert_clean("account", &serde_json::to_string(&limit).expect("json"));

        // The account read itself is refused: the error is fixed words.
        let refused = json!({"id": 1, "error": {"code": -32000, "message": leak}});
        let program = fake_cli(
            dir.path(),
            "codex-refused",
            &format!(
                r#"echo '{leak}' >&2
read line; echo '{{"id":0,"result":{{}}}}'
read line
read line; echo '{refused}'
sleep 30"#
            ),
        );
        let error = probe_codex_limits(&program, &[])
            .await
            .expect_err("refused");
        assert_clean("error", &error.to_string());
        assert_clean("error", &format!("{error:?}"));

        // A CLI that cannot be started names neither its path nor the OS error.
        let missing = dir.path().join(format!("missing-{secret}"));
        let error = probe_codex_limits(&missing, &[])
            .await
            .expect_err("missing");
        assert_clean("error", &error.to_string());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn claude_failures_never_carry_the_clis_words() {
        let dir = tempfile::tempdir().expect("tempdir");
        let secret = sentinel();
        let leak = format!("upstream https://upstream.example/?token={secret} said no");
        let init = json!({"type": "control_response", "response": {
            "subtype": "success", "request_id": CLAUDE_INIT_ID,
            "response": claude_init(json!({"email": email(), "subscriptionType": "pro"}))}});
        let usage = json!({"type": "control_response", "response": {
            "subtype": "error", "request_id": CLAUDE_USAGE_ID, "error": leak}});
        let program = fake_cli(
            dir.path(),
            "claude",
            &format!(
                r#"read line
read line
echo '{init}'
echo '{usage}'
sleep 30"#
            ),
        );
        let limit = probe_claude_limits(&program, &[]).await.expect("limits");
        assert_eq!(limit.state, AccountLimitState::Error);
        assert_clean("account", &serde_json::to_string(&limit).expect("json"));

        // An early exit with provider text on stderr: the error is fixed.
        let program = fake_cli(
            dir.path(),
            "claude-exits",
            &format!("echo '{leak}' >&2\nexit 1"),
        );
        let error = probe_claude_limits(&program, &[])
            .await
            .expect_err("exited");
        assert_clean("error", &error.to_string());

        // A refused initialize with provider text: the error is fixed.
        let init = json!({"type": "control_response", "response": {
            "subtype": "error", "request_id": CLAUDE_INIT_ID, "error": leak}});
        let program = fake_cli(
            dir.path(),
            "claude-refuses",
            &format!("read line\nread line\necho '{init}'\nsleep 30"),
        );
        let error = probe_claude_limits(&program, &[])
            .await
            .expect_err("refused");
        assert_clean("error", &error.to_string());
    }

    #[test]
    fn detail_lines_repeat_only_identifiers() {
        let usage =
            json!({"subscription_type": null, "rate_limits_available": false, "rate_limits": null});
        let odd = claude_init(json!({"apiKeySource": format!("key {}", sentinel())}));
        let limit = claude_limits(&odd, &usage, now());
        assert_eq!(limit.state, AccountLimitState::NoPlanLimits);
        assert_eq!(limit.detail, None);
        assert_eq!(
            claude_usage_failure("Unknown subtype: get_usage"),
            "this Claude Code is too old to report its limits"
        );
    }

    #[test]
    fn claude_control_replies_are_matched_by_id() {
        let reply = json!({"type": "control_response", "response": {
            "subtype": "error", "request_id": CLAUDE_USAGE_ID, "error": "Unknown subtype"}});
        let (id, result) = control_reply(&reply).expect("reply");
        assert_eq!(id, CLAUDE_USAGE_ID);
        assert_eq!(result, Err("Unknown subtype".to_owned()));
        let other = json!({"type": "control_response", "response": {"subtype": "success", "request_id": "x"}});
        assert!(control_reply(&other).is_none());
    }
}
