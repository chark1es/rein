//! Thread extras (ADR-112): regenerate a title, move a thread to another
//! project, turn a chat into a project, and side chats.
//!
//! **Regenerate title** waits for a model, so the read loop runs it off the
//! loop ([`thread_off_loop`]); the others are quick record changes.

use rein_protocol::{
    ClientRequest, Project, ProjectSource, ProtoError, ProtoErrorCode, ResponseBody,
};
use serde_json::json;
use tokio::task::JoinHandle;

use crate::server::{AppState, Connection, SessionOrigin};
use crate::threads::{ManagerError, same_folder};

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::RegenerateThreadTitle { .. }
            | ClientRequest::ThreadMoveOptions { .. }
            | ClientRequest::MoveThreadToComputer { .. }
            | ClientRequest::CancelThreadMove { .. }
            | ClientRequest::MoveThreadToProject { .. }
            | ClientRequest::TurnChatIntoProject { .. }
            | ClientRequest::StartSideChat { .. }
    )
}

/// Join a start even if the original connection closed. After a restart
/// the question's journal append is the receipt, as for CreateThread.
async fn side_chat(
    state: &AppState,
    parent: &rein_protocol::ThreadId,
    turn: Option<rein_protocol::TurnId>,
    question: String,
    start_id: Option<String>,
) -> Result<crate::threads::ForkedThread, ProtoError> {
    use crate::thread_starts::{StartedThread, valid_start_id};
    let Some(id) = start_id else {
        return state
            .manager
            .start_side_chat(parent, turn.as_ref(), &question)
            .await
            .map_err(ManagerError::into_proto);
    };
    if !valid_start_id(&id) {
        return Err(ProtoError::new(
            ProtoErrorCode::InvalidRequest,
            "Invalid side chat start id",
            "Send a UUID as the start id",
        ));
    }
    let manager = state.manager.clone();
    let source = parent.clone();
    // Hash the request as submitted. An omitted turn always refers to
    // the original choice, even if the parent has since moved on.
    let bytes = serde_json::to_vec(&(parent, &turn, &question)).expect("strings serialize");
    let print = *blake3::hash(&bytes).as_bytes();
    let key = id.clone();
    let permission = crate::server::current_permission();
    let result = state
        .thread_starts
        .run(
            &id,
            || {
                state.manager.thread_for_start(&id).map(|thread_id| {
                    Ok(StartedThread {
                        thread_id,
                        turn_id: None,
                        summary: None,
                    })
                })
            },
            move || async move {
                crate::server::checked_task(
                    permission,
                    manager.start_side_chat_once(
                        &source,
                        turn.as_ref(),
                        &question,
                        Some((key, print)),
                    ),
                )
                .await
                .map(|side| StartedThread {
                    thread_id: side.thread_id,
                    turn_id: None,
                    summary: Some(side.summary),
                })
                .map_err(ManagerError::into_proto)
            },
        )
        .await
        .ok_or_else(|| {
            ProtoError::new(
                ProtoErrorCode::Internal,
                "The side chat start stopped",
                "Retry with the same start id",
            )
        })?;
    if result.is_err() {
        state.thread_starts.forget_finished(&id);
    }
    let started = result?;
    let thread_id = started.thread_id;
    let summary = match started.summary {
        Some(summary) => summary,
        None => state
            .manager
            .lookup_thread(&thread_id)
            .await
            .map_err(ManagerError::into_proto)?
            .ok_or_else(|| {
                ProtoError::new(
                    ProtoErrorCode::NotFound,
                    "This side chat has since been deleted",
                    "Ask a new question",
                )
            })?,
    };
    if summary.side_chat_of.as_ref() != Some(parent)
        || !state
            .manager
            .side_start_matches(&thread_id, &id, print)
            .await
    {
        return Err(ProtoError::new(
            ProtoErrorCode::Conflict,
            "This start id belongs to another question or source turn",
            "Choose a new start id",
        ));
    }
    Ok(crate::threads::ForkedThread { thread_id, summary })
}

