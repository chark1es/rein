//! User-configured ACP agents ("local ACP commands").
//!
//! An ACP agent is any executable that speaks the Agent Client Protocol on
//! stdio. rein launches it directly, with a literal argument list and no shell,
//! so the same command a person would type works here unchanged. The daemon
//! persists the list in its data directory; these types are the wire shape the
//! settings screen and the new-thread picker read.
//!
//! A configured command is third-party code that runs with the daemon user's
//! privileges, which is why every write needs the `admin` scope. Installing
//! one from the public registry is in [`crate::provider_catalog`].

use std::collections::BTreeMap;

use crate::ts::TS;
use serde::{Deserialize, Serialize};

/// Where a configured agent is started.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AcpWorkingDir {
    /// The thread's workspace (the default).
    #[default]
    ThreadWorkspace,
    /// One fixed directory on the host.
    FixedPath {
        /// Absolute path of the directory.
        path: String,
    },
}

/// What a user configures for one ACP agent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AcpAgentSpec {
    /// Stable instance id: a lowercase slug, unique in this daemon.
    pub id: String,
    /// Display name shown in Settings and the new-thread picker.
    pub name: String,
    /// Executable name (resolved on `PATH`) or an absolute path.
    pub command: String,
    /// Literal arguments, one row per argument. No shell expansion.
    #[serde(default)]
    pub args: Vec<String>,
    /// Extra environment variables for the child process.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Where the agent starts.
    #[serde(default)]
    pub working_dir: AcpWorkingDir,
}

/// A configured agent and the installation facts this host knows.
///
/// This is the view-scoped shape: environment values are masked and the
/// literal argument list is omitted, because either can carry a credential.
/// The real configuration is only returned by the admin-scoped
/// [`crate::ClientRequest::GetAcpAgent`] request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AcpAgent {
    /// Stable instance id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Configured executable.
    pub command: String,
    /// Environment overrides, with each value masked.
    pub env: BTreeMap<String, String>,
    /// Working-directory policy.
    pub working_dir: AcpWorkingDir,
    /// Whether the executable resolves to an executable file on this host.
    pub installed: bool,
    /// Absolute executable path when it resolved.
    #[serde(default)]
    #[ts(optional)]
    pub path: Option<String>,
    /// Version the agent reported in `initialize`, when it ever reported one.
    #[serde(default)]
    #[ts(optional)]
    pub version: Option<String>,
    /// The ACP registry entry rein installed this agent from, when it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub registry_id: Option<String>,
    /// Models from the last successful probe, so a view-scoped device can
    /// offer them without starting the agent.
    #[serde(default)]
    pub models: Vec<AcpAgentModel>,
    /// Modes from the last successful probe.
    #[serde(default)]
    pub modes: Vec<AcpAgentMode>,
    // Thinking levels (the ACP `thought_level` option's values) from the last
    // successful probe. They describe the session's default model; empty when
    // the agent exposes no thinking-level option. A plain comment, kept last:
    // ts-rs writes a doc comment's field with a trailing space before it.
    #[allow(missing_docs)]
    #[serde(default)]
    pub efforts: Vec<String>,
}

/// One model an agent advertised over ACP.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AcpAgentModel {
    /// Model id passed back to the agent.
    pub id: String,
    /// Human label.
    pub name: String,
}

/// One mode an agent advertised over ACP.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AcpAgentMode {
    /// Mode id passed back to the agent.
    pub id: String,
    /// Human label.
    pub name: String,
    /// Optional longer description.
    #[serde(default)]
    #[ts(optional)]
    pub description: Option<String>,
}

/// The result of asking a configured agent to introduce itself.
///
/// A probe starts the command, performs the ACP `initialize` handshake and
/// opens a session so the models and modes the agent advertises can be shown.
/// `error` is set when the command exists but could not complete that exchange;
/// the configuration is still saved exactly as the user wrote it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AcpAgentProbe {
    /// Instance id probed.
    pub id: String,
    /// Whether the executable was found on this host.
    pub installed: bool,
    /// Absolute executable path when found.
    #[serde(default)]
    #[ts(optional)]
    pub path: Option<String>,
    /// Version from the agent's `initialize` reply.
    #[serde(default)]
    #[ts(optional)]
    pub version: Option<String>,
    /// Models the agent advertises.
    #[serde(default)]
    pub models: Vec<AcpAgentModel>,
    /// Modes the agent advertises.
    #[serde(default)]
    pub modes: Vec<AcpAgentMode>,
    /// Reasoning-effort values the agent advertises.
    ///
    /// Empty when the agent has no effort control. A thread that asks for an
    /// effort the agent never named cannot start a session, so a harness switch
    /// resolves this before it commits and drops an unsupported value.
    #[serde(default)]
    pub efforts: Vec<String>,
    /// The model the probe's session opened on (its `currentModelId`), which
    /// the picker starts on.
    #[serde(default)]
    #[ts(optional)]
    pub current_model: Option<String>,
    /// The reasoning level the probe's session opened on.
    #[serde(default)]
    #[ts(optional)]
    pub current_effort: Option<String>,
    /// Why the probe did not complete, when it did not.
    #[serde(default)]
    #[ts(optional)]
    pub error: Option<String>,
    // Whether the agent can load or resume a session (its `initialize`
    // capabilities). Such an agent continues a thread's conversation on the
    // model it was running, so "its default model" names nothing a resumed
    // thread can select. A plain comment, kept last: ts-rs writes a doc
    // comment's field with a trailing space before it.
    #[allow(missing_docs)]
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub resumes: bool,
}
