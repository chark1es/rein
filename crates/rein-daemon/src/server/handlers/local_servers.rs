//! Dev-server lists and preview tunnels (ADR-158).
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
#[cfg(test)]
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::local_servers::{ConnectionServers, LocalServerService};
use crate::remote::{DeviceRegistry, SessionOrigin};
#[cfg(test)]
use crate::server::Outbound;
use crate::server::{Connection, ReplySender, error_frame, response_frame};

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
                thread_id: Some(_),
                ..
            } | LocalServersRequest::OpenTunnel { .. }
                | LocalServersRequest::Stop { .. }
        }
    )
}

/// Whether this connection may stop a thread's servers (ADR-203).
pub(crate) fn stoppable(devices: &DeviceRegistry, origin: &SessionOrigin) -> bool {
    crate::remote::authorize_scope(devices, origin, PairScope::Terminal).is_ok()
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
        stoppable: service.discovery() == rein_protocol::LocalServerDiscovery::On
            && stoppable(devices, origin),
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
        LocalServersRequest::Watch {
            thread_id: None, ..
        } => {
            conn.local_servers.end_watches();
            Ok(ResponseBody::Ack)
        }
        LocalServersRequest::Unwatch { thread_id } => {
            conn.local_servers.end_watch(&thread_id);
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
        LocalServersRequest::Watch { .. }
        | LocalServersRequest::OpenTunnel { .. }
        | LocalServersRequest::Stop { .. } => Err(crate::server::not_implemented(
            &ClientRequest::LocalServers { request },
        )),
    }
}

/// What a deferred request needs from its connection.
pub(in crate::server) struct Deferred {
    pub(in crate::server) service: Arc<LocalServerService>,
    pub(in crate::server) devices: Arc<DeviceRegistry>,
    pub(in crate::server) origin: SessionOrigin,
    pub(in crate::server) servers: Arc<ConnectionServers>,
    pub(in crate::server) replies: ReplySender,
    pub(in crate::server) frame_limit: Option<usize>,
    /// Records what a stop did, for the audit trail.
    pub(in crate::server) audit: Audit,
}

/// Records one action of this connection's device in the audit trail.
pub(in crate::server) type Audit = Arc<dyn Fn(&str, serde_json::Value) + Send + Sync>;

/// Answers `watch`, `open_tunnel` and `stop` from their own task.
pub(in crate::server) fn spawn_deferred(id: u64, request: ClientRequest, deferred: Deferred) {
    let ClientRequest::LocalServers { request } = request else {
        return;
    };
    match request {
        LocalServersRequest::Watch {
            thread_id: Some(thread_id),
            background,
        } => match deferred.servers.begin_watch(&thread_id) {
            Ok(stopped) => {
                crate::server::spawn_checked(follow(id, thread_id, background, stopped, deferred));
            }
            Err(error) => {
                crate::server::spawn_checked(async move {
                    let _ = deferred.replies.send(error_frame(id, error)).await;
                });
            }
        },
        LocalServersRequest::OpenTunnel { thread_id, port } => {
            crate::server::spawn_checked(async move {
                let result = deferred
                    .servers
                    .tunnels
                    .open_waiting(&deferred.service, &thread_id, port)
                    .await;
                match result {
                    Ok((stream_id, start)) => {
                        let text =
                            response_frame(id, ResponseBody::TunnelOpened { stream_id }, None);
                        let reply = deferred.replies.reply(text);
                        if reply.announce_stream(&deferred.replies.tx).await {
                            let _ = start.send(());
                        } else {
                            deferred.servers.tunnels.discard(stream_id);
                        }
                    }
                    Err(error) => {
                        let _ = deferred.replies.send(error_frame(id, error)).await;
                    }
                }
            });
        }
        LocalServersRequest::Stop { thread_id, port } => {
            crate::server::spawn_checked(async move {
                let result = deferred.service.stop_listed(&thread_id, port).await;
                (deferred.audit)(
                    "local_server.stop",
                    serde_json::json!({
                        "thread_id": thread_id.as_str(),
                        "port": port,
                        "ok": result.is_ok(),
                    }),
                );
                let frame = match result {
                    Ok(()) => response_frame(id, ResponseBody::Ack, None),
                    Err(error) => error_frame(id, error),
                };
                let _ = deferred.replies.send(frame).await;
            });
        }
        _ => {}
    }
}

