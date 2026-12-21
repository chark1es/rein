//! The person's instruction layers and the effective-prompt view (ADR-242).
//!
//! Answered whether or not memory is on: layers are not a memory feature
//! and have no Labs switch. Saving needs the same scope as a setting.

use rein_protocol::{ClientRequest, InstructionsRequest, ProtoError, ProtoErrorCode, ResponseBody};
use tokio::task::JoinHandle;

use crate::server::Connection;

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(request, ClientRequest::Instructions { .. })
}

/// Handles one instructions request.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    let ClientRequest::Instructions { request } = request else {
        return Err(crate::server::not_implemented(&request));
    };
    let service = &conn.state.instructions;
    match request {
        InstructionsRequest::Get { layer } => service
            .get(&layer)
            .await
            .map(|layer| ResponseBody::InstructionLayer { layer }),
        InstructionsRequest::Put {
            layer,
            body,
            inherit_global,
            base_revision,
        } => service
            .put(&layer, &body, inherit_global, base_revision, "person")
            .await
            .map(|outcome| ResponseBody::InstructionPut { outcome }),
        InstructionsRequest::History { layer } => service
            .history(&layer)
            .await
            .map(|revisions| ResponseBody::InstructionHistory { revisions }),
        InstructionsRequest::Effective {
            harness,
            workspace_path,
            project_id,
            thread_id,
        } => {
            let facts = match &thread_id {
                Some(thread_id) => Some(
                    conn.state
                        .manager
                        .thread_instruction_facts(thread_id)
                        .await
                        .map_err(|_| {
                            ProtoError::plain(
                                ProtoErrorCode::NotFound,
                                format!("no thread {thread_id} here"),
                            )
                        })?,
                ),
                None => None,
            };
            // A thread's own folder and window stand in for the ones not
            // given; the harness asked about stays the caller's.
            let workspace = workspace_path
                .filter(|path| !path.trim().is_empty())
                .or_else(|| {
                    project_id
                        .is_none()
                        .then(|| facts.as_ref().map(|facts| facts.workspace_path.clone()))
                        .flatten()
                });
            let window = facts.as_ref().and_then(|facts| facts.context_window);
            service
                .effective(
                    harness,
                    workspace.as_deref(),
                    project_id.as_deref(),
                    window,
                    facts.as_ref(),
                )
                .await
                .map(|view| ResponseBody::InstructionsEffective { view })
        }
    }
}

/// Instructions publish no transient events: a client re-reads what it
/// shows after it saves.
pub(super) fn spawn(_conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(async {})
}
