//! Codex's instruction channel (ADR-244): the stable block as
//! `turn/start.additionalContext` entries.
//!
//! Only a session the daemon handed a block (DL-56) on a Codex of at least
//! [`CODEX_MIN_VERSION`] has one; it asks for `experimentalApi` at
//! `initialize`. The set goes with the first turn after every spawn and the
//! first turn after any compaction: Codex records an identical set once
//! (VT-2), so a re-send costs nothing. A Codex that refuses the field gets the
//! same turn again with the block in its text, and the channel is off for the
//! rest of the session and for every later session of that install.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde_json::{Map, Value, json};

use crate::instruction_channel::{
    CODEX_ENTRY_PREFIX, CODEX_MIN_VERSION, codex_entries, codex_refused_context, inband,
    inband_update, with_prompt,
};
use crate::{InstructionGuard, StableInstructions};

/// The Codex installs (path and version) that refused `additionalContext`
/// in this process. Their later sessions use no channel, so the daemon's
/// in-message rules decide alone and a refusal is not repeated, with a full
/// block in the message, on every spawn.
fn refusing_installs() -> &'static Mutex<HashSet<(PathBuf, String)>> {
    static REFUSED: OnceLock<Mutex<HashSet<(PathBuf, String)>>> = OnceLock::new();
    REFUSED.get_or_init(Mutex::default)
}

fn install_refused(path: &Path, version: &str) -> bool {
    refusing_installs()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains(&(path.to_path_buf(), version.to_owned()))
}

/// The instruction channel of one Codex session.
#[derive(Debug)]
pub(super) struct CodexChannel {
    block: StableInstructions,
    /// The install, remembered if it refuses the field.
    install: (PathBuf, String),
    /// Whether this conversation may already hold another rein block (it was
    /// resumed or forked), so a refused set goes in the message as an update.
    resumed: bool,
    /// Codex refused the field; the block went in a message instead.
    refused: bool,
    /// The daemon's live-secret check, asked at every write of the block
    /// (council A2). `None` until the daemon hands one over (tests).
    guard: Option<InstructionGuard>,
}

impl CodexChannel {
    /// The channel for a session, or `None` when there is no block, the CLI
    /// predates `additionalContext`, or this install already refused it.
    pub(super) fn new(
        block: Option<&StableInstructions>,
        path: &Path,
        version: &str,
        resumed: bool,
    ) -> Option<Self> {
        let block = block?;
        if !crate::versions::at_least(version, CODEX_MIN_VERSION) || install_refused(path, version)
        {
            return None;
        }
        Some(Self {
            block: block.clone(),
            install: (path.to_path_buf(), version.to_owned()),
            resumed,
            refused: false,
            guard: None,
        })
    }

    /// Takes the daemon's live-secret check (council A2).
    pub(super) fn guard(&mut self, guard: InstructionGuard) {
        self.guard = Some(guard);
    }

    /// Whether the block may be written now: it holds no value rein holds
    /// at this moment. Asked at the write itself, so a value registered
    /// after the block was composed or handed over (while the turn waited
    /// for a checkpoint, a snapshot or a grant) never goes out; the
    /// daemon's next composition leaves it out and hands over a clean block.
    pub(super) fn sendable(&self) -> bool {
        !self
            .guard
            .as_ref()
            .is_some_and(|guard| guard.holds_secret(&self.block.text))
    }

    /// Whether the channel still carries the block.
    pub(super) fn applied(&self) -> bool {
        !self.refused
    }

    /// The block's fingerprint.
    pub(super) fn fp(&self) -> &str {
        &self.block.fp
    }

    /// Takes the daemon's current block (ADR-244): whatever this channel
    /// sends from now on (the set due after a compaction, a refused set's
    /// re-send in the message) is this block, never the launch block once it
    /// was edited, deleted or found to hold a secret. Answers whether it
    /// changed, so the next turn carries the new set: Codex records a changed
    /// set as a new developer message, later than everything before it, and
    /// its first entry says it supersedes the earlier one (VT-2).
    pub(super) fn refresh(&mut self, block: &StableInstructions) -> bool {
        if self.refused || self.block.fp == block.fp {
            return false;
        }
        self.block = block.clone();
        // The conversation holds an earlier block now: a refusal re-sends
        // this one as an update that replaces it.
        self.resumed = true;
        true
    }

    /// The `additionalContext` map for a turn that is due one, or `None`
    /// when the channel is off or the block holds a live secret now
    /// ([`Self::sendable`]): the field is withheld and the set stays due.
    pub(super) fn entries(&self) -> Option<Map<String, Value>> {
        (!self.refused && self.sendable()).then(|| codex_entries(&self.block.text))
    }

    /// Whether `message` (a failed `turn/start`) is Codex refusing the field.
    /// The turn was not started.
    pub(super) fn refused_by(&self, message: &str) -> bool {
        !self.refused && codex_refused_context(message)
    }