/// Handles one thread-extras request.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    match request {
        request @ (ClientRequest::RegenerateThreadTitle { .. }
        | ClientRequest::ThreadMoveOptions { .. }
        | ClientRequest::MoveThreadToComputer { .. }
        | ClientRequest::CancelThreadMove { .. }) => {
            thread_off_loop(&conn.state, &conn.origin, request).await
        }
        ClientRequest::MoveThreadToProject {
            thread_id,
            project_path,
        } => {
            let (summary, project) =
                move_thread_to_project(&conn.state, &thread_id, &project_path).await?;
            conn.audit(
                "thread.moved",
                Some("thread"),
                Some(thread_id.as_str()),
                json!({ "project": project.id }),
            );
            Ok(ResponseBody::ThreadMoved { summary })
        }
        ClientRequest::TurnChatIntoProject { thread_id } => {
            let (summary, project) = turn_chat_into_project(&conn.state, &thread_id).await?;
            conn.audit(
                "thread.chat_into_project",
                Some("thread"),
                Some(thread_id.as_str()),
                json!({ "project": project.id }),
            );
            Ok(ResponseBody::ThreadMoved { summary })
        }
        ClientRequest::StartSideChat {
            start_id,
            thread_id,
            turn_id,
            question,
        } => {
            let forked = side_chat(&conn.state, &thread_id, turn_id, question, start_id).await?;
            conn.audit(
                "thread.side_chat",
                Some("thread"),
                Some(forked.thread_id.as_ref()),
                json!({
                    "parent": thread_id.as_str(),
                    "turn": forked.summary.forked_from.as_ref().map(|origin| origin.turn_id.as_str()),
                }),
            );
            Ok(ResponseBody::ThreadForked {
                thread_id: forked.thread_id,
                summary: forked.summary,
            })
        }
        other => Err(crate::server::not_implemented(&other)),
    }
}

