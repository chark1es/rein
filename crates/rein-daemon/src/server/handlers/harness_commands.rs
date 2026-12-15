//! Harness commands and skills for the composer's `/` menu (ADR-119).

use std::path::PathBuf;

use rein_protocol::{ClientRequest, HarnessKind, ProtoError, ProtoErrorCode, ResponseBody};
use tokio::task::JoinHandle;

use crate::server::Connection;

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::ListHarnessCommands { .. } | ClientRequest::ThreadGoal { .. }
    )
}

/// Lists what a harness offers: what the thread's session advertised, then
/// what the harness reads itself.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    match request {
        ClientRequest::ListHarnessCommands {
            host,
            harness,
            agent_id,
            workspace_path,
            thread_id,
        } => {
            if host.is_some_and(|host| host != conn.state.hosts.local_id()) {
                return Err(ProtoError::plain(
                    ProtoErrorCode::NotFound,
                    "Host is not served by this daemon",
                ));
            }
            let manager = &conn.state.manager;
            // A thread's own harness, agent and folder outrank the request's.
            let meta = match &thread_id {
                Some(thread_id) => manager.thread_meta(thread_id).await,
                None => None,
            };
            let (harness, agent_id, workspace) = match &meta {
                Some(meta) => (
                    meta.harness,
                    meta.agent_id.clone(),
                    Some(meta.workspace_path.clone()),
                ),
                None => (harness, agent_id, workspace_path),
            };
            let advertised = thread_id
                .as_ref()
                .and_then(|thread_id| manager.advertised_commands(thread_id))
                .or_else(|| manager.latest_advertised_commands(harness, agent_id.as_deref()));
            // A configured agent's commands exist only in its sessions.
            let listed = if harness == HarnessKind::Acp {
                rein_harness::commands::CommandSet::default()
            } else {
                conn.state
                    .harness_commands
                    .list_set(harness, workspace.as_deref().and_then(workspace_dir))
                    .await
            };
            // `/goal` is rein's command where goals work (ADR-144), and only
            // in a thread a person works in: a new thread has nothing to set
            // it on yet, and subagents and side chats answer to their thread.
            // The harness's own entry (or a project file named `goal`) is
            // dropped so the menu lists it once.
            let goals = meta
                .as_ref()
                .filter(|meta| crate::goals::takes_goals(meta))
                .and_then(|_| crate::goals::driver_for(harness, listed.native_goal))
                .map(crate::goals::support);
            let mut commands = crate::harness_commands::combine(advertised, listed.commands);
            if goals.is_some() {
                commands.retain(|command| command.invocation != "/goal");
            }
            Ok(ResponseBody::HarnessCommands { commands, goals })
        }
        ClientRequest::ThreadGoal { thread_id, command } => {
            let manager = &conn.state.manager;
            let meta = manager.thread_meta(&thread_id).await.ok_or_else(|| {
                ProtoError::plain(ProtoErrorCode::NotFound, "No such thread on this computer")
            })?;
            // Who would pursue a goal set now: Claude Code's own `/goal` when
            // its CLI has one, otherwise rein (ADR-144). The same read the
            // menu used answers it, so the two never disagree; only a new goal
            // needs to ask.
            let driver = match &command {
                rein_protocol::GoalCommand::Set { .. } => {
                    let native = meta.harness == HarnessKind::ClaudeCode
                        && conn
                            .state
                            .harness_commands
                            .list_set(meta.harness, workspace_dir(&meta.workspace_path))
                            .await
                            .native_goal;
                    crate::goals::driver_for(meta.harness, native)
                }
                _ => crate::goals::driver_for(meta.harness, false),
            };
            manager
                .thread_goal(&thread_id, command, driver)
                .await
                .map(|goal| ResponseBody::ThreadGoal { goal })
                .map_err(crate::threads::ManagerError::into_proto)
        }
        other => Err(crate::server::not_implemented(&other)),
    }
}

/// The folder a prompt runs in, as an absolute path; `~` is the daemon
/// user's home. Anything else (empty, relative) reads no project files.
fn workspace_dir(path: &str) -> Option<PathBuf> {
    let trimmed = path.trim();
    let expanded = match trimmed.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => {
            dirs::home_dir()?.join(rest.trim_start_matches('/'))
        }
        _ => PathBuf::from(trimmed),
    };
    expanded.is_absolute().then_some(expanded)
}

/// No events: the menu asks again each time it opens.
pub(super) fn spawn(_conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(async {})
}

#[cfg(test)]
mod tests {
    use super::workspace_dir;

    #[test]
    fn only_absolute_folders_are_read() {
        assert!(workspace_dir("").is_none());
        assert!(workspace_dir("relative/path").is_none());
        assert!(workspace_dir("~/code").is_some_and(|path| path.is_absolute()));
        #[cfg(unix)]
        assert_eq!(
            workspace_dir("/srv/app"),
            Some(std::path::PathBuf::from("/srv/app"))
        );
    }
}
