//! Apps offering their theme and sidebar to agents. The calls themselves go
//! out from the hub's tool provider (`crate::app_appearance`) on the app's own
//! queue.

use rein_protocol::{AppAppearanceRequest, ClientRequest, ProtoError, ResponseBody};
use tokio::task::JoinHandle;

use crate::server::Connection;

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(request, ClientRequest::AppAppearance { .. })
}

pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    let ClientRequest::AppAppearance { request } = request else {
        return Err(crate::server::not_implemented(&request));
    };
    let service = &conn.state.app_appearance;
    // The id that already tells browser hosts apart names this app too: it is
    // unique per connection for as long as the daemon runs.
    let connection = conn.browser_connection;
    match request {
        AppAppearanceRequest::Host { active, version } => {
            let (name, platform) = conn.device.as_ref().map_or(("", ""), |device| {
                (device.name.as_str(), device.platform.as_str())
            });
            service.host(connection, name, platform, version, active, conn.tx.clone());
            Ok(ResponseBody::Ack)
        }
        AppAppearanceRequest::Reply { call_id, result } => {
            if service.reply(connection, call_id, result) {
                Ok(ResponseBody::Ack)
            } else {
                Err(ProtoError::new(
                    rein_protocol::ProtoErrorCode::NotFound,
                    "no agent call is waiting for this reply",
                    "The agent's call timed out; it can read the appearance again",
                ))
            }
        }
    }
}

/// Nothing to forward per connection: calls go out from the tool provider.
pub(super) fn spawn(_conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(async {})
}
