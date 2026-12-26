//! This machine's load warnings, its room for more work, and force-stopping
//! an agent (ADR-140).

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
        ClientRequest::ForceStopAgent { .. } | ClientRequest::GetMachineCapacity
    )
}

/// Handles one request. The scope gate already ran: approve to stop an
/// agent, as for Stop, and view to read.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    match request {
        ClientRequest::ForceStopAgent {
            thread_id,
            agent_id,
        } => conn
            .state
            .manager
            .force_stop_agent(&thread_id, agent_id.as_deref())
            .await
            .map(|()| ResponseBody::Ack)
            .map_err(crate::threads::ManagerError::into_proto),
        ClientRequest::GetMachineCapacity => Ok(ResponseBody::MachineCapacity {
            capacity: conn.state.host_load.capacity(),
        }),
        other => Err(crate::server::not_implemented(&other)),
    }
}

/// Forwards each change of this machine's load to one connection. A lagging
/// connection skips to the newest state: each frame carries all of it.
pub(super) fn spawn(conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(forward_loop(
        conn.state.host_load.subscribe(),
        ForwardContext::for_connection(conn),
        ForwardConfig {
            label: "host load",
            topic: Some(Topic::Hosts),
            lag: LagPolicy::Skip,
            full: FullPolicy::Drop,
            after_replay: false,
        },
        |load: rein_protocol::HostLoad, _last| {
            Some(ForwardFrame::transient(ServerFrame::HostLoadChanged {
                load: crate::host_load::HostLoadService::told(load),
            }))
        },
    ))
}
