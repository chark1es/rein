//! Registered projects: list, add (open, create, clone), rename, remove,
//! directory browsing for the add-project picker, background clones and the
//! rein-managed clone folder.
//!
//! Clone progress is a transient frame; a client that reconnects asks for the
//! current clones with `ListProjectClones`.

use rein_protocol::{ClientRequest, ProtoError, ResponseBody, ServerFrame};
use tokio::task::JoinHandle;

use crate::server::forward::{
    ForwardConfig, ForwardContext, ForwardFrame, LagPolicy, forward_loop,
};
use crate::server::{Connection, reads};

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
    if let Some(error) = host(&request).and_then(|host| conn.local_host_error(host)) {
        return Err(error);
    }
    deferred(conn.state.projects.clone(), request).await
}

pub(in crate::server) fn host(request: &ClientRequest) -> Option<&rein_protocol::HostId> {
    use ClientRequest::*;
    match request {
        ListProjects { host }
        | AddProject { host, .. }
        | RenameProject { host, .. }
        | RemoveProject { host, .. }
        | StartProjectClone { host, .. }
        | CancelProjectClone { host, .. }
        | ListProjectClones { host }
        | GetProjectSettings { host }
        | SetProjectSettings { host, .. } => Some(host),
        _ => None,
    }
}

/// The existing service performs synchronous path, Git metadata and
/// registry I/O. Run that entire operation on a bounded worker.
pub(in crate::server) async fn deferred(
    projects: std::sync::Arc<crate::projects::ProjectService>,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    if matches!(
        request,
        ClientRequest::CancelProjectClone { .. } | ClientRequest::ListProjects { .. }
    ) {
        return execute(projects, request).await;
    }
    static JOBS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(8);
    let runtime = tokio::runtime::Handle::current();
    crate::server::reads::bounded_read(&JOBS, move || runtime.block_on(execute(projects, request)))
        .await
}

async fn with_repositories<F>(
    projects: &crate::projects::ProjectService,
    mut list: Vec<rein_protocol::Project>,
    read: impl Fn(String) -> F,
) -> Result<Vec<rein_protocol::Project>, ProtoError>
where
    F: std::future::Future<Output = Result<Option<String>, ProtoError>>,
{
    use futures::StreamExt;
    // Queue independently by drive so even the futures waiting on a
    // blocked drive cannot crowd other names out of the 300 ms window.
    // The shared pool enforces both limits across callers and timeouts.
    let mut groups = std::collections::BTreeMap::new();
    for (index, project) in list.iter_mut().enumerate().filter(|(_, p)| p.git) {
        project.repo = projects.known_repository(&project.id);
        let group = reads::path_group(std::path::Path::new(&project.path));
        groups
            .entry(group)
            .or_insert_with(Vec::new)
            .push((index, project.path.clone()));
    }
    let mut names = futures::stream::select_all(groups.into_values().map(|paths| {
        futures::stream::iter(paths)
            .map(|(index, path)| {
                let result = read(path);
                async move { (index, result.await) }
            })
            .buffer_unordered(reads::REPOSITORY_LOOKUPS / 2)
    }));
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(300);
    while let Ok(Some((index, result))) = tokio::time::timeout_at(deadline, names.next()).await {
        match result {
            Ok(name) => {
                list[index].repo = name;
                projects.remember_repository(&list[index]);
            }
            Err(error) if error.code == rein_protocol::ProtoErrorCode::Forbidden => {
                return Err(error);
            }
            Err(_) => {}
        }
    }
    crate::server::check_effect()?;
    Ok(list)
}

