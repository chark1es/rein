//! `rein.json`: reading it, approving it, overrides and running its actions
//! (ADR-147).
//!
//! Every request names a folder, which must be a folder this daemon already
//! serves files for (a registered project or a thread's workspace), the
//! same rule the IDE's file requests follow. Run progress is a transient
//! frame; a client that reconnects asks again with `ListProjectActionRuns`.

use std::path::PathBuf;

use rein_protocol::{ClientRequest, ProtoError, ProtoErrorCode, ResponseBody, ServerFrame};
use tokio::task::JoinHandle;

use crate::project_config::store::RunRefusal;
use crate::server::Connection;
use crate::server::forward::{
    ForwardConfig, ForwardContext, ForwardFrame, LagPolicy, forward_loop,
};

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::GetProjectConfig { .. }
            | ClientRequest::SetProjectConfigTrust { .. }
            | ClientRequest::SetProjectConfigOverrides { .. }
            | ClientRequest::GetProjectConfigDefaults { .. }
            | ClientRequest::SetProjectConfigDefaults { .. }
            | ClientRequest::RunProjectAction { .. }
            | ClientRequest::ListProjectActionRuns { .. }
    )
}

/// The folder, canonical, when this daemon serves it.
async fn folder(conn: &Connection, path: String) -> Result<PathBuf, ProtoError> {
    let fs = std::sync::Arc::clone(&conn.state.fs);
    tokio::task::spawn_blocking(move || fs.workspace(&path))
        .await
        .map_err(|error| {
            ProtoError::plain(
                ProtoErrorCode::Internal,
                format!("could not check the folder: {error}"),
            )
        })?
        .map_err(crate::fs::FsError::into_proto)
}

fn saved(error: String) -> ProtoError {
    ProtoError::new(
        ProtoErrorCode::InvalidRequest,
        error,
        "Check the value and try again",
    )
}

/// Handles one project config request for this daemon's host.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    let actions = &conn.state.project_actions;
    match request {
        ClientRequest::GetProjectConfig { host, path } => {
            if let Some(error) = conn.local_host_error(&host) {
                return Err(error);
            }
            let folder = folder(conn, path).await?;
            Ok(ResponseBody::ProjectConfig {
                view: actions.view(folder).await?,
            })
        }
        ClientRequest::SetProjectConfigTrust {
            host,
            path,
            hash,
            worktree_commands,
        } => {
            if let Some(error) = conn.local_host_error(&host) {
                return Err(error);
            }
            let folder = folder(conn, path).await?;
            let store = std::sync::Arc::clone(actions.store());
            let target = folder.clone();
            let result = tokio::task::spawn_blocking(move || {
                store.set_trust_covering(&target, hash.as_deref(), worktree_commands)
            })
            .await
            .map_err(|error| {
                ProtoError::plain(
                    ProtoErrorCode::Internal,
                    format!("could not save the approval: {error}"),
                )
            })?;
            match result {
                Ok(()) => {}
                Err(RunRefusal::Changed) => {
                    return Err(ProtoError::new(
                        ProtoErrorCode::Conflict,
                        "rein.json changed since you reviewed it",
                        "Review the file again before approving it",
                    ));
                }
                Err(_) => {
                    return Err(ProtoError::new(
                        ProtoErrorCode::NotFound,
                        "this folder has no usable rein.json to approve",
                        "Fix the file, then review it again",
                    ));
                }
            }
            Ok(ResponseBody::ProjectConfig {
                view: actions.view(folder).await?,
            })
        }
        ClientRequest::SetProjectConfigOverrides {
            host,
            path,
            overrides,
            fields,
            expected_overrides,
        } => {
            if let Some(error) = conn.local_host_error(&host) {
                return Err(error);
            }
            let folder = folder(conn, path).await?;
            let store = std::sync::Arc::clone(actions.store());
            let target = folder.clone();
            let written = tokio::task::spawn_blocking(move || {
                store.edit_overrides(
                    &target,
                    overrides,
                    fields.as_deref(),
                    expected_overrides.as_ref(),
                )
            })
            .await
            .map_err(|error| ProtoError::plain(ProtoErrorCode::Internal, error.to_string()))?
            .map_err(saved)?;
            if !written {
                return Err(ProtoError::plain(
                    ProtoErrorCode::Conflict,
                    "The project setting changed. Review the latest value and save again.",
                ));
            }
            Ok(ResponseBody::ProjectConfig {
                view: actions.view(folder).await?,
            })
        }
        ClientRequest::GetProjectConfigDefaults { host } => {
            if let Some(error) = conn.local_host_error(&host) {
                return Err(error);
            }
            Ok(ResponseBody::ProjectConfigDefaults {
                defaults: actions.store().defaults(),
            })
        }
        ClientRequest::SetProjectConfigDefaults { host, defaults } => {
            if let Some(error) = conn.local_host_error(&host) {
                return Err(error);
            }
            let store = std::sync::Arc::clone(actions.store());
            let defaults = tokio::task::spawn_blocking(move || store.set_defaults(defaults))
                .await
                .map_err(|error| ProtoError::plain(ProtoErrorCode::Internal, error.to_string()))?
                .map_err(saved)?;
            Ok(ResponseBody::ProjectConfigDefaults { defaults })
        }
        ClientRequest::RunProjectAction {
            host,
            path,
            thread_id,
            action,
            hash,
            cols,
            rows,
        } => {
            if let Some(error) = conn.local_host_error(&host) {
                return Err(error);
            }
            let device = conn.require_device()?;
            let folder = folder(conn, path).await?;
            actions
                .run_manual(folder, thread_id, &action, &hash, (cols, rows), &device)
                .await
                .map(|run| ResponseBody::ProjectActionRun { run })
        }
        ClientRequest::ListProjectActionRuns { host, thread_id } => {
            if let Some(error) = conn.local_host_error(&host) {
                return Err(error);
            }
            Ok(ResponseBody::ProjectActionRuns {
                runs: actions.runs(thread_id.as_ref()),
            })
        }
        other => Err(crate::server::not_implemented(&other)),
    }
}

/// Spawns the action-run forwarder for one connection.
///
/// Each frame is the run's whole state, so a client that falls behind only
/// needs the newer ones.
pub(super) fn spawn(conn: &Connection) -> JoinHandle<()> {
    let mut config = ForwardConfig::always_on("project action broadcast");
    config.lag = LagPolicy::Skip;
    tokio::spawn(forward_loop(
        conn.state.project_actions.subscribe(),
        ForwardContext::for_connection(conn),
        config,
        |event: rein_protocol::ProjectActionEvent, _last| {
            Some(ForwardFrame::transient(ServerFrame::ProjectActionEvent {
                event,
            }))
        },
    ))
}