/// Moves a thread to a project registered on the thread's own host.
///
/// Only such a project is a destination, so a client can never point a thread
/// at an arbitrary folder, or at a same-named folder on another host.
async fn move_thread_to_project(
    state: &AppState,
    thread_id: &rein_protocol::ThreadId,
    project_path: &str,
) -> Result<(rein_protocol::ThreadSummary, Project), ProtoError> {
    let Some(thread) = state.manager.thread_summary(thread_id).await else {
        return Err(ManagerError::NotFound(format!("thread {thread_id}")).into_proto());
    };
    let projects = state.projects.list().await;
    let Some(project) = projects
        .into_iter()
        .find(|project| project.host == thread.host && same_folder(&project.path, project_path))
    else {
        return Err(ProtoError::new(
            ProtoErrorCode::NotFound,
            "that folder is not a project on this thread's computer",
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
    let summary = state
        .manager
        .move_thread_to_project(thread_id, &project.path)
        .await
        .map_err(ManagerError::into_proto)?;
    Ok((summary, project))
}

/// One **Turn into project** at a time, so one request never removes the
/// project another one just registered.
static TURNING_INTO_PROJECT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Registers a chat's folder as a project on this computer and stops treating
/// the thread as a chat.
///
/// Only a chat on this daemon's own host can become one of its projects. The
/// project is registered first so the folder is checked, then the thread is
/// flipped; if the flip fails, a project this request added is removed again,
/// so a refusal never leaves a stray project behind.
async fn turn_chat_into_project(
    state: &AppState,
    thread_id: &rein_protocol::ThreadId,
) -> Result<(rein_protocol::ThreadSummary, Project), ProtoError> {
    let _turning = TURNING_INTO_PROJECT.lock().await;
    let (folder, host) = state
        .manager
        .chat_folder(thread_id)
        .await
        .map_err(ManagerError::into_proto)?;
    if host != *state.projects.host() {
        return Err(ProtoError::new(
            ProtoErrorCode::InvalidRequest,
            "only a chat on this computer can become one of its projects",
            "Turn the chat into a project from the computer it runs on.",
        ));
    }
    let known: Vec<String> = state
        .projects
        .list()
        .await
        .into_iter()
        .map(|project| project.id)
        .collect();
    let project = state
        .projects
        .add(ProjectSource::Existing { path: folder }, None)
        .await?;
    match state.manager.turn_chat_into_project(thread_id).await {
        Ok(summary) => Ok((summary, project)),
        Err(error) => {
            if !known.contains(&project.id)
                && let Err(removal) = state.projects.remove(&project.id).await
            {
                tracing::warn!(%thread_id, error = %removal.message, "could not remove the project a failed Turn into project added");
            }
            Err(error.into_proto())
        }
    }
}

/// Runs **Regenerate title** and audits it, whichever loop called it.
///
/// The model can take its whole deadline to answer, and the connection must
/// keep answering everything else meanwhile.
pub(crate) async fn thread_off_loop(
    state: &AppState,
    origin: &SessionOrigin,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    match request {
        ClientRequest::ThreadMoveOptions { thread_id } => {
            let (targets, reason) = match state.subagents.thread_move_options(&thread_id).await {
                Ok(targets) => (targets, None),
                Err(reason) => (Vec::new(), Some(reason)),
            };
            return Ok(ResponseBody::ThreadMoveOptions { targets, reason });
        }
        ClientRequest::MoveThreadToComputer {
            thread_id,
            computer,
            project_id,
        } => {
            let summary = state
                .subagents
                .move_thread_to_computer(thread_id.clone(), computer, project_id)
                .await
                .map_err(ManagerError::into_proto)?;
            crate::server::record_audit(
                state,
                origin,
                "thread.move_started",
                Some("thread"),
                Some(thread_id.as_str()),
                json!({}),
            );
            return Ok(ResponseBody::ThreadMoved { summary });
        }
        ClientRequest::CancelThreadMove { thread_id, move_id } => {
            let summary = state
                .manager
                .cancel_move(&thread_id, &move_id)
                .await
                .map_err(ManagerError::into_proto)?;
            return Ok(ResponseBody::ThreadMoved { summary });
        }
        _ => {}
    }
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use rein_protocol::{Event, HarnessKind, HostId, RuntimeMode, ThreadId};

    use super::*;
    use crate::config::Config;
    use crate::daemon::DaemonBuilder;
    use crate::projects::ProjectService;
    use crate::threads::NewThread;

    const HOST: &str = "host_extras_handler";

    /// A daemon with a fake harness, kept alive with its data folder and the
    /// managed folder its chats are made in.
    struct Harness {
        _data: tempfile::TempDir,
        _managed: tempfile::TempDir,
        _bound: crate::daemon::BoundDaemon,
        state: AppState,
    }

    async fn daemon() -> Harness {
        let data = tempfile::tempdir().expect("daemon dir");
        let config = Config {
            data_dir: data.path().to_path_buf(),
            bind: "127.0.0.1:0".parse().expect("bind"),
            extra_bind: None,
            log_level: "off".to_owned(),
            tailscale: crate::remote::TailscaleMode::Off,
            network_access: None,
            network_port: 0,
        };
        let daemon = DaemonBuilder::new(config)
            .with_local_host(HostId::new(HOST), "extras test")
            .without_title_agents()
            .with_catalog(Arc::new(crate::harnesses::StaticHarnessCatalog::with(
                Arc::new(rein_harness::FakeHarness::new()),
            )))
            .build()
            .await
            .expect("build daemon");
        let bound = daemon.bind().await.expect("bind daemon");
        let state = bound.app_state().clone();
        // A chat's folder is made under the managed folder: keep it out of
        // the real home.
        let managed = tempfile::tempdir().expect("managed folder");
        state
            .projects
            .set_managed_root(Some(&managed.path().display().to_string()))
            .await
            .expect("managed folder");
        Harness {
            _data: data,
            _managed: managed,
            _bound: bound,
            state,
        }
    }

    /// A thread whose first turn has finished, with the folder it runs in:
    /// `folder` for a project thread, its own new folder for a chat.
    async fn finished(
        state: &AppState,
        folder: &std::path::Path,
        chat: bool,
    ) -> (ThreadId, String) {
        let mut events = state.manager.subscribe();
        let created = state
            .manager
            .create_thread(NewThread {
                thread_id: None,
                parent_thread_id: None,
                subagent_id: None,
                host: HostId::new(HOST),
                harness: HarnessKind::ClaudeCode,
                agent_id: None,
                workspace_path: folder.display().to_string(),
                model: "fake-model".into(),
                prompt: "first".into(),
                attachments: Vec::new(),
                runtime_mode: RuntimeMode::ApprovalRequired,
                reasoning_effort: None,
                fast: false,
                worktree: None,
                start_from_origin: false,
                chat,
                start_id: None,
            })
            .await
            .expect("create thread");
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let wire = events.recv().await.expect("events");
                if wire.thread_id == created.thread_id
                    && matches!(wire.event, Event::TurnCompleted { .. })
                {
                    return;
                }
            }
        })
        .await
        .expect("the first turn finished");
        let workspace = state
            .manager
            .thread_summary(&created.thread_id)
            .await
            .expect("summary")
            .workspace_path;
        (created.thread_id, workspace)
    }

    /// Projects registered for a host this daemon does not run threads on.
    fn elsewhere() -> (tempfile::TempDir, Arc<ProjectService>) {
        let data = tempfile::tempdir().expect("other projects");
        let service = ProjectService::open(data.path(), HostId::new("host_elsewhere"))
            .expect("open projects");
        (data, Arc::new(service))
    }

    fn registers(projects: &[Project], folder: &str) -> bool {
        projects
            .iter()
            .any(|project| same_folder(&project.path, folder))
    }

    #[tokio::test]
    async fn a_move_only_reaches_a_project_on_the_threads_own_host() {
        let harness = daemon().await;
        let from = tempfile::tempdir().expect("from");
        let to = tempfile::tempdir().expect("to");
        let (thread_id, _) = finished(&harness.state, from.path(), false).await;
        let to_path = to.path().display().to_string();

        // The same folder, registered as a project of another host.
        let (_other_data, other) = elsewhere();
        other
            .add(
                ProjectSource::Existing {
                    path: to_path.clone(),
                },
                None,
            )
            .await
            .expect("add on the other host");
        let mut foreign = harness.state.clone();
        foreign.projects = other;
        let refusal = move_thread_to_project(&foreign, &thread_id, &to_path)
            .await
            .expect_err("another host's project is no destination");
        assert_eq!(refusal.code, ProtoErrorCode::NotFound, "{refusal:?}");
        let meta = harness
            .state
            .manager
            .thread_meta(&thread_id)
            .await
            .expect("meta");
        assert!(same_folder(
            &meta.workspace_path,
            &from.path().display().to_string()
        ));

        let project = harness
            .state
            .projects
            .add(ProjectSource::Existing { path: to_path }, None)
            .await
            .expect("add here");
        let (summary, moved_to) = move_thread_to_project(&harness.state, &thread_id, &project.path)
            .await
            .expect("this host's project is a destination");
        assert_eq!(moved_to.id, project.id);
        assert!(same_folder(&summary.workspace_path, &project.path));
        harness.state.manager.shutdown().await;
    }

    #[tokio::test]
    async fn only_a_chat_on_this_computer_becomes_one_of_its_projects() {
        let harness = daemon().await;
        let (thread_id, _) = finished(&harness.state, std::path::Path::new(""), true).await;

        let (_other_data, other) = elsewhere();
        let mut foreign = harness.state.clone();
        foreign.projects = Arc::clone(&other);
        let refusal = turn_chat_into_project(&foreign, &thread_id)
            .await
            .expect_err("a chat on another host is refused");
        assert_eq!(refusal.code, ProtoErrorCode::InvalidRequest, "{refusal:?}");
        assert!(other.list().await.is_empty(), "nothing was registered");
        let summary = harness
            .state
            .manager
            .thread_summary(&thread_id)
            .await
            .expect("summary");
        assert!(summary.chat, "the thread is still a chat");
        harness.state.manager.shutdown().await;
    }

    #[tokio::test]
    async fn a_failed_turn_into_project_removes_only_the_project_it_added() {
        let harness = daemon().await;
        let state = &harness.state;
        let (thread_id, folder) = finished(state, std::path::Path::new(""), true).await;

        // The thread cannot be written: the project this request added goes.
        state
            .manager
            .fail_next_append("injected journal write failure");
        turn_chat_into_project(state, &thread_id)
            .await
            .expect_err("the flip failed");
        assert!(
            !registers(&state.projects.list().await, &folder),
            "no stray project is left behind"
        );
        assert!(
            state
                .manager
                .thread_summary(&thread_id)
                .await
                .expect("summary")
                .chat
        );

        // A project the person already had is never removed by a failure.
        let existing = state
            .projects
            .add(
                ProjectSource::Existing {
                    path: folder.clone(),
                },
                None,
            )
            .await
            .expect("add the folder first");
        state
            .manager
            .fail_next_append("injected journal write failure");
        turn_chat_into_project(state, &thread_id)
            .await
            .expect_err("the flip failed again");
        assert!(
            state
                .projects
                .list()
                .await
                .iter()
                .any(|project| project.id == existing.id),
            "the earlier project stays"
        );

        let (summary, project) = turn_chat_into_project(state, &thread_id)
            .await
            .expect("turned into a project");
        assert!(!summary.chat);
        assert_eq!(project.id, existing.id);
        state.manager.shutdown().await;
    }

    #[tokio::test]
    async fn a_lost_side_chat_answer_rejoins_the_same_question_even_after_the_registry_forgets() {
        let harness = daemon().await;
        let state = &harness.state;
        let (parent, _) = finished(state, std::path::Path::new(""), true).await;
        let ask = || {
            side_chat(
                state,
                &parent,
                None,
                "why?".into(),
                Some("question-1".into()),
            )
        };
        let changed = || {
            side_chat(
                state,
                &parent,
                None,
                "different question".into(),
                Some("question-1".into()),
            )
        };
        let (first, racing, other) = tokio::join!(biased; ask(), ask(), changed());
        assert_eq!(other.unwrap_err().code, ProtoErrorCode::Conflict);
        let first = first.unwrap();
        assert_eq!(first.thread_id, racing.unwrap().thread_id);
        assert_eq!(first.summary.start_id.as_deref(), Some("question-1"));
        state.thread_starts.forget_finished("question-1");
        assert_eq!(first.thread_id, ask().await.unwrap().thread_id);
        assert_eq!(changed().await.unwrap_err().code, ProtoErrorCode::Conflict);
        let other_turn = side_chat(
            state,
            &parent,
            Some(rein_protocol::TurnId::new("other")),
            "why?".into(),
            Some("question-1".into()),
        )
        .await;
        assert_eq!(other_turn.unwrap_err().code, ProtoErrorCode::Conflict);
        state.manager.shutdown().await;
    }

    #[tokio::test]
    async fn a_side_chat_never_turns_into_a_project() {
        let harness = daemon().await;
        let state = &harness.state;
        let (thread_id, folder) = finished(state, std::path::Path::new(""), true).await;
        let side = state
            .manager
            .start_side_chat(&thread_id, None, "why?")
            .await
            .expect("side chat");
        assert!(side.summary.chat, "a chat's side chat runs in its folder");

        let refusal = turn_chat_into_project(state, &side.thread_id)
            .await
            .expect_err("a side chat belongs to its thread");
        assert_eq!(refusal.code, ProtoErrorCode::Conflict, "{refusal:?}");
        assert!(
            !registers(&state.projects.list().await, &folder),
            "nothing was registered"
        );
        state.manager.shutdown().await;
    }
}
