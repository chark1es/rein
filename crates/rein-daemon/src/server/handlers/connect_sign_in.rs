//! Signing this computer in for the desktop app (ADR-096).
//!
//! Only the local loopback socket may start or stop it. A paired device,
//! whatever its scopes, could otherwise move this computer to an account it
//! controls; the request is refused before it reaches the service.

use rein_protocol::{ClientRequest, ProtoError, ProtoErrorCode, ResponseBody};
use tokio::task::JoinHandle;

use crate::remote::SignInRequest;
use crate::server::Connection;

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::StartConnectSignIn { .. } | ClientRequest::CancelConnectSignIn
    )
}

/// The refusal a session from another device gets.
pub(crate) fn refuse_remote(remote: bool) -> Result<(), ProtoError> {
    if remote {
        return Err(ProtoError::new(
            ProtoErrorCode::Forbidden,
            "only this computer's own app can sign it in to rein-connect",
            "Sign in from the rein desktop app on this computer, or run `reind login` there",
        ));
    }
    Ok(())
}

/// Handles one sign-in request.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    refuse_remote(conn.origin.is_remote())?;
    match request {
        ClientRequest::StartConnectSignIn {
            connect_url,
            provider,
            machine_name,
            expected_user_id,
            replace,
        } => {
            let sign_in = conn
                .state
                .connect_sign_in
                .start(SignInRequest {
                    connect_url,
                    provider,
                    machine_name,
                    expected_user_id,
                    replace,
                })
                .await?;
            Ok(ResponseBody::ConnectSignIn { sign_in })
        }
        ClientRequest::CancelConnectSignIn => {
            conn.state.connect_sign_in.cancel();
            Ok(ResponseBody::Ack)
        }
        other => Err(crate::server::not_implemented(&other)),
    }
}

/// No transient events: progress is part of `GetRelayStatus`.
pub(super) fn spawn(_conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(async {})
}
