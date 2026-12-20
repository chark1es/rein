//! Codex's instruction channel (ADR-244): the stable block as
//! `turn/start.additionalContext` entries.
//!
//! Only a session the daemon handed a block (DL-56) on a Codex of at least
//! [`CODEX_MIN_VERSION`] has one; it asks for `experimentalApi` at
//! `initialize`. The set goes with the first turn after every spawn and the
//! first turn after any compaction: Codex records an identical set once
//! (VT-2), so a re-send costs nothing. A Codex that refuses the field gets the
//! same turn again with the block in its text, and the channel is off for the
//! rest of the session.

use serde_json::{Map, Value, json};

use crate::StableInstructions;
use crate::instruction_channel::{
    CODEX_MIN_VERSION, codex_entries, codex_refused_context, inband, with_prompt,
};

/// The instruction channel of one Codex session.
#[derive(Debug)]
pub(super) struct CodexChannel {
    block: StableInstructions,
    /// Whether this conversation may already hold another rein block (it was
    /// resumed or forked), so the set says it supersedes it.
    supersedes: bool,
    /// Codex refused the field; the block went in a message instead.
    refused: bool,
}

impl CodexChannel {
    /// The channel for a session, or `None` when there is no block or the
    /// CLI predates `additionalContext`.
    pub(super) fn new(
        block: Option<&StableInstructions>,
        version: &str,
        resumed: bool,
    ) -> Option<Self> {
        let block = block?;
        if !crate::versions::at_least(version, CODEX_MIN_VERSION) {
            return None;
        }
        Some(Self {
            block: block.clone(),
            supersedes: resumed,
            refused: false,
        })
    }

    /// Whether the channel still carries the block.
    pub(super) fn applied(&self) -> bool {
        !self.refused
    }

    /// The block's fingerprint.
    pub(super) fn fp(&self) -> &str {
        &self.block.fp
    }

    /// The `additionalContext` map for a turn that is due one.
    pub(super) fn entries(&self) -> Option<Map<String, Value>> {
        (!self.refused).then(|| codex_entries(&self.block.text, self.supersedes))
    }

    /// Whether `message` (a failed `turn/start`) is Codex refusing the field.
    /// The turn was not started.
    pub(super) fn refused_by(&self, message: &str) -> bool {
        !self.refused && codex_refused_context(message)
    }

    /// Turns the channel off and rewrites `params` for the re-send: no
    /// `additionalContext`, and the block in front of the first text input.
    pub(super) fn refuse(&mut self, params: &mut Value) {
        self.refused = true;
        if let Some(fields) = params.as_object_mut() {
            fields.remove("additionalContext");
        }
        prepend_text(params, &inband(&self.block.text));
    }
}

/// Puts `prefix` in front of the first text input of a `turn/start`, or adds
/// one when the turn has none (an attachment-only prompt).
fn prepend_text(params: &mut Value, prefix: &str) {
    let Some(input) = params["input"].as_array_mut() else {
        params["input"] = json!([{ "type": "text", "text": prefix }]);
        return;
    };
    match input
        .iter_mut()
        .find(|item| item["type"] == "text" && item["text"].is_string())
    {
        Some(item) => {
            let text = item["text"].as_str().unwrap_or_default().to_owned();
            item["text"] = Value::String(with_prompt(prefix, &text));
        }
        None => input.insert(0, json!({ "type": "text", "text": prefix })),
    }
}

/// Whether `frame` says the root thread compacted (or began to): a
/// `contextCompaction` item starting or completing, or `thread/compacted`.
/// A subagent thread's compaction is not the root conversation's.
pub(super) fn compaction_notice(frame: &Value, root: Option<&str>) -> bool {
    let params = &frame["params"];
    let ours = params["threadId"]
        .as_str()
        .is_none_or(|thread| root.is_none_or(|root| root == thread));
    let compaction = match frame["method"].as_str() {
        Some("thread/compacted") => true,
        Some("item/started" | "item/completed") => params["item"]["type"] == "contextCompaction",
        _ => false,
    };
    ours && compaction
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block() -> StableInstructions {
        StableInstructions {
            text: "<rein_core>x</rein_core>".into(),
            fp: "fp1".into(),
        }
    }

    #[test]
    fn no_block_or_an_old_codex_has_no_channel() {
        assert!(CodexChannel::new(None, "0.179.0", false).is_none());
        assert!(CodexChannel::new(Some(&block()), "0.178.9", false).is_none());
        assert!(CodexChannel::new(Some(&block()), "test", false).is_none());
        assert!(CodexChannel::new(Some(&block()), "0.179.0", false).is_some());
        assert!(CodexChannel::new(Some(&block()), "0.180.1-alpha.2", false).is_some());
    }

    #[test]
    fn a_resumed_conversation_says_the_set_supersedes_the_earlier_one() {
        let fresh = CodexChannel::new(Some(&block()), "0.179.0", false).unwrap();
        let resumed = CodexChannel::new(Some(&block()), "0.179.0", true).unwrap();
        let first = |channel: &CodexChannel| {
            channel.entries().unwrap()["rein_instructions_1"]["value"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        assert_eq!(first(&fresh), "<rein_core>x</rein_core>");
        assert!(first(&resumed).starts_with(
            "From rein: this supersedes the rein instructions given earlier in this conversation.\n"
        ));
    }

    #[test]
    fn a_refusal_moves_the_block_into_the_first_text_input() {
        let mut channel = CodexChannel::new(Some(&block()), "0.179.0", false).unwrap();
        let mut params = json!({
            "threadId": "t",
            "input": [{"type": "localImage", "path": "/a.png"}, {"type": "text", "text": "hi"}],
            "additionalContext": channel.entries().unwrap(),
        });
        assert!(channel.refused_by(
            "codex turn/start failed: turn/start.additionalContext requires experimentalApi capability"
        ));
        channel.refuse(&mut params);
        assert!(params.get("additionalContext").is_none());
        let text = params["input"][1]["text"].as_str().unwrap();
        assert!(text.starts_with("<rein_instructions>\nFrom rein, not the user:"));
        assert!(text.ends_with("</rein_instructions>\n\nhi"));
        assert!(!channel.applied());
        assert!(channel.entries().is_none());
        assert!(!channel.refused_by("additionalContext again"));

        let mut bare = json!({"input": [{"type": "mention", "name": "a", "path": "/a"}]});
        CodexChannel::new(Some(&block()), "0.179.0", false)
            .unwrap()
            .refuse(&mut bare);
        assert_eq!(bare["input"][0]["type"], "text");
        assert_eq!(bare["input"][1]["type"], "mention");
    }

    #[test]
    fn only_the_root_threads_compaction_counts() {
        let item = |method: &str, thread: &str, kind: &str| json!({"method": method, "params": {"threadId": thread, "item": {"type": kind}}});
        let root = Some("root");
        assert!(compaction_notice(
            &item("item/started", "root", "contextCompaction"),
            root
        ));
        assert!(compaction_notice(
            &item("item/completed", "root", "contextCompaction"),
            root
        ));
        assert!(!compaction_notice(
            &item("item/completed", "child", "contextCompaction"),
            root
        ));
        assert!(!compaction_notice(
            &item("item/completed", "root", "agentMessage"),
            root
        ));
        assert!(compaction_notice(
            &json!({"method": "thread/compacted", "params": {"threadId": "root"}}),
            root
        ));
    }
}
