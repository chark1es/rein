//! Pull request stacks: reading one, restacking it and merging its bottom
//! layers.
//!
//! A write takes a fetch, a push or several merges, so the connection answers
//! these from their own task (see [`defers_reply`]). That task runs to its end
//! when the connection closes, so a stack is never left half changed because
//! someone closed the app.

use rein_protocol::{
    ClientRequest, ForgeStackOutcome, ForgeStackStepStatus, ProtoError, ResponseBody,
};
use serde_json::json;
use tokio::task::JoinHandle;

use crate::forge::ForgeServiceError;
use crate::server::{AppState, Connection, SessionOrigin, record_audit};

/// Requests owned by this module.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::ForgeGetPrStack { .. }
            | ClientRequest::ForgeRestackPrs { .. }
            | ClientRequest::ForgeMergePrStack { .. }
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
    // Only a change that did something, or may have, answers with an outcome.
    let changed = |repo: String, name: &str, outcome: ForgeStackOutcome| {
        record_audit(
            state,
            origin,
            name,
            Some("forge_repo"),
            Some(&repo),
            json!({"complete": outcome.complete, "steps": outcome.steps}),
        );
        ResponseBody::ForgePrStackChanged { outcome }
    };
    match request {
        ClientRequest::ForgeGetPrStack {
            account_id,
            repo,
            number,
        } => state
            .forge
            .pr_stack(account_id.as_deref(), &repo, number)
            .await
            .map(|stack| ResponseBody::ForgePrStack { stack })
            .map_err(ForgeServiceError::into_proto),
        ClientRequest::ForgeRestackPrs {
            account_id,
            repo,
            number,
            base_branch,
            pins,
        } => {
            let projects = state.projects.list().await;
            state
                .forge
                .restack_prs(
                    account_id.as_deref(),
                    &projects,
                    &repo,
                    number,
                    &base_branch,
                    &pins,
                )
                .await
                .map(|outcome| changed(repo.full_name(), "forge.stack_restacked", outcome))
                .map_err(ForgeServiceError::into_proto)
        }
        ClientRequest::ForgeMergePrStack {
            account_id,
            repo,
            base_branch,
            pins,
            method,
        } => {
            let outcome = state
                .forge
                .merge_pr_stack(account_id.as_deref(), &repo, &base_branch, &pins, method)
                .await
                .map_err(ForgeServiceError::into_proto)?;
            for step in &outcome.steps {
                if step.status == ForgeStackStepStatus::Done {
                    super::pr_actions::note_state(state, account_id.as_deref(), &repo, step.number)
                        .await;
                }
            }
            Ok(changed(repo.full_name(), "forge.stack_merged", outcome))
        }
        other => Err(crate::server::not_implemented(&other)),
    }
}

/// These requests have no transient events.
pub(super) fn spawn(_conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(async {})
}
