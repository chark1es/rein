//! A pull request's discussion: what can be done to it now, and doing it.
//!
//! Like the lifecycle actions, each is several forge calls, so the connection
//! answers them from their own task (see [`defers_reply`]).

use rein_protocol::{ClientRequest, ForgePrWrite, ProtoError, ResponseBody};
use serde_json::json;
use tokio::task::JoinHandle;

use crate::forge::ForgeServiceError;
use crate::server::{AppState, Connection, SessionOrigin, record_audit};

/// Requests owned by this module.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::ForgeGetPrReviewTools { .. }
            | ClientRequest::ForgeListPrChoices { .. }
            | ClientRequest::ForgeWritePr { .. }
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
        ClientRequest::ForgeGetPrReviewTools {
            account_id,
            repo,
            number,
        } => state
            .forge
            .pr_review_tools(account_id.as_deref(), &repo, number)
            .await
            .map(|tools| ResponseBody::ForgePrReviewTools { tools })
            .map_err(ForgeServiceError::into_proto),
        ClientRequest::ForgeListPrChoices {
            account_id,
            repo,
            number,
            kind,
            query,
        } => state
            .forge
            .pr_choices(account_id.as_deref(), &repo, number, kind, query.trim())
            .await
            .map(|choices| ResponseBody::ForgePrChoices { choices })
            .map_err(ForgeServiceError::into_proto),
        ClientRequest::ForgeWritePr {
            account_id,
            repo,
            number,
            write,
        } => {
            let result = state
                .forge
                .write_pr(account_id.as_deref(), &repo, number, &write)
                .await;
            if result.as_ref().is_ok_and(|written| written.changed) {
                record_audit(
                    state,
                    origin,
                    "forge.pr_write",
                    Some("forge_pr"),
                    Some(&format!("{}#{number}", repo.full_name())),
                    json!({"write": write_kind(&write)}),
                );
            }
            result
                .map(|written| ResponseBody::ForgePrWritten { written })
                .map_err(ForgeServiceError::into_proto)
        }
        other => Err(crate::server::not_implemented(&other)),
    }
}

/// The write's name. What was written stays out of the audit log.
fn write_kind(write: &ForgePrWrite) -> &'static str {
    match write {
        ForgePrWrite::Edit { .. } => "edit",
        ForgePrWrite::EditComment { .. } => "edit_comment",
        ForgePrWrite::React { .. } => "react",
        ForgePrWrite::SetReviewers { .. } => "set_reviewers",
        ForgePrWrite::SetLabels { .. } => "set_labels",
        ForgePrWrite::SubmitReview { .. } => "submit_review",
        ForgePrWrite::ResolveThread { .. } => "resolve_thread",
    }
}

/// These requests have no transient events.
pub(super) fn spawn(_conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(async {})
}
