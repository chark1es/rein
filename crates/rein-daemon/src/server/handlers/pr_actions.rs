//! A pull request's lifecycle: what can be done to it now, and doing it.
//!
//! Both are several forge calls, and a merge can wait for the forge to work
//! out whether it is allowed, so the connection answers them from their own
//! task (see [`defers_reply`]) and keeps serving other frames meanwhile.

use rein_protocol::{ClientRequest, ProtoError, ResponseBody};
use serde_json::json;
use tokio::task::JoinHandle;

use crate::forge::ForgeServiceError;
use crate::server::{AppState, Connection, SessionOrigin, record_audit};

/// Requests owned by this module.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::ForgeGetPrLifecycle { .. } | ClientRequest::ForgeActOnPr { .. }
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
        ClientRequest::ForgeActOnPr {
            account_id,
            repo,
            number,
            expected_head,
            action,
        } => {
            let result = state
                .forge
                .act_on_pr(account_id.as_deref(), &repo, number, &expected_head, action)
                .await;
            if result.is_ok() {
                record_audit(
                    state,
                    origin,
                    "forge.pr_action",
                    Some("forge_pr"),
                    Some(&format!("{}#{number}", repo.full_name())),
                    json!({"action": action, "head": expected_head}),
                );
            }
            result
                .map(|outcome| ResponseBody::ForgePrActed { outcome })
                .map_err(ForgeServiceError::into_proto)
        }
        other => Err(crate::server::not_implemented(&other)),
    }
}

/// These requests have no transient events.
pub(super) fn spawn(_conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(async {})
}
