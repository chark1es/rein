//! Text generation: thread titles, generators and their settings.
//!
//! Generator keys travel only into the daemon; every response reports whether
//! a key exists. Writes and tests need the `admin` scope, listing is `view`.
//! Renaming a thread is the owner's action and needs `approve`.
//!
//! Dictation settings live here too: they name a text generator. A
//! transcription is the owner's action (`approve`) and, like a Test, runs off
//! the connection's request loop.

use rein_protocol::{ClientRequest, ProtoError, ResponseBody, VoiceWordsRequest};
use tokio::task::JoinHandle;

use crate::server::{AppState, Connection, SessionOrigin};

/// Requests owned by this service.
pub(super) fn matches(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::ListTextGenerators
            | ClientRequest::AddTextGenerator { .. }
            | ClientRequest::UpdateTextGenerator { .. }
            | ClientRequest::RemoveTextGenerator { .. }
            | ClientRequest::TestTextGenerator { .. }
            | ClientRequest::GetTextGenerationSettings
            | ClientRequest::SetTextGenerationSettings { .. }
            | ClientRequest::RenameThread { .. }
            | ClientRequest::GetDictationSettings
            | ClientRequest::SetDictationSettings { .. }
            | ClientRequest::EnhancePrompt { .. }
            | ClientRequest::TranscribeAudio { .. }
            | ClientRequest::DiscardRecording { .. }
    )
}

/// Handles one text-generation or rename request.
pub(super) async fn handle(
    conn: &Connection,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    match request {
        ClientRequest::ListTextGenerators => Ok(ResponseBody::TextGenerators {
            generators: conn.state.text_generation.generators().await,
        }),
        ClientRequest::AddTextGenerator { generator } => {
            let generator = conn.state.text_generation.add_generator(generator).await?;
            conn.audit(
                "text_generator.added",
                Some("text_generator"),
                Some(generator.id.as_str()),
                serde_json::json!({
                    "name": generator.name,
                    "kind": generator.kind,
                    "base_url": generator.base_url,
                }),
            );
            Ok(ResponseBody::TextGenerator { generator })
        }
        ClientRequest::UpdateTextGenerator {
            generator_id,
            patch,
        } => {
            let generator = conn
                .state
                .text_generation
                .update_generator(&generator_id, patch)
                .await?;
            conn.audit(
                "text_generator.updated",
                Some("text_generator"),
                Some(generator.id.as_str()),
                serde_json::json!({
                    "name": generator.name,
                    "kind": generator.kind,
                    "base_url": generator.base_url,
                    "has_api_key": generator.has_api_key,
                }),
            );
            Ok(ResponseBody::TextGenerator { generator })
        }
        ClientRequest::RemoveTextGenerator { generator_id } => {
            conn.state
                .text_generation
                .remove_generator(&generator_id)
                .await?;
            conn.audit(
                "text_generator.removed",
                Some("text_generator"),
                Some(generator_id.as_str()),
                serde_json::json!({}),
            );
            Ok(ResponseBody::Ack)
        }
        // The read loop defers this request to [`off_loop`]; reaching it
        // here means a caller asked for it directly, which is the same work.
        ClientRequest::TestTextGenerator {
            generator_id,
            model,
        } => test(conn, generator_id, model).await,
        ClientRequest::GetTextGenerationSettings => Ok(ResponseBody::TextGenerationSettings {
            settings: conn.state.text_generation.settings().await,
        }),
        ClientRequest::SetTextGenerationSettings { settings } => {
            let current = conn.state.text_generation.settings().await;
            let merged = settings.merged_with(&current);
            let settings = conn.state.text_generation.set_settings(merged).await?;
            conn.audit(
                "text_generation.settings_changed",
                Some("setting"),
                Some("text_generation"),
                serde_json::json!({
                    "title": settings.title,
                    "source_control": settings.source_control.mode,
                }),
            );
            Ok(ResponseBody::TextGenerationSettings { settings })
        }
        ClientRequest::GetDictationSettings => Ok(ResponseBody::DictationSettings {
            settings: conn.state.text_generation.dictation_settings().await,
        }),
        ClientRequest::SetDictationSettings { settings } => {
            let settings = conn
                .state
                .text_generation
                .set_dictation_settings(settings)
                .await?;
            conn.audit(
                "dictation.settings_changed",
                Some("setting"),
                Some("dictation"),
                serde_json::json!({
                    "generator_id": settings.generator_id,
                    "model": settings.model,
                    "language": settings.language,
                }),
            );
            Ok(ResponseBody::DictationSettings { settings })
        }
        ClientRequest::DiscardRecording { blob } => {
            discard_recording(&conn.state, &blob).await?;
            Ok(ResponseBody::Ack)
        }
        // Deferred by the read loop like a Test; the same work if called here.
        request @ (ClientRequest::TranscribeAudio { .. } | ClientRequest::EnhancePrompt { .. }) => {
            off_loop(&conn.state, &conn.origin, request).await
        }
        ClientRequest::RenameThread { thread_id, title } => {
            let summary = conn
                .state
                .manager
                .rename_thread(&thread_id, &title)
                .await
                .map_err(crate::threads::ManagerError::into_proto)?;
            conn.audit(
                "thread.renamed",
                Some("thread"),
                Some(thread_id.as_str()),
                serde_json::json!({ "title": summary.title }),
            );
            Ok(ResponseBody::ThreadRenamed { summary })
        }
        other => Err(crate::server::not_implemented(&other)),
    }
}

