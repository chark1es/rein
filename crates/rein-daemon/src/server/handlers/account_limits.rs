//! Account limits on the Usage page (ADR-064, ADR-065): the report, this
//! machine's background-read interval, and the live report frames.

use rein_protocol::{ClientRequest, ProtoError, ProtoErrorCode, ResponseBody, ServerFrame, Topic};
use tokio::task::JoinHandle;

use crate::server::forward::{
    ForwardConfig, ForwardContext, ForwardFrame, FullPolicy, LagPolicy, forward_loop,
};
use crate::server::{AppState, Connection};

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::GetAccountLimits { .. }
            | ClientRequest::GetAccountLimitsSettings
            | ClientRequest::SetAccountLimitsSettings { .. }
    )
}

/// Requests whose answer can take as long as the slowest source.
///
/// A report waits on every CLI, proxy profile and connect (up to the
/// per-source backstops), so handling it on the connection's receive loop
/// would hold every other request on that socket behind it. The server
/// spawns these after the scope check and writes the frame when they finish.
pub(in crate::server) fn defers_reply(request: &ClientRequest) -> bool {
    matches!(request, ClientRequest::GetAccountLimits { .. })
}

/// Answers one deferred request, off the connection's receive loop.
pub(in crate::server) async fn handle_deferred(
    state: &AppState,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    match request {
        ClientRequest::GetAccountLimits { refresh } => Ok(ResponseBody::AccountLimits {
            report: state.account_limits.report(refresh).await,
        }),
        other => Err(crate::server::not_implemented(&other)),
    }
}

/// Handles one account-limits request.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    let service = &conn.state.account_limits;
    match request {
        // The read loop defers this; handling one here is the same work.
        request @ ClientRequest::GetAccountLimits { .. } => {
            handle_deferred(&conn.state, request).await
        }
        ClientRequest::GetAccountLimitsSettings => Ok(ResponseBody::AccountLimitsSettings {
            settings: service.settings(),
            // The same check the save goes through, so a view-only device
            // can show the setting without offering to change it.
            editable: crate::remote::authorize_scope(
                &conn.state.devices,
                &conn.origin,
                rein_protocol::PairScope::Admin,
            )
            .is_ok(),
        }),
        ClientRequest::SetAccountLimitsSettings { settings } => service
            .set_settings(settings)
            .map(|settings| ResponseBody::AccountLimitsSettings {
                settings,
                editable: true,
            })
            .map_err(|error| {
                ProtoError::new(
                    ProtoErrorCode::Internal,
                    format!("could not save the account-limit settings: {error}"),
                    "Check that the daemon's data folder is writable",
                )
            }),
        other => Err(crate::server::not_implemented(&other)),
    }
}

/// Spawns the report forwarder for one connection.
pub(super) fn spawn(conn: &Connection) -> JoinHandle<()> {
    // The connection counts as a client while its forwarder runs, so the
    // background reads run only while someone is connected (ADR-125).
    let client = conn.state.account_limits.client_connected();
    let forward = forward_loop(
        conn.state.account_limits.subscribe(),
        ForwardContext::for_connection(conn),
        // Each frame is a whole report, so a missed one is repaired by the
        // next; a slow client skips ahead instead of being dropped.
        ForwardConfig {
            label: "account limits broadcast",
            topic: Some(Topic::Usage),
            lag: LagPolicy::Skip,
            full: FullPolicy::Drop,
            after_replay: false,
        },
        |report, _last| {
            Some(ForwardFrame::transient(ServerFrame::AccountLimitsChanged {
                report,
            }))
        },
    );
    tokio::spawn(async move {
        let _client = client;
        forward.await;
    })
}
