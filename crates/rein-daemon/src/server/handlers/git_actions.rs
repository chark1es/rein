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

/// No transient event stream: the forwarder finishes at once.
pub(super) fn spawn(_conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(async {})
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
            expect,
        } => {
            let result = git_actions::commit(
                &state.manager,
                &thread_id,
                message,
                include_unstaged,
                paths,
                expect,
                Some(naming(state)),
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
            expect,
        } => {
            let result = git_actions::push(
                &state.manager,
                &thread_id,
                set_upstream,
                expect,
                Some(naming(state)),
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
            fallback,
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
        } => {
            let enabled = state.text_generation.source_control_enabled().await;
            if !enabled && !fallback {
                return Ok(ResponseBody::GeneratedPullRequestText {
                    title: String::new(),
                    body: String::new(),
                    fallback: false,
                });
            }
            let input =
                git_actions::pull_request_input(&state.manager, &thread_id, base, base_remote)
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
                        .get_thread(&thread_id, 0)
                        .await
                        .map(|snapshot| snapshot.summary.title)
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
    let snapshot = state
        .manager
        .get_thread(thread_id, 0)
        .await
        .map_err(|error| error.into_proto())?;
    Ok(snapshot.summary.harness)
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
