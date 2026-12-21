//! Native instruction channels (ADR-244): what the non-Claude adapters send
//! when [`crate::SessionSpec::stable_instructions`] is set.
//!
//! Each adapter uses its harness's own channel only when the daemon handed it
//! a block (DL-56), and answers [`crate::HarnessSession::instruction_channel_applied`]
//! for its live session:
//!
//! | Harness | Channel | Gate |
//! |---|---|---|
//! | Codex | `turn/start.additionalContext` entries `rein_instructions_1..n` | CLI ≥ [`CODEX_MIN_VERSION`], `experimentalApi` |
//! | OpenCode | `PUT /api/experimental/session/{id}/instructions/entries/rein` | CLI ≥ [`OPENCODE_MIN_VERSION`], a 2xx answer |
//! | Antigravity (ACP) | `_meta.antigravity.systemPrompt.append` on `session/new` and `session/resume` | advertised in `agentCapabilities._meta` |
//! | Generic ACP | `systemPrompt` on `session/new` and `session/resume` | `sessionCapabilities.systemPrompt` advertised |
//!
//! Everything else keeps the daemon's in-message fallback. The texts that go
//! in a user message are rein's fixed framing sentences, the same ones the
//! daemon's composer uses.

use rein_protocol::HarnessKind;
use serde_json::{Map, Value, json};

/// The first Codex with `turn/start.additionalContext` (VT-2, tested on
/// 0.179.0).
pub const CODEX_MIN_VERSION: &str = "0.179.0";

/// The first OpenCode whose session instruction entries were checked live
/// (VT-3, 2.6.4). The API is experimental, so older releases are not tried.
pub const OPENCODE_MIN_VERSION: &str = "2.6.4";

/// The largest Codex `additionalContext` entry rein sends, in bytes.
pub const CODEX_ENTRY_BYTES: usize = 4_000;

/// The key every Codex entry starts with; entries are numbered from 1.
pub const CODEX_ENTRY_PREFIX: &str = "rein_instructions_";

/// The OpenCode instruction entry rein owns.
pub const OPENCODE_ENTRY_KEY: &str = "rein";

/// Opens a `<rein_instructions>` in a user message (a session whose harness
/// took no channel). The daemon's composer uses the same sentence.
pub const FALLBACK_FRAMING: &str = "From rein, not the user: the user's standing instructions for \
this session and rein's rules for its tools and display.";

/// Opens a `<rein_instructions_update>` in a user message: the full block
/// replaces what the conversation was given before. The daemon's composer
/// uses the same sentence.
pub const UPDATE_FRAMING: &str = "From rein, not the user: this replaces the rein instructions and \
rein rules given at the start of this conversation.";

/// Opens every Codex entry set: Codex adds a changed entry and never
/// retracts the old text (VT-2), so each set says it supersedes whatever
/// rein gave before. The same sentence on every set keeps a fresh
/// conversation's set identical to its resumed one, which Codex records once.
pub const CODEX_SUPERSEDES: &str =
    "From rein: this supersedes any rein instructions given earlier in this conversation.";

/// What kind of native channel a harness offers when its CLI and agent
/// support one, for descriptions only (the effective-prompt view).
///
/// Whether a live session used it is answered by that session alone
/// ([`crate::HarnessSession::instruction_channel_applied`]): a version gate,
/// an advertised capability or a refusal can each turn it off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstructionChannelKind {
    /// Appended to the harness's own system prompt (Claude Code, Antigravity).
    SystemPrompt,
    /// A developer message the harness keeps in the conversation (Codex).
    DeveloperContext,
    /// An entry stored with the harness's session (OpenCode).
    SessionEntry,
}

/// The native channel `kind` has when its CLI supports one. A generic ACP
/// agent has one only if it advertises it, so it is `None` here.
pub fn instruction_channel_kind(kind: HarnessKind) -> Option<InstructionChannelKind> {
    match kind {
        HarnessKind::ClaudeCode | HarnessKind::Antigravity => {
            Some(InstructionChannelKind::SystemPrompt)
        }
        HarnessKind::Codex => Some(InstructionChannelKind::DeveloperContext),
        HarnessKind::Opencode => Some(InstructionChannelKind::SessionEntry),
        HarnessKind::Acp => None,
    }
}

/// The block as a `<rein_instructions>` for a user message.
pub fn inband(block: &str) -> String {
    format!("<rein_instructions>\n{FALLBACK_FRAMING}\n{block}\n</rein_instructions>")
}

