//! This computer's colour (ADR-150): saved here, pushed to every client.

use rein_protocol::{ClientRequest, ProtoError, ProtoErrorCode, ResponseBody, ServerFrame, Topic};
use tokio::task::JoinHandle;

use crate::server::Connection;
use crate::server::forward::{
    ForwardConfig, ForwardContext, ForwardFrame, FullPolicy, LagPolicy, forward_loop,
};

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(request, ClientRequest::SetMachineAppearance { .. })
}

/// Saves the colour. The scope gate (admin) already ran.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    let ClientRequest::SetMachineAppearance { appearance } = request else {
        return Err(crate::server::not_implemented(&request));
    };
    let appearance = conn
        .state
        .machine_appearance
        .set(appearance)
        .map_err(|error| {
            ProtoError::new(
                ProtoErrorCode::Internal,
                format!("could not save this computer's colour: {error}"),
                "Check that rein can write to its data folder, then try again.",
            )
        })?;
    Ok(ResponseBody::MachineAppearance { appearance })
}

/// Sends each later change to this connection, on the `hosts` topic.
pub(super) fn spawn(conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(forward_loop(
        conn.state.machine_appearance.subscribe(),
        ForwardContext::for_connection(conn),
        ForwardConfig {
            label: "machine appearance",
            topic: Some(Topic::Hosts),
            // Each frame carries the whole look, so the next one makes good a
            // missed one.
            lag: LagPolicy::Skip,
            full: FullPolicy::Drop,
            after_replay: false,
        },
        |appearance, _last| {
            Some(ForwardFrame::transient(ServerFrame::MachineAppearance {
                appearance,
            }))
        },
    ))
}
