//! Suggested next prompt (ADR-143).
//!
//! After a turn of Claude Code or Codex completes, the harness predicts the
//! message the person will send next. Each harness does it the way T3 Code
//! drives it, so the request reuses the conversation's prompt cache:
//!
//! - Claude Code is started with `--prompt-suggestions`; after each turn the
//!   CLI itself writes a `prompt_suggestion` frame (and skips the first turn
//!   and accounts near their limits on its own).
//! - Codex is asked with the app-server's `thread/sample` request (an
//!   experimental method, Codex 0.165 and newer), which forks the loaded
//!   conversation for one short, cached reply.
//!
//! The daemon owns the policy: the machine's **Suggest next prompt** setting
//! and its account-limit metering. It hands an adapter a [`PromptSuggestions`]
//! gate in [`crate::SessionSpec`]; an adapter asks it right before it spends a
//! request, so a setting turned off or an account that got close to its limit
//! stops the next suggestion without restarting the session.

use std::sync::Arc;

use rein_protocol::HarnessKind;

/// The oldest Claude Code that takes `--prompt-suggestions`.
///
/// Checked against 2.1.341, the oldest build on hand that has the flag; an
/// older CLI would refuse to start on an unknown option, so it gets no
/// suggestions instead.
pub const MIN_CLAUDE_VERSION: &str = "2.1.341";

/// The oldest Codex whose app-server answers `thread/sample` (T3 Code's floor).
pub const MIN_CODEX_VERSION: &str = "0.165.0";

/// What Codex is asked when it samples a suggestion (T3 Code's prompt).
pub const CODEX_SAMPLE_PROMPT: &str = "Predict the next message the user will send in this conversation. Reply with only that message, written as the user would type it, in under 20 words. Do not use tools. If there is no clear next step, reply with nothing.";

/// The longest suggestion kept, in characters. Suggestions are short; a reply
/// longer than this is not a prompt prediction.
pub const MAX_SUGGESTION_CHARS: usize = 400;

/// The daemon's answer to "may this session spend a request on a suggestion
/// now?".
pub trait PromptSuggestionPolicy: Send + Sync {
    /// Whether a suggestion may be made now. Must not block: it is asked from
    /// an adapter's reader task.
    fn allow(&self) -> bool;
}

/// A session's gate for suggested prompts.
///
/// `None` in [`crate::SessionSpec::prompt_suggestions`] means the session never
/// suggests (the setting was off when it started, the thread is a subagent, or
/// the harness has no such request). Two gates compare equal only when they
/// are the same gate.
#[derive(Clone)]
pub struct PromptSuggestions(Arc<dyn PromptSuggestionPolicy>);

impl PromptSuggestions {
    /// Wraps the daemon's policy.
    pub fn new(policy: Arc<dyn PromptSuggestionPolicy>) -> Self {
        Self(policy)
    }

    /// A gate that always allows (tests and tools).
    pub fn always() -> Self {
        struct Always;
        impl PromptSuggestionPolicy for Always {
            fn allow(&self) -> bool {
                true
            }
        }
        Self(Arc::new(Always))
    }

    /// A gate that never allows (tests and tools).
    pub fn never() -> Self {
        struct Never;
        impl PromptSuggestionPolicy for Never {
            fn allow(&self) -> bool {
                false
            }
        }
        Self(Arc::new(Never))
    }

    /// Whether a suggestion may be made now.
    pub fn allow(&self) -> bool {
        self.0.allow()
    }
}

impl std::fmt::Debug for PromptSuggestions {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("PromptSuggestions(..)")
    }
}

impl PartialEq for PromptSuggestions {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for PromptSuggestions {}

/// Whether `kind` can suggest a next prompt at all.
pub fn supported(kind: HarnessKind) -> bool {
    matches!(kind, HarnessKind::ClaudeCode | HarnessKind::Codex)
}

/// Whether the installed `version` of `kind` can suggest a next prompt.
///
/// An unknown version is treated as too old: guessing wrong would make Claude
/// Code refuse to start.
pub fn version_supported(kind: HarnessKind, version: &str) -> bool {
    match kind {
        HarnessKind::ClaudeCode => crate::versions::at_least(version, MIN_CLAUDE_VERSION),
        HarnessKind::Codex => crate::versions::at_least(version, MIN_CODEX_VERSION),
        _ => false,
    }
}

/// The suggestion a harness produced, cleaned, or `None` when it is not one.
///
/// Trims it and drops an empty reply, one longer than
/// [`MAX_SUGGESTION_CHARS`], and one that imitates a delegated task's
/// completion message (T3 Code's filter: those arrive as user input, so a
/// prediction can copy them).
pub fn clean(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty()
        || text.chars().count() > MAX_SUGGESTION_CHARS
        || text.starts_with("Delegated task")
    {
        return None;
    }
    Some(text.to_owned())
}

/// Whether `suggestion` repeats `prompt`, a prompt that carried
/// attachments (T3 Code's `repeatsAttachmentPrompt`).
///
/// Taking a suggestion fills in only text, so offering "the same again"
/// after a prompt with images would send the words without the files.
/// Compared trimmed and without regard to case.
pub fn repeats_attachment_prompt(prompt: Option<&str>, suggestion: &str) -> bool {
    prompt.is_some_and(|prompt| prompt.trim().to_lowercase() == suggestion.trim().to_lowercase())
}

/// The text of a prompt as [`repeats_attachment_prompt`] remembers it: the
/// prompt when it carried attachments, else `None`.
pub fn attachment_prompt(text: &str, attachments: usize) -> Option<String> {
    (attachments > 0).then(|| text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_repeat_of_a_prompt_with_attachments_is_not_a_suggestion() {
        let with_files = attachment_prompt("Fix this screenshot", 1);
        assert!(repeats_attachment_prompt(
            with_files.as_deref(),
            "fix this SCREENSHOT "
        ));
        assert!(!repeats_attachment_prompt(
            with_files.as_deref(),
            "now run the tests"
        ));
        // Without attachments a repeat loses nothing.
        let plain = attachment_prompt("Fix this screenshot", 0);
        assert!(!repeats_attachment_prompt(
            plain.as_deref(),
            "Fix this screenshot"
        ));
    }

    #[test]
    fn cleans_suggestions() {
        assert_eq!(
            clean("  run the tests \n").as_deref(),
            Some("run the tests")
        );
        assert_eq!(clean("   "), None);
        assert_eq!(clean("Delegated task finished: ..."), None);
        assert_eq!(clean(&"a".repeat(MAX_SUGGESTION_CHARS + 1)), None);
        assert!(clean(&"a".repeat(MAX_SUGGESTION_CHARS)).is_some());
    }

    #[test]
    fn version_floors() {
        assert!(version_supported(HarnessKind::ClaudeCode, "2.1.341"));
        assert!(version_supported(HarnessKind::ClaudeCode, "2.2.0"));
        assert!(!version_supported(HarnessKind::ClaudeCode, "2.1.340"));
        assert!(!version_supported(HarnessKind::ClaudeCode, ""));
        assert!(version_supported(HarnessKind::Codex, "0.165.0"));
        assert!(version_supported(HarnessKind::Codex, "0.177.3"));
        assert!(!version_supported(HarnessKind::Codex, "0.164.9"));
        assert!(!version_supported(HarnessKind::Opencode, "9.9.9"));
    }

    #[test]
    fn gates_compare_by_identity() {
        let one = PromptSuggestions::always();
        let same = one.clone();
        assert_eq!(one, same);
        assert_ne!(one, PromptSuggestions::always());
        assert!(one.allow());
        assert!(!PromptSuggestions::never().allow());
    }
}
