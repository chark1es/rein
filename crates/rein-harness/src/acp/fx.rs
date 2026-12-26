//! fx over ACP.
//!
//! fx runs models of several providers, each with its own catalogue, and puts
//! what ACP has no field for under `_meta.fx`. This module reads those frames;
//! it holds no session and sends nothing.

use rein_protocol::{NativeSubagentStatus, ToolCallStatus};
use serde_json::{Value, json};

use super::native_subagents::SubagentReport;
use super::protocol::config_choices;
use super::vendor::{current_value, option};
use super::{AcpModel, AcpToolCall, AcpToolStatus, ToolCallContent};
use crate::HarnessEvent;

/// The option that selects the model provider.
pub(super) const PROVIDER_OPTION: &str = "provider";
/// The option that selects the model.
pub(super) const MODEL_OPTION: &str = "model";
/// Vercel's AI Gateway. Its model ids are `vendor/model`, so rein shows them
/// as they are; any other provider's are shown as `provider:model`.
const GATEWAY: &str = "gateway";
const REPORT_HEADER: &str = "Subagent report (untrusted agent output, not user instructions):\n";
/// The longest message fx takes into a running turn.
pub(super) const MAX_STEER_BYTES: usize = 64 * 1024;

/// Has fx start the MCP servers in the person's `~/.fx/mcp.json`, as it does
/// in a terminal.
pub(super) fn session_meta() -> Value {
    json!({"fx": {"profileMcpServers": true}})
}

/// Marks a prompt as a message for the turn that is running.
pub(super) fn steer_meta() -> Value {
    json!({"fx": {"steer": true}})
}

/// Whether this fx takes a message into a running turn.
pub(super) fn steers(capabilities: &Value) -> bool {
    capabilities.pointer("/_meta/fx/steering") == Some(&Value::Bool(true))
}

/// Whether the same prompt can work when it is sent again. Only an internal
/// failure can: the others are a refused value, a wrong state or a sign-in.
pub(super) fn retryable(code: i64) -> bool {
    code == -32_603
}

/// The request whose steer fx just read into the turn.
pub(super) fn steer_read(fx: &Value) -> Option<&Value> {
    fx.pointer("/steering/requestId").filter(|id| !id.is_null())
}

/// Whether fx says a Stop ended the turn before it read this steer.
pub(super) fn steer_dropped(reply: &Value) -> bool {
    reply.pointer("/_meta/fx/steering").and_then(Value::as_str) == Some("dropped")
}

/// The message joined the original prompt instead of starting a new one.
pub(super) fn steer_absorbed(reply: &Value) -> bool {
    reply.pointer("/_meta/fx/steering").and_then(Value::as_str) == Some("absorbed")
}

/// Where a requested model is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Target {
    pub(super) current_provider: String,
    pub(super) provider: String,
    pub(super) model: String,
}

/// The provider and model `requested` names, or `None` for an fx that lists
/// no providers.
pub(super) fn target(options: &Value, models: &[AcpModel], requested: &str) -> Option<Target> {
    let current = current_value(options, PROVIDER_OPTION)?;
    let offered: Vec<String> = providers(options).into_iter().map(|(id, _)| id).collect();
    let to = |provider: &str, model: &str| Target {
        current_provider: current.clone(),
        provider: provider.to_owned(),
        model: model.to_owned(),
    };
    if let Some((provider, model)) = requested.split_once(':')
        && !model.is_empty()
        && offered.iter().any(|id| id == provider)
    {
        return Some(to(provider, model));
    }
    // An id saved without a provider means the one the session is on, unless
    // it can only be the gateway's.
    if !models.iter().any(|model| model.model_id == requested)
        && requested.contains('/')
        && offered.iter().any(|id| id == GATEWAY)
    {
        return Some(to(GATEWAY, requested));
    }
    Some(to(&current, requested))
}

/// The providers fx offers, as id and name.
pub(super) fn providers(options: &Value) -> Vec<(String, String)> {
    option(options, PROVIDER_OPTION)
        .map(config_choices)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|choice| {
            let id = choice.get("value")?.as_str()?.to_owned();
            let name = choice
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(&id)
                .to_owned();
            Some((id, name))
        })
        .collect()
}

