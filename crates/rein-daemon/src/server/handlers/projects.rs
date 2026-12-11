//! Registered projects: list, add (open, create, clone), rename, remove,
//! directory browsing for the add-project picker, background clones and the
//! rein-managed clone folder.
//!
//! Clone progress is a transient frame; a client that reconnects asks for the
//! current clones with `ListProjectClones`.

use rein_protocol::{ClientRequest, ProtoError, ResponseBody, ServerFrame};
use tokio::task::JoinHandle;

use crate::server::Connection;
use crate::server::forward::{
    ForwardConfig, ForwardContext, ForwardFrame, LagPolicy, forward_loop,
};

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::ListProjects { .. }
            | ClientRequest::AddProject { .. }
            | ClientRequest::RenameProject { .. }
            | ClientRequest::RemoveProject { .. }
            | ClientRequest::BrowseDirectories { .. }
            | ClientRequest::StartProjectClone { .. }
            | ClientRequest::CancelProjectClone { .. }
            | ClientRequest::ListProjectClones { .. }
            | ClientRequest::GetProjectSettings { .. }
            | ClientRequest::SetProjectSettings { .. }
    )
}

/// Handles one project request for this daemon's host.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    let projects = &conn.state.projects;
    match request {
        ClientRequest::ListProjects { host } => {
            if let Some(error) = conn.local_host_error(&host) {
                return Err(error);
            }
            // Each names its repository, so a client can group the same
            // repository on several computers (ADR-134).
            let list = projects.list().await;
            let projects = tokio::task::spawn_blocking(move || {
                list.into_iter()
                    .map(crate::projects::repo::described)
                    .collect::<Vec<_>>()
            })
            .await
            .map_err(|error| {
                ProtoError::plain(
                    rein_protocol::ProtoErrorCode::Internal,
                    format!("could not list projects: {error}"),
                )
            })?;
            Ok(ResponseBody::Projects { projects })
        }
        ClientRequest::AddProject { host, source, name } => {
            if let Some(error) = conn.local_host_error(&host) {
                return Err(error);
            }
            projects
                .add(source, name)
                .await
                .map(|project| ResponseBody::Project { project })
        }
        ClientRequest::RenameProject {
            host,
            project_id,
            name,
        } => {
            if let Some(error) = conn.local_host_error(&host) {
                return Err(error);
            }
            projects
                .rename(&project_id, &name)
                .await
                .map(|project| ResponseBody::Project { project })
        }
        ClientRequest::RemoveProject { host, project_id } => {
            if let Some(error) = conn.local_host_error(&host) {
                return Err(error);
            }
            projects
                .remove(&project_id)
                .await
                .map(|()| ResponseBody::Ack)
        }
        ClientRequest::BrowseDirectories { host, path } => {
            if let Some(error) = conn.local_host_error(&host) {
                return Err(error);
            }
            projects
                .browse(path.as_deref())
                .map(|listing| ResponseBody::Directories { listing })
        }
        ClientRequest::StartProjectClone {
            host,
            url,
            parent,
            folder,
            name,
            submission_id,
        } => {
            if let Some(error) = conn.local_host_error(&host) {
                return Err(error);
            }
            let submission_id = super::submission_id(submission_id)?;
            projects
                .start_clone(
                    &url,
                    parent.as_deref(),
                    folder.as_deref(),
                    name,
                    submission_id,
                )
                .await
                .map(|clone| ResponseBody::ProjectClone { clone })
        }
        ClientRequest::CancelProjectClone { host, clone_id } => {
            if let Some(error) = conn.local_host_error(&host) {
                return Err(error);
            }
            projects
                .cancel_clone(&clone_id)
                .await
                .map(|clone| ResponseBody::ProjectClone { clone })
        }
        ClientRequest::ListProjectClones { host } => {
            if let Some(error) = conn.local_host_error(&host) {
                return Err(error);
            }
            Ok(ResponseBody::ProjectClones {
                clones: projects.clones(),
            })
        }
        ClientRequest::GetProjectSettings { host } => {
            if let Some(error) = conn.local_host_error(&host) {
                return Err(error);
            }
            Ok(ResponseBody::ProjectSettings {
                settings: projects.settings(),
            })
        }
        ClientRequest::SetProjectSettings { host, managed_root } => {
            if let Some(error) = conn.local_host_error(&host) {
                return Err(error);
            }
            projects
                .set_managed_root(managed_root.as_deref())
                .await
                .map(|settings| ResponseBody::ProjectSettings { settings })
        }
        other => Err(crate::server::not_implemented(&other)),
    }
}

/// Spawns the clone progress forwarder for one connection.
///
/// Progress frames are snapshots, so a client that falls behind only needs
/// the newer ones: lag skips instead of dropping the connection.
pub(super) fn spawn(conn: &Connection) -> JoinHandle<()> {
    let mut config = ForwardConfig::always_on("clone progress broadcast");
    config.lag = LagPolicy::Skip;
    tokio::spawn(forward_loop(
        conn.state.projects.subscribe_clones(),
        ForwardContext::for_connection(conn),
        config,
        |event: rein_protocol::ProjectCloneEvent, _last| {
            Some(ForwardFrame::transient(ServerFrame::ProjectCloneEvent {
                event,
            }))
        },
    ))
}
