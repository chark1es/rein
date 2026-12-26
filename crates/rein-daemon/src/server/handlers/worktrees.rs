//! Worktree listing and clearing requests.
//!
//! The tracker lives in [`crate::worktrees`]; this module is the protocol edge.
//! There is no transient event stream: Settings refetches on demand.

use std::path::Path;

use rein_protocol::{ClientRequest, ProtoError, ProtoErrorCode, ResponseBody};
use tokio::task::JoinHandle;

use crate::server::{AppState, Connection};
use crate::worktrees::settings::{expand_location, validate_location};

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::ListWorktrees
            | ClientRequest::ClearWorktrees { .. }
            | ClientRequest::GetWorktreeSettings
            | ClientRequest::GetWorktreeCleanup
            | ClientRequest::SetWorktreeSettings { .. }
    )
}

/// Whether the request answers from its own task.
///
/// A listing runs git in every tracked checkout and may take up to its git
/// budget on a slow or wedged one. On the connection's receive loop it held
/// every later request on that socket, so the thread list timed out and the
/// app said it could not reach the daemon (ADR-099). It only reads, so its
/// answer may overtake later frames.
///
/// Clearing runs git in every entry it removes, and saving the settings runs
/// git in every project to check the location, so both answer from their own
/// task too. A save takes its place in line when it arrives ([`Deferred`]),
/// so saves still end as the last one asked for.
pub(in crate::server) fn defers_reply(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::ListWorktrees
            | ClientRequest::ClearWorktrees { .. }
            | ClientRequest::SetWorktreeSettings { .. }
    )
}

/// A deferred request, with what it took on the receive loop.
pub(in crate::server) struct Deferred {
    request: ClientRequest,
    /// A settings save's place in line.
    ticket: u64,
}

impl Deferred {
    /// Takes what the request needs from the receive loop, in arrival order.
    pub(in crate::server) fn arrive(state: &AppState, request: ClientRequest) -> Self {
        let ticket = match request {
            ClientRequest::SetWorktreeSettings { .. } => state.worktree_settings.ticket(),
            _ => 0,
        };
        Self { request, ticket }
    }
}

/// Answers one deferred request, off the connection's receive loop.
pub(in crate::server) async fn handle_deferred(
    state: &AppState,
    deferred: Deferred,
) -> Result<ResponseBody, ProtoError> {
    let Deferred { request, ticket } = deferred;
    match request {
        ClientRequest::ListWorktrees => Ok(ResponseBody::Worktrees {
            worktrees: state.worktrees.list().await,
        }),
        ClientRequest::ClearWorktrees {
            paths,
            force,
            bulk,
            seen,
        } => Ok(clear(state, paths, force, bulk, &seen).await),
        ClientRequest::SetWorktreeSettings { settings } => save(state, ticket, &settings).await,
        other => Err(crate::server::not_implemented(&other)),
    }
}

async fn clear(
    state: &AppState,
    paths: Option<Vec<String>>,
    force: bool,
    bulk: bool,
    seen: &std::collections::BTreeMap<String, String>,
) -> ResponseBody {
    let outcome = state.worktrees.clear(paths, force, bulk, seen).await;
    ResponseBody::WorktreesCleared {
        removed: outcome.removed,
        skipped: outcome.skipped,
        worktrees: outcome.worktrees,
    }
}

async fn save(
    state: &AppState,
    ticket: u64,
    settings: &rein_protocol::WorktreeSettings,
) -> Result<ResponseBody, ProtoError> {
    state.worktree_settings.authorize(settings)?;
    let checked = validate_for_save(state, settings).await?;
    let saved = state.worktree_settings.set_in_order(ticket, checked);
    // The listing reads the settings' location; the next one starts over.
    state.worktrees.invalidate_listing();
    saved.map(shown).map_err(|message| {
        let hint = settings_hint(&message);
        ProtoError::new(ProtoErrorCode::InvalidRequest, message, hint)
    })
}

/// The settings as a client reads them: always with `naming`, which tells the
/// app this daemon has it (ADR-280).
fn shown(mut settings: rein_protocol::WorktreeSettings) -> ResponseBody {
    settings.naming.get_or_insert_with(Default::default);
    ResponseBody::WorktreeSettings { settings }
}

