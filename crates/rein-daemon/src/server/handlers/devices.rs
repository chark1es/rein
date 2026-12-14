//! Simulators, emulators and Android phones beside a thread (ADR-153).
//!
//! Listing, starting, watching and input all run a device tool that can
//! take seconds, so the loop hands them to [`spawn_deferred`] and keeps
//! serving frames; unwatching and the switches answer at once. The scope a
//! request needs is checked centrally before it gets here.

use std::sync::Arc;

use rein_protocol::{
    ClientRequest, DevicesRequest, DevicesView, PairScope, ProtoError, ProtoErrorCode,
    ResponseBody, ServerFrame, Topic,
};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::devices::ConnectionDevices;
use crate::remote::SessionOrigin;
use crate::server::forward::{
    ForwardConfig, ForwardContext, ForwardFrame, FullPolicy, LagPolicy, forward_loop,
};
use crate::server::{AppState, Connection, Outbound, error_frame, record_audit, response_frame};

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(request, ClientRequest::Devices { .. })
}

/// Whether the loop should hand this request to [`spawn_deferred`].
pub(in crate::server) fn defers_reply(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::Devices {
            request: DevicesRequest::List
                | DevicesRequest::Start { .. }
                | DevicesRequest::Stop { .. }
                | DevicesRequest::Watch { .. }
                | DevicesRequest::Input { .. }
                | DevicesRequest::SetSettings { .. }
        }
    )
}

/// What a deferred request needs from its connection.
pub(in crate::server) struct Deferred {
    pub(in crate::server) state: AppState,
    pub(in crate::server) origin: SessionOrigin,
    pub(in crate::server) watches: Arc<ConnectionDevices>,
    pub(in crate::server) tx: mpsc::Sender<Outbound>,
    pub(in crate::server) frame_limit: Option<usize>,
}

async fn view(deferred: &Deferred) -> DevicesView {
    let service = &deferred.state.device_hub;
    let settings = service.settings();
    let listing = service.list().await;
    let allowed = |scope| {
        crate::remote::authorize_scope(&deferred.state.devices, &deferred.origin, scope).is_ok()
    };
    DevicesView {
        enabled: settings.enabled,
        agent_tools: settings.agent_tools,
        tools: if settings.enabled {
            listing.tools.statuses()
        } else {
            Vec::new()
        },
        devices: listing.devices,
        problems: listing.problems,
        control: allowed(PairScope::Terminal),
        editable: allowed(PairScope::Admin),
    }
}

/// Answers the deferred requests from their own task.
pub(in crate::server) fn spawn_deferred(id: u64, request: ClientRequest, deferred: Deferred) {
    let ClientRequest::Devices { request } = request else {
        return;
    };
    tokio::spawn(async move {
        let result = answer(&deferred, request).await;
        let frame = match result {
            Ok(body) => response_frame(id, body, deferred.frame_limit),
            Err(error) => error_frame(id, error),
        };
        let _ = deferred.tx.send(Outbound::Text(frame)).await;
    });
}

async fn answer(deferred: &Deferred, request: DevicesRequest) -> Result<ResponseBody, ProtoError> {
    let service = &deferred.state.device_hub;
    let audit = |action: &str, device: Option<&str>, metadata: serde_json::Value| {
        record_audit(
            &deferred.state,
            &deferred.origin,
            action,
            device.map(|_| "device"),
            device,
            metadata,
        );
    };
    match request {
        DevicesRequest::List => Ok(ResponseBody::Devices {
            view: view(deferred).await,
        }),
        DevicesRequest::Start { device_id } => {
            service.start(&device_id).await?;
            audit("device.start", Some(&device_id), serde_json::json!({}));
            Ok(ResponseBody::Ack)
        }
        DevicesRequest::Stop { device_id } => {
            service.stop(&device_id).await?;
            audit("device.stop", Some(&device_id), serde_json::json!({}));
            Ok(ResponseBody::Ack)
        }
        DevicesRequest::Watch { device_id } => {
            let events = service.watch(&device_id).await?;
            let stream_id = deferred.watches.start(events)?;
            Ok(ResponseBody::DeviceWatch { stream_id })
        }
        DevicesRequest::Input { device_id, input } => {
            service.input(&device_id, &input).await?;
            Ok(ResponseBody::Ack)
        }
        DevicesRequest::SetSettings {
            enabled,
            agent_tools,
        } => {
            service
                .set_settings(enabled, agent_tools)
                .map_err(|error| {
                    ProtoError::new(
                        ProtoErrorCode::Internal,
                        format!("the device settings could not be saved: {error}"),
                        "Check that rein can write its data folder, then try again",
                    )
                })?;
            audit(
                "devices.settings",
                None,
                serde_json::json!({ "enabled": enabled, "agent_tools": agent_tools }),
            );
            Ok(ResponseBody::Devices {
                view: view(deferred).await,
            })
        }
        DevicesRequest::Unwatch { .. } => {
            Err(crate::server::not_implemented(&ClientRequest::Devices {
                request,
            }))
        }
    }
}

/// Handles the requests that answer at once.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    match request {
        ClientRequest::Devices {
            request: DevicesRequest::Unwatch { stream_id },
        } => {
            conn.devices.stop(stream_id);
            Ok(ResponseBody::Ack)
        }
        other => Err(crate::server::not_implemented(&other)),
    }
}

/// Sends each later change of the Devices switch to this connection, on the
/// `hosts` topic, so its Device tab appears or goes without a reconnect.
/// Each watch's stills forward from their own task.
pub(super) fn spawn(conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(forward_loop(
        conn.state.device_hub.subscribe(),
        ForwardContext::for_connection(conn),
        ForwardConfig {
            label: "devices switch",
            topic: Some(Topic::Hosts),
            // Each frame carries the whole switch, so the next one makes
            // good a missed one.
            lag: LagPolicy::Skip,
            full: FullPolicy::Drop,
            after_replay: false,
        },
        |settings, _last| {
            Some(ForwardFrame::transient(ServerFrame::DevicesEnabled {
                enabled: settings.enabled,
            }))
        },
    ))
}
