//! The daemon's own link to rein-connect, for Settings → Remote (ADR-090).
//!
//! Read-only: the connector follows the stored session by itself, so there is
//! nothing to change here. The status carries reason codes, never error text,
//! and the progress of a sign-in the desktop started (ADR-096).

use rein_protocol::{ClientRequest, ProtoError, RelayLinkState, RelayLinkStatus, ResponseBody};
use tokio::task::JoinHandle;

use crate::server::Connection;

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(request, ClientRequest::GetRelayStatus)
}

/// Handles one relay-status request.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    match request {
        ClientRequest::GetRelayStatus => Ok(ResponseBody::RelayStatus {
            status: current(&conn.state),
        }),
        other => Err(crate::server::not_implemented(&other)),
    }
}

/// The link's state; a daemon without the secure transport never joins the
/// relay, whatever the dialer last recorded.
fn current(state: &crate::server::AppState) -> RelayLinkStatus {
    if state.secure.is_none() {
        return RelayLinkStatus::new(RelayLinkState::Off);
    }
    RelayLinkStatus {
        sign_in: state.connect_sign_in.progress(),
        ..state.relay.status()
    }
}

/// No transient events: the settings page asks again while it is open.
pub(super) fn spawn(_conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(async {})
}