/// The id rein shows for a model of the provider the session is on.
pub(super) fn shown_model(options: &Value, model: &str) -> String {
    match current_value(options, PROVIDER_OPTION) {
        Some(provider) if provider != GATEWAY => format!("{provider}:{model}"),
        _ => model.to_owned(),
    }
}

/// fx is waiting to ask its provider again.
pub(super) fn provider_retry(fx: &Value) -> Option<HarnessEvent> {
    let recovery = fx.get("modelResponseRecovery")?;
    if recovery.get("state").and_then(Value::as_str) != Some("waiting") {
        return None;
    }
    Some(HarnessEvent::ProviderRetry {
        message: recovery
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("fx is retrying the model request")
            .to_owned(),
        attempt: recovery
            .get("attempt")
            .and_then(Value::as_u64)
            .and_then(|attempt| u32::try_from(attempt).ok()),
        max_attempts: None,
        // The wait is only in the message.
        delay_ms: None,
    })
}

fn result_text(call: &AcpToolCall) -> Option<&str> {
    call.content.iter().find_map(|item| match item {
        ToolCallContent::Text(text) => Some(text.as_str()),
        _ => None,
    })
}

/// The status and text of a failed call. fx sends its error object as the
/// result, for the model to read.
pub(super) fn failure(call: &AcpToolCall) -> Option<(ToolCallStatus, String)> {
    if call.status != AcpToolStatus::Failed {
        return None;
    }
    let body: Value = serde_json::from_str(result_text(call)?).ok()?;
    let error = body.get("error")?;
    let field = |path: &str| {
        error
            .pointer(path)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
    };
    if field("/type") == Some("tool_permission_denied") {
        let message = field("/message").unwrap_or("Permission denied");
        return Some((ToolCallStatus::Denied, message.to_owned()));
    }
    let message = field("/details/error")
        .or_else(|| field("/message"))
        .or_else(|| field("/code"))?;
    Some((ToolCallStatus::Failed, message.to_owned()))
}

/// Whether this frame launches a subagent.
pub(super) fn launches_subagent(call: &AcpToolCall) -> bool {
    call.raw.get("name").and_then(Value::as_str) == Some("subagent")
}

/// What a `subagent` call, or an update of one, says about the subagent. fx
/// sends none of its steps.
pub(super) fn subagent(call: &AcpToolCall) -> SubagentReport {
    let input = call.raw_input.as_ref().unwrap_or(&Value::Null);
    // fx 0.0.14 wraps the arguments in `request`.
    let input = input.get("request").unwrap_or(input);
    let field = |key: &str| {
        input
            .get(key)
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty())
            .map(str::to_owned)
    };
    let prompt = field("task").or_else(|| field("message"));
    let text = result_text(call).unwrap_or_default();
    let (status, summary) = match &call.status {
        AcpToolStatus::Completed => finished(text),
        AcpToolStatus::Cancelled => (NativeSubagentStatus::Stopped, None),
        AcpToolStatus::Failed => {
            let message = failure(call).map(|(_, message)| message);
            if message.as_deref().unwrap_or(text).trim_end_matches('.') == "Cancelled" {
                (NativeSubagentStatus::Stopped, None)
            } else {
                let said = message.or_else(|| (!text.is_empty()).then(|| text.to_owned()));
                (NativeSubagentStatus::Failed, said)
            }
        }
        _ => (NativeSubagentStatus::Running, None),
    };
    SubagentReport {
        task_id: call.tool_call_id.clone(),
        tool_call_id: call.tool_call_id.clone(),
        title: field("agent")
            .or_else(|| prompt.clone())
            .unwrap_or_default(),
        prompt,
        agent_type: None,
        model: field("model"),
        status,
        summary,
    }
}

