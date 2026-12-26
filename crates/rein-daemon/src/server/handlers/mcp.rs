//! MCP hub requests and transient events (ADR-006, ADR-036, ADR-037).
//!
//! The hub itself lives in [`crate::mcp`]; this module is the protocol edge:
//! one request envelope plus the legacy variants older clients still send, and
//! the forwarder that pushes status and tool-call events at subscribers of
//! [`rein_protocol::Topic::Mcp`].

use std::sync::atomic::{AtomicU64, Ordering};

use rein_mcp::hub::HubEvent;
use rein_protocol::{
    ClientRequest, Event, McpRequest, ProtoError, ResponseBody, ServerFrame, Topic,
};
use tokio::task::JoinHandle;

use crate::server::Connection;
use crate::server::forward::{
    ForwardConfig, ForwardContext, ForwardFrame, FullPolicy, LagPolicy, forward_loop,
};

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::Mcp { .. }
            | ClientRequest::McpList
            | ClientRequest::McpUpsert { .. }
            | ClientRequest::McpRemove { .. }
    )
}

/// Handles one MCP request.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    match request {
        // Confirming another computer for MCP secrets (ADR-136) is done on
        // this computer, in its own app: a remote client, which rein-connect
        // vouches for, cannot decide whom this machine trusts.
        ClientRequest::Mcp {
            request: request @ McpRequest::ConfirmSyncMachine { .. },
        } => {
            refuse_remote_confirm(conn.origin.is_remote())?;
            let answer = conn.state.mcp.handle(request).await?;
            // The same decision is whom the vault key travels to (ADR-249):
            // vault sync goes now, so a computer waiting for the key gets it
            // without waiting for the next periodic round (final council C
            // P1-16).
            conn.state.vault.sync_soon();
            Ok(answer)
        }
        ClientRequest::Mcp {
            request:
                request @ (McpRequest::ReadAppDocument { .. }
                | McpRequest::GetAppTool { .. }
                | McpRequest::CallAppTool { .. }
                | McpRequest::ReadAppResource { .. }),
        } => app_request(conn, request).await,
        ClientRequest::Mcp { request } => conn.state.mcp.handle(request).await,
        ClientRequest::McpList => conn.state.mcp.handle(McpRequest::ListServers).await,
        ClientRequest::McpUpsert { input } => {
            conn.state.mcp.handle(McpRequest::Upsert { input }).await
        }
        ClientRequest::McpRemove { name } => {
            conn.state.mcp.handle(McpRequest::Remove { name }).await
        }
        other => Err(crate::server::not_implemented(&other)),
    }
}

/// The app an MCP App request names, and the MCP scope it runs under
/// (ADR-149).
///
/// The request names only the thread and the journaled tool call; the app's
/// server, its identity and its `ui://` resource come from that record, so a
/// client cannot point an app at another server or resource. The scope is
/// the thread's harness's: an app reaches its server only as far as the
/// thread's own agent could.
async fn resolve_app(
    conn: &Connection,
    thread_id: &rein_protocol::ThreadId,
    tool_call_id: &str,
) -> Result<(rein_mcp::session::McpScope, rein_protocol::McpAppRef), ProtoError> {
    let found = conn
        .state
        .manager
        .mcp_app_for(thread_id, tool_call_id)
        .await
        .map_err(|error| match error {
            crate::threads::ManagerError::NotFound(_) => ProtoError::plain(
                rein_protocol::ProtoErrorCode::NotFound,
                format!("thread {thread_id} is not on this computer"),
            ),
            other => other.into_proto(),
        })?;
    let Some((harness, app)) = found else {
        return Err(ProtoError::plain(
            rein_protocol::ProtoErrorCode::NotFound,
            format!("tool call {tool_call_id} in thread {thread_id} showed no MCP App"),
        ));
    };
    // Whether the server's apps are on is checked by the hub under the
    // server's name *now* (a rename keeps the app), before anything reaches
    // it; its refusal is the same quiet `conflict` (ADR-149).
    let scope = rein_mcp::session::McpScope::harness(
        harness,
        conn.state.mcp.hub().local_host().clone(),
        Some(thread_id.clone()),
    );
    Ok((scope, app))
}

