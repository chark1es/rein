//! Git actions for a thread: status, commit, push and generated text.
//!
//! Status is a quick read. Commit, push, pull and generation can take as long
//! as a hook, a remote or a model does, so the connection defers them to their
//! own task (see [`defers_reply`]) and keeps answering other frames meanwhile.

use rein_protocol::{ClientRequest, ProtoError, ResponseBody};
use tokio::task::JoinHandle;

use crate::git_actions;
use crate::server::{AppState, Connection, SessionOrigin};
use crate::text_generation::TextGeneration as _;

/// Requests owned by this module.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::GitStatus { .. }
            | ClientRequest::GitCommit { .. }
            | ClientRequest::GitPush { .. }
            | ClientRequest::GitFetch { .. }
            | ClientRequest::GitPull { .. }
            | ClientRequest::GitCreateBranch { .. }
            | ClientRequest::RestoreWorktree { .. }
            | ClientRequest::SetUpWorktree { .. }
            | ClientRequest::GenerateGitCommitMessage { .. }
            | ClientRequest::GeneratePullRequestText { .. }
    )
}

/// Whether the request should answer from its own task.
///
/// A status is read-only but runs git in the thread's checkout, which can be
/// slow; it must not hold the thread list and every other frame behind it
/// (ADR-099).
pub(crate) fn defers_reply(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::GitStatus { .. }
            | ClientRequest::GitCommit { .. }
            | ClientRequest::GitPush { .. }
            | ClientRequest::GitFetch { .. }
            | ClientRequest::GitPull { .. }
            | ClientRequest::GitCreateBranch { .. }
            | ClientRequest::RestoreWorktree { .. }
            | ClientRequest::SetUpWorktree { .. }
            | ClientRequest::GenerateGitCommitMessage { .. }
            | ClientRequest::GeneratePullRequestText { .. }
    )
}

/// Only recent explicit status readers hear about writes. Remember their
/// original engine and thread so a replacement cannot inherit the interest.
#[derive(Clone, Default)]
pub(crate) struct View(std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<Interest>>>);

#[derive(Clone)]
struct Interest {
    head: Option<std::sync::Arc<crate::fs::heads::Lease>>,
    workspace: String,
    thread: rein_protocol::ThreadId,
    paired: Option<rein_transport::server::SessionSender>,
}

impl View {
    pub(crate) fn clear(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    pub(crate) async fn arrive(
        &self,
        fs: &std::sync::Arc<crate::fs::FsService>,
        workspace: Option<String>,
        request: &ClientRequest,
        tx: &crate::server::ReplySender,
    ) -> Option<String> {
        use ClientRequest::*;
        let workspace = workspace?;
        let thread = match request {
            GitStatus {
                thread_id,
                updates: true,
            } => thread_id,
            GitCommit { .. }
            | GitPush { .. }
            | GitFetch { .. }
            | GitPull { .. }
            | GitCreateBranch { .. }
            | RestoreWorktree { .. }
            | SetUpWorktree { .. } => return Some(workspace),
            _ => return None,
        };
        let previous = self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|item| item.workspace == workspace)
            .and_then(|item| item.head.clone());
        let head = match previous {
            Some(lease) => Some(lease),
            None => fs.watch_head(workspace.clone()).await,
        };
        let mut recent = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if tx
            .paired
            .as_ref()
            .is_some_and(|p| p.check_engine().is_err())
        {
            return None;
        }
        recent.retain(|item| item.workspace != workspace);
        recent.push_front(Interest {
            head,
            workspace,
            thread: thread.clone(),
            paired: tx.paired.clone(),
        });
        recent.truncate(32);
        None
    }
}

