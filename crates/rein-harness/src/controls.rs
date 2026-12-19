//! What a harness can change on a thread, and when.
//!
//! A thread's permission mode, model, reasoning effort and fast tier are not
//! uniform across adapters: Claude Code has a plan mode and an effort flag, Codex
//! has per-turn reasoning effort and a fast service tier, OpenCode has neither,
//! and a configured ACP agent advertises its own list at session start. This
//! module is the one place that says which harness offers which control, so the
//! daemon and the UI never offer a switch a harness cannot honour.

use std::collections::BTreeMap;

use rein_protocol::{HarnessKind, RuntimeMode};

/// The effort values Claude Code's `--effort` flag accepts.
pub const CLAUDE_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

/// The reasoning efforts Codex models advertise today.
///
/// Codex publishes the exact list per model; these are the values every current
/// coding model accepts, so the picker never shows an empty list for a model it
/// has not catalogued.
pub const CODEX_EFFORTS: &[&str] = &["minimal", "low", "medium", "high", "xhigh", "max", "ultra"];

/// Maps an ACP mode id the agent advertised onto rein's permission modes.
///
/// An id rein has no label for is not guessed: it is simply not offered. The
/// daemon's harness switch resolves an ACP agent's catalogue with this so the
/// switch drops a mode the agent never named instead of failing at session
/// start.
pub fn runtime_mode_for_acp_mode_id(id: &str) -> Option<RuntimeMode> {
    let id = id.trim().to_ascii_lowercase();
    match id.as_str() {
        "default" | "ask" | "manual" | "supervised" => Some(RuntimeMode::ApprovalRequired),
        "accept-edits" | "acceptedits" | "accept_edits" => Some(RuntimeMode::AutoAcceptEdits),
        "plan" | "read-only" | "readonly" => Some(RuntimeMode::Plan),
        "auto" | "full-access" | "full_access" | "bypass" | "bypasspermissions" => {
            Some(RuntimeMode::FullAccess)
        }
        _ => None,
    }
}

/// What one harness offers for a thread's settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadControls {
    /// Permission modes this harness can run in, in display order.
    pub modes: Vec<RuntimeMode>,
    /// Reasoning-effort values in the harness's own vocabulary; empty when the
    /// harness has no real effort control.
    pub efforts: Vec<String>,
    /// Whether the harness has a real fast tier.
    pub fast: bool,
    /// Whether a live session can switch the permission mode in place.
    pub switch_mode: bool,
    /// Whether a live session can switch the model in place.
    pub switch_model: bool,
    /// Whether a live session can switch reasoning effort in place.
    pub switch_effort: bool,
    /// Whether a live session can switch its fast tier in place.
    pub switch_fast: bool,
}

impl ThreadControls {
    /// Whether `mode` is one this harness can run in.
    pub fn offers_mode(&self, mode: RuntimeMode) -> bool {
        self.modes.contains(&mode)
    }

    /// Whether `effort` is one this harness accepts.
    pub fn offers_effort(&self, effort: &str) -> bool {
        self.efforts.iter().any(|value| value == effort)
    }
}

fn efforts(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_string()).collect()
}

/// The thread controls a built-in harness offers.
///
/// A configured ACP agent is the exception: its modes and efforts are
/// advertised by the agent at `session/new`, so this returns the rein modes it
/// may map and leaves the final check to the session (see
/// [`crate::SessionControls`]).
pub fn thread_controls(kind: HarnessKind) -> ThreadControls {
    match kind {
        HarnessKind::ClaudeCode => ThreadControls {
            modes: vec![
                RuntimeMode::ApprovalRequired,
                RuntimeMode::AutoAcceptEdits,
                RuntimeMode::Plan,
                RuntimeMode::FullAccess,
            ],
            efforts: efforts(CLAUDE_EFFORTS),
            fast: false,
            switch_mode: true,
            switch_model: true,
            // Applied to the live process with `apply_flag_settings`
            // (ADR-228); a CLI that cannot defers it to the next session.
            switch_effort: true,
            switch_fast: false,
        },
        HarnessKind::Codex => ThreadControls {
            modes: vec![
                RuntimeMode::ApprovalRequired,
                RuntimeMode::AutoAcceptEdits,
                RuntimeMode::FullAccess,
            ],
            efforts: efforts(CODEX_EFFORTS),
            fast: true,
            switch_mode: true,
            switch_model: true,
            switch_effort: true,
            switch_fast: true,
        },
        HarnessKind::Opencode => ThreadControls {
            modes: vec![
                RuntimeMode::ApprovalRequired,
                RuntimeMode::AutoAcceptEdits,
                RuntimeMode::FullAccess,
            ],
            efforts: Vec::new(),
            fast: false,
            switch_mode: true,
            switch_model: true,
            switch_effort: false,
            switch_fast: false,
        },
        // Antigravity's stream-json fallback has a real plan mode; its ACP
        // transport only offers plan when the agent advertises it, which the
        // session checks before ignoring the request.
        HarnessKind::Antigravity => ThreadControls {
            modes: vec![
                RuntimeMode::ApprovalRequired,
                RuntimeMode::AutoAcceptEdits,
                RuntimeMode::Plan,
                RuntimeMode::FullAccess,
            ],
            efforts: Vec::new(),
            fast: false,
            switch_mode: true,
            switch_model: true,
            switch_effort: false,
            switch_fast: false,
        },
        // A configured ACP agent names its own modes. Plan is included so a
        // client can ask for it; the session refuses it when the agent does not
        // advertise a plan mode.
        HarnessKind::Acp => ThreadControls {
            modes: vec![
                RuntimeMode::ApprovalRequired,
                RuntimeMode::AutoAcceptEdits,
                RuntimeMode::Plan,
                RuntimeMode::FullAccess,
            ],
            efforts: Vec::new(),
            fast: false,
            switch_mode: true,
            switch_model: true,
            switch_effort: true,
            switch_fast: false,
        },
    }
}