async fn execute(
    projects: std::sync::Arc<crate::projects::ProjectService>,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    match request {
        ClientRequest::ListProjects { .. } => {
            let projects =
                with_repositories(&projects, projects.list().await, reads::repository).await?;
            Ok(ResponseBody::Projects { projects })
        }
        ClientRequest::AddProject {
            host: _,
            source,
            name,
        } => projects
            .add(source, name)
            .await
            .map(|project| ResponseBody::Project { project }),
        ClientRequest::RenameProject {
            host: _,
            project_id,
            name,
        } => projects
            .rename(&project_id, &name)
            .await
            .map(|project| ResponseBody::Project { project }),
        ClientRequest::RemoveProject {
            host: _,
            project_id,
        } => projects
            .remove(&project_id)
            .await
            .map(|()| ResponseBody::Ack),
        ClientRequest::StartProjectClone {
            host: _,
            url,
            parent,
            folder,
            name,
            submission_id,
        } => {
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
        ClientRequest::CancelProjectClone { host: _, clone_id } => projects
            .cancel_clone(&clone_id)
            .await
            .map(|clone| ResponseBody::ProjectClone { clone }),
        ClientRequest::ListProjectClones { .. } => Ok(ResponseBody::ProjectClones {
            clones: projects.clones(),
        }),
        ClientRequest::GetProjectSettings { .. } => Ok(ResponseBody::ProjectSettings {
            settings: projects.settings(),
        }),
        ClientRequest::SetProjectSettings {
            host: _,
            managed_root,
        } => projects
            .set_managed_root(managed_root.as_deref())
            .await
            .map(|settings| ResponseBody::ProjectSettings { settings }),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::{Permission, checked_task};
    use rein_protocol::{HostId, ProjectSource, ProtoErrorCode};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    #[tokio::test(start_paused = true)]
    async fn the_registry_is_available_while_remote_names_are_blocked() {
        let project = rein_protocol::Project {
            id: "p".into(),
            host: HostId::new("h"),
            path: "/offline".into(),
            name: "Offline".into(),
            created_at: chrono::Utc::now(),
            git: true,
            repo: None,
        };
        let data = tempfile::tempdir().unwrap();
        let projects =
            crate::projects::ProjectService::open(data.path(), project.host.clone()).unwrap();
        let mut other = project.clone();
        other.id = "other".into();
        other.path = "/local".into();
        let mut list = Vec::new();
        for index in 0..reads::REPOSITORY_LOOKUPS {
            let mut offline = project.clone();
            offline.id = format!("offline-{index}");
            offline.path = format!("/mnt/offline/{index}");
            list.push(offline);
        }
        list.push(other);
        with_repositories(&projects, list.clone(), |path| async move {
            Ok(Some(format!("host{path}")))
        })
        .await
        .unwrap();
        let answer = with_repositories(&projects, list.clone(), |path| async move {
            if path.starts_with("/mnt/offline/") {
                std::future::pending::<()>().await;
            }
            Ok(Some("host/changed".into()))
        })
        .await
        .unwrap();
        assert_eq!(answer[0].repo.as_deref(), Some("host/mnt/offline/0"));
        assert_eq!(answer.last().unwrap().repo.as_deref(), Some("host/changed"));
        // A successful read without a remote clears the remembered name.
        let answer = with_repositories(&projects, list, |_| async { Ok(None) })
            .await
            .unwrap();
        assert!(answer.iter().all(|p| p.repo.is_none()));
        assert_eq!(projects.known_repository("other"), None);
    }

    #[tokio::test]
    async fn a_project_worker_keeps_the_grant_after_the_first_check() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let host = HostId::new("h");
        let projects = Arc::new(
            crate::projects::ProjectService::open_with_home(
                data.path(),
                host.clone(),
                home.path().into(),
            )
            .unwrap(),
        );
        let request = ClientRequest::AddProject {
            host,
            source: ProjectSource::NewFolder {
                parent: "~".into(),
                name: "forbidden".into(),
                git_init: true,
            },
            name: None,
        };
        assert!(crate::server::reads::Job::of(&request).is_some());
        let initial = AtomicBool::new(true);
        let grant = Permission::new(move || {
            if initial.swap(false, Ordering::AcqRel) {
                Ok(())
            } else {
                Err(ProtoError::plain(ProtoErrorCode::Forbidden, "revoked"))
            }
        });
        let result = checked_task(Some(grant), deferred(projects.clone(), request)).await;
        assert_eq!(result.unwrap_err().code, ProtoErrorCode::Forbidden);
        assert!(!home.path().join("forbidden").exists());
        assert!(projects.list().await.is_empty());
    }
}
