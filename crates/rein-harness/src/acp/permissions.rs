//! How an agent's own permission controls map onto rein's modes.
//!
//! ACP leaves the meaning of a session "mode" to the agent. For most agents it
//! is a permission level, and [`AcpPermissions::Advertised`] reads its id with
//! rein's shared table. The agents rein knows by name are not all like that:
//! Kiro's modes are personas and its permission level is another option, pi's
//! adapter publishes thinking levels as modes, and fx's `auto` is a reviewed
//! mode rather than full access. Reading those with the shared table would
//! show one permission level and run another, so each names its control here.
//!
//! Every kind but `Advertised` fails closed: a level the agent does not offer
//! in this session refuses the start instead of leaving the agent as it is.

use rein_protocol::{AcpAgentMode, RuntimeMode};
use serde_json::Value;

use super::protocol::{AcpMode, config_choices, string_field};
use super::session::{mode_id_for, runtime_mode_for_id};

/// An agent's native value for one of rein's modes.
pub(crate) type ModeValue = (&'static str, RuntimeMode);

/// Where an agent's permission level is read and set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum AcpPermissions {
    /// The session modes, read with rein's shared table of ids.
    #[default]
    Advertised,
    /// The session modes, read with the agent's own ids.
    Modes(&'static [ModeValue]),
    /// A select in `configOptions` that is not the mode option.
    Option {
        /// The option's id.
        id: &'static str,
        /// Its values.
        values: &'static [ModeValue],
    },
    /// An argument when the process starts. The agent's in-session switch is
    /// not used (fx saves it as the person's own default).
    Launch {
        /// The flag the value follows.
        flag: &'static str,
        /// Its values.
        values: &'static [ModeValue],
    },
    /// The agent has one level and no control for it.
    Always(RuntimeMode),
}

impl AcpPermissions {
    /// Whether rein uses its shared table and rules for this agent.
    pub(crate) fn is_advertised(self) -> bool {
        self == Self::Advertised
    }

    /// Whether the level is fixed for the life of the process.
    pub(crate) fn fixed_at_start(self) -> bool {
        matches!(self, Self::Launch { .. } | Self::Always(_))
    }

    /// Whether a `current_mode_update` names the permission level. For an agent
    /// that keeps it in an option of its own, modes are something else.
    pub(crate) fn announced_as_mode(self) -> bool {
        match self {
            Self::Advertised | Self::Modes(_) | Self::Launch { .. } => true,
            Self::Option { .. } | Self::Always(_) => false,
        }
    }

    /// The arguments that start the agent in `mode`. Empty for an agent that
    /// is told in the session, and for a level it does not have: the session
    /// start refuses that one with a reason.
    pub(crate) fn launch_args(self, mode: RuntimeMode) -> Vec<String> {
        match self {
            Self::Launch { flag, values } => values
                .iter()
                .find(|(_, offered)| *offered == mode)
                .map(|(value, _)| vec![flag.to_owned(), (*value).to_owned()])
                .unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    /// The rein mode a native id stands for.
    pub(crate) fn runtime_mode(self, id: &str) -> Option<RuntimeMode> {
        match self {
            Self::Advertised => runtime_mode_for_id(id),
            Self::Modes(values) | Self::Option { values, .. } | Self::Launch { values, .. } => {
                values
                    .iter()
                    .find(|(value, _)| *value == id)
                    .map(|(_, mode)| *mode)
            }
            Self::Always(mode) => (id == mode_id_for(mode)).then_some(mode),
        }
    }

    /// Whether two native ids stand for the same level. An agent can take one
    /// spelling and report another (`accept_edits`, `acceptEdits`).
    pub(crate) fn same_level(self, left: &str, right: &str) -> bool {
        left == right
            || self
                .runtime_mode(left)
                .is_some_and(|level| self.runtime_mode(right) == Some(level))
    }

    /// Whether the native id may allow what `held` does not. One rein has no
    /// name for can allow anything, and nothing allows more than Full access.
    pub(crate) fn exceeds(self, id: &str, held: RuntimeMode) -> bool {
        held != RuntimeMode::FullAccess
            && self
                .runtime_mode(id)
                .is_none_or(|running| running.clamped_to(held) != running)
    }

    /// The id among `modes` that runs the agent in `mode`.
    pub(crate) fn mode_id(self, mode: RuntimeMode, modes: &[AcpMode]) -> Option<String> {
        modes
            .iter()
            .find(|advertised| self.runtime_mode(&advertised.id) == Some(mode))
            .map(|advertised| advertised.id.clone())
    }

    /// Replaces a session's modes with this agent's permission control, when
    /// that is something other than its session modes.
    pub(crate) fn normalize(
        self,
        config_options: &Value,
        modes: &mut Vec<AcpMode>,
        current: &mut Option<String>,
        config_id: &mut Option<String>,
    ) {
        match self {
            Self::Advertised | Self::Modes(_) => {}
            Self::Option { id, .. } => {
                let option = config_options.as_array().and_then(|options| {
                    options
                        .iter()
                        .find(|option| string_field(option, &["id"]).as_deref() == Some(id))
                });
                *modes = option
                    .map(|option| {
                        config_choices(option)
                            .into_iter()
                            .filter_map(|choice| {
                                let id = string_field(choice, &["value"])?;
                                let name = string_field(choice, &["name"]);
                                Some(AcpMode {
                                    name: name.unwrap_or_else(|| id.clone()),
                                    id,
                                    description: string_field(choice, &["description"]),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                *current = option
                    .and_then(|option| string_field(option, &["currentValue", "current_value"]));
                *config_id = option.map(|_| id.to_owned());
            }
            Self::Launch { values, .. } => {
                *modes = values.iter().map(|(value, _)| plain_mode(value)).collect();
                *config_id = None;
            }
            Self::Always(mode) => {
                let id = mode_id_for(mode);
                *modes = vec![plain_mode(id)];
                *current = Some(id.to_owned());
                *config_id = None;
            }
        }
    }

    /// What a probe reports as modes. The daemon and the app read mode ids
    /// with the shared table, so an agent with its own control is reported in
    /// that table's ids, and a level rein has no name for is left out.
    pub(crate) fn probe_modes(self, modes: &[AcpMode]) -> Vec<AcpAgentMode> {
        if self.is_advertised() {
            return modes
                .iter()
                .map(|mode| AcpAgentMode {
                    id: mode.id.clone(),
                    name: mode.name.clone(),
                    description: mode.description.clone(),
                })
                .collect();
        }
        let mut reported: Vec<AcpAgentMode> = Vec::new();
        for mode in modes {
            let Some(runtime_mode) = self.runtime_mode(&mode.id) else {
                continue;
            };
            let id = mode_id_for(runtime_mode);
            if !reported.iter().any(|known| known.id == id) {
                reported.push(AcpAgentMode {
                    id: id.to_owned(),
                    name: mode.name.clone(),
                    description: mode.description.clone(),
                });
            }
        }
        reported
    }

    /// The levels this session can run in, for a refusal's text.
    pub(crate) fn offered(self, modes: &[AcpMode]) -> String {
        let names: Vec<&str> = [
            RuntimeMode::ApprovalRequired,
            RuntimeMode::AutoAcceptEdits,
            RuntimeMode::Plan,
            RuntimeMode::FullAccess,
        ]
        .into_iter()
        .filter(|mode| self.mode_id(*mode, modes).is_some())
        .map(label)
        .collect();
        if names.is_empty() {
            "this version of the agent offers no permission control rein knows; update it".into()
        } else {
            format!("rein can run this agent in: {}", names.join(", "))
        }
    }
}

/// A permission mode's name in an error.
pub(crate) fn label(mode: RuntimeMode) -> &'static str {
    match mode {
        RuntimeMode::ApprovalRequired => "Approval required",
        RuntimeMode::AutoAcceptEdits => "Auto-accept edits",
        RuntimeMode::Plan => "Plan",
        RuntimeMode::FullAccess => "Full access",
    }
}

fn plain_mode(id: &str) -> AcpMode {
    AcpMode {
        id: id.to_owned(),
        name: id.to_owned(),
        description: None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::acp::AcpSessionInfo;

    const AUTOPILOT: AcpPermissions = AcpPermissions::Option {
        id: "autopilot",
        values: &[
            ("off", RuntimeMode::ApprovalRequired),
            ("on", RuntimeMode::FullAccess),
        ],
    };
    const LAUNCH: AcpPermissions = AcpPermissions::Launch {
        flag: "--permission-mode",
        values: &[
            ("ask", RuntimeMode::ApprovalRequired),
            ("full-access", RuntimeMode::FullAccess),
        ],
    };

    fn session(reply: Value, permissions: AcpPermissions) -> AcpSessionInfo {
        AcpSessionInfo::from_value(&reply, "s-1")
            .prefer_config_options()
            .with_permissions(permissions)
    }

    fn personas() -> Value {
        json!({
            "sessionId": "s-1",
            "configOptions": [
                {"type": "select", "id": "mode", "category": "mode", "currentValue": "vibe",
                 "options": [
                    {"value": "vibe", "name": "Default"},
                    {"value": "plan", "name": "Plan"}
                 ]},
                {"type": "select", "id": "autopilot", "currentValue": "on",
                 "options": [
                    {"value": "on", "name": "Autopilot"},
                    {"value": "off", "name": "Supervised"}
                 ]}
            ]
        })
    }

    #[test]
    fn a_separate_option_is_the_permission_control_not_the_personas() {
        let session = session(personas(), AUTOPILOT);
        assert_eq!(session.mode_config_id.as_deref(), Some("autopilot"));
        assert_eq!(session.current_mode_id.as_deref(), Some("on"));
        assert_eq!(
            AUTOPILOT
                .mode_id(RuntimeMode::ApprovalRequired, &session.modes)
                .as_deref(),
            Some("off")
        );
        // The persona called `plan` is not rein's Plan permission level.
        assert_eq!(AUTOPILOT.mode_id(RuntimeMode::Plan, &session.modes), None);
        let reported: Vec<String> = AUTOPILOT
            .probe_modes(&session.modes)
            .into_iter()
            .map(|mode| mode.id)
            .collect();
        assert_eq!(reported, ["auto", "default"]);
    }

    #[test]
    fn a_refreshed_option_list_keeps_the_permission_control() {
        let mut session = session(personas(), AUTOPILOT);
        let mut options = personas()["configOptions"].clone();
        options[1]["currentValue"] = json!("off");
        assert!(session.apply_config_at(1, options));
        assert_eq!(session.mode_config_id.as_deref(), Some("autopilot"));
        assert_eq!(session.current_mode_id.as_deref(), Some("off"));
    }

    #[test]
    fn another_spelling_is_the_same_level_and_an_unknown_one_may_allow_more() {
        let shared = AcpPermissions::Advertised;
        assert!(shared.same_level("accept_edits", "acceptEdits"));
        assert!(!shared.same_level("default", "auto"));
        // Two ids rein has no name for are not the same for that reason.
        assert!(!shared.same_level("one", "two"));
        assert!(shared.same_level("one", "one"));

        assert!(shared.exceeds("auto", RuntimeMode::ApprovalRequired));
        assert!(shared.exceeds("one", RuntimeMode::AutoAcceptEdits));
        assert!(!shared.exceeds("plan", RuntimeMode::ApprovalRequired));
        assert!(!shared.exceeds("one", RuntimeMode::FullAccess));
        // fx's reviewed `auto` is not one of its levels.
        assert!(LAUNCH.exceeds("auto", RuntimeMode::ApprovalRequired));
    }

    #[test]
    fn a_missing_option_offers_nothing() {
        let session = session(
            json!({"sessionId": "s-1", "modes": {
                "availableModes": [{"id": "default", "name": "Default"}],
                "currentModeId": "default"
            }}),
            AUTOPILOT,
        );
        assert!(session.modes.is_empty());
        assert!(AUTOPILOT.offered(&session.modes).contains("update it"));
    }

    #[test]
    fn a_launch_level_is_an_argument_and_ignores_the_agents_other_modes() {
        assert_eq!(
            LAUNCH.launch_args(RuntimeMode::FullAccess),
            ["--permission-mode", "full-access"]
        );
        assert!(LAUNCH.launch_args(RuntimeMode::Plan).is_empty());
        let session = session(
            json!({"sessionId": "s-1", "modes": {
                "availableModes": [{"id": "auto", "name": "Auto"}, {"id": "ask", "name": "Ask"}],
                "currentModeId": "ask"
            }}),
            LAUNCH,
        );
        // `auto` is a reviewed mode there, so it is never full access.
        assert_eq!(LAUNCH.runtime_mode("auto"), None);
        assert_eq!(session.current_mode_id.as_deref(), Some("ask"));
        assert!(LAUNCH.fixed_at_start());
    }

    #[test]
    fn an_agent_with_one_level_ignores_the_modes_it_lists() {
        let always = AcpPermissions::Always(RuntimeMode::FullAccess);
        let session = session(
            json!({"sessionId": "s-1", "modes": {
                "availableModes": [
                    {"id": "off", "name": "Thinking: off"},
                    {"id": "high", "name": "Thinking: high"}
                ],
                "currentModeId": "high"
            }}),
            always,
        );
        assert_eq!(session.current_mode_id.as_deref(), Some("auto"));
        assert_eq!(
            always.mode_id(RuntimeMode::ApprovalRequired, &session.modes),
            None
        );
        assert_eq!(always.probe_modes(&session.modes)[0].id, "auto");
        assert_eq!(
            always.offered(&session.modes),
            "rein can run this agent in: Full access"
        );
    }
}
