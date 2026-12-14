//! Secret references and secret cards (ADR-151).
//!
//! Three requests: whether `op` can read references here, a one-off check of
//! one reference, and the person's answer to a card. None of them ever sends
//! a value back out.

use rein_mcp::references::OnePassword;
use rein_protocol::{ClientRequest, ProtoError, ResponseBody, SecretRequestStatus, SecretsStatus};
use tokio::task::JoinHandle;

use crate::secret_requests::Answered;
use crate::server::Connection;

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::GetSecretsStatus
            | ClientRequest::CheckSecretReference { .. }
            | ClientRequest::AnswerSecretRequest { .. }
    )
}

/// The scope gate already ran: view, admin and approve respectively.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    match request {
        ClientRequest::GetSecretsStatus => {
            let one_password = OnePassword::shared().status().await;
            let delivered_files =
                u32::try_from(conn.state.secret_requests.delivered().count()).unwrap_or(u32::MAX);
            Ok(ResponseBody::SecretsStatus {
                status: SecretsStatus {
                    one_password,
                    delivered_files,
                },
            })
        }
        ClientRequest::CheckSecretReference { reference } => {
            let check = OnePassword::shared().check(&reference).await;
            Ok(ResponseBody::SecretReferenceChecked { check })
        }
        ClientRequest::AnswerSecretRequest {
            thread_id,
            request_id,
            answer,
        } => {
            // The values are written and the agent woken before any event
            // goes out; the event says only how the card ended.
            let answered = conn
                .state
                .secret_requests
                .answer(&thread_id, &request_id, answer)?;
            let status = match answered {
                Answered::Saved(_) => SecretRequestStatus::Saved,
                Answered::Declined => SecretRequestStatus::Declined,
            };
            if let Err(error) = conn
                .state
                .manager
                .record_secret_resolution(&thread_id, &request_id, status)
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