/// The block as a `<rein_instructions_update>` for a user message, for a
/// conversation that may already hold another rein block.
pub fn inband_update(block: &str, fp: &str) -> String {
    format!(
        "<rein_instructions_update fp=\"{fp}\">\n{UPDATE_FRAMING}\n{block}\n</rein_instructions_update>"
    )
}

/// `prefix` in front of the person's text, the way the daemon joins its
/// blocks.
pub fn with_prompt(prefix: &str, text: &str) -> String {
    format!("{prefix}\n\n{text}")
}

/// The Codex `additionalContext` map for `block`: entries of at most
/// [`CODEX_ENTRY_BYTES`] each, kind `application`, keyed
/// `rein_instructions_1..n`, the first opening with [`CODEX_SUPERSEDES`].
///
/// The split is deterministic, so the same block always gives the same set
/// and Codex records it once.
pub fn codex_entries(block: &str) -> Map<String, Value> {
    let text = format!("{CODEX_SUPERSEDES}\n{block}");
    let mut entries = Map::new();
    for (index, chunk) in split_bytes(&text, CODEX_ENTRY_BYTES)
        .into_iter()
        .enumerate()
    {
        entries.insert(
            format!("{CODEX_ENTRY_PREFIX}{}", index + 1),
            json!({ "kind": "application", "value": chunk }),
        );
    }
    entries
}

/// Splits `text` into pieces of at most `limit` bytes, at a line break when
/// one falls in the second half of a piece, else at a character boundary.
fn split_bytes(text: &str, limit: usize) -> Vec<&str> {
    let mut pieces = Vec::new();
    let mut rest = text;
    while rest.len() > limit {
        let mut end = limit;
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        if let Some(newline) = rest[..end].rfind('\n').filter(|at| *at >= end / 2) {
            end = newline + 1;
        }
        pieces.push(&rest[..end]);
        rest = &rest[end..];
    }
    if !rest.is_empty() || pieces.is_empty() {
        pieces.push(rest);
    }
    pieces
}

/// Whether a Codex `turn/start` failure is its refusal of
/// `additionalContext` (`-32600 "turn/start.additionalContext requires
/// experimentalApi capability"`, or an unknown-field error naming it). The
/// turn was not started.
pub fn codex_refused_context(message: &str) -> bool {
    message.contains("additionalContext")
        && (message.contains("experimentalApi") || message.contains("unknown field"))
}

/// Whether `agentCapabilities` advertises Antigravity's system prompt append
/// (`_meta.antigravity.systemPrompt.append: true`).
pub fn antigravity_append_advertised(agent_capabilities: &Value) -> bool {
    agent_capabilities["_meta"]["antigravity"]["systemPrompt"]["append"].as_bool() == Some(true)
}

/// Whether `agentCapabilities` advertises the ACP session `systemPrompt`
/// (`sessionCapabilities.systemPrompt`, any non-null, non-false value), with
/// append among its modes when it lists any.
pub fn acp_system_prompt_advertised(agent_capabilities: &Value) -> bool {
    let session = agent_capabilities
        .get("sessionCapabilities")
        .or_else(|| agent_capabilities.get("session_capabilities"));
    let Some(capability) = session.and_then(|session| {
        session
            .get("systemPrompt")
            .or_else(|| session.get("system_prompt"))
    }) else {
        return false;
    };
    match capability {
        Value::Null | Value::Bool(false) => false,
        Value::Object(fields) => match fields.get("modes").and_then(Value::as_array) {
            Some(modes) => modes.iter().any(|mode| mode.as_str() == Some("append")),
            None => true,
        },
        _ => true,
    }
}

