//! Agents rein knows how to run, and the public ACP registry.
//!
//! The provider catalog is rein's own list: how each named agent is started,
//! which permission levels it can really run in, and what rein cannot do with
//! it. The registry is a public list of agents. Installing from it runs
//! third-party code, so it takes two requests: a plan that says exactly what
//! would be downloaded, from where and how it would be started, and an install
//! that names that plan. A plan that no longer matches is refused.

use crate::acp_agent::AcpAgentSpec;
use crate::common::RuntimeMode;
use crate::ts::TS;
use serde::{Deserialize, Serialize};

/// Something rein cannot do with an agent, or a person should know first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ProviderLimitation {
    /// The vendor calls its ACP support a preview or an experiment.
    PreviewProtocol,
    /// Runs through an adapter the vendor does not make.
    CommunityAdapter,
    /// The agent never asks before it acts.
    NoApprovals,
    /// The agent decides by itself what to ask about, so rein does not offer
    /// Approval required.
    ApprovalsUnconfirmed,
    /// A permission change starts with the next message.
    PermissionAtStart,
    /// The agent's own sandbox stays on in Full access.
    SandboxStaysOn,
    /// The agent's model provider is chosen in the agent, not in rein.
    ProviderChosenInAgent,
    /// The agent's personas are chosen in the agent, not in rein.
    PersonasChosenInAgent,
    /// The vendor ships nothing for Windows.
    NoWindows,
}

/// One agent rein knows by name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProviderCatalogEntry {
    /// Stable id (`copilot`, `kiro`, …), also the suggested instance id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// The configuration [`crate::ClientRequest::AddAcpAgent`] takes.
    pub agent: AcpAgentSpec,
    /// Where the command was found on this host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub path: Option<String>,
    /// Commands the agent needs that this host does not have.
    pub missing: Vec<String>,
    /// Configured agents that run this provider.
    pub configured: Vec<String>,
    /// The agent's id in the ACP registry, when it is listed there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub registry_id: Option<String>,
    /// The vendor's own install command for this host. Shown to copy; rein
    /// never runs it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub install_command: Option<String>,
    /// The command that signs in, run in a terminal.
    pub sign_in_command: String,
    /// Documentation for the agent's supported protocol.
    pub docs_url: String,
    /// Permission levels rein can run it in.
    pub modes: Vec<RuntimeMode>,
    /// What rein cannot do with it.
    pub limitations: Vec<ProviderLimitation>,
}

/// How a registry agent is distributed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AcpRegistryKind {
    /// A program or archive downloaded from the publisher.
    Binary,
    /// An npm package.
    Npm,
    /// A Python package.
    Python,
}

/// One agent in the public ACP registry, as it applies to this host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AcpRegistryAgent {
    /// Registry id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Version the registry lists.
    pub version: String,
    /// What the publisher says it is.
    pub description: String,
    /// Who the registry says publishes it.
    pub authors: Vec<String>,
    /// License id, or `proprietary`.
    pub license: String,
    /// The agent's page: its website, else its repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub url: Option<String>,
    /// How it would be installed here. `None` when the registry has nothing
    /// for this host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub kind: Option<AcpRegistryKind>,
    /// The configured agent rein installed from this entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub installed_as: Option<String>,
    /// The version that agent runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub installed_version: Option<String>,
}

/// Exactly what installing one registry agent would do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AcpRegistryPlan {
    /// The agent.
    pub agent: AcpRegistryAgent,
    /// How it is installed.
    pub kind: AcpRegistryKind,
    /// The download address, or the exact package and version.
    pub source: String,
    /// The checksum the registry publishes for the download.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub sha256: Option<String>,
    /// The commands rein runs to install it, in order. Empty for a download.
    pub commands: Vec<String>,
    /// The folder it is installed in.
    pub directory: String,
    /// The program started for a thread: a path in that folder, or the
    /// package's own command.
    pub program: String,
    /// The arguments it is started with.
    pub args: Vec<String>,
    /// The variables it is started with, as `NAME=value`, or just `NAME` for
    /// a saved variable an update keeps without disclosing its value.
    pub env: Vec<String>,
    /// The instance id it is added under. An agent rein already installed
    /// from this entry is updated in place.
    pub instance_id: String,
    /// Names this plan in [`crate::ClientRequest::InstallAcpRegistryAgent`].
    pub confirmation: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The clients' types call these fields optional, not nullable.
    fn assert_left_out(value: &impl Serialize, fields: &[&str]) {
        let sent = serde_json::to_value(value).expect("encode");
        let sent = sent.as_object().expect("an object");
        for field in fields {
            assert!(!sent.contains_key(*field), "`{field}` was sent: {sent:?}");
        }
    }

    #[test]
    fn what_is_absent_is_left_out_instead_of_sent_as_null() {
        let agent = AcpRegistryAgent {
            id: "demo".into(),
            name: "Demo".into(),
            version: "1.0.0".into(),
            description: String::new(),
            authors: Vec::new(),
            license: String::new(),
            url: None,
            kind: None,
            installed_as: None,
            installed_version: None,
        };
        assert_left_out(
            &agent,
            &["url", "kind", "installed_as", "installed_version"],
        );
        let plan = AcpRegistryPlan {
            agent: agent.clone(),
            kind: AcpRegistryKind::Binary,
            source: "https://example.com/demo".into(),
            sha256: None,
            commands: Vec::new(),
            directory: "/data".into(),
            program: "/data/demo".into(),
            args: Vec::new(),
            env: Vec::new(),
            instance_id: "demo".into(),
            confirmation: "plan".into(),
        };
        assert_left_out(&plan, &["sha256"]);
        let entry = ProviderCatalogEntry {
            id: "demo".into(),
            name: "Demo".into(),
            agent: AcpAgentSpec {
                id: "demo".into(),
                name: "Demo".into(),
                command: "demo".into(),
                args: Vec::new(),
                env: Default::default(),
                working_dir: crate::acp_agent::AcpWorkingDir::ThreadWorkspace,
            },
            path: None,
            missing: vec!["demo".into()],
            configured: Vec::new(),
            registry_id: None,
            install_command: None,
            sign_in_command: "demo login".into(),
            docs_url: "https://example.com".into(),
            modes: vec![RuntimeMode::FullAccess],
            limitations: Vec::new(),
        };
        assert_left_out(&entry, &["path", "registry_id", "install_command"]);

        // Left out and `null` both read as absent.
        let mut sent = serde_json::to_value(&agent).expect("encode");
        let read: AcpRegistryAgent = serde_json::from_value(sent.clone()).expect("decode");
        assert_eq!(read, agent);
        sent["installed_as"] = serde_json::Value::Null;
        let read: AcpRegistryAgent = serde_json::from_value(sent).expect("decode");
        assert_eq!(read, agent);
    }
}