/// Answers a watch, then sends each change of the thread's list or of this
/// connection's tunnel availability until the thread is unwatched, watched
/// again, or the connection closes. A watch ended before it answered still
/// answers.
async fn follow(
    id: u64,
    thread_id: ThreadId,
    background: bool,
    mut stopped: tokio::sync::oneshot::Receiver<()>,
    deferred: Deferred,
) {
    let Deferred {
        service,
        devices,
        origin,
        servers,
        replies,
        frame_limit,
        audit: _,
    } = deferred;
    // The follower must not keep the connection's state alive: its stop
    // sender drops with it, which is what ends this task.
    drop(servers);
    // Held for as long as this follows: the scanner runs while it is, at
    // the slow pace when nobody looks (ADR-205).
    let (_guard, mut snapshots) = service.watch_as(background);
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
    if !replies.reply(answer).announce_stream(&replies.tx).await {
        return;
    }
    loop {
        tokio::select! {
            biased;
            _ = &mut stopped => return,
            changed = snapshots.changed() => if changed.is_err() { return },
            changed = tunnel.changed() => if changed.is_err() { return },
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
        if crate::server::check_effect().is_err() || replies.send(text).await.is_err() {
            return;
        }
    }
}

/// Nothing to forward per connection: a watch's follower is its own task.
pub(super) fn spawn(_conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(async {})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_servers::scan::{Bind, Listening};
    use crate::local_servers::tests::{
        agent_root, root, service_with, two_thread_probe, vite_probe,
    };
    use std::time::Duration;

    /// The next frame on the connection: an answer's view by request id, or
    /// a pushed change's view.
    async fn next_view(rx: &mut mpsc::Receiver<Outbound>) -> (Option<u64>, LocalServersView) {
        let frame = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("a frame in time")
            .expect("the connection is open");
        let Outbound::Text(text) = frame else {
            panic!("expected text");
        };
        match serde_json::from_str::<ServerFrame>(&text).unwrap() {
            ServerFrame::Response {
                id,
                result: Ok(ResponseBody::LocalServers { view }),
            } => (Some(id), view),
            ServerFrame::LocalServersChanged { view } => (None, view),
            other => panic!("unexpected frame {other:?}"),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn one_connection_follows_two_threads_and_an_unwatch_ends_only_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let probe = two_thread_probe(5173);
        let service = service_with(
            dir.path(),
            Arc::clone(&probe),
            vec![agent_root("t1"), root("t2", 200)],
        );
        service.start();
        let (tx, mut rx) = mpsc::channel(16);
        let servers = Arc::new(ConnectionServers::new(tx.clone()));
        let devices = Arc::new(DeviceRegistry::in_memory());
        let deferred = || Deferred {
            service: Arc::clone(&service),
            devices: Arc::clone(&devices),
            origin: SessionOrigin::local(),
            servers: Arc::clone(&servers),
            replies: ReplySender {
                tx: tx.clone(),
                paired: None,
            },
            frame_limit: None,
            audit: Arc::new(|_: &str, _: serde_json::Value| {}),
        };
        let watch = |thread: &str| ClientRequest::LocalServers {
            request: LocalServersRequest::Watch {
                thread_id: Some(ThreadId::new(thread)),
                background: false,
            },
        };
        // The panel's thread and a forwarded page's thread, side by side.
        spawn_deferred(1, watch("t1"), deferred());
        let (id, view) = next_view(&mut rx).await;
        assert_eq!(
            (id, view.thread_id.as_str(), view.servers.len()),
            (Some(1), "t1", 1)
        );
        spawn_deferred(2, watch("t2"), deferred());
        let (id, view) = next_view(&mut rx).await;
        assert_eq!(
            (id, view.thread_id.as_str(), view.servers.len()),
            (Some(2), "t2", 0)
        );

        // t2 starts a server: t2's follower says so, and t1's still runs.
        probe.listening.lock().unwrap().push(Listening {
            pid: 201,
            port: 8000,
            bind: Bind::Loopback4,
        });
        let (id, view) = next_view(&mut rx).await;
        assert_eq!((id, view.thread_id.as_str()), (None, "t2"));
        assert_eq!(view.servers[0].port, 8000);

        // Unwatching t2 ends only t2's follower: both servers stop, and only
        // t1 hears about it.
        servers.end_watch(&ThreadId::new("t2"));
        probe.listening.lock().unwrap().clear();
        let (id, view) = next_view(&mut rx).await;
        assert_eq!(
            (id, view.thread_id.as_str(), view.servers.len()),
            (None, "t1", 0)
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(4500), rx.recv())
                .await
                .is_err(),
            "an unwatched thread is not followed"
        );
        service.stop();
    }

    #[test]
    fn a_device_without_the_terminal_scope_sees_the_list_but_may_not_tunnel() {
        let dir = tempfile::tempdir().unwrap();
        let service = service_with(dir.path(), vite_probe(5173), vec![agent_root("t1")]);
        let devices = DeviceRegistry::in_memory();
        let viewer = [7u8; 32];
        let operator = [8u8; 32];
        devices
            .insert_scoped(
                "dev_view",
                viewer,
                vec![PairScope::View, PairScope::Approve],
            )
            .unwrap();
        devices
            .insert_scoped(
                "dev_term",
                operator,
                vec![PairScope::View, PairScope::Terminal],
            )
            .unwrap();
        assert_eq!(
            availability(&service, &devices, &SessionOrigin::secure(viewer)),
            TunnelAvailability::NotPermitted
        );
        assert_eq!(
            availability(&service, &devices, &SessionOrigin::secure(operator)),
            TunnelAvailability::Available
        );
        // An unknown key is denied too: missing authority is never assumed.
        assert_eq!(
            availability(&service, &devices, &SessionOrigin::secure([9u8; 32])),
            TunnelAvailability::NotPermitted
        );
        assert_eq!(
            availability(&service, &devices, &SessionOrigin::local()),
            TunnelAvailability::Available
        );
        // The setting is checked first: off is off for everyone.
        service.set_tunnel_enabled(false).unwrap();
        assert_eq!(
            availability(&service, &devices, &SessionOrigin::local()),
            TunnelAvailability::TurnedOff
        );
        // Stopping needs the terminal scope, whatever the tunnel setting.
        let t1 = ThreadId::new("t1");
        assert!(
            !view(
                &service,
                &devices,
                &SessionOrigin::secure(viewer),
                &t1,
                Vec::new()
            )
            .stoppable
        );
        assert!(
            view(
                &service,
                &devices,
                &SessionOrigin::secure(operator),
                &t1,
                Vec::new()
            )
            .stoppable
        );
        assert!(view(&service, &devices, &SessionOrigin::local(), &t1, Vec::new()).stoppable);
    }

    #[test]
    fn only_the_waiting_requests_leave_the_loop() {
        let thread = || ThreadId::new("t1");
        let request = |request| ClientRequest::LocalServers { request };
        assert!(defers_reply(&request(LocalServersRequest::Watch {
            thread_id: Some(thread()),
            background: true,
        })));
        assert!(defers_reply(&request(LocalServersRequest::OpenTunnel {
            thread_id: thread(),
            port: 5173
        })));
        // A stop waits up to the grace for the server to go.
        assert!(defers_reply(&request(LocalServersRequest::Stop {
            thread_id: thread(),
            port: 5173
        })));
        assert!(!defers_reply(&request(LocalServersRequest::Watch {
            thread_id: None,
            background: false,
        })));
        assert!(!defers_reply(&request(LocalServersRequest::Unwatch {
            thread_id: thread()
        })));
        assert!(!defers_reply(&request(LocalServersRequest::CloseTunnel {
            stream_id: 1
        })));
        assert!(!defers_reply(&request(LocalServersRequest::GetSettings)));
    }
}