pub(crate) fn spawn(conn: &Connection) -> JoinHandle<()> {
    let mut changes = conn.state.fs.git_changes.subscribe();
    let view = conn.git_view.clone();
    let state = conn.state.clone();
    let origin = conn.origin.clone();
    let viewer = conn.viewer_id;
    let tx = conn.tx.clone();
    tokio::spawn(async move {
        loop {
            let (source, workspace) = match changes.recv().await {
                Ok(change) => change,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            };
            if source == viewer {
                continue;
            }
            let seen = view
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .find(|i| i.workspace == workspace)
                .cloned();
            let Some(Interest { thread, paired, .. }) = seen else {
                continue;
            };
            let request = ClientRequest::GitStatus {
                thread_id: thread.clone(),
                updates: true,
            };
            if state
                .manager
                .thread_meta(&thread)
                .await
                .is_none_or(|meta| meta.workspace_path != workspace)
                || crate::remote::authorize_scopes(&state.devices, &origin, &request).is_err()
            {
                continue;
            }
            if let Ok(text) =
                serde_json::to_string(&rein_protocol::ServerFrame::GitStatusChanged { workspace })
            {
                let devices = state.devices.clone();
                let origin = origin.clone();
                let permission = crate::server::Permission::new(move || {
                    crate::remote::authorize_scopes(&devices, &origin, &request)
                });
                let _ = tx.try_send(
                    crate::server::ReplySender::message(paired, text, false)
                        .guarded(Some(permission)),
                );
            }
        }
    })
}

/// How this daemon names a status's push target and the branch it suggests:
/// the forge hosts, the fork Labs switch and the branch prefix, read per
/// request so a change applies at once.
fn naming(state: &AppState) -> git_actions::RepoNaming {
    git_actions::RepoNaming {
        hosts: state.forge.hosts(),
        fork_prs: state.git_settings.fork_prs(),
        branch_prefix: state.worktree_settings.get().branch_prefix,
    }
}

/// Handles one git request on the connection's own loop.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    match request {
        ClientRequest::GitStatus { thread_id, .. } => {
            let status =
                git_actions::status_with_repo(&conn.state.manager, &thread_id, naming(&conn.state))
                    .await?;
            Ok(ResponseBody::GitStatus { status })
        }
        // The read loop defers these; handling one here is the same work.
        other => run(&conn.state, &conn.origin, other).await,
    }
}

/// Handles one deferred git request.
pub(crate) async fn handle_deferred(
    state: &AppState,
    origin: &SessionOrigin,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    run(state, origin, request).await
}

