//! Installing and signing in harnesses from the app (ADR-116).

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
        ClientRequest::GetHarnessSetup
            | ClientRequest::InstallHarness { .. }
            | ClientRequest::SignInHarness { .. }
            | ClientRequest::SubmitHarnessSignInCode { .. }
            | ClientRequest::CancelHarnessSetup { .. }
    )
}

/// Handles one harness setup request.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    let setup = &conn.state.harness_setup;
    match request {
        ClientRequest::GetHarnessSetup => Ok(ResponseBody::HarnessSetup {
            harnesses: setup.list().await,
        }),
        ClientRequest::InstallHarness { harness } => setup
            .start_install(harness)
            .await
            .map(|()| ResponseBody::Ack),
        ClientRequest::SignInHarness {
            harness,
            same_machine,
        } => setup
            .start_sign_in(harness, same_machine)
            .await
            .map(|()| ResponseBody::Ack),
        ClientRequest::SubmitHarnessSignInCode { harness, code } => setup
            .submit_code(harness, code)
            .map(|()| ResponseBody::Ack),
        ClientRequest::CancelHarnessSetup { harness } => {
            setup.cancel(harness).map(|()| ResponseBody::Ack)
        }
        other => Err(crate::server::not_implemented(&other)),
    }
}

/// Spawns this service's transient-event forwarder for one connection.
pub(super) fn spawn(conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(forward_loop(
        conn.state.harness_setup.subscribe(),
        ForwardContext::for_connection(conn),
        ForwardConfig {
            label: "harness setup broadcast",
            topic: Some(Topic::Hosts),
            lag: LagPolicy::Skip,
            full: FullPolicy::Drop,
            after_replay: false,
        },
        |event: rein_protocol::HarnessSetupEvent, _last| {
            Some(ForwardFrame::transient(ServerFrame::HarnessSetupEvent {
                event,
            }))
        },
    ))
}
