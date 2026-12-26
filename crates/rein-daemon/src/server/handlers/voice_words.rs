//! Words dictation gets right (ADR-282): a project's preferred spellings and
//! the model that cleans up a transcript. The scope gate already ran.
//!
//! A cleanup waits for a model, so the read loop answers it from its own task
//! through [`super::text_generation::off_loop`], like a transcription.

use rein_protocol::{ClientRequest, ProtoError, ProtoErrorCode, ResponseBody, VoiceWordsRequest};
use serde_json::json;
use tokio::task::JoinHandle;

use crate::server::{AppState, Connection, SessionOrigin};

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(request, ClientRequest::VoiceWords { .. })
}

/// The key a folder's spellings are kept under: its project's main checkout,
/// so worktrees share them. Only a folder this daemon serves has one.
pub(super) async fn project_key(state: &AppState, path: String) -> Result<String, ProtoError> {
    let fs = std::sync::Arc::clone(&state.fs);
    tokio::task::spawn_blocking(move || {
        fs.workspace(&path).map(|folder| {
            crate::project_config::store::project_key(&folder)
                .to_string_lossy()
                .into_owned()
        })
    })
    .await
    .map_err(|error| {
        ProtoError::plain(
            ProtoErrorCode::Internal,
            format!("could not check the folder: {error}"),
        )
    })?
    .map_err(crate::fs::FsError::into_proto)
}

/// Handles one voice words request for this daemon's host.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    let ClientRequest::VoiceWords { request } = request else {
        return Err(crate::server::not_implemented(&request));
    };
    let service = &conn.state.text_generation;
    let view = match request {
        VoiceWordsRequest::Get { host, path } => {
            if let Some(error) = conn.local_host_error(&host) {
                return Err(error);
            }
            let project = match path {
                Some(path) => Some(project_key(&conn.state, path).await?),
                None => None,
            };
            service.voice_words(project.as_deref()).await
        }
        VoiceWordsRequest::SetSpellings {
            host,
            path,
            spellings,
        } => {
            if let Some(error) = conn.local_host_error(&host) {
                return Err(error);
            }
            let project = project_key(&conn.state, path).await?;
            let view = service.set_spellings(&project, spellings).await?;
            conn.audit(
                "dictation.spellings_changed",
                Some("project"),
                Some(&project),
                json!({ "spellings": view.spellings.len() }),
            );
            view
        }
        VoiceWordsRequest::SetCleanup { host, cleanup } => {
            if let Some(error) = conn.local_host_error(&host) {
                return Err(error);
            }
            let view = service.set_cleanup(cleanup).await?;
            conn.audit(
                "dictation.cleanup_changed",
                Some("setting"),
                Some("dictation"),
                json!({
                    "generator_id": view.cleanup.generator_id,
                    "model": view.cleanup.model,
                }),
            );
            view
        }
        // Deferred by the read loop; the same work if called here.
        VoiceWordsRequest::Clean { path, text } => {
            return clean(&conn.state, &conn.origin, path, text).await;
        }
    };
    Ok(ResponseBody::VoiceWords { view })
}

/// Cleans up one transcript. The words themselves are never audited, and a
/// folder this daemon does not serve only costs the project's spellings.
pub(super) async fn clean(
    state: &AppState,
    origin: &SessionOrigin,
    path: Option<String>,
    text: String,
) -> Result<ResponseBody, ProtoError> {
    let project = match path {
        Some(path) => project_key(state, path).await.ok(),
        None => None,
    };
    let result = state
        .text_generation
        .clean_transcript(project.as_deref(), &text)
        .await;
    crate::server::record_audit(
        state,
        origin,
        "dictation.cleaned",
        Some("dictation"),
        None,
        json!({ "ok": result.is_ok(), "chars": text.chars().count() }),
    );
    let text = result.map_err(|error| {
        let error = ProtoError::from(error);
        ProtoError::new(
            error.code,
            error.message,
            "Check the cleanup model in Settings → Voice.",
        )
    })?;
    Ok(ResponseBody::Transcription { text })
}

/// Nothing to push: the words are read when a dictation starts.
pub(super) fn spawn(_conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(async {})
}
