//! Home-screen widgets (ADR-260): the list agents write, read by every app
//! and pushed when it changes. An app can only remove one.

use rein_protocol::{
    ClientRequest, HomeWidgetsRequest, ProtoError, ProtoErrorCode, ResponseBody, ServerFrame, Topic,
};
use serde_json::json;
use tokio::task::JoinHandle;

use crate::server::Connection;
use crate::server::forward::{
    ForwardConfig, ForwardContext, ForwardFrame, FullPolicy, LagPolicy, forward_loop,
};

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(request, ClientRequest::HomeWidgets { .. })
}

/// Reads the list or removes one widget. The scope gate already ran.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    let ClientRequest::HomeWidgets { request } = request else {
        return Err(crate::server::not_implemented(&request));
    };
    let store = &conn.state.home_widgets;
    if let HomeWidgetsRequest::Remove { id } = request {
        let removed = store.remove(&id).map_err(|error| {
            ProtoError::new(
                ProtoErrorCode::Internal,
                format!("could not remove the widget: {error}"),
                "Check that rein can write to its data folder, then try again.",
            )
        })?;
        if removed {
            conn.audit(
                "home_widget.remove",
                Some("home_widget"),
                Some(&id),
                json!({}),
            );
        }
    }
    Ok(ResponseBody::HomeWidgets { view: store.view() })
}

/// Sends each later change to this connection, on the `hosts` topic.
pub(super) fn spawn(conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(forward_loop(
        conn.state.home_widgets.subscribe(),
        ForwardContext::for_connection(conn),
        ForwardConfig {
            label: "home widgets",
            topic: Some(Topic::Hosts),
            // Each frame carries the whole list, so the next one makes good a
            // missed one.
            lag: LagPolicy::Skip,
            full: FullPolicy::Drop,
            after_replay: false,
        },
        |view, _last| {
            Some(ForwardFrame::transient(ServerFrame::HomeWidgetsChanged {
                view,
            }))
        },
    ))
}
