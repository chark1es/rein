//! The agent browser's setting, and desktop apps hosting agents' tabs
//! (ADR-148). The calls themselves go out from the hub's tool provider
//! (`crate::browser_agent`) on the hosting connection's own queue.

use rein_protocol::{BrowserRequest, ClientRequest, PairScope, ProtoError, ResponseBody};
use tokio::task::JoinHandle;

use crate::server::Connection;

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(request, ClientRequest::Browser { .. })
}

pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    let ClientRequest::Browser { request } = request else {
        return Err(crate::server::not_implemented(&request));
    };
    let service = &conn.state.browser_agent;
    match request {
        BrowserRequest::GetSettings => {
            // A connection that reads the setting hears when it changes.
            service.watch(conn.browser_connection, conn.tx.clone());
            Ok(ResponseBody::BrowserSettings {
                settings: service.settings(),
                editable: crate::remote::authorize_scope(
                    &conn.state.devices,
                    &conn.origin,
                    PairScope::Admin,
                )
                .is_ok(),
            })
        }
        BrowserRequest::SetAgentAccess { enabled } => {
            let settings = service.set_enabled(enabled).map_err(|error| {
                ProtoError::new(
                    rein_protocol::ProtoErrorCode::Internal,
                    format!("the agent browser setting could not be saved: {error}"),
                    "Check that rein can write its data folder, then try again",
                )
            })?;
            conn.audit(
                "browser_agent.set",
                None,
                None,
                serde_json::json!({ "enabled": enabled }),
            );
            Ok(ResponseBody::BrowserSettings {
                settings,
                editable: true,
            })
        }
        BrowserRequest::SetAgentScripts { enabled } => {
            if enabled && !service.enabled() {
                return Err(ProtoError::new(
                    rein_protocol::ProtoErrorCode::InvalidRequest,
                    "agent browser access is off on this computer",
                    "Turn it on first in Settings → Labs → Agent browser access",
                ));
            }
            let settings = service.set_scripts(enabled).map_err(|error| {
                ProtoError::new(
                    rein_protocol::ProtoErrorCode::Internal,
                    format!("the agent browser setting could not be saved: {error}"),
                    "Check that rein can write its data folder, then try again",
                )
            })?;
            conn.audit(
                "browser_agent.scripts.set",
                None,
                None,
                serde_json::json!({ "enabled": settings.scripts }),
            );
            Ok(ResponseBody::BrowserSettings {
                settings,
                editable: true,
            })
        }
        BrowserRequest::Host {
            enabled,
            version,
            page_actions,
        } => {
            if enabled {
                if !service.enabled() {
                    return Err(ProtoError::new(
                        rein_protocol::ProtoErrorCode::InvalidRequest,
                        "agent browser access is off on this computer",
                        "Turn it on in Settings → Labs → Agent browser access",
                    ));
                }
                service.host(
                    conn.browser_connection,
                    conn.tx.clone(),
                    version,
                    page_actions,
                );
            } else {
                service.unhost(conn.browser_connection);
            }
            Ok(ResponseBody::Ack)
        }
        BrowserRequest::Reply { call_id, result } => {
            reply_answer(service.reply(conn.browser_connection, call_id, result))
        }
        BrowserRequest::TabClosed { tab } => {
            service.tab_closed(conn.browser_connection, &tab);
            Ok(ResponseBody::Ack)
        }
    }
}

/// The answer to a reply. One nobody waits for any more (the call timed out,
/// or it was another connection's) is dropped, and the app hears so: a tab
/// it opened for that call is one the agent never got, so the app closes it
/// with its forward (ADR-205). Older apps ignore the error.
fn reply_answer(accepted: bool) -> Result<ResponseBody, ProtoError> {
    if accepted {
        Ok(ResponseBody::Ack)
    } else {
        Err(ProtoError::new(
            rein_protocol::ProtoErrorCode::NotFound,
            "no agent call is waiting for this reply",
            "The agent's call timed out; it can try again",
        ))
    }
}

/// Nothing to forward per connection: calls go out from the tool provider.
pub(super) fn spawn(_conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(async {})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reply_nobody_waits_for_is_answered_not_found() {
        assert!(matches!(reply_answer(true), Ok(ResponseBody::Ack)));
        let error = reply_answer(false).unwrap_err();
        assert_eq!(error.code, rein_protocol::ProtoErrorCode::NotFound);
    }
}