/// Answers one MCP App request for the app its thread journaled.
async fn app_request(conn: &Connection, request: McpRequest) -> Result<ResponseBody, ProtoError> {
    let hub = conn.state.mcp.hub();
    let error = rein_mcp::hub::HubError::into_proto;
    match request {
        McpRequest::ReadAppDocument {
            thread_id,
            tool_call_id,
            offset,
            digest,
        } => {
            let (scope, app) = resolve_app(conn, &thread_id, &tool_call_id).await?;
            hub.read_app_document(&scope, &app, offset, digest.as_deref())
                .await
                .map(|document| ResponseBody::McpAppDocument { document })
                .map_err(error)
        }
        McpRequest::GetAppTool {
            thread_id,
            tool_call_id,
            tool,
        } => {
            let (scope, app) = resolve_app(conn, &thread_id, &tool_call_id).await?;
            hub.app_tool_info(&scope, &app, &tool)
                .await
                .map(|info| ResponseBody::McpAppTool { info })
                .map_err(error)
        }
        McpRequest::CallAppTool {
            thread_id,
            tool_call_id,
            tool,
            arguments,
        } => {
            let (scope, app) = resolve_app(conn, &thread_id, &tool_call_id).await?;
            hub.call_app_tool(&scope, &app, &tool, arguments)
                .await
                .map(|result| ResponseBody::McpAppToolResult { result })
                .map_err(error)
        }
        McpRequest::ReadAppResource {
            thread_id,
            tool_call_id,
            uri,
        } => {
            let (scope, app) = resolve_app(conn, &thread_id, &tool_call_id).await?;
            hub.read_app_resource(&scope, &app, &uri)
                .await
                .map(|contents| ResponseBody::McpAppResource { contents })
                .map_err(error)
        }
        other => conn.state.mcp.handle(other).await,
    }
}

/// Refuses a machine confirmation that did not come from this computer.
fn refuse_remote_confirm(remote: bool) -> Result<(), ProtoError> {
    if remote {
        return Err(ProtoError::new(
            rein_protocol::ProtoErrorCode::Forbidden,
            "only this computer's own app can confirm another computer for MCP secrets",
            "Open rein on this computer and confirm it there",
        ));
    }
    Ok(())
}

/// Spawns this service's transient-event forwarder for one connection.
///
/// Hub events carry no durable sequence (a server can start or fail with no
/// turn in flight), so each frame echoes the cursor the connection has already
/// reached, exactly like `FsChanged`. A lagged client skips missed events
/// rather than reconnecting: status is re-listed on demand.
pub(super) fn spawn(conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(forward_loop(
        conn.state.mcp.hub().subscribe(),
        ForwardContext::for_connection(conn),
        ForwardConfig {
            label: "MCP hub broadcast",
            topic: Some(Topic::Mcp),
            lag: LagPolicy::Skip,
            full: FullPolicy::Wait,
            after_replay: false,
        },
        |event: HubEvent, last: &AtomicU64| map_event(event, last),
    ))
}

/// Maps one hub event onto a transient frame, dropping internal cache changes.
fn map_event(event: HubEvent, last: &AtomicU64) -> Option<ForwardFrame> {
    let event = match event {
        HubEvent::Status {
            server,
            status,
            tool_count,
            message,
            sign_in,
            at,
        } => Event::McpServerStatus {
            server,
            status,
            tool_count,
            message,
            sign_in,
            at,
        },
        HubEvent::ToolCalled {
            server,
            tool,
            qualified_name,
            caller,
            ok,
            duration_ms,
            error,
            at,
        } => Event::McpToolCalled {
            server,
            tool,
            qualified_name,
            caller,
            ok,
            duration_ms,
            error,
            at,
        },
        HubEvent::ShareApprovalRequested { approval } => {
            Event::McpShareApprovalRequested { approval }
        }
        HubEvent::ShareApprovalResolved {
            approval_id,
            decision,
        } => Event::McpShareApprovalResolved {
            approval_id,
            decision,
        },
        HubEvent::SyncChanged { status } => Event::McpSyncChanged { status },
        HubEvent::AppsChanged {
            server,
            server_id,
            enabled,
        } => Event::McpAppsChanged {
            server,
            server_id,
            enabled,
        },
        // Cache invalidation is internal; the UI learns the new list when it
        // asks for it.
        HubEvent::ToolsChanged { .. } => return None,
    };
    Some(ForwardFrame::transient(ServerFrame::Event {
        seq: last.load(Ordering::Relaxed),
        event,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_refusals_are_conflicts_clients_can_recognise() {
        // The client reads these two to show a quiet line, not a failure.
        let off = rein_mcp::hub::HubError::AppsOff("chart".into()).into_proto();
        assert_eq!(off.code, rein_protocol::ProtoErrorCode::Conflict);
        assert!(off.message.starts_with("MCP Apps are off"));
        let gone = rein_mcp::hub::HubError::AppGone("chart".into()).into_proto();
        assert_eq!(gone.code, rein_protocol::ProtoErrorCode::Conflict);
        assert!(
            gone.message
                .contains("is not the server that showed this app")
        );
    }

    #[test]
    fn only_this_computers_app_confirms_a_machine_for_mcp_secrets() {
        let refused = refuse_remote_confirm(true).unwrap_err();
        assert_eq!(refused.code, rein_protocol::ProtoErrorCode::Forbidden);
        assert!(refuse_remote_confirm(false).is_ok());
    }
}
