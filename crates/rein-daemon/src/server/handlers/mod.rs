//! Per-service request handlers and transient-event forwarders.
//!
//! The core request match in [`crate::server`] owns protocol plumbing (hello,
//! subscriptions, terminals, filesystem, blobs). Everything a feature adds on
//! top lives in a module here and is registered exactly once in
//! [`declare_services`]. Adding metering means a new `handlers/<name>.rs`
//! with `matches`, `handle` and `spawn`, plus one line in the list below.

use rein_protocol::{ClientRequest, ProtoError, ResponseBody};
use tokio::task::JoinHandle;

use crate::server::Connection;

pub(super) mod account_limits;
pub(super) mod acp_agents;
pub(super) mod alerts;
pub(super) mod app_appearance;
pub(super) mod browser;
pub(super) mod connect_sign_in;
pub(super) mod devices;
pub(super) mod forge;
pub(super) mod git_actions;
pub(super) mod guest;
pub(super) mod harness_commands;
pub(super) mod harness_models;
pub(super) mod harness_setup;
pub(super) mod harness_versions;
pub(super) mod home_widgets;
pub(super) mod host_load;
pub(super) mod host_update;
pub(super) mod hosts;
pub(super) mod import;
pub(super) mod instructions;
pub(super) mod jira;
pub(super) mod local_servers;
pub(super) mod local_speech;
pub(super) mod machine_appearance;
pub(super) mod mcp;
pub(super) mod memory;
pub(super) mod network_access;
pub(super) mod pr_actions;
pub(super) mod pr_artifacts;
pub(super) mod pr_review;
pub(super) mod pr_stacks;
pub(super) mod project_config;
pub(super) mod project_folders;
pub(super) mod projects;
pub(super) mod proxy;
pub(super) mod relay_status;
pub(super) mod schedules;
pub(super) mod secrets;
pub(super) mod server_browser;
pub(super) mod skills;
pub(super) mod subagents;
pub(super) mod text_generation;
pub(super) mod thread_extras;
pub(super) mod thread_lifecycle;
pub(super) mod usage;
pub(super) mod vault;
pub(super) mod voice_words;
pub(super) mod workflows;
pub(super) mod worktrees;

/// Generates the service enum, request classification, dispatch and forwarder
/// spawning from one registration list.
macro_rules! declare_services {
    ($($variant:ident => $module:ident),* $(,)?) => {
        /// A feature group with its own requests and transient event stream.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub(super) enum Service {
            $($variant),*
        }

        impl Service {
            /// Every registered service, in registration order.
            pub(super) const ALL: &'static [Self] = &[$(Self::$variant),*];

            /// The service that owns this request, if any.
            pub(super) fn of(request: &ClientRequest) -> Option<Self> {
                Self::ALL
                    .iter()
                    .copied()
                    .find(|service| service.matches(request))
            }

            fn matches(self, request: &ClientRequest) -> bool {
                match self {
                    $(Self::$variant => $module::matches(request),)*
                }
            }

            /// Handles one request owned by this service.
            pub(super) async fn handle(
                self,
                conn: &Connection,
                request: ClientRequest,
            ) -> Result<ResponseBody, ProtoError> {
                match self {
                    $(Self::$variant => $module::handle(conn, request).await,)*
                }
            }

            /// Spawns this service's forwarder for one connection.
            fn spawn(self, conn: &Connection) -> JoinHandle<()> {
                match self {
                    $(Self::$variant => $module::spawn(conn),)*
                }
            }
        }
    };
}

declare_services! {
    Proxy => proxy,
    Forge => forge,
    Jira => jira,
    PrActions => pr_actions,
    PrReview => pr_review,
    PrArtifacts => pr_artifacts,
    PrStacks => pr_stacks,
    GitActions => git_actions,
    Skills => skills,
    Mcp => mcp,
    Memory => memory,
    Instructions => instructions,
    Vault => vault,
    Subagents => subagents,
    Usage => usage,
    AccountLimits => account_limits,
    HarnessVersions => harness_versions,
    HarnessSetup => harness_setup,
    HostUpdate => host_update,
    HarnessModels => harness_models,
    HarnessCommands => harness_commands,
    AcpAgents => acp_agents,
    Worktrees => worktrees,
    Projects => projects,
    ProjectFolders => project_folders,
    ProjectConfig => project_config,
    NetworkAccess => network_access,
    RelayStatus => relay_status,
    ConnectSignIn => connect_sign_in,
    TextGeneration => text_generation,
    VoiceWords => voice_words,
    Guest => guest,
    Alerts => alerts,
    Schedules => schedules,
    Import => import,
    ThreadLifecycle => thread_lifecycle,
    ThreadExtras => thread_extras,
    Hosts => hosts,
    LocalServers => local_servers,
    LocalSpeech => local_speech,
    Browser => browser,
    ServerBrowser => server_browser,
    AppAppearance => app_appearance,
    Devices => devices,
    HostLoad => host_load,
    MachineAppearance => machine_appearance,
    HomeWidgets => home_widgets,
    Workflows => workflows,
    Secrets => secrets,
}

/// Spawns every registered service's forwarder for one connection.
pub(super) fn spawn_forwarders(conn: &Connection) -> Vec<JoinHandle<()>> {
    Service::ALL
        .iter()
        .copied()
        .map(|service| service.spawn(conn))
        .collect()
}

/// Longest submission id a start may carry.
const SUBMISSION_ID_MAX: usize = 128;

/// The client's id for one clone or import start, stored with the work and
/// echoed back so the client can find its own work after a lost reply.
///
/// Blank counts as none; a longer id than [`SUBMISSION_ID_MAX`] or one with
/// control characters is refused rather than cut, since a cut id would never
/// match the one the client kept.
pub(super) fn submission_id(id: Option<String>) -> Result<Option<String>, ProtoError> {
    let Some(id) = id.filter(|id| !id.trim().is_empty()) else {
        return Ok(None);
    };
    // Characters, as the protocol says, not bytes (at most four bytes each).
    if id.chars().count() > SUBMISSION_ID_MAX || id.chars().any(char::is_control) {
        return Err(ProtoError::new(
            rein_protocol::ProtoErrorCode::InvalidRequest,
            "the submission id is too long or has control characters",
            "Send at most 128 printable characters.",
        ));
    }
    Ok(Some(id))
}

#[cfg(test)]
mod submission_tests {
    use super::submission_id;

    #[test]
    fn keeps_an_id_and_treats_blank_as_none() {
        assert_eq!(
            submission_id(Some("sub_1".into())).unwrap().as_deref(),
            Some("sub_1")
        );
        assert_eq!(submission_id(Some("  ".into())).unwrap(), None);
        assert_eq!(submission_id(None).unwrap(), None);
    }

    #[test]
    fn refuses_an_id_it_would_have_to_cut_or_clean() {
        assert!(submission_id(Some("x".repeat(129))).is_err());
        assert!(submission_id(Some("a\nb".into())).is_err());
        assert!(submission_id(Some("x".repeat(128))).is_ok());
        // The limit counts characters, not bytes.
        assert!(submission_id(Some("é".repeat(128))).is_ok());
        assert!(submission_id(Some("é".repeat(129))).is_err());
    }
}