/// Runs one git action and records what a remote session asked for.
async fn run(
    state: &AppState,
    origin: &SessionOrigin,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    match request {
        ClientRequest::GitStatus { thread_id, .. } => {
            let status =
                git_actions::status_with_repo(&state.manager, &thread_id, naming(state)).await?;
            Ok(ResponseBody::GitStatus { status })
        }
        ClientRequest::GitCommit {
            thread_id,
            message,
            include_unstaged,
            paths,
            whole,
            expect,
        } => {
            let result = git_actions::commit(
                &state.manager,
                &thread_id,
                message,
                include_unstaged,
                paths,
                whole,
                expect,
                Some(naming(state)),
                state.worktrees.staging_backups(),
            )
            .await?;
            crate::server::record_audit(
                state,
                origin,
                "git.committed",
                Some("thread"),
                Some(thread_id.as_str()),
                serde_json::json!({
                    "commit": result.commit,
                    "include_unstaged": include_unstaged,
                }),
            );
            Ok(ResponseBody::GitCommitted { result })
        }
        ClientRequest::GitPush {
            thread_id,
            set_upstream,
            long_push,
            expect,
        } => {
            let result = git_actions::push(
                &state.manager,
                &thread_id,
                set_upstream,
                expect,
                Some(naming(state)),
                long_push,
            )
            .await?;
            crate::server::record_audit(
                state,
                origin,
                "git.pushed",
                Some("thread"),
                Some(thread_id.as_str()),
                serde_json::json!({
                    "branch": result.branch,
                    "remote_branch": result.remote_branch,
                    "set_upstream": set_upstream,
                }),
            );
            Ok(ResponseBody::GitPushed { result })
        }
        ClientRequest::GitFetch { thread_id } => {
            let status = git_actions::fetch(&state.manager, &thread_id, naming(state)).await?;
            Ok(ResponseBody::GitStatus { status })
        }
        ClientRequest::GitPull { thread_id, expect } => {
            let status =
                git_actions::pull(&state.manager, &thread_id, expect, naming(state)).await?;
            crate::server::record_audit(
                state,
                origin,
                "git.pulled",
                Some("thread"),
                Some(thread_id.as_str()),
                serde_json::json!({ "branch": status.branch }),
            );
            Ok(ResponseBody::GitStatus { status })
        }
        ClientRequest::GitCreateBranch {
            thread_id,
            name,
            expect,
        } => {
            let status =
                git_actions::create_branch(&state.manager, &thread_id, name, expect, naming(state))
                    .await?;
            crate::server::record_audit(
                state,
                origin,
                "git.branch_created",
                Some("thread"),
                Some(thread_id.as_str()),
                serde_json::json!({ "branch": status.branch }),
            );
            Ok(ResponseBody::GitStatus { status })
        }
        ClientRequest::RestoreWorktree {
            thread_id,
            commit,
            use_as_it_is,
        } => {
            let made_branch = commit.is_some();
            let as_it_is = use_as_it_is.is_some();
            state
                .manager
                .restore_worktree(
                    &thread_id,
                    crate::threads::RestoreChoice {
                        commit,
                        as_it_is: use_as_it_is,
                    },
                )
                .await
                .map_err(crate::threads::ManagerError::into_proto)?;
            crate::server::record_audit(
                state,
                origin,
                "worktree.restored",
                Some("thread"),
                Some(thread_id.as_str()),
                serde_json::json!({ "made_branch": made_branch, "as_it_is": as_it_is }),
            );
            let status =
                git_actions::status_with_repo(&state.manager, &thread_id, naming(state)).await?;
            Ok(ResponseBody::GitStatus { status })
        }
        ClientRequest::SetUpWorktree { thread_id } => {
            state
                .manager
                .set_up_worktree(&thread_id)
                .await
                .map_err(crate::threads::ManagerError::into_proto)?;
            crate::server::record_audit(
                state,
                origin,
                "worktree.set_up",
                Some("thread"),
                Some(thread_id.as_str()),
                serde_json::json!({}),
            );
            let status =
                git_actions::status_with_repo(&state.manager, &thread_id, naming(state)).await?;
            Ok(ResponseBody::GitStatus { status })
        }
        ClientRequest::GenerateGitCommitMessage {
            thread_id,
            include_unstaged,
            paths,
            whole,
            fallback,
            expect,
        } => {
            let enabled = state.text_generation.source_control_enabled().await;
            if !enabled && !fallback {
                return Ok(ResponseBody::GeneratedCommitMessage {
                    message: String::new(),
                    fallback: false,
                });
            }
            let input = git_actions::commit_input(
                &state.manager,
                &thread_id,
                include_unstaged,
                paths.clone(),
                whole.clone(),
                expect.clone(),
            )
            .await?;
            let generated = if enabled {
                let harness = thread_harness(state, &thread_id).await?;
                match state
                    .text_generation
                    .commit_message(harness, &input.diff, &input.recent_subjects)
                    .await
                {
                    Ok(message) => Some(message),
                    Err(error) if fallback && no_model_can_write(&error) => None,
                    Err(error) => return Err(error.into()),
                }
            } else {
                None
            };
            let (message, used_fallback) = match generated {
                Some(message) => (message, false),
                None => (
                    git_actions::fallback_commit_message(
                        &state.manager,
                        &thread_id,
                        include_unstaged,
                        paths,
                        whole,
                        expect,
                    )
                    .await?
                    .unwrap_or_default(),
                    true,
                ),
            };
            crate::server::record_audit(
                state,
                origin,
                "git_text.generated",
                Some("thread"),
                Some(thread_id.as_str()),
                serde_json::json!({
                    "kind": "commit_message",
                    "chars": message.len(),
                    "fallback": used_fallback,
                }),
            );
            Ok(ResponseBody::GeneratedCommitMessage {
                message,
                fallback: used_fallback,
            })
        }
        ClientRequest::GeneratePullRequestText {
            thread_id,
            base,
            base_remote,
            fallback,
            expect,
        } => {
            let enabled = state.text_generation.source_control_enabled().await;
            if !enabled && !fallback {
                return Ok(ResponseBody::GeneratedPullRequestText {
                    title: String::new(),
                    body: String::new(),
                    fallback: false,
                });
            }
            let input = git_actions::pull_request_input(
                &state.manager,
                &thread_id,
                base,
                base_remote,
                expect,
            )
            .await?;
            let generated = if enabled {
                let harness = thread_harness(state, &thread_id).await?;
                match state
                    .text_generation
                    .pull_request(harness, &input.commits, &input.diff_stat)
                    .await
                {
                    Ok(text) => Some((text.title, text.body)),
                    Err(error) if fallback && no_model_can_write(&error) => None,
                    Err(error) => return Err(error.into()),
                }
            } else {
                None
            };
            let ((title, body), used_fallback) = match generated {
                Some(text) => (text, false),
                None => {
                    let thread_title = state
                        .manager
                        .thread_meta(&thread_id)
                        .await
                        .map(|meta| meta.title)
                        .unwrap_or_default();
                    (input.fallback_text(&thread_title), true)
                }
            };
            crate::server::record_audit(
                state,
                origin,
                "git_text.generated",
                Some("thread"),
                Some(thread_id.as_str()),
                serde_json::json!({
                    "kind": "pull_request",
                    "base": input.base,
                    "chars": body.len(),
                    "fallback": used_fallback,
                }),
            );
            Ok(ResponseBody::GeneratedPullRequestText {
                title,
                body,
                fallback: used_fallback,
            })
        }
        other => Err(ProtoError::new(
            rein_protocol::ProtoErrorCode::NotImplemented,
            format!("{other:?} is not a git action"),
            "Reload the client; this daemon does not serve that request here.",
        )),
    }
}