/// Runs one provider Test and audits it, whichever loop called it.
async fn run_test(
    state: &AppState,
    origin: &SessionOrigin,
    generator_id: rein_protocol::TextGeneratorId,
    model: Option<String>,
) -> Result<ResponseBody, ProtoError> {
    let report = state
        .text_generation
        .test_generator(&generator_id, model.as_deref())
        .await?;
    crate::server::record_audit(
        state,
        origin,
        "text_generator.tested",
        Some("text_generator"),
        Some(generator_id.as_str()),
        serde_json::json!({
            "ok": report.ok,
            "latency_ms": report.latency_ms,
        }),
    );
    Ok(ResponseBody::TextGeneratorTested { report })
}

/// Runs one provider Test for a live connection.
async fn test(
    conn: &Connection,
    generator_id: rein_protocol::TextGeneratorId,
    model: Option<String>,
) -> Result<ResponseBody, ProtoError> {
    run_test(&conn.state, &conn.origin, generator_id, model).await
}

/// Whether the read loop answers this request from its own task.
pub(crate) fn runs_off_loop(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::TestTextGenerator { .. }
            | ClientRequest::TranscribeAudio { .. }
            | ClientRequest::EnhancePrompt { .. }
            | ClientRequest::VoiceWords {
                request: VoiceWordsRequest::Clean { .. }
            }
    )
}

/// Runs a provider request without holding the connection's request
/// loop.
///
/// A provider can take the whole HTTP timeout to answer, and the person may be
/// using the same connection for anything else meanwhile.
pub(crate) async fn off_loop(
    state: &AppState,
    origin: &SessionOrigin,
    request: ClientRequest,
) -> Result<ResponseBody, ProtoError> {
    match request {
        ClientRequest::TestTextGenerator {
            generator_id,
            model,
        } => run_test(state, origin, generator_id, model).await,
        ClientRequest::EnhancePrompt {
            review_guide,
            prompt,
            instructions,
            harness,
            model,
            generator_id,
        } => {
            let text = state
                .text_generation
                .transform_record(
                    review_guide.unwrap_or(false),
                    &prompt,
                    &instructions,
                    harness,
                    &model,
                    generator_id.as_ref(),
                    &state.proxy,
                )
                .await?;
            Ok(ResponseBody::PromptEnhanced { text })
        }
        ClientRequest::TranscribeAudio {
            blob,
            path,
            local_only,
            speech_epoch,
        } => transcribe(state, origin, blob, path, local_only, speech_epoch).await,
        ClientRequest::VoiceWords {
            request: VoiceWordsRequest::Clean { path, text },
        } => super::voice_words::clean(state, origin, path, text).await,
        other => Err(crate::server::not_implemented(&other)),
    }
}

