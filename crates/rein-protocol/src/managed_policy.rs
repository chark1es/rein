//! What a daemon says about the administrator who manages its computer.
//!
//! The policy itself is a file only an administrator can write, enforced by
//! the daemon. Apps get this summary to explain why a change is refused. It
//! has no values: a locked setting's value is the one the setting shows.

use crate::HarnessKind;
use crate::ts::TS;
use serde::{Deserialize, Serialize};

/// How rein updates itself on a managed computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ManagedUpdateMode {
    /// The background check stays on.
    Auto,
    /// Only when a person asks.
    Manual,
    /// Never.
    Off,
}

/// The policy in force on a computer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ManagedPolicySummary {
    /// Who manages the computer.
    pub organization: String,
    /// Where to ask about it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub support_url: Option<String>,
    /// The settings nobody can change, by their names in the policy.
    #[serde(default)]
    pub locked_settings: Vec<String>,
    /// The only harnesses that run; absent allows every one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub allowed_harnesses: Option<Vec<HarnessKind>>,
    /// Whether people may add ACP agents of their own.
    pub user_agents: bool,
    /// Ids of the ACP agents the administrator defined.
    #[serde(default)]
    pub managed_agents: Vec<String>,
    /// Which built-in agents use an administrator's launch command.
    /// Paths, arguments and environment values are never sent to clients.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub managed_harnesses: Option<Vec<HarnessKind>>,
    /// An administrator provides the update feed. Its address stays local.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub managed_feed: Option<bool>,
    /// Pre-release updates are blocked on this computer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub stable_only: Option<bool>,
    /// How rein updates; absent leaves it to the person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub updates: Option<ManagedUpdateMode>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_summary_leaves_out_what_the_policy_does_not_say() {
        let summary = ManagedPolicySummary {
            organization: "Example Corp".into(),
            support_url: None,
            locked_settings: vec!["threads.moves".into()],
            allowed_harnesses: None,
            user_agents: true,
            managed_agents: Vec::new(),
            managed_harnesses: None,
            managed_feed: None,
            stable_only: None,
            updates: Some(ManagedUpdateMode::Off),
        };
        let value = serde_json::to_value(&summary).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "organization": "Example Corp",
                "locked_settings": ["threads.moves"],
                "user_agents": true,
                "managed_agents": [],
                "updates": "off",
            })
        );
        assert_eq!(
            serde_json::from_value::<ManagedPolicySummary>(value).unwrap(),
            summary
        );
    }
}
