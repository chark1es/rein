//! A pull request's lifecycle: what can be done to it now, and doing it.
//!
//! Both are several forge calls, and a merge can wait for the forge to work
//! out whether it is allowed, so the connection answers them from their own
//! task (see [`defers_reply`]) and keeps serving other frames meanwhile.

use rein_protocol::{ClientRequest, ForgePrActionKind, ForgeRepoRef, ProtoError, ResponseBody};
use serde_json::json;
use tokio::task::JoinHandle;

use crate::forge::{ForgeServiceError, action_outcome};
use crate::server::{AppState, Connection, SessionOrigin, record_audit};

/// Requests owned by this module.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::ForgeGetPrLifecycle { .. } | ClientRequest::ForgeApplyPrLifecycle { .. }
    )
}

/// Whether the request should answer from its own task.
pub(crate) fn defers_reply(request: &ClientRequest) -> bool {
    matches(request)
}

/// Handles one request on the connection's own loop.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    handle_deferred(&conn.state, &conn.origin, request).await
}

/// Handles one deferred request.
pub(crate) async fn handle_deferred(
    state: &AppState,
    origin: &SessionOrigin,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    match request {
        ClientRequest::ForgeGetPrLifecycle {
            account_id,
            repo,
            number,
        } => state
            .forge
            .pr_lifecycle(account_id.as_deref(), &repo, number)
            .await
            .map(|lifecycle| ResponseBody::ForgePrLifecycle { lifecycle })
            .map_err(ForgeServiceError::into_proto),
        ClientRequest::ForgeApplyPrLifecycle {
            account_id,
            repo,
            number,
            expected_head,
            action,
        } => {
            let result = state
                .forge
                .apply_pr_lifecycle(
                    account_id.as_deref(),
                    &repo,
                    number,
                    &expected_head,
                    action,
                )
                .await;
            let outcome = action_outcome(&result);
            // One whose answer was lost may have gone through, and only this
            // trail says which device asked for it.
            if matches!(outcome, "done" | "unknown") {
                record_audit(
                    state,
                    origin,
                    "forge.pr_action",
                    Some("forge_pr"),
                    Some(&format!("{}#{number}", repo.full_name())),
                    json!({"action": action, "head": expected_head, "outcome": outcome}),
                );
            }
            if result.is_ok()
                && matches!(
                    action.kind(),
                    ForgePrActionKind::Merge | ForgePrActionKind::Close | ForgePrActionKind::Reopen
                )
            {
                note_state(state, account_id.as_deref(), &repo, number).await;
            }
            result
                .map(|outcome| ResponseBody::ForgePrLifecycleApplied { outcome })
                .map_err(ForgeServiceError::into_proto)
        }
        other => Err(crate::server::not_implemented(&other)),
    }
}

/// Reads a pull request that just merged, closed or reopened from rein, so its
/// threads show that and may settle now, not after the next read (ADR-266).
pub(super) async fn note_state(
    state: &AppState,
    account_id: Option<&str>,
    repo: &ForgeRepoRef,
    number: u32,
) {
    match state.forge.get_pr_quiet(account_id, repo, number).await {
        Ok(pr) => {
            state.pr_links.note_acted(&pr.summary).await;
            state.manager.sweep_settled_soon();
        }
        Err(error) => {
            tracing::debug!(%error, number, "could not read a pull request after acting on it");
        }
    }
}

/// These requests have no transient events.
pub(super) fn spawn(_conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(async {})
}
