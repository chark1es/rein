//! Dev-server lists and preview tunnels (ADR-139).
//!
//! `watch` and `open_tunnel` can wait on a scan or a dial, so the connection
//! loop hands them to [`spawn_deferred`] and keeps serving frames; the rest
//! answer at once. A watch's follower sends the answer first and every change
//! after it, so a client never sees a change before the list it changes.

use std::sync::Arc;

use rein_protocol::{
    ClientRequest, LocalServersRequest, LocalServersView, PairScope, ProtoError, ResponseBody,
    ServerFrame, ThreadId, TunnelAvailability,
};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::local_servers::{ConnectionServers, LocalServerService};
use crate::remote::{DeviceRegistry, SessionOrigin};
use crate::server::{Connection, Outbound, error_frame, response_frame};

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(request, ClientRequest::LocalServers { .. })
}

/// Whether the loop should hand this request to [`spawn_deferred`].
pub(in crate::server) fn defers_reply(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::LocalServers {
            request: LocalServersRequest::Watch {
                thread_id: Some(_)
            } | LocalServersRequest::OpenTunnel { .. }
        }
    )
}

/// Whether this connection may tunnel: the setting, then its own scope.
pub(crate) fn availability(
    service: &LocalServerService,
    devices: &DeviceRegistry,
    origin: &SessionOrigin,
) -> TunnelAvailability {
    if !service.tunnel_enabled() {
        TunnelAvailability::TurnedOff
    } else if crate::remote::authorize_scope(devices, origin, PairScope::Terminal).is_err() {
        TunnelAvailability::NotPermitted
    } else {
        TunnelAvailability::Available
    }
}

fn view(
    service: &LocalServerService,
    devices: &DeviceRegistry,
    origin: &SessionOrigin,
    thread_id: &ThreadId,
    servers: Vec<rein_protocol::LocalServer>,
) -> LocalServersView {
    LocalServersView {
        thread_id: thread_id.clone(),
        servers,
        discovery: service.discovery(),
        tunnel: availability(service, devices, origin),
    }
}

/// Handles the requests that answer at once.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    let ClientRequest::LocalServers { request } = request else {
        return Err(crate::server::not_implemented(&request));
    };
    let service = &conn.state.local_servers;
    match request {
        LocalServersRequest::Watch { thread_id: None } => {
            let _ = conn.local_servers.begin_watch();
            Ok(ResponseBody::Ack)
        }
        LocalServersRequest::CloseTunnel { stream_id } => {
            conn.local_servers.tunnels.close(stream_id);
            Ok(ResponseBody::Ack)
        }
        LocalServersRequest::GetSettings => Ok(ResponseBody::PreviewTunnelSettings {
            settings: service.tunnel_settings(),
            editable: crate::remote::authorize_scope(
                &conn.state.devices,
                &conn.origin,
                PairScope::Admin,
            )
            .is_ok(),
        }),
        LocalServersRequest::SetTunnelEnabled { enabled } => {
            let settings = service.set_tunnel_enabled(enabled).map_err(|error| {
                ProtoError::new(
                    rein_protocol::ProtoErrorCode::Internal,
                    format!("the preview tunnel setting could not be saved: {error}"),
                    "Check that rein can write its data folder, then try again",
                )
            })?;
            conn.audit(
                "preview_tunnel.set",
                None,
                None,
                serde_json::json!({ "enabled": enabled }),
            );
            Ok(ResponseBody::PreviewTunnelSettings {
                settings,
                editable: true,
            })
        }
        // Deferred: the loop never routes these here.
        LocalServersRequest::Watch { .. } | LocalServersRequest::OpenTunnel { .. } => Err(
            crate::server::not_implemented(&ClientRequest::LocalServers { request }),
        ),
    }
}

/// What a deferred request needs from its connection.
pub(in crate::server) struct Deferred {
    pub(in crate::server) service: Arc<LocalServerService>,
    pub(in crate::server) devices: Arc<DeviceRegistry>,
    pub(in crate::server) origin: SessionOrigin,
    pub(in crate::server) servers: Arc<ConnectionServers>,
    pub(in crate::server) tx: mpsc::Sender<Outbound>,
    pub(in crate::server) frame_limit: Option<usize>,
}

/// Answers `watch` and `open_tunnel` from their own task.
pub(in crate::server) fn spawn_deferred(id: u64, request: ClientRequest, deferred: Deferred) {
    let ClientRequest::LocalServers { request } = request else {
        return;
    };
    match request {
        LocalServersRequest::Watch {
            thread_id: Some(thread_id),
        } => {
            let (generation, generations) = deferred.servers.begin_watch();
            tokio::spawn(follow(id, thread_id, generation, generations, deferred));
        }
        LocalServersRequest::OpenTunnel { thread_id, port } => {
            tokio::spawn(async move {
                let result = deferred
                    .servers
                    .tunnels
                    .open(&deferred.service, &thread_id, port)
                    .await;
                let frame = match result {
                    Ok(stream_id) => {
                        response_frame(id, ResponseBody::TunnelOpened { stream_id }, None)
                    }
                    Err(error) => error_frame(id, error),
                };
                let _ = deferred.tx.send(Outbound::Text(frame)).await;
            });
        }
        _ => {}
    }
}

/// Answers a watch, then sends each change of the thread's list or of this
/// connection's tunnel availability until a newer watch begins or the
/// connection closes. A watch replaced before it answered still answers.
async fn follow(
    id: u64,
    thread_id: ThreadId,
    generation: u64,
    mut generations: tokio::sync::watch::Receiver<u64>,
    deferred: Deferred,
) {
    let Deferred {
        service,
        devices,
        origin,
        servers,
        tx,
        frame_limit,
    } = deferred;
    // The follower must not keep the connection's state alive: the
    // generation sender drops with it, which is what ends this task.
    drop(servers);
    // Held for as long as this follows: the scanner runs while it is.
    let (_guard, mut snapshots) = service.watch();
    let mut tunnel = service.tunnel_watch();
    let first = service.fresh(&thread_id).await;
    snapshots.borrow_and_update();
    tunnel.borrow_and_update();
    let mut last = view(&service, &devices, &origin, &thread_id, first);
    let answer = response_frame(
        id,
        ResponseBody::LocalServers { view: last.clone() },
        frame_limit,
    );
    if tx.send(Outbound::Text(answer)).await.is_err() {
        return;
    }
    loop {
        if *generations.borrow_and_update() != generation {
            return;
        }
        tokio::select! {
            changed = snapshots.changed() => if changed.is_err() { return },
            changed = tunnel.changed() => if changed.is_err() { return },
            changed = generations.changed() => {
                if changed.is_err() { return }
                continue;
            }
        }
        let next = view(
            &service,
            &devices,
            &origin,
            &thread_id,
            service.servers(&thread_id),
        );
        if next == last {
            continue;
        }
        last = next;
        let frame = ServerFrame::LocalServersChanged { view: last.clone() };
        let Ok(text) = serde_json::to_string(&frame) else {
            continue;
        };
        if tx.send(Outbound::Text(text)).await.is_err() {
            return;
        }
    }
}

/// Nothing to forward per connection: a watch's follower is its own task.
pub(super) fn spawn(_conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(async {})
}
