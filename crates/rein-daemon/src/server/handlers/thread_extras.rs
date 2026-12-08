//! Thread extras (ADR-112): regenerate a title, move a thread to another
//! project, turn a chat into a project, and side chats.
//!
//! **Regenerate title** waits for a model, so the read loop runs it off the
//! loop ([`regenerate_off_loop`]); the others are quick record changes.

use rein_protocol::{ClientRequest, ProjectSource, ProtoError, ProtoErrorCode, ResponseBody};
use serde_json::json;
use tokio::task::JoinHandle;

use crate::server::{AppState, Connection, SessionOrigin};
use crate::threads::ManagerError;

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::RegenerateThreadTitle { .. }
            | ClientRequest::MoveThreadToProject { .. }
            | ClientRequest::TurnChatIntoProject { .. }
            | ClientRequest::StartSideChat { .. }
    )
}

/// Handles one thread-extras request.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    match request {
        request @ ClientRequest::RegenerateThreadTitle { .. } => {
            regenerate_off_loop(&conn.state, &conn.origin, request).await
        }
        ClientRequest::MoveThreadToProject {
            thread_id,
            project_path,
        } => {
            // Only a project registered on this host is a destination, so a
            // client can never point a thread at an arbitrary folder.
            let projects = conn.state.projects.list().await;
            let Some(project) = projects
                .iter()
                .find(|project| same_folder(&project.path, &project_path))
            else {
                return Err(ProtoError::new(
                    ProtoErrorCode::NotFound,
                    "that folder is not a project on this computer",
                    "Add the folder as a project first, then move the thread.",
                ));
            };
            if !std::path::Path::new(&project.path).is_dir() {
                return Err(ProtoError::new(
                    ProtoErrorCode::NotFound,
                    format!("{} is missing", project.path),
                    "Restore the folder or pick another project.",
                ));
            }
            let summary = conn
                .state
                .manager
                .move_thread_to_project(&thread_id, &project.path)
                .await
                .map_err(ManagerError::into_proto)?;
            conn.audit(
                "thread.moved",
                Some("thread"),
                Some(thread_id.as_str()),
                json!({ "project": project.id }),
            );
            Ok(ResponseBody::ThreadMoved { summary })
        }
        ClientRequest::TurnChatIntoProject { thread_id } => {
            let folder = conn
                .state
                .manager
                .chat_folder(&thread_id)
                .await
                .map_err(ManagerError::into_proto)?;
            let project = conn
                .state
                .projects
                .add(ProjectSource::Existing { path: folder }, None)
                .await?;
            let summary = conn
                .state
                .manager
                .turn_chat_into_project(&thread_id)
                .await
                .map_err(ManagerError::into_proto)?;
            conn.audit(
                "thread.chat_into_project",
                Some("thread"),
                Some(thread_id.as_str()),
                json!({ "project": project.id }),
            );
            Ok(ResponseBody::ThreadMoved { summary })
        }
        ClientRequest::StartSideChat {
            thread_id,
            turn_id,
            question,
        } => {
            let forked = conn
                .state
                .manager
                .start_side_chat(&thread_id, &turn_id, &question)
                .await
                .map_err(ManagerError::into_proto)?;
            conn.audit(
                "thread.side_chat",
                Some("thread"),
                Some(forked.thread_id.as_ref()),
                json!({ "parent": thread_id.as_str(), "turn": turn_id.as_str() }),
            );
            Ok(ResponseBody::ThreadForked {
                thread_id: forked.thread_id,
                summary: forked.summary,
            })
        }
        other => Err(crate::server::not_implemented(&other)),
    }
}

/// Runs **Regenerate title** and audits it, whichever loop called it.
///
/// The model can take its whole deadline to answer, and the connection must
/// keep answering everything else meanwhile.
pub(crate) async fn regenerate_off_loop(
    state: &AppState,
    origin: &SessionOrigin,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    let ClientRequest::RegenerateThreadTitle { thread_id } = request else {
        return Err(crate::server::not_implemented(&request));
    };
    let summary = state
        .manager
        .regenerate_thread_title(&thread_id)
        .await
        .map_err(ManagerError::into_proto)?;
    crate::server::record_audit(
        state,
        origin,
        "thread.title_regenerated",
        Some("thread"),
        Some(thread_id.as_str()),
        json!({ "title": summary.title }),
    );
    Ok(ResponseBody::ThreadRenamed { summary })
}

/// Thread rows arrive as normal upserts; no stream of its own.
pub(super) fn spawn(_conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(async {})
}

fn same_folder(left: &str, right: &str) -> bool {
    let trim = |path: &str| path.trim_end_matches(['/', '\\']).to_owned();
    trim(left) == trim(right)
}
