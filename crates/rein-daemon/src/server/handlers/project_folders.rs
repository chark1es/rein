//! A project's other repositories and folders (ADR-278): read and replaced as
//! a whole. The scope gate already ran.

use rein_protocol::{ClientRequest, ProjectFoldersRequest, ProtoError, ResponseBody};
use serde_json::json;
use tokio::task::JoinHandle;

use crate::server::Connection;

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(request, ClientRequest::ProjectFolders { .. })
}

/// Reads or saves one project's list.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    let ClientRequest::ProjectFolders { request } = request else {
        return Err(crate::server::not_implemented(&request));
    };
    let (ProjectFoldersRequest::Get { host, .. } | ProjectFoldersRequest::Set { host, .. }) =
        &request;
    if let Some(error) = conn.local_host_error(host) {
        return Err(error);
    }
    let service = &conn.state.project_folders;
    let view = match request {
        ProjectFoldersRequest::Get { project_id, .. } => service.view(&project_id).await?,
        ProjectFoldersRequest::Set {
            project_id,
            revision,
            folders,
            ..
        } => {
            let view = service.set(&project_id, revision, folders).await?;
            conn.audit(
                "project.folders",
                Some("project"),
                Some(&project_id),
                json!({"folders": view.folders.len()}),
            );
            view
        }
    };
    Ok(ResponseBody::ProjectFolders { view })
}

/// Nothing to push: a list is read when it is shown, and a save made from an
/// old one is refused.
pub(super) fn spawn(_conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(async {})
}
