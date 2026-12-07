//! Live host-list updates (ADR-057).
//!
//! Switching a host on or off in Connect changes which hosts this daemon
//! offers. The peer sync applies the switch to the host inventory, and this
//! forwarder sends every connected client the new list, so pickers and the
//! hosts view follow the switch on every device without a reconnect.
//! `ListHosts` itself stays in the core request match.

use std::sync::atomic::{AtomicU64, Ordering};

use rein_protocol::{ClientRequest, Event, ProtoError, ResponseBody, ServerFrame, Topic};
use tokio::task::JoinHandle;

use crate::server::Connection;
use crate::server::forward::{
    ForwardConfig, ForwardContext, ForwardFrame, FullPolicy, LagPolicy, forward_loop,
};

/// This service owns no requests; it only forwards host-list changes.
pub(super) fn matches(_request: &ClientRequest) -> bool {
    false
}

/// Never reached, since [`matches`] claims nothing.
pub(super) async fn handle(
    _conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    Err(crate::server::not_implemented(&request))
}

/// Spawns this service's transient-event forwarder for one connection.
pub(super) fn spawn(conn: &Connection) -> JoinHandle<()> {
    let hosts = std::sync::Arc::clone(&conn.state.hosts);
    tokio::spawn(forward_loop(
        hosts.subscribe(),
        ForwardContext::for_connection(conn),
        ForwardConfig {
            label: "host list broadcast",
            topic: Some(Topic::Hosts),
            // Each notice carries the whole current list, so a missed one is
            // made good by the next; nothing needs a reconnect.
            lag: LagPolicy::Skip,
            full: FullPolicy::Drop,
            after_replay: false,
        },
        move |(), last: &AtomicU64| {
            Some(ForwardFrame::transient(ServerFrame::Event {
                seq: last.load(Ordering::Relaxed),
                event: host_list_event(&hosts),
            }))
        },
    ))
}

/// The event a client receives when the host list changes.
pub(crate) fn host_list_event(hosts: &crate::hosts::HostInventory) -> Event {
    Event::HostsChanged {
        hosts: hosts.client_summaries(),
    }
}
