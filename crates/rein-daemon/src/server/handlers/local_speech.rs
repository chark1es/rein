//! Speech models this computer downloads and runs itself. An app reads the
//! list again while a download runs, so nothing is pushed.

use std::sync::Arc;

use rein_protocol::local_speech::LocalSpeechRequest;
use rein_protocol::{ClientRequest, ProtoError, ProtoErrorCode, ResponseBody};
use serde_json::json;
use tokio::task::JoinHandle;

use crate::local_speech::LocalSpeechError;
use crate::server::Connection;

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(request, ClientRequest::LocalSpeech { .. })
}

/// Runs disk work off the async workers.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, LocalSpeechError> + Send + 'static,
) -> Result<T, ProtoError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| {
            ProtoError::new(
                ProtoErrorCode::Internal,
                format!("the speech model change stopped: {error}"),
                "Try again.",
            )
        })?
        .map_err(ProtoError::from)
}

/// Handles one request. The scope gate already ran.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    let ClientRequest::LocalSpeech { request } = request else {
        return Err(crate::server::not_implemented(&request));
    };
    let service = Arc::clone(&conn.state.local_speech);
    let audit = |action: &str, model: Option<&str>| {
        conn.audit(action, Some("speech_model"), model, json!({}));
    };
    let mut view = match request {
        LocalSpeechRequest::Status => blocking(move || Ok(service.view())).await?,
        LocalSpeechRequest::Download { model_id } => {
            let view = service.download(&model_id)?;
            audit("local_speech.download", Some(&model_id));
            view
        }
        LocalSpeechRequest::CancelDownload => {
            let view = service.cancel_download();
            audit("local_speech.download_cancelled", None);
            view
        }
        LocalSpeechRequest::RemovePartial { model_id } => {
            let id = model_id.clone();
            let view = blocking(move || service.remove_partial(&id)).await?;
            audit("local_speech.partial_removed", Some(&model_id));
            view
        }
        LocalSpeechRequest::Remove { model_id } => {
            let id = model_id.clone();
            let view = blocking(move || service.remove(&id)).await?;
            audit("local_speech.removed", Some(&model_id));
            view
        }
        LocalSpeechRequest::Configure { model_id, language } => {
            let id = model_id.clone();
            let view =
                blocking(move || service.configure(id.as_deref(), language.as_deref())).await?;
            audit("local_speech.configured", model_id.as_deref());
            view
        }
    };
    if let Some(epoch) = &mut view.speech_epoch {
        epoch.push('.');
        epoch.push_str(&conn.state.text_generation.dictation_destination().await);
    }
    Ok(ResponseBody::LocalSpeech { view })
}

/// The list is read, never pushed, so the service has no events.
pub(super) fn spawn(_conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(async {})
}