/// Whether a generation failure means no model can write this text here (off,
/// an agent rein does not run for text, none installed, or nothing usable
/// back), as opposed to a model that was asked and failed (a timeout, a
/// refused key), which is reported rather than papered over.
fn no_model_can_write(error: &crate::text_generation::TextGenerationError) -> bool {
    use crate::text_generation::TextGenerationError as E;
    matches!(
        error,
        E::Disabled | E::NotConfigured(_) | E::UnsupportedHarness(_) | E::EmptyOutput
    )
}

/// The thread's own harness, so the default backend follows the thread.
async fn thread_harness(
    state: &AppState,
    thread_id: &rein_protocol::ThreadId,
) -> Result<rein_protocol::HarnessKind, ProtoError> {
    let meta = crate::git_actions::thread_info(&state.manager, thread_id)
        .await
        .map_err(|error| error.into_proto())?;
    Ok(meta.harness)
}

#[cfg(test)]
mod tests {
    use super::no_model_can_write;
    use crate::text_generation::TextGenerationError as E;

    /// Only "no model can write this here" falls back to plain words; a
    /// model that was asked and failed is reported.
    #[test]
    fn only_an_unavailable_model_falls_back() {
        for error in [
            E::Disabled,
            E::NotConfigured("no agent installed".into()),
            E::UnsupportedHarness("Codex".into()),
            E::EmptyOutput,
        ] {
            assert!(no_model_can_write(&error), "{error:?}");
        }
        for error in [
            E::Timeout,
            E::Unauthorized,
            E::Provider("overloaded".into()),
            E::OversizedOutput,
            E::LeakedKey,
            E::InvalidRequest("bad".into()),
            E::NotFound("gone".into()),
            E::Local("disk".into()),
        ] {
            assert!(!no_model_can_write(&error), "{error:?}");
        }
    }
}