/// What one live session can switch, as the agent itself advertised it.
///
/// An adapter returns this when its catalogue only exists at runtime (a
/// configured ACP agent, for example). Values here override
/// [`thread_controls`] for that session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionControls {
    /// Permission modes the session advertised, mapped to rein's vocabulary.
    pub modes: Vec<RuntimeMode>,
    /// Model ids the session advertised, when it named a catalogue.
    pub models: Option<Vec<String>>,
    /// The model the session is actually running, when the adapter knows it.
    ///
    /// A resumed ACP session keeps the model the agent restored, which may not
    /// be the id the thread asked for (the `default` alias, or a catalogue that
    /// changed): the daemon shows this one in the summary instead of an alias
    /// the agent has already resolved.
    pub current_model: Option<String>,
    /// Model ids that mean "the agent's own default" to this adapter.
    ///
    /// A request for one of these is valid even when the advertised catalogue
    /// does not list it: the alias names the agent's own choice, not a model.
    /// Empty for an adapter without such an alias.
    pub default_models: Vec<String>,
    /// Reasoning-effort values the session advertised; empty when it has no
    /// real effort control.
    pub efforts: Vec<String>,
    /// Whether the session's current model offers a fast tier, when known.
    ///
    /// `None` is the honest answer when the catalogue names no entry for the
    /// model (a CLI that dropped it) or the adapter has no such catalogue: the
    /// tier is unknown, so the row is not offered and a request is not refused
    /// on a guess.
    pub fast: Option<bool>,
    /// Which advertised models the catalogue says offer a fast tier.
    ///
    /// A catalogue that names every model's options (Codex's `model/list`)
    /// answers for each one, not only the model the session runs. The daemon
    /// keeps these answers beside the model list, so a thread switched to
    /// another model while no session is live still knows whether that model
    /// has a tier instead of guessing from the harness.
    pub fast_by_model: BTreeMap<String, bool>,
    /// Whether this session can switch its permission mode in place.
    pub switch_mode: bool,
    /// Whether this session can switch its model in place.
    pub switch_model: bool,
    /// Whether this session can switch its reasoning effort in place.
    pub switch_effort: bool,
    /// Whether this session can switch its fast tier in place.
    pub switch_fast: bool,
    /// Orders snapshots of one session's controls: a later snapshot never has
    /// a lower version. The daemon reads controls from more than one task, and
    /// keeps an older snapshot from replacing a newer one it already stored.
    /// An ACP session reports the sequence of the option list it applied; an
    /// adapter whose controls only change on request reports `0`.
    pub version: u64,
    /// Whether a later start with this session's id continues it (an ACP
    /// agent that can load or resume a session), and so keeps the model it
    /// was running rather than starting on the agent's default.
    pub resumes: bool,
}

impl Default for SessionControls {
    /// A session that advertised nothing and can switch nothing: the safe
    /// default for an adapter that must restart to apply a setting.
    fn default() -> Self {
        Self {
            modes: Vec::new(),
            models: None,
            current_model: None,
            default_models: Vec::new(),
            efforts: Vec::new(),
            fast: None,
            fast_by_model: BTreeMap::new(),
            switch_mode: false,
            switch_model: false,
            switch_effort: false,
            switch_fast: false,
            version: 0,
            resumes: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_is_offered_only_where_the_harness_has_it() {
        assert!(thread_controls(HarnessKind::ClaudeCode).offers_mode(RuntimeMode::Plan));
        assert!(!thread_controls(HarnessKind::Codex).offers_mode(RuntimeMode::Plan));
        assert!(!thread_controls(HarnessKind::Opencode).offers_mode(RuntimeMode::Plan));
    }

    #[test]
    fn effort_and_fast_are_offered_only_where_real() {
        let claude = thread_controls(HarnessKind::ClaudeCode);
        assert!(claude.offers_effort("xhigh"));
        assert!(!claude.fast);
        assert!(
            claude.switch_effort,
            "Claude Code takes an effort change on the live process (ADR-228)"
        );
        let codex = thread_controls(HarnessKind::Codex);
        assert!(codex.offers_effort("ultra"));
        assert!(
            codex.offers_effort("minimal"),
            "Codex's minimal reasoning effort is part of every current model's list"
        );
        assert!(codex.fast);
        assert!(codex.switch_effort && codex.switch_fast);
        assert!(thread_controls(HarnessKind::Opencode).efforts.is_empty());
        assert!(!thread_controls(HarnessKind::Antigravity).fast);
    }
}
