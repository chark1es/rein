//! Importing conversations that Claude Code and Codex already saved.
//!
//! Scanning is read-only and needs `view`; starting an import creates projects
//! and threads, so it needs `approve`. Progress is a transient frame; a client
//! that reconnects asks for the current run with `SessionImportStatus`.

use rein_protocol::{ClientRequest, ProtoError, ResponseBody, ServerFrame};
use tokio::task::JoinHandle;

use crate::server::Connection;
use crate::server::forward::{ForwardConfig, ForwardContext, ForwardFrame, forward_loop};

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::ScanSessionImports { .. }
            | ClientRequest::ImportSessions { .. }
            | ClientRequest::SessionImportStatus { .. }
    )
}

/// Scan and start use the bounded background queue, which checks the
/// host before dispatch and checks the grant again beside the reply.
pub(in crate::server) async fn deferred(
    import: &crate::import::ImportService,
    request: ClientRequest,
    check: impl FnOnce() -> Result<(), ProtoError>,
) -> Result<ResponseBody, ProtoError> {
    // A client-side timeout doesn't close the connection. Drop discovery
    // at the same deadline so its worker sees cancellation on the next read.
    let limit = std::time::Duration::from_secs(60);
    match request {
        ClientRequest::ScanSessionImports { .. } => Ok(ResponseBody::SessionImports {
            scan: tokio::time::timeout(limit, import.scan())
                .await
                .map_err(|_| crate::server::reads::read_timeout())?,
        }),
        ClientRequest::ImportSessions {
            projects,
            submission_id,
            ..
        } => {
            let submission_id = super::submission_id(submission_id)?;
            let start = import.start_checked(projects, submission_id, check);
            let progress = tokio::time::timeout(limit, start)
                .await
                .map_err(|_| crate::server::reads::read_timeout())??;
            Ok(ResponseBody::SessionImportStatus {
                progress: Some(progress),
            })
        }
        other => Err(crate::server::not_implemented(&other)),
    }
}

/// Status needs no filesystem walk and stays on the connection.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    match request {
        ClientRequest::SessionImportStatus { host } => {
            if let Some(error) = conn.local_host_error(&host) {
                return Err(error);
            }
            Ok(ResponseBody::SessionImportStatus {
                progress: conn.state.import.status().await,
            })
        }
        other => Err(crate::server::not_implemented(&other)),
    }
}

/// Spawns this service's progress forwarder for one connection.
pub(super) fn spawn(conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(forward_loop(
        conn.state.import.subscribe(),
        ForwardContext::for_connection(conn),
        ForwardConfig::always_on("import progress broadcast"),
        |event: rein_protocol::ImportEvent, _last| {
            Some(ForwardFrame::transient(ServerFrame::ImportEvent { event }))
        },
    ))
}
