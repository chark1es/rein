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
pub(super) mod connect_sign_in;
pub(super) mod forge;
pub(super) mod git_actions;
pub(super) mod guest;
pub(super) mod harness_commands;
pub(super) mod harness_models;
pub(super) mod harness_setup;
pub(super) mod harness_versions;
pub(super) mod host_update;
pub(super) mod hosts;
pub(super) mod import;
pub(super) mod mcp;
pub(super) mod memory;
pub(super) mod network_access;
pub(super) mod projects;
pub(super) mod proxy;
pub(super) mod relay_status;
pub(super) mod schedules;
pub(super) mod skills;
pub(super) mod subagents;
pub(super) mod text_generation;
pub(super) mod thread_extras;
pub(super) mod thread_lifecycle;
pub(super) mod usage;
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
    GitActions => git_actions,
    Skills => skills,
    Mcp => mcp,
    Memory => memory,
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
    NetworkAccess => network_access,
    RelayStatus => relay_status,
    ConnectSignIn => connect_sign_in,
    TextGeneration => text_generation,
    Guest => guest,
    Alerts => alerts,
    Schedules => schedules,
    Import => import,
    ThreadLifecycle => thread_lifecycle,
    ThreadExtras => thread_extras,
    Hosts => hosts,
}

/// Spawns every registered service's forwarder for one connection.
pub(super) fn spawn_forwarders(conn: &Connection) -> Vec<JoinHandle<()>> {
    Service::ALL
        .iter()
        .copied()
        .map(|service| service.spawn(conn))
        .collect()
}
