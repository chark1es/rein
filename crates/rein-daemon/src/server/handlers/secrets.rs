//! Secret references and secret cards (ADR-151).
//!
//! Three requests: whether `op` can read references here, a one-off check of
//! one reference, and the person's answer to a card. None of them ever sends
//! a value back out.
//!
//! The two 1Password requests run `op`, which may wait tens of seconds on an
//! approval prompt, so they answer from their own task (see
//! [`defers_reply`]) and the connection keeps serving other frames.

use rein_mcp::references::OnePassword;
use rein_protocol::{
    ClientRequest, ProtoError, ProtoErrorCode, ResponseBody, SecretRequestStatus, SecretsStatus,
};
use tokio::task::JoinHandle;

use crate::secret_requests::Answered;
use crate::server::{AppState, Connection};

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::GetSecretsStatus
            | ClientRequest::CheckSecretReference { .. }
            | ClientRequest::AnswerSecretRequest { .. }
    )
}

/// Requests that run the 1Password CLI and answer off the receive loop.
pub(in crate::server) fn defers_reply(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::GetSecretsStatus | ClientRequest::CheckSecretReference { .. }
    )
}

/// Answers one deferred request, off the connection's receive loop. A check
/// ends within the daemon's own 45-second deadline, waiting behind another
/// read included.
pub(in crate::server) async fn handle_deferred(
    state: &AppState,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    match request {
        ClientRequest::GetSecretsStatus => {
            let one_password = OnePassword::shared().status().await;
            let delivered_files =
                u32::try_from(state.secret_requests.delivered().count()).unwrap_or(u32::MAX);
            Ok(ResponseBody::SecretsStatus {
                status: SecretsStatus {
                    one_password,
                    delivered_files,
                    files_problem: state.secret_requests.unavailable().map(str::to_owned),
                },
            })
        }
        ClientRequest::CheckSecretReference { reference } => {
            let check = OnePassword::shared().check(&reference).await;
            Ok(ResponseBody::SecretReferenceChecked { check })
        }
        other => Err(crate::server::not_implemented(&other)),
    }
}

/// The scope gate already ran: view, admin and approve respectively.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    match request {
        // The read loop defers these; handling one here is the same work.
        request
        @ (ClientRequest::GetSecretsStatus | ClientRequest::CheckSecretReference { .. }) => {
            handle_deferred(&conn.state, request).await
        }
        ClientRequest::AnswerSecretRequest {
            thread_id,
            request_id,
            answer,
        } => {
            // A value travels only inside a Noise session or on this
            // computer's own loopback socket with the local token (ADR-151).
            if !conn.origin.private_channel {
                return Err(ProtoError::new(
                    ProtoErrorCode::Unauthorized,
                    "secrets are only accepted over an encrypted connection",
                    "Answer the card from the rein app, which connects end to end encrypted.",
                ));
            }
            // The values are written and the agent woken before any event
            // goes out; the event says only how the card ended.
            let card = conn
                .state
                .secret_requests
                .answer(&thread_id, &request_id, answer)?;
            let status = match card.answered {
                Answered::Saved(_) => SecretRequestStatus::Saved,
                Answered::Declined => SecretRequestStatus::Declined,
            };
            if let Err(error) = conn
                .state
                .manager
                .record_secret_resolution(
                    &card.thread_id,
                    card.mirror.as_ref(),
                    &request_id,
                    status,
                )
                .await
            {
                // The agent already has its answer; the card catches up when
                // the turn ends.
                tracing::warn!(%error, "could not journal a secret card's answer");
            }
            Ok(ResponseBody::Ack)
        }
        other => Err(crate::server::not_implemented(&other)),
    }
}

/// No stream of its own: cards travel as thread events.
pub(super) fn spawn(_conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(async {})
}
