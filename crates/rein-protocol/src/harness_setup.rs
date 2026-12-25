//! Setting up harness CLIs from the app: install and sign in (ADR-116).
//!
//! The Welcome page lists each harness this daemon can run, installs a missing
//! one with its vendor's own installer, and drives the CLI's own sign-in. The
//! daemon runs every command; the view shows the exact command it runs, its
//! live output, and the sign-in link or device code the CLI produced. rein
//! never reads, stores or forwards the harness's credentials: success is the
//! CLI's own exit status and its own "am I signed in" answer.

use crate::ts::TS;
use serde::{Deserialize, Serialize};

use crate::{HarnessKind, HarnessOutputStream};

/// How a harness is signed in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HarnessSignInMethod {
    /// The daemon drives the CLI's own sign-in; the view shows its link and
    /// code ([`crate::ClientRequest::SignInHarness`]).
    InApp,
    /// The CLI signs in interactively only: the person runs this command in a
    /// terminal on the computer.
    Terminal {
        /// The command as a person would type it.
        command: String,
    },
}

/// One step of setting a harness up.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum HarnessSetupStep {
    /// Running the vendor's installer.
    Install,
    /// Running the CLI's own sign-in.
    SignIn,
}

/// What the CLI asked the person to do to sign in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct HarnessSignInPrompt {
    /// The vendor's sign-in page, as the CLI gave it. Always `https`.
    pub url: String,
    /// A code to enter on that page (a device-code sign-in), when there is one.
    #[ts(optional)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_code: Option<String>,
    /// Whether the page shows a code the person pastes back into rein
    /// ([`crate::ClientRequest::SubmitHarnessSignInCode`]).
    #[serde(default)]
    pub accepts_code: bool,
}

/// One harness on this computer, as far as setting it up goes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct HarnessSetupInfo {
    /// Which harness.
    pub harness: HarnessKind,
    /// Whether its CLI was found on this computer.
    pub installed: bool,
    /// The version it reported, when installed and known.
    #[ts(optional)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Whether the CLI says it is signed in. `None` when it was not asked
    /// (not installed, busy) or has no way to say.
    #[ts(optional)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_in: Option<bool>,
    /// The vendor's installer command this daemon would run, shown verbatim.
    /// `None` when rein knows no installer for this platform.
    #[ts(optional)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_command: Option<String>,
    /// How it signs in.
    pub sign_in: HarnessSignInMethod,
    /// The step running now, if any.
    #[ts(optional)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running: Option<HarnessSetupStep>,
    /// The sign-in prompt of a sign-in in progress, so a page opened later
    /// can still show the link and code.
    #[ts(optional)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<HarnessSignInPrompt>,
}

/// How one step ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum HarnessSetupOutcome {
    /// It worked: installed, or signed in.
    Done,
    /// It failed; the message says how.
    Failed,
    /// The person cancelled it; the command was stopped.
    Cancelled,
}

/// Live progress of an install or sign-in, outside the durable log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HarnessSetupEvent {
    /// A step started.
    Started {
        /// Harness being set up.
        harness: HarnessKind,
        /// The step.
        step: HarnessSetupStep,
        /// The command that runs, as a person would type it.
        command: String,
    },
    /// One line the command printed.
    Output {
        /// Harness being set up.
        harness: HarnessKind,
        /// The step.
        step: HarnessSetupStep,
        /// Stream the line came from.
        stream: HarnessOutputStream,
        /// The line, without its newline or terminal colour codes.
        line: String,
    },
    /// The CLI's sign-in link (and code) is ready.
    Prompt {
        /// Harness being signed in.
        harness: HarnessKind,
        /// What to show.
        prompt: HarnessSignInPrompt,
    },
    /// The step ended. `info` is the harness as it is now.
    Finished {
        /// Harness that was set up.
        harness: HarnessKind,
        /// The step.
        step: HarnessSetupStep,
        /// How it ended.
        outcome: HarnessSetupOutcome,
        /// A sentence for the person, safe to render verbatim.
        message: String,
        /// The harness after the step, re-detected.
        #[ts(optional)]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        info: Option<HarnessSetupInfo>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_round_trips_and_omits_empty_fields() {
        let info = HarnessSetupInfo {
            harness: HarnessKind::Codex,
            installed: false,
            version: None,
            signed_in: None,
            install_command: Some("curl -fsSL https://example.invalid | sh".into()),
            sign_in: HarnessSignInMethod::InApp,
            running: None,
            prompt: None,
        };
        let value = serde_json::to_value(&info).expect("serialize");
        assert!(value.get("version").is_none());
        assert!(value.get("running").is_none());
        assert_eq!(value["sign_in"]["kind"], "in_app");
        let back: HarnessSetupInfo = serde_json::from_value(value).expect("deserialize");
        assert_eq!(back, info);
    }

    #[test]
    fn events_are_tagged_by_type() {
        let event = HarnessSetupEvent::Prompt {
            harness: HarnessKind::ClaudeCode,
            prompt: HarnessSignInPrompt {
                url: "https://claude.ai/oauth".into(),
                user_code: None,
                accepts_code: true,
            },
        };
        let value = serde_json::to_value(&event).expect("serialize");
        assert_eq!(value["type"], "prompt");
        assert_eq!(value["harness"], "claude_code");
        assert!(value["prompt"].get("user_code").is_none());
    }
}
