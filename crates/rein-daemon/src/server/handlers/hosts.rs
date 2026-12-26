//! Live host-list updates (ADR-057) and the computer's name (ADR-141).
//!
//! Switching a host on or off in Connect changes which hosts this daemon
//! offers. The peer sync applies the switch to the host inventory, and this
//! forwarder sends every connected client the new list, so pickers and the
//! hosts view follow the switch on every device without a reconnect.
//! `ListHosts` itself stays in the core request match.

use std::sync::atomic::{AtomicU64, Ordering};

use rein_protocol::{
    ClientRequest, Event, ProtoError, ProtoErrorCode, ResponseBody, ServerFrame, Topic,
};
use tokio::task::JoinHandle;

use crate::server::Connection;
use crate::server::forward::{
    ForwardConfig, ForwardContext, ForwardFrame, FullPolicy, LagPolicy, forward_loop,
};

/// Renaming the computer is this service's one request; the host list
/// itself is read with `ListHosts` and `hello`.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(request, ClientRequest::SetComputerName { .. })
}

/// Renames the computer (ADR-141). Every connected client hears it from the
/// host-list forwarder below, and the name keeper gives it to rein-connect.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    let ClientRequest::SetComputerName { name } = request else {
        return Err(crate::server::not_implemented(&request));
    };
    crate::remote::authorize_computer_rename(&conn.state.devices, &conn.origin)?;
    let name = rein_protocol::normalize_computer_name(name.as_deref().unwrap_or_default())
        .map_err(|error| {
            ProtoError::new(
                ProtoErrorCode::InvalidRequest,
                error.to_string(),
                format!(
                    "Use at most {} characters on one line, or leave it empty for the host name.",
                    rein_protocol::COMPUTER_NAME_MAX_CHARS
                ),
            )
        })?;
    let names = std::sync::Arc::clone(&conn.state.computer_names);
    let custom = name.is_some();
    let saved = name.clone();
    tokio::task::spawn_blocking(move || names.rename(saved))
        .await
        .map_err(|error| internal(error.to_string()))?
        .map_err(|error| internal(error.to_string()))?;
    conn.audit(
        "computer.renamed",
        Some("machine"),
        None,
        serde_json::json!({ "name": name }),
    );
    Ok(ResponseBody::ComputerName {
        name: conn.state.hosts.computer_name(),
        custom,
    })
}

fn internal(message: String) -> ProtoError {
    ProtoError::new(
        ProtoErrorCode::Internal,
        format!("the computer's name could not be saved: {message}"),
        "Free disk space or fix the data directory, then try again.",
    )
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
            full: FullPolicy::Wait,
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
        computer_name: Some(hosts.computer_name()),
    }
}