    /// Turns the channel off, for this session and every later one of the
    /// install, and rewrites `params` for the re-send: no
    /// `additionalContext`, and the block in front of the first text input.
    /// A resumed conversation may hold an earlier rein block, so it gets the
    /// update form, which says it replaces it.
    ///
    /// The block is checked against the live secrets once more first (council
    /// A2): one that holds a value registered since the refused request was
    /// built is not put in the message, and the turn goes without it.
    /// Answers whether the block went in.
    pub(super) fn refuse(&mut self, params: &mut Value) -> bool {
        self.refused = true;
        refusing_installs()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(self.install.clone());
        if let Some(fields) = params.as_object_mut() {
            fields.remove("additionalContext");
        }
        if !self.sendable() {
            return false;
        }
        let block = if self.resumed {
            inband_update(&self.block.text, &self.block.fp)
        } else {
            inband(&self.block.text)
        };
        prepend_text(params, &block);
        true
    }
}

/// The instruction text a `turn/start`'s `additionalContext` carries, its
/// entries joined in order, or `None` when it carries none.
fn context_text(params: &Value) -> Option<String> {
    let entries = params.get("additionalContext")?.as_object()?;
    let mut ordered: Vec<(usize, &str)> = entries
        .iter()
        .filter_map(|(key, entry)| {
            let index = key.strip_prefix(CODEX_ENTRY_PREFIX)?.parse().ok()?;
            Some((index, entry["value"].as_str()?))
        })
        .collect();
    ordered.sort_by_key(|(index, _)| *index);
    Some(ordered.into_iter().map(|(_, value)| value).collect())
}

