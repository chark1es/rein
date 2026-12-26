//! Harness CLI version listing and update requests (ADR-043).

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
        ClientRequest::ListHarnessVersions
            | ClientRequest::UpdateHarness { .. }
            | ClientRequest::HoldInstallsForRestart { .. }
            | ClientRequest::ReleaseInstallHold { .. }
    )
}

/// Handles one harness version request.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    match request {
        ClientRequest::ListHarnessVersions => {
            // The listing just detected every CLI: keep the host list's
            // harnesses in step with it (an install or uninstall since the
            // daemon started shows up there too; a CLI too slow to answer
            // `--version` is not taken for an uninstall).
            let harnesses = conn
                .state
                .harness_versions
                .list_into(&conn.state.hosts)
                .await;
            let running = conn.state.harness_versions.machine_installs().in_flight();
            Ok(ResponseBody::HarnessVersions {
                harnesses,
                installs_running: Some(u32::try_from(running).unwrap_or(u32::MAX)),
            })
        }
        // The desktop app restarting into its update (ADR-161).
        ClientRequest::HoldInstallsForRestart { hold_id } => {
            let installs = conn.state.harness_versions.machine_installs();
            let answer =
                installs.hold_for_restart(hold_id, crate::harness_versions::RESTART_HOLD_TTL);
            Ok(ResponseBody::InstallHold {
                held: answer.is_ok(),
                installs_running: u32::try_from(answer.err().unwrap_or(0)).unwrap_or(u32::MAX),
            })
        }
        ClientRequest::ReleaseInstallHold { hold_id } => {
            conn.state
                .harness_versions
                .machine_installs()
                .release_hold(&hold_id);
            Ok(ResponseBody::Ack)
        }
        ClientRequest::UpdateHarness { harness } => conn
            .state
            .harness_versions
            .start_update(harness)
            .await
            .map(|()| ResponseBody::Ack),
        other => Err(crate::server::not_implemented(&other)),
    }
}

/// Spawns this service's transient-event forwarder for one connection.
pub(super) fn spawn(conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(forward_loop(
        conn.state.harness_versions.subscribe(),
        ForwardContext::for_connection(conn),
        ForwardConfig {
            label: "harness update broadcast",
            topic: Some(Topic::Hosts),
            lag: LagPolicy::Skip,
            full: FullPolicy::Wait,
            after_replay: false,
        },
        |event: rein_protocol::HarnessUpdateEvent, _last| {
            Some(ForwardFrame::transient(ServerFrame::HarnessEvent { event }))
        },
    ))
}