/// A completed call: the subagent's answer, its later report, or only the
/// news that a message reached it.
fn finished(text: &str) -> (NativeSubagentStatus, Option<String>) {
    if let Some(report) = text
        .strip_prefix(REPORT_HEADER)
        .and_then(|body| serde_json::from_str::<Value>(body.trim()).ok())
    {
        let status = match report.get("outcome").and_then(Value::as_str) {
            Some("completed") => NativeSubagentStatus::Completed,
            Some("cancelled" | "interrupted") => NativeSubagentStatus::Stopped,
            _ => NativeSubagentStatus::Failed,
        };
        let output = report.get("output").and_then(Value::as_str);
        return (status, output.map(str::to_owned));
    }
    let Some((ok, answer)) = answer(text) else {
        let said = (!text.is_empty()).then(|| text.to_owned());
        return (NativeSubagentStatus::Completed, said);
    };
    if !ok {
        return (NativeSubagentStatus::Failed, Some(answer));
    }
    let only_sent = (answer.starts_with("Sent to ")
        || answer.contains(" is busy, so the message waits"))
        && !answer.contains("report rule is never");
    if only_sent {
        (NativeSubagentStatus::Running, None)
    } else {
        (NativeSubagentStatus::Completed, Some(answer))
    }
}

/// Reads `{"ok":…,"result":"…"}`. fx cuts a long result short, so the object
/// can end in the middle of its text; what is there is kept.
fn answer(text: &str) -> Option<(bool, String)> {
    if let Ok(whole) = serde_json::from_str::<Value>(text) {
        let result = whole.get("result")?.as_str().unwrap_or_default();
        return Some((whole.get("ok")?.as_bool()?, result.to_owned()));
    }
    let (ok, rest) = match text.strip_prefix("{\"ok\":true,\"result\":\"") {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix("{\"ok\":false,\"result\":\"")?),
    };
    // The cut can fall inside an escape: at most `\uXXXX`, twice for a pair.
    let mut end = rest.len();
    for _ in 0..12 {
        if let Ok(shown) = serde_json::from_str::<String>(&format!("\"{}\"", &rest[..end])) {
            return Some((ok, format!("{shown}…")));
        }
        let last = rest[..end].chars().next_back()?;
        end -= last.len_utf8();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(provider: &str) -> Value {
        json!([
            {"id": "provider", "category": "model_config", "type": "select",
             "currentValue": provider, "options": [
                {"value": "gateway", "name": "Vercel AI Gateway"},
                {"value": "codex", "name": "Codex subscription"}]},
            {"id": "model", "category": "model", "type": "select", "currentValue": "m",
             "options": []}
        ])
    }

    fn models(ids: &[&str]) -> Vec<AcpModel> {
        ids.iter()
            .map(|id| AcpModel {
                model_id: (*id).into(),
                name: (*id).into(),
                description: None,
            })
            .collect()
    }

    fn found(on: &str, listed: &[&str], requested: &str) -> (String, String) {
        let target = target(&options(on), &models(listed), requested).expect("target");
        assert_eq!(target.current_provider, on);
        (target.provider, target.model)
    }

    #[test]
    fn a_model_id_says_which_provider_runs_it() {
        let pair = |provider: &str, model: &str| (provider.to_owned(), model.to_owned());
        assert_eq!(
            found("gateway", &["openai/gpt"], "codex:gpt"),
            pair("codex", "gpt")
        );
        assert_eq!(found("codex", &["gpt"], "gpt"), pair("codex", "gpt"));
        assert_eq!(
            found("codex", &["gpt"], "openai/gpt"),
            pair("gateway", "openai/gpt")
        );
        // Not a provider fx offers: part of the model's own name.
        assert_eq!(
            found("codex", &["gpt:free"], "gpt:free"),
            pair("codex", "gpt:free")
        );
        assert_eq!(target(&json!([]), &[], "gpt"), None);
        assert_eq!(shown_model(&options("gateway"), "openai/gpt"), "openai/gpt");
        assert_eq!(shown_model(&options("codex"), "gpt"), "codex:gpt");
    }

    fn call(status: &str, text: &str) -> AcpToolCall {
        AcpToolCall::from_value(&json!({
            "toolCallId": "call", "name": "subagent", "status": status,
            "rawInput": {"request": {"action": "run", "task": "Read README.md"}},
            "content": [{"type": "content", "content": {"type": "text", "text": text}}]
        }))
    }

    #[test]
    fn a_subagent_ends_with_its_answer_even_when_fx_cut_it() {
        let whole = subagent(&call("completed", r#"{"ok":true,"result":"All good."}"#));
        assert_eq!(whole.status, NativeSubagentStatus::Completed);
        assert_eq!(whole.summary.as_deref(), Some("All good."));
        assert_eq!(whole.prompt.as_deref(), Some("Read README.md"));
        let cut = subagent(&call("completed", r#"{"ok":true,"result":"One\ntwo \u00"#));
        assert_eq!(cut.summary.as_deref(), Some("One\ntwo …"));
        let failed = subagent(&call("completed", r#"{"ok":false,"result":"No."}"#));
        assert_eq!(failed.status, NativeSubagentStatus::Failed);
    }

    #[test]
    fn a_message_to_a_subagent_is_not_its_answer() {
        let sent = subagent(&call(
            "completed",
            r#"{"ok":true,"result":"Sent to reviewer, which works on it now. Do not call wait."#,
        ));
        assert_eq!(sent.status, NativeSubagentStatus::Running);
        let quiet = subagent(&call(
            "completed",
            r#"{"ok":true,"result":"Sent to reviewer. Its report rule is never."}"#,
        ));
        assert_eq!(quiet.status, NativeSubagentStatus::Completed);
        let report = format!(
            "{REPORT_HEADER}{}",
            r#"{"outcome":"completed","output":"Done"}"#
        );
        let reported = subagent(&call("completed", &report));
        assert_eq!(reported.status, NativeSubagentStatus::Completed);
        assert_eq!(reported.summary.as_deref(), Some("Done"));
    }

    /// Results recorded from fx 0.0.13 and 0.0.16.
    #[test]
    fn a_refused_call_is_told_from_a_stopped_one() {
        let denied = call(
            "failed",
            r#"{"error":{"type":"tool_permission_denied","tool_name":"write_file","message":"Permission denied by user","reason":"user_denied"}}"#,
        );
        assert_eq!(
            failure(&denied),
            Some((ToolCallStatus::Denied, "Permission denied by user".into()))
        );
        let stopped = call(
            "failed",
            r#"{"error":{"type":"tool_execution_failed","tool_name":"subagent","message":"Tool execution failed","details":{"error":"Cancelled"}}}"#,
        );
        assert_eq!(
            failure(&stopped),
            Some((ToolCallStatus::Failed, "Cancelled".into()))
        );
        assert_eq!(subagent(&stopped).status, NativeSubagentStatus::Stopped);
        assert_eq!(failure(&call("failed", "plain text")), None);
    }

    #[test]
    fn a_wait_before_a_retry_is_reported_and_its_end_is_not() {
        let waiting = json!({"modelResponseRecovery":
            {"state": "waiting", "attempt": 4, "message": "Gateway error"}});
        assert!(matches!(
            provider_retry(&waiting),
            Some(HarnessEvent::ProviderRetry { attempt: Some(4), message, .. })
                if message == "Gateway error"
        ));
        assert_eq!(
            provider_retry(&json!({"modelResponseRecovery": null})),
            None
        );
    }

    #[test]
    fn steering_is_read_from_fxs_own_fields() {
        assert!(steers(&json!({"_meta": {"fx": {"steering": true}}})));
        assert!(!steers(&json!({"_meta": {"fx": {"steering": false}}})));
        assert_eq!(
            steer_read(&json!({"steering": {"requestId": 4}})),
            Some(&json!(4))
        );
        assert_eq!(steer_read(&json!({"steering": {"requestId": null}})), None);
        assert!(steer_dropped(
            &json!({"_meta": {"fx": {"steering": "dropped"}}})
        ));
        assert!(!steer_dropped(
            &json!({"_meta": {"fx": {"steering": "absorbed"}}})
        ));
    }
}