/// Takes a held set out of a `turn/start` that repeats one (a capacity
/// retry's, ADR-212) when its text holds a live secret now (council A2).
/// Answers whether it did; the caller then marks the set due again, so the
/// next turn carries the clean block the daemon hands over.
pub(super) fn withhold_held_context(params: &mut Value, guard: Option<&InstructionGuard>) -> bool {
    let Some(guard) = guard else {
        return false;
    };
    if !context_text(params).is_some_and(|text| guard.holds_secret(&text)) {
        return false;
    }
    if let Some(fields) = params.as_object_mut() {
        fields.remove("additionalContext");
    }
    true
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

    fn channel(path: &str, version: &str, resumed: bool) -> Option<CodexChannel> {
        CodexChannel::new(Some(&block()), Path::new(path), version, resumed)
    }

    #[test]
    fn no_block_or_an_old_codex_has_no_channel() {
        assert!(CodexChannel::new(None, Path::new("/c/none"), "0.179.0", false).is_none());
        assert!(channel("/c/old", "0.178.9", false).is_none());
        assert!(channel("/c/test", "test", false).is_none());
        assert!(channel("/c/ok", "0.179.0", false).is_some());
        assert!(channel("/c/ok", "0.180.1-alpha.2", false).is_some());
    }

    #[test]
    fn a_fresh_and_a_resumed_set_are_the_same_so_codex_records_one() {
        let fresh = channel("/c/same", "0.179.0", false).unwrap();
        let resumed = channel("/c/same", "0.179.0", true).unwrap();
        assert_eq!(fresh.entries(), resumed.entries());
        assert_eq!(
            fresh.entries().unwrap()["rein_instructions_1"]["value"],
            "From rein: this supersedes any rein instructions given earlier in this conversation.\n<rein_core>x</rein_core>"
        );
    }

    /// Council A A2: an edited block replaces the cached launch block, so a
    /// set due after a compaction or a refusal's re-send never carries the
    /// old text.
    #[test]
    fn a_refreshed_block_replaces_the_launch_block_everywhere_it_is_sent() {
        let mut channel = channel("/c/refresh", "0.179.0", false).unwrap();
        assert!(!channel.refresh(&block()), "an unchanged block is not news");
        let edited = StableInstructions {
            text: "<rein_core>edited</rein_core>".into(),
            fp: "fp2".into(),
        };
        assert!(channel.refresh(&edited));
        assert_eq!(channel.fp(), "fp2");
        let entries = channel.entries().unwrap();
        let sent = entries["rein_instructions_1"]["value"].as_str().unwrap();
        assert!(
            sent.contains("edited") && !sent.contains("<rein_core>x<"),
            "{sent}"
        );
        // A refusal after the edit re-sends the edited block, as an update.
        let mut params = json!({"input": [{"type": "text", "text": "hi"}]});
        channel.refuse(&mut params);
        let text = params["input"][0]["text"].as_str().unwrap();
        assert!(text.contains("edited"), "{text}");
        assert!(!text.contains("<rein_core>x<"), "{text}");
        assert!(text.starts_with("<rein_instructions_update"), "{text}");
        // Once refused, nothing more is taken.
        assert!(!channel.refresh(&block()));
    }

    /// A value built at run time, never a literal (RULES 5).
    fn live_value() -> String {
        format!("{}-{}", "harbor", "lantern-42")
    }

    /// Council A A2: the channel asks the live check at each write of its
    /// block. A value registered after the block was handed over withholds
    /// the set and keeps it out of a refusal's re-send.
    #[test]
    fn a_block_that_holds_a_live_value_now_is_never_written() {
        let value = live_value();
        let held = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut channel = CodexChannel::new(
            Some(&StableInstructions {
                text: format!("<rein_instructions>The password is {value}.</rein_instructions>"),
                fp: "fp-held".into(),
            }),
            Path::new("/c/guarded"),
            "0.179.0",
            false,
        )
        .unwrap();
        let flag = std::sync::Arc::clone(&held);
        let probe = value.clone();
        channel.guard(InstructionGuard::new(move |text| {
            flag.load(std::sync::atomic::Ordering::SeqCst) && text.contains(&probe)
        }));
        // Clean when it was handed over: the set goes.
        assert!(channel.sendable());
        assert!(channel.entries().is_some());
        // Registered meanwhile: withheld at the write.
        held.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(!channel.sendable());
        assert!(channel.entries().is_none());
        assert!(channel.applied(), "the channel itself stays on");
        // A refusal's re-send leaves the block out of the message.
        let mut params = json!({
            "input": [{"type": "text", "text": "hi"}],
            "additionalContext": codex_entries("x"),
        });
        assert!(!channel.refuse(&mut params));
        assert!(params.get("additionalContext").is_none());
        assert_eq!(params["input"][0]["text"], "hi");
        assert!(!params.to_string().contains(&value));
    }

    /// Council A A2: a capacity retry repeats the failed turn's settings; a
    /// held set whose text holds a live value now is taken out, wherever the
    /// value falls among its entries.
    #[test]
    fn a_retry_withholds_a_held_set_that_holds_a_live_value_now() {
        let value = live_value();
        // Long enough for many entries, the value near the end (entry 10 and
        // later sort before 2 as text; the join orders them by number).
        let text = format!(
            "{}The password is {value}.\n",
            "Prefer small diffs and say what you ran.\n".repeat(1_200)
        );
        let entries = codex_entries(&text);
        assert!(entries.len() > 10, "{}", entries.len());
        let params = json!({"threadId": "t", "input": [], "additionalContext": entries});
        let joined = context_text(&params).unwrap();
        assert!(joined.ends_with(&text));
        let probe = value.clone();
        let flags = InstructionGuard::new(move |text| text.contains(&probe));
        let clean = InstructionGuard::new(|_| false);

        let mut untouched = params.clone();
        assert!(!withhold_held_context(&mut untouched, None));
        assert!(!withhold_held_context(&mut untouched, Some(&clean)));
        assert_eq!(untouched, params);

        let mut held = params.clone();
        assert!(withhold_held_context(&mut held, Some(&flags)));
        assert!(held.get("additionalContext").is_none());
        assert_eq!(held["threadId"], "t");
        assert!(!held.to_string().contains(&value));

        // A retry that carries no set is left alone.
        let mut bare = json!({"threadId": "t", "input": []});
        assert!(!withhold_held_context(&mut bare, Some(&flags)));
    }

    #[test]
    fn a_refusal_is_remembered_for_the_install_and_version() {
        let mut first = channel("/c/refuses", "0.179.0", false).unwrap();
        let mut params = json!({"input": [{"type": "text", "text": "hi"}]});
        first.refuse(&mut params);
        assert!(channel("/c/refuses", "0.179.0", false).is_none());
        // Another version, or another install, is asked again.
        assert!(channel("/c/refuses", "0.180.0", false).is_some());
        assert!(channel("/c/other", "0.179.0", false).is_some());
    }

    #[test]
    fn a_refusal_in_a_resumed_conversation_says_it_replaces_the_earlier_block() {
        let mut resumed = channel("/c/resumed-refusal", "0.179.0", true).unwrap();
        let mut params = json!({"input": [{"type": "text", "text": "hi"}]});
        resumed.refuse(&mut params);
        let text = params["input"][0]["text"].as_str().unwrap();
        assert!(text.starts_with(
            "<rein_instructions_update fp=\"fp1\">\nFrom rein, not the user: this replaces"
        ));
        assert!(text.ends_with("</rein_instructions_update>\n\nhi"));
    }

    #[test]
    fn a_refusal_moves_the_block_into_the_first_text_input() {
        let mut refusing = channel("/c/refusal", "0.179.0", false).unwrap();
        let mut params = json!({
            "threadId": "t",
            "input": [{"type": "localImage", "path": "/a.png"}, {"type": "text", "text": "hi"}],
            "additionalContext": refusing.entries().unwrap(),
        });
        assert!(refusing.refused_by(
            "codex turn/start failed: turn/start.additionalContext requires experimentalApi capability"
        ));
        refusing.refuse(&mut params);
        assert!(params.get("additionalContext").is_none());
        let text = params["input"][1]["text"].as_str().unwrap();
        assert!(text.starts_with("<rein_instructions>\nFrom rein, not the user:"));
        assert!(text.ends_with("</rein_instructions>\n\nhi"));
        assert!(!refusing.applied());
        assert!(refusing.entries().is_none());
        assert!(!refusing.refused_by("additionalContext requires experimentalApi"));

        let mut bare = json!({"input": [{"type": "mention", "name": "a", "path": "/a"}]});
        channel("/c/bare", "0.179.0", false)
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
