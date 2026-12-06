//! Harness model lists, answered from the daemon's cache.

use rein_protocol::{ClientRequest, ProtoError, ProtoErrorCode, ResponseBody, ServerFrame};
use tokio::task::JoinHandle;

use crate::server::Connection;
use crate::server::forward::{
    ForwardConfig, ForwardContext, ForwardFrame, FullPolicy, LagPolicy, forward_loop,
};

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(request, ClientRequest::ListHarnessModels { .. })
}

/// Handles one model-list request. Never waits on a harness CLI.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    match request {
        ClientRequest::ListHarnessModels {
            host,
            refresh,
            harness,
            agent_id,
        } => {
            // Only this daemon's own harnesses are listed; another host's
            // lists live on its own daemon.
            if host.is_some_and(|host| host != conn.state.hosts.local_id()) {
                return Err(ProtoError::plain(
                    ProtoErrorCode::NotFound,
                    "Host is not served by this daemon",
                ));
            }
            // Re-probing a configured ACP agent starts a third-party command,
            // so only a device that may probe agents itself (the admin
            // Settings "Check") refreshes them; anyone else reads the stored
            // list, and its refreshes are rate-limited per list.
            let probe_agents = crate::remote::authorize_scopes(
                &conn.state.devices,
                &conn.origin,
                &ClientRequest::ProbeAcpAgent { id: String::new() },
            )
            .is_ok();
            let catalogs =
                conn.state
                    .harness_models
                    .list(refresh, harness, agent_id.as_deref(), probe_agents);
            // rein 1.2.0 asked for one harness and read a flat id list.
            let models = match harness {
                Some(kind) if kind != rein_protocol::HarnessKind::Acp => catalogs
                    .iter()
                    .find(|catalog| catalog.harness == kind)
                    .map(|catalog| {
                        catalog
                            .models
                            .iter()
                            .map(|model| model.id.clone())
                            .collect()
                    })
                    .unwrap_or_default(),
                _ => Vec::new(),
            };
            Ok(ResponseBody::HarnessModels { catalogs, models })
        }
        other => Err(crate::server::not_implemented(&other)),
    }
}

/// Spawns this service's catalogue-change forwarder for one connection.
pub(super) fn spawn(conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(forward_loop(
        conn.state.harness_models.subscribe(),
        ForwardContext::for_connection(conn),
        // A skipped catalogue would leave the client on a stale list (or a
        // Refresh stuck on "detecting") with nothing to repair it. Like the
        // usage and skill streams, a lagging or full connection is dropped
        // with a resume hint; the client reconnects and its model store
        // re-reads every list on coming back online.
        ForwardConfig {
            label: "harness model broadcast",
            topic: None,
            lag: LagPolicy::Disconnect,
            full: FullPolicy::Disconnect,
            after_replay: false,
        },
        |catalog, _last| {
            Some(ForwardFrame::transient(ServerFrame::HarnessModelsEvent {
                catalog,
            }))
        },
    ))
}
