//! Updating this machine from another rein (ADR-095).

use rein_protocol::{ClientRequest, ProtoError, ResponseBody, ServerFrame, Topic};
use tokio::task::JoinHandle;

use crate::server::Connection;
use crate::server::forward::{
    ForwardConfig, ForwardContext, ForwardFrame, FullPolicy, LagPolicy, forward_loop,
};

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::PrepareHostUpdate { .. }
            | ClientRequest::CommitHostUpdate { .. }
            | ClientRequest::CancelHostUpdate { .. }
    )
}

/// Handles one host update request. The scope gate (admin) already ran.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    let service = &conn.state.host_updates;
    let refused = match request {
        ClientRequest::PrepareHostUpdate { request_id } => service.prepare(request_id),
        ClientRequest::CommitHostUpdate {
            request_id,
            stop_running_turns,
            stop_terminals,
        } => {
            let stop_terminals = stop_terminals.unwrap_or(stop_running_turns);
            service
                .commit(request_id, stop_running_turns, stop_terminals)
                .await
        }
        ClientRequest::CancelHostUpdate { request_id } => {
            service.cancel(request_id).await;
            None
        }
        other => return Err(crate::server::not_implemented(&other)),
    };
    Ok(ResponseBody::HostUpdate { refused })
}

/// Spawns this service's forwarders for one connection: each request's
/// progress, and each change of the release this machine offers (ADR-138).
pub(super) fn spawn(conn: &Connection) -> JoinHandle<()> {
    let progress = forward_loop(
        conn.state.host_updates.subscribe(),
        ForwardContext::for_connection(conn),
        ForwardConfig {
            label: "host update broadcast",
            topic: Some(Topic::Hosts),
            lag: LagPolicy::Skip,
            full: FullPolicy::Drop,
            after_replay: false,
        },
        |event: rein_protocol::HostUpdateEvent, _last| {
            Some(ForwardFrame::transient(ServerFrame::HostUpdateEvent {
                event,
            }))
        },
    );
    let available = forward_loop(
        conn.state.host_updates.subscribe_available(),
        ForwardContext::for_connection(conn),
        ForwardConfig {
            label: "host update availability",
            topic: Some(Topic::Hosts),
            lag: LagPolicy::Skip,
            full: FullPolicy::Drop,
            after_replay: false,
        },
        |available_version: Option<String>, _last| {
            Some(ForwardFrame::transient(ServerFrame::HostUpdateAvailable {
                available_version,
            }))
        },
    );
    tokio::spawn(async move {
        // Either ends only when the connection does; the other goes with it.
        tokio::select! {
            () = progress => {}
            () = available => {}
        }
    })
}