/// Transcribes one uploaded recording, then deletes it unless something else
/// uses the same bytes. The audio is never kept once its text is back, and a
/// failed attempt deletes it too: the device still has it and can send again.
async fn transcribe(
    state: &AppState,
    origin: &SessionOrigin,
    blob: rein_protocol::AttachmentId,
    path: Option<String>,
    local_only: bool,
    speech_epoch: Option<String>,
) -> Result<ResponseBody, ProtoError> {
    use crate::blobs::BlobError;
    use crate::local_speech::LocalSpeechError;
    use crate::text_generation::{DictationError, MAX_RECORDING_BYTES};

    // The project's spellings are words to expect. A folder this daemon does
    // not serve has none, and never fails the transcription.
    let hint = match path {
        Some(path) => match super::voice_words::project_key(state, path).await {
            Ok(project) => state.text_generation.transcription_hint(&project).await,
            Err(_) => None,
        },
        None => None,
    };

    // Older clients sent a bare epoch or no choice at all. An explicitly
    // empty destination still binds the recording to dictation being off.
    let (local_epoch, destination) = match speech_epoch.as_deref() {
        Some(epoch) => match epoch.split_once('.') {
            Some((local, target)) => (Some(local.to_owned()), Some(target)),
            None => (Some(epoch.to_owned()), None),
        },
        None => (None, None),
    };

    // The same choice check also runs just before handing audio to the
    // generator. An older app cannot satisfy it by retrying the upload.
    let generator_error = |error: DictationError| {
        if speech_epoch.is_none() && matches!(error, DictationError::ChoiceChanged) {
            ProtoError::new(
                rein_protocol::ProtoErrorCode::Conflict,
                error.to_string(),
                "Update the app you recorded with, then record again.",
            )
        } else {
            error.into_proto()
        }
    };

    // The recorded size is checked first: an oversized blob is never read
    // into memory.
    let (size, result) = match state
        .blobs
        .read_at_most(&blob, MAX_RECORDING_BYTES as u64)
        .await
    {
        // A speech model picked on this computer transcribes here, and only
        // here: when it cannot, nothing goes to the text generator instead.
        Ok((info, bytes)) if state.local_speech.is_selected() => (
            info.size,
            state
                .local_speech
                .transcribe(&bytes)
                .await
                .map_err(|error| match error {
                    // A model picked during upload needs the app to retry
                    // with a WAV. One removed during upload can be restored.
                    LocalSpeechError::InvalidAudio(_) if !local_only => {
                        DictationError::ChoiceChanged.into()
                    }
                    LocalSpeechError::NotReady | LocalSpeechError::UnknownModel => {
                        DictationError::ChoiceChanged.into()
                    }
                    other => ProtoError::from(other),
                }),
        ),
        Ok((info, _))
            if local_only || !state.local_speech.permits_generator(local_epoch.as_deref()) =>
        {
            (
                info.size,
                Err(generator_error(DictationError::ChoiceChanged)),
            )
        }
        Ok((info, bytes)) => (
            info.size,
            state
                .text_generation
                .transcribe_hinted(&bytes, &info.mime, hint.as_deref(), destination, {
                    let speech = state.local_speech.clone();
                    move || speech.permits_generator(local_epoch.as_deref())
                })
                .await
                .map_err(generator_error),
        ),
        Err(BlobError::TooLarge { size, max }) => (
            size,
            Err(DictationError::InvalidAudio(format!(
                "the recording is larger than {} MiB",
                max / (1024 * 1024)
            ))
            .into()),
        ),
        Err(error) => return Err(error.into_proto()),
    };
    if let Err(error) = state.blobs.discard_if_unused(&blob).await {
        tracing::warn!(%error, "could not delete a dictation recording; the sweep will");
    }
    crate::server::record_audit(
        state,
        origin,
        "dictation.transcribed",
        Some("dictation"),
        None,
        serde_json::json!({
            "ok": result.is_ok(),
            "bytes": size,
        }),
    );
    let text = result?;
    Ok(ResponseBody::Transcription { text })
}

/// Deletes a recording the person discarded after its upload finished but
/// before it was transcribed. Only audio goes, and only when nothing else uses
/// the same bytes; a blob already gone is not an error.
async fn discard_recording(
    state: &AppState,
    blob: &rein_protocol::AttachmentId,
) -> Result<(), ProtoError> {
    let info = match state.blobs.info(blob).await {
        Ok(info) => info,
        Err(crate::blobs::BlobError::NotFound(_)) => return Ok(()),
        Err(error) => return Err(error.into_proto()),
    };
    if crate::text_generation::audio_extension(&info.mime).is_none() {
        return Err(ProtoError::new(
            rein_protocol::ProtoErrorCode::InvalidRequest,
            "only a dictation recording can be discarded this way",
            "Remove other attachments from the composer instead.",
        ));
    }
    crate::server::check_effect()?;
    state
        .blobs
        .discard_if_unused(blob)
        .await
        .map_err(crate::blobs::BlobError::into_proto)?;
    Ok(())
}

/// Settings live in files and renames arrive as normal thread upserts, so the
/// service has no transient event stream of its own.
pub(super) fn spawn(_conn: &Connection) -> JoinHandle<()> {
    tokio::spawn(async {})
}