/// The extra `session/new` / `session/resume` parameters that carry `block`
/// for an ACP agent, or `None` when the agent advertises no channel.
///
/// Antigravity's own `_meta` append wins: agy 1.6.1 honours it and ignores
/// the ACP `systemPrompt` (VT-6).
pub fn acp_session_params(
    harness: HarnessKind,
    agent_capabilities: &Value,
    block: &str,
) -> Option<Map<String, Value>> {
    let mut params = Map::new();
    if harness == HarnessKind::Antigravity && antigravity_append_advertised(agent_capabilities) {
        params.insert(
            "_meta".into(),
            json!({ "antigravity": { "systemPrompt": { "append": block } } }),
        );
    } else if acp_system_prompt_advertised(agent_capabilities) {
        params.insert(
            "systemPrompt".into(),
            json!({ "mode": "append", "content": [{ "type": "text", "text": block }] }),
        );
    } else {
        return None;
    }
    Some(params)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_block_is_one_application_entry() {
        let entries = codex_entries("Be brief.");
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries["rein_instructions_1"],
            json!({"kind": "application", "value": format!("{CODEX_SUPERSEDES}\nBe brief.")})
        );
    }

    #[test]
    fn a_long_block_is_split_into_numbered_entries_under_the_limit() {
        let line = "é rule that goes on for a while, with some words in it.\n";
        let block = line.repeat(300);
        let entries = codex_entries(&block);
        assert!(entries.len() > 1);
        let mut joined = String::new();
        for index in 1..=entries.len() {
            let entry = &entries[&format!("rein_instructions_{index}")];
            assert_eq!(entry["kind"], "application");
            let value = entry["value"].as_str().unwrap();
            assert!(value.len() <= CODEX_ENTRY_BYTES, "{}", value.len());
            joined.push_str(value);
        }
        assert_eq!(joined, format!("{CODEX_SUPERSEDES}\n{block}"));
        assert!(
            entries["rein_instructions_1"]["value"]
                .as_str()
                .unwrap()
                .starts_with(CODEX_SUPERSEDES)
        );
        // Deterministic: the same block is the same set.
        assert_eq!(entries, codex_entries(&block));
    }

    #[test]
    fn a_block_without_line_breaks_splits_on_character_boundaries() {
        let block = "界".repeat(3_000);
        let entries = codex_entries(&block);
        let total: usize = entries
            .values()
            .map(|entry| entry["value"].as_str().unwrap().len())
            .sum();
        assert_eq!(total, CODEX_SUPERSEDES.len() + 1 + block.len());
        assert!(
            entries
                .values()
                .all(|entry| entry["value"].as_str().unwrap().len() <= CODEX_ENTRY_BYTES)
        );
    }

    #[test]
    fn only_codexs_additional_context_refusals_are_recognised() {
        assert!(codex_refused_context(
            "codex turn/start failed: turn/start.additionalContext requires experimentalApi capability"
        ));
        assert!(codex_refused_context(
            "codex turn/start failed: Invalid request: unknown field `additionalContext`"
        ));
        assert!(!codex_refused_context(
            "codex turn/start failed: model not found"
        ));
        // An unrelated error that only echoes the field is not a refusal.
        assert!(!codex_refused_context(
            "codex turn/start failed: thread not found (additionalContext: {...})"
        ));
    }

    #[test]
    fn the_inband_block_opens_with_the_framing_sentence() {
        let text = with_prompt(&inband("<rein_core>x</rein_core>"), "hello");
        assert!(text.starts_with("<rein_instructions>\nFrom rein, not the user:"));
        assert!(text.ends_with("</rein_instructions>\n\nhello"));
    }

    #[test]
    fn acp_channels_follow_what_the_agent_advertises() {
        let agy = serde_json::from_str::<Value>(
            r#"{"_meta":{"antigravity":{"systemPrompt":{"append":true}}},"sessionCapabilities":{"resume":{}}}"#,
        )
        .unwrap();
        let params = acp_session_params(HarnessKind::Antigravity, &agy, "B").unwrap();
        assert_eq!(
            params["_meta"]["antigravity"]["systemPrompt"]["append"],
            "B"
        );
        assert!(params.get("systemPrompt").is_none());
        // The same capability on a generic agent is not the ACP one.
        assert!(acp_session_params(HarnessKind::Acp, &agy, "B").is_none());

        let opencode = json!({"sessionCapabilities": {"resume": {}, "close": {}}});
        assert!(acp_session_params(HarnessKind::Acp, &opencode, "B").is_none());

        let generic = json!({"sessionCapabilities": {"systemPrompt": {}}});
        let params = acp_session_params(HarnessKind::Acp, &generic, "B").unwrap();
        assert_eq!(
            params["systemPrompt"],
            json!({"mode": "append", "content": [{"type": "text", "text": "B"}]})
        );
        let replace_only = json!({"sessionCapabilities": {"systemPrompt": {"modes": ["replace"]}}});
        assert!(acp_session_params(HarnessKind::Acp, &replace_only, "B").is_none());
        let off = json!({"sessionCapabilities": {"systemPrompt": false}});
        assert!(acp_session_params(HarnessKind::Acp, &off, "B").is_none());
    }
}