/// Handles one worktree request.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    match request {
        ClientRequest::GetWorktreeSettings => Ok(shown(conn.state.worktree_settings.get())),
        ClientRequest::GetWorktreeCleanup => Ok(ResponseBody::WorktreeCleanup {
            report: conn.state.worktrees.cleanup_report(),
        }),
        // The read loop defers these; handling one here is the same work.
        deferred @ (ClientRequest::ListWorktrees
        | ClientRequest::ClearWorktrees { .. }
        | ClientRequest::SetWorktreeSettings { .. }) => {
            handle_deferred(&conn.state, Deferred::arrive(&conn.state, deferred)).await
        }
        other => Err(crate::server::not_implemented(&other)),
    }
}

/// A location that resolves inside a local project checkout would put new
/// worktrees in that project's main checkout, so it is refused while the person
/// can still fix it instead of failing their first worktree request.
async fn validate_for_save(
    state: &AppState,
    settings: &rein_protocol::WorktreeSettings,
) -> Result<rein_protocol::WorktreeSettings, ProtoError> {
    let Some(location) = settings
        .location
        .as_deref()
        .map(str::trim)
        .filter(|location| !location.is_empty())
    else {
        return Ok(settings.clone());
    };
    // An invalid path is refused by `set` with its own message.
    if validate_location(location).is_err() {
        return Ok(settings.clone());
    }
    let Some(expanded) = expand_location(location, dirs::home_dir().as_deref()).ok() else {
        return Ok(settings.clone());
    };
    let local = state.manager.local_host();
    let projects: Vec<String> = state
        .projects
        .list()
        .await
        .into_iter()
        .filter(|project| project.host == local && project.git)
        .map(|project| project.path)
        .collect();
    // Checkouts go to `<location>/<project>/<branch>`, so the location may be
    // outside the repository while the folder it holds for a project is the
    // repository itself (Location `~/code` for the project `~/code/api`). The
    // destination must be outside the project's own checkout, its main checkout
    // and every sibling worktree: a project registered as a linked worktree (or
    // a separate-git-dir repository, a submodule, or a linked worktree of a bare
    // repository) is named after the main checkout, so the folder the location
    // holds for it can be the main checkout even though it is nowhere near the
    // registered path. Resolving the project folders shells out to git, so it
    // runs off the runtime.
    let refused = tokio::task::spawn_blocking(move || {
        for path in projects {
            let registered = Path::new(&path).to_path_buf();
            // A project whose folder was deleted (or lives on an unmounted
            // volume), or whose git repository is gone, cannot be checked and
            // must not block every save: skip it. A repository that is still
            // there but whose main checkout cannot be proved keeps refusing,
            // because a checkout could land inside it.
            if !registered.is_dir() || !crate::worktrees::git::is_git_repo(&registered) {
                continue;
            }
            let repo = crate::worktrees::git::toplevel(&registered).unwrap_or(registered);
            if let Some(message) = crate::worktrees::create::destination_refusal(&repo, &expanded) {
                return Some(message);
            }
        }
        None
    })
    .await
    .map_err(|error| {
        ProtoError::new(
            ProtoErrorCode::Internal,
            format!("could not check the worktree location: {error}"),
            "Try again",
        )
    })?;
    if let Some(message) = refused {
        let hint = settings_hint(&message);
        return Err(ProtoError::new(
            ProtoErrorCode::InvalidRequest,
            message,
            hint,
        ));
    }
    Ok(settings.clone())
}

/// The hint that fits the reason a settings value was refused.
fn settings_hint(message: &str) -> &'static str {
    if message.contains("naming instructions") {
        "Shorten the instructions"
    } else if message.contains("branch prefix") {
        "Use letters, digits and `-`, `_`, `.` or `/` for the branch prefix, with each `/` part not starting with `.`"
    } else if message.contains("inside the project checkout")
        || message.contains("inside another worktree")
        || message.contains("inside the bare repository's git directory")
        || message.contains("inside the repository")
    {
        "Choose a folder outside the project checkout"
    } else if message.contains("worktree cleanup") {
        "Choose a number of days in that range, or turn the cleanup off"
    } else if message.contains("could not be checked") {
        "Repair the repository's git worktree metadata and try again"
    } else {
        "Use an absolute path or one starting with `~/`"
    }
}

/// This service has no stream, so its forwarder has nothing to do.
pub(super) fn spawn(_conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(async {})
}
