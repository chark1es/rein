//! A pull request's CI artifacts: listing them and reading the files in one.
//!
//! Opening one downloads it, so the connection answers these from their own
//! task (see [`defers_reply`]) and keeps serving other frames meanwhile.

use rein_protocol::{ClientRequest, ProtoError, ResponseBody};
use tokio::task::JoinHandle;

use crate::forge::{ArtifactRef, ForgeServiceError};
use crate::server::{AppState, Connection};

/// Requests owned by this module.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::ForgeListPrArtifacts { .. }
            | ClientRequest::ForgeOpenPrArtifact { .. }
            | ClientRequest::ForgeReadPrArtifact { .. }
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
    handle_deferred(&conn.state, request).await
}

/// Handles one deferred request.
pub(crate) async fn handle_deferred(
    state: &AppState,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    match request {
        ClientRequest::ForgeListPrArtifacts {
            account_id,
            repo,
            number,
            revision,
        } => state
            .forge
            .list_artifacts(account_id.as_deref(), &repo, number, revision.as_deref())
            .await
            .map(|artifacts| ResponseBody::ForgePrArtifacts { artifacts })
            .map_err(ForgeServiceError::into_proto),
        ClientRequest::ForgeOpenPrArtifact {
            account_id,
            repo,
            number,
            revision,
            artifact_id,
        } => state
            .forge
            .artifact_contents(ArtifactRef {
                account_id: account_id.as_deref(),
                repo: &repo,
                number,
                revision: &revision,
                artifact_id: &artifact_id,
            })
            .await
            .map(|contents| ResponseBody::ForgePrArtifactContents { contents })
            .map_err(ForgeServiceError::into_proto),
        ClientRequest::ForgeReadPrArtifact {
            account_id,
            repo,
            number,
            revision,
            artifact_id,
            path,
            offset,
        } => state
            .forge
            .read_artifact(
                ArtifactRef {
                    account_id: account_id.as_deref(),
                    repo: &repo,
                    number,
                    revision: &revision,
                    artifact_id: &artifact_id,
                },
                &path,
                offset,
            )
            .await
            .map(|chunk| ResponseBody::ForgePrArtifactChunk { chunk })
            .map_err(ForgeServiceError::into_proto),
        other => Err(crate::server::not_implemented(&other)),
    }
}

/// These requests have no transient events.
pub(super) fn spawn(_conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(async {})
}
