//! Dictation on the host: one recording in, its text out (ADR-111).
//!
//! A device records, uploads the audio as a blob and asks the daemon to
//! transcribe it. The daemon sends it to the text generator picked in
//! Settings → Voice, at its OpenAI-compatible `/audio/transcriptions`
//! endpoint, with the key it stores. The key never leaves this host, and the
//! reply is only the text.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use rein_protocol::{
    DictationSettings, MAX_DICTATION_FIELD_CHARS, ProtoError, ProtoErrorCode, TextGeneratorKind,
};

use super::{
    StoredGenerator, TextGenerationError, TextGenerationService, excerpt, read_response_capped,
    redact_secrets,
};

/// Largest recording sent for transcription, OpenAI's own limit.
pub const MAX_RECORDING_BYTES: usize = 25 * 1024 * 1024;

/// How long one transcription may take, upload included.
pub const TRANSCRIBE_TIMEOUT: Duration = Duration::from_secs(120);

/// Largest reply read from the provider.
const REPLY_MAX_BYTES: usize = 256 * 1024;

/// Longest transcript returned. The cap keeps a broken provider's reply inside one secure
/// frame (`MAX_RESPONSE_BYTES`, about 504 KiB) even when every character is
/// a JSON `\uXXXX` escape (6 bytes): 50 000 × 6 = 300 000 bytes.
const TRANSCRIPT_MAX_CHARS: usize = 50_000;

/// A dictation failure at the daemon boundary.
#[derive(Clone, Debug, thiserror::Error)]
pub enum DictationError {
    /// No text generator is picked for dictation.
    #[error("dictation is off on this host")]
    Off,
    /// The picked generator cannot transcribe right now.
    #[error("{0}")]
    NotConfigured(String),
    /// The recording cannot be tied to the current speech setting.
    #[error("The speech setting changed or could not be verified. No audio went to a generator.")]
    ChoiceChanged,
    /// A retry is safe only after restoring the original generator and endpoint.
    #[error("The dictation service or its address changed. The recording was not sent.")]
    DestinationChanged,
    /// The recording cannot be sent.
    #[error("{0}")]
    InvalidAudio(String),
    /// The provider rejected the key.
    #[error("the transcription service rejected its key")]
    Unauthorized,
    /// The provider refused or failed the request.
    #[error("{0}")]
    Provider(String),
    /// The provider did not answer in time.
    #[error("transcription timed out")]
    Timeout,
    /// The provider echoed the stored key in its reply.
    #[error("the transcription service echoed the stored key; the reply was discarded")]
    LeakedKey,
    /// A local read failed.
    #[error("{0}")]
    Local(String),
}

impl DictationError {
    /// Maps the failure onto the protocol error class and a user hint.
    pub fn into_proto(self) -> ProtoError {
        let (code, hint) = match &self {
            Self::Off => (
                ProtoErrorCode::Unsupported,
                "Pick a text generator for dictation in Settings → Voice.",
            ),
            Self::NotConfigured(_) => (
                ProtoErrorCode::NotFound,
                "Check the dictation generator and model in Settings → Voice.",
            ),
            Self::DestinationChanged => (
                ProtoErrorCode::Conflict,
                "Restore the original service and address in Settings, then try again.",
            ),
            Self::ChoiceChanged => (
                ProtoErrorCode::Conflict,
                "Choose a local speech model in Settings → Voice to retry this recording, or make a new recording.",
            ),
            Self::InvalidAudio(_) => (ProtoErrorCode::InvalidRequest, "Record again."),
            Self::Unauthorized => (
                ProtoErrorCode::Unauthorized,
                "Replace the API key for this text generator in Settings → Providers.",
            ),
            Self::Provider(_) => (
                ProtoErrorCode::Internal,
                "Check the transcription model and the generator's base URL in Settings → Voice.",
            ),
            Self::Timeout => (
                ProtoErrorCode::Internal,
                "The transcription service did not answer in time. Try a shorter recording.",
            ),
            Self::LeakedKey => (
                ProtoErrorCode::Internal,
                "Check the base URL, then replace the key if it may have been exposed.",
            ),
            Self::Local(_) => (
                ProtoErrorCode::Internal,
                "Check the daemon data directory and retry.",
            ),
        };
        ProtoError::new(code, self.to_string(), hint)
    }
}

impl From<DictationError> for ProtoError {
    fn from(error: DictationError) -> Self {
        error.into_proto()
    }
}

/// Trims the free-text fields and turns an empty one into `None`.
pub(super) fn normalize(
    settings: DictationSettings,
) -> Result<DictationSettings, TextGenerationError> {
    fn field(value: Option<String>, label: &str) -> Result<Option<String>, TextGenerationError> {
        let Some(value) = value.map(|value| value.trim().to_owned()) else {
            return Ok(None);
        };
        if value.is_empty() {
            return Ok(None);
        }
        if value.chars().count() > MAX_DICTATION_FIELD_CHARS {
            return Err(TextGenerationError::InvalidRequest(format!(
                "the {label} is at most {MAX_DICTATION_FIELD_CHARS} characters"
            )));
        }
        if value.chars().any(char::is_control) {
            return Err(TextGenerationError::InvalidRequest(format!(
                "the {label} cannot contain control characters"
            )));
        }
        Ok(Some(value))
    }
    let model = field(settings.model, "transcription model")?;
    let language = field(settings.language, "language")?.map(|value| value.to_ascii_lowercase());
    if let Some(language) = language.as_deref()
        && !(2..=8).contains(&language.len())
    {
        return Err(TextGenerationError::InvalidRequest(
            "the language is a two-letter code such as en or ja".into(),
        ));
    }
    if let Some(language) = language.as_deref()
        && !language.chars().all(|c| c.is_ascii_lowercase() || c == '-')
    {
        return Err(TextGenerationError::InvalidRequest(
            "the language is a two-letter code such as en or ja".into(),
        ));
    }
    Ok(DictationSettings {
        generator_id: settings.generator_id,
        model,
        language,
    })
}

/// Checks a dictation setting against the generators that exist now.
pub(super) fn validate(
    settings: &DictationSettings,
    generators: &[StoredGenerator],
) -> Result<(), TextGenerationError> {
    let Some(id) = settings.generator_id.as_ref() else {
        return Ok(());
    };
    let generator = generators
        .iter()
        .find(|generator| &generator.id == id)
        .ok_or_else(|| TextGenerationError::NotFound("no such text generator".into()))?;
    if generator.kind != TextGeneratorKind::OpenAiCompatible {
        return Err(TextGenerationError::InvalidRequest(
            "only an OpenAI-compatible text generator can transcribe".into(),
        ));
    }
    if settings.model.is_none() {
        return Err(TextGenerationError::InvalidRequest(
            "name the transcription model".into(),
        ));
    }
    Ok(())
}

/// The file extension a transcription endpoint reads the format from, or
/// `None` for a type it does not take.
pub fn audio_extension(mime: &str) -> Option<&'static str> {
    let base = mime
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    // The blob store names a type by its bytes: a browser's WebM recording is
    // `video/webm` there even though it holds only audio.
    Some(match base.as_str() {
        "audio/webm" | "video/webm" => "webm",
        "audio/ogg" | "application/ogg" => "ogg",
        "audio/mp4" | "video/mp4" => "mp4",
        "audio/m4a" | "audio/x-m4a" => "m4a",
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/wav" | "audio/x-wav" | "audio/wave" => "wav",
        "audio/flac" | "audio/x-flac" => "flac",
        _ => return None,
    })
}

/// One `multipart/form-data` body for `/audio/transcriptions`.
///
/// Field values were checked for control characters when they were saved, so
/// none can break out of its part.
pub(super) fn multipart_body(
    boundary: &str,
    model: &str,
    language: Option<&str>,
    hint: Option<&str>,
    extension: &str,
    mime: &str,
    audio: &[u8],
) -> Vec<u8> {
    let mut body = Vec::with_capacity(audio.len() + 512);
    let mut text_part = |name: &str, value: &str| {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    };
    text_part("model", model);
    text_part("response_format", "json");
    if let Some(language) = language {
        text_part("language", language);
    }
    if let Some(hint) = hint {
        text_part("prompt", hint);
    }
    let content_type = mime.split(';').next().unwrap_or(mime).trim();
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"recording.{extension}\"\r\nContent-Type: {content_type}\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(audio);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

/// The transcript in a provider's JSON reply: `{"text": "..."}`.
fn transcript_text(parsed: &serde_json::Value) -> Option<String> {
    parsed
        .get("text")
        .and_then(serde_json::Value::as_str)
        .map(|text| text.trim().to_owned())
}

impl super::Store {
    fn destination(&self) -> Option<&StoredGenerator> {
        let id = self.dictation.generator_id.as_ref()?;
        self.generators.iter().find(|generator| &generator.id == id)
    }
}

/// Keep destination tags stable across daemon restarts without exposing
/// the configured URL to clients that cannot list generators.
pub(super) fn destination_key(dir: &std::path::Path) -> anyhow::Result<[u8; 32]> {
    let path = dir.join("dictation-destination.secret");
    if let Some(key) = crate::atomic_file::read_secret_json(&path)? {
        return Ok(key);
    }
    let key: [u8; 32] = rand::random();
    rein_transport::keys::write_secret_file(&path, &serde_json::to_vec(&key)?)?;
    Ok(key)
}

// The app needs to recognise a destination, never to learn its URL. Restoring
// the same generator and URL permits retry. Changing only the model is fine.
fn destination_tag(key: &[u8; 32], generator: &StoredGenerator) -> String {
    let mut hash = blake3::Hasher::new_keyed(key);
    hash.update(generator.id.as_str().as_bytes());
    hash.update(&[0]);
    hash.update(generator.base_url.as_bytes());
    hash.finalize().to_hex().to_string()
}

impl TextGenerationService {
    /// The opaque destination part of the recording's speech epoch.
    pub(crate) async fn dictation_destination(&self) -> String {
        self.store
            .lock()
            .await
            .destination()
            .map_or_else(String::new, |g| destination_tag(&self.destination_key, g))
    }

    /// Transcribes one recording with the host's dictation settings.
    ///
    /// `mime` is the blob's sniffed type. An empty transcript is a valid
    /// answer: the recording held no speech.
    #[cfg(test)]
    async fn transcribe(&self, audio: &[u8], mime: &str) -> Result<String, DictationError> {
        self.transcribe_hinted(
            audio,
            mime,
            None,
            Some(&self.dictation_destination().await),
            || true,
        )
        .await
    }

    /// Transcribe with words the recording may hold, which the
    /// speech model then spells that way (`prompt` in OpenAI's API).
    pub(crate) async fn transcribe_hinted(
        &self,
        audio: &[u8],
        mime: &str,
        hint: Option<&str>,
        destination: Option<&str>,
        allowed: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<String, DictationError> {
        self.transcribe_within(audio, mime, hint, TRANSCRIBE_TIMEOUT, destination, allowed)
            .await
    }

    /// [`Self::transcribe_hinted`] with one deadline, `budget` from now, for the
    /// whole provider call: sending the recording and reading the reply share
    /// it, so a slow provider never gets the budget twice.
    async fn transcribe_within(
        &self,
        audio: &[u8],
        mime: &str,
        hint: Option<&str>,
        budget: Duration,
        destination: Option<&str>,
        allowed: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<String, DictationError> {
        let deadline = tokio::time::Instant::now() + budget;
        if audio.is_empty() {
            return Err(DictationError::InvalidAudio(
                "the recording is empty".into(),
            ));
        }
        if audio.len() > MAX_RECORDING_BYTES {
            return Err(DictationError::InvalidAudio(format!(
                "the recording is larger than {} MiB",
                MAX_RECORDING_BYTES / (1024 * 1024)
            )));
        }
        let extension = audio_extension(mime).ok_or_else(|| {
            DictationError::InvalidAudio(format!("{mime} is not a recording rein can transcribe"))
        })?;
        // Read the selection, endpoint and its key under one lock. In
        // particular, removing the generator midway must retain the audio
        // just like any other change of destination.
        let (settings, generator, key) = {
            let store = self.store.lock().await;
            let Some(generator) = store.destination() else {
                return Err(if destination.is_none_or(str::is_empty) {
                    DictationError::Off
                } else {
                    DictationError::DestinationChanged
                });
            };
            if destination.is_some_and(|expected| {
                destination_tag(&self.destination_key, generator) != expected
            }) {
                return Err(DictationError::DestinationChanged);
            }
            let key = self
                .keys
                .load_async(&generator.id)
                .await
                .map_err(|error| DictationError::Local(error.to_string()))?;
            (store.dictation.clone(), generator.clone(), key)
        };
        let model = settings.model.ok_or_else(|| {
            DictationError::NotConfigured("no transcription model is named".into())
        })?;
        if generator.kind != TextGeneratorKind::OpenAiCompatible {
            return Err(DictationError::NotConfigured(
                "only an OpenAI-compatible text generator can transcribe".into(),
            ));
        }
        let key = key.as_deref().map(str::trim).filter(|key| !key.is_empty());
        let boundary = format!("rein-{:032x}", rand::random::<u128>());
        let body = multipart_body(
            &boundary,
            &model,
            settings.language.as_deref(),
            hint,
            extension,
            mime,
            audio,
        );
        let url = format!(
            "{}/audio/transcriptions",
            generator.base_url.trim_end_matches('/')
        );
        // The settings and key reads above may have waited for the disk.
        // Check again now, and at the actual handoff of the one audio
        // frame: even the first poll of send() may only start a connection.
        if !allowed() {
            return Err(DictationError::ChoiceChanged);
        }
        // A transport error *after* handoff cannot prove the audio stayed
        // here. Only the body itself can report that it refused the upload.
        let blocked = Arc::new(OnceLock::new());
        let store = Arc::clone(&self.store);
        let refused = Arc::clone(&blocked);
        let size = body.len();
        let body = reqwest::Body::wrap_stream(futures::stream::once(async move {
            // Both settings writers take this lock. Keep it until the one
            // frame is released, never across socket I/O.
            let current = store.lock().await;
            let reason = if !current
                .destination()
                .is_some_and(|now| now.id == generator.id && now.base_url == generator.base_url)
            {
                DictationError::DestinationChanged
            } else if !allowed() {
                DictationError::ChoiceChanged
            } else {
                return Ok(body);
            };
            let _ = refused.set(reason.clone());
            Err(reason)
        }));
        let mut request = self
            .http
            .post(&url)
            .timeout(budget)
            .header(
                "content-type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .header("content-length", size)
            .body(body);
        if let Some(key) = key {
            request = request.bearer_auth(key);
        }
        let failed = |message: String| DictationError::Provider(redact_secrets(&message, key));
        crate::server::check_effect().map_err(|e| DictationError::Local(e.message))?;
        let mut response = tokio::time::timeout_at(deadline, request.send())
            .await
            .map_err(|_| DictationError::Timeout)?
            .map_err(|error| {
                if let Some(reason) = blocked.get() {
                    return reason.clone();
                }
                if error.is_timeout() {
                    DictationError::Timeout
                } else {
                    failed(format!(
                        "could not reach the transcription service: {error}"
                    ))
                }
            })?;
        let status = response.status();
        let (bytes, truncated) = tokio::time::timeout_at(
            deadline,
            read_response_capped(&mut response, REPLY_MAX_BYTES),
        )
        .await
        .map_err(|_| DictationError::Timeout)?
        .map_err(|error| {
            if error.is_timeout() {
                DictationError::Timeout
            } else {
                failed(format!("read the transcription reply: {error}"))
            }
        })?;
        let body = String::from_utf8_lossy(&bytes).into_owned();
        if !status.is_success() {
            let detail = excerpt(&redact_secrets(body.trim(), key));
            if status.is_redirection() {
                return Err(failed(format!(
                    "the service redirected ({status}) instead of answering; rein never follows a redirect: {detail}"
                )));
            }
            if status == reqwest::StatusCode::UNAUTHORIZED
                || status == reqwest::StatusCode::FORBIDDEN
            {
                return Err(DictationError::Unauthorized);
            }
            return Err(DictationError::Provider(format!(
                "the transcription service answered {status}: {detail}"
            )));
        }
        if truncated {
            return Err(failed(format!(
                "the transcription reply was larger than {} KiB",
                REPLY_MAX_BYTES / 1024
            )));
        }
        let parsed: serde_json::Value = serde_json::from_str(body.trim())
            .map_err(|error| failed(format!("the transcription reply was not JSON: {error}")))?;
        let text = transcript_text(&parsed).ok_or_else(|| {
            failed(format!(
                "the transcription reply had no text: {}",
                excerpt(body.trim())
            ))
        })?;
        if let Some(key) = key
            && text.contains(key)
        {
            return Err(DictationError::LeakedKey);
        }
        Ok(text.chars().take(TRANSCRIPT_MAX_CHARS).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rein_protocol::{TextGeneratorDraft, TextGeneratorId};

    fn service() -> (tempfile::TempDir, TextGenerationService) {
        let dir = tempfile::tempdir().expect("tempdir");
        let service = TextGenerationService::open_in(dir.path(), false)
            .expect("open")
            .with_file_keys()
            .expect("file keys");
        (dir, service)
    }

    /// A key that only exists in this test, built at runtime so no scanner
    /// sees a credential-shaped literal.
    fn fake_key() -> String {
        format!("rein-dictation-{}", "not-a-real-key")
    }

    async fn add_generator(
        service: &TextGenerationService,
        kind: TextGeneratorKind,
        base_url: &str,
        key: Option<&str>,
    ) -> TextGeneratorId {
        service
            .add_generator(TextGeneratorDraft {
                name: "Speech".into(),
                kind,
                base_url: base_url.into(),
                model: "chat-model".into(),
                api_key: key.map(str::to_owned),
            })
            .await
            .expect("add generator")
            .id
    }

    fn settings(id: &TextGeneratorId, model: &str) -> DictationSettings {
        DictationSettings {
            generator_id: Some(id.clone()),
            model: Some(model.into()),
            language: None,
        }
    }

    /// The first bytes of a WebM file, which is what a browser records.
    fn webm_bytes() -> Vec<u8> {
        let mut bytes = vec![0x1a, 0x45, 0xdf, 0xa3];
        bytes.extend_from_slice(b"\x9f\x42\x82\x84webm");
        bytes.extend(std::iter::repeat_n(0u8, 64));
        bytes
    }

    #[tokio::test]
    async fn a_recording_cannot_follow_a_generator_or_url_change() {
        let old = wiremock::MockServer::start().await;
        let new = wiremock::MockServer::start().await;
        let (dir, service) = service();
        let kind = TextGeneratorKind::OpenAiCompatible;
        let one = add_generator(&service, kind, &old.uri(), None).await;
        let two = add_generator(&service, kind, &new.uri(), None).await;
        service
            .set_dictation_settings(settings(&one, "first"))
            .await
            .unwrap();
        let start = service.dictation_destination().await;
        drop(service);
        let service = TextGenerationService::open_in(dir.path(), false).unwrap();
        assert_eq!(service.dictation_destination().await, start);
        service
            .set_dictation_settings(settings(&two, "first"))
            .await
            .unwrap();
        let audio = webm_bytes();
        let retry = || service.transcribe_hinted(&audio, "video/webm", None, Some(&start), || true);
        assert!(matches!(
            retry().await,
            Err(DictationError::DestinationChanged)
        ));
        service
            .set_dictation_settings(settings(&one, "different-model"))
            .await
            .unwrap();
        assert_eq!(service.dictation_destination().await, start);
        service
            .update_generator(
                &one,
                rein_protocol::TextGeneratorPatch {
                    base_url: Some(new.uri()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(matches!(
            retry().await,
            Err(DictationError::DestinationChanged)
        ));
        assert!(new.received_requests().await.unwrap().is_empty());
        assert!(old.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn the_audio_frame_rechecks_the_endpoint_after_the_post_is_prepared() {
        let server = wiremock::MockServer::start().await;
        let (_dir, service) = service();
        let id = add_generator(
            &service,
            TextGeneratorKind::OpenAiCompatible,
            &server.uri(),
            None,
        )
        .await;
        service
            .set_dictation_settings(settings(&id, "speech"))
            .await
            .unwrap();
        let store = service.store.clone();
        let first = std::sync::atomic::AtomicBool::new(true);
        let result = service
            .transcribe_hinted(
                &webm_bytes(),
                "video/webm",
                None,
                Some(&service.dictation_destination().await),
                move || {
                    if first.swap(false, std::sync::atomic::Ordering::SeqCst) {
                        store.try_lock().unwrap().generators[0].base_url =
                            "https://other.invalid".into();
                    }
                    true
                },
            )
            .await;
        assert!(matches!(result, Err(DictationError::DestinationChanged)));
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_change_while_opening_the_connection_withholds_the_audio_frame() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use wiremock::MockServer;

        let server = MockServer::start().await;
        let (_dir, service) = service();
        let id = add_generator(
            &service,
            TextGeneratorKind::OpenAiCompatible,
            &server.uri(),
            None,
        )
        .await;
        service
            .set_dictation_settings(settings(&id, "speech"))
            .await
            .unwrap();
        // Allowed when assembling the POST, revoked when the HTTP client
        // asks for the bytes. A check only before send() would leak them.
        let checks = AtomicUsize::new(0);
        let result = service
            .transcribe_hinted(
                &webm_bytes(),
                "video/webm",
                None,
                Some(&service.dictation_destination().await),
                move || checks.fetch_add(1, Ordering::SeqCst) == 0,
            )
            .await;
        let error = result.unwrap_err();
        assert!(matches!(error, DictationError::ChoiceChanged));
        assert!(error.into_proto().hint.unwrap().contains("new recording"));
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_recording_goes_to_the_transcription_endpoint_with_the_stored_key() {
        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let key = fake_key();
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/audio/transcriptions"))
            .and(header("authorization", format!("Bearer {key}").as_str()))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "text": "  fix the flaky test \n" })),
            )
            .mount(&server)
            .await;

        let (_dir, service) = service();
        let id = add_generator(
            &service,
            TextGeneratorKind::OpenAiCompatible,
            &format!("{}/v1", server.uri()),
            Some(&key),
        )
        .await;
        service
            .set_dictation_settings(DictationSettings {
                language: Some(" EN ".into()),
                ..settings(&id, " speech-model ")
            })
            .await
            .expect("save");

        let audio = webm_bytes();
        let text = service
            .transcribe(&audio, "video/webm")
            .await
            .expect("transcribe");
        assert_eq!(text, "fix the flaky test");

        let requests = server.received_requests().await.expect("requests");
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        let content_type = request
            .headers
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .expect("content type");
        let boundary = content_type
            .strip_prefix("multipart/form-data; boundary=")
            .expect("multipart");
        let body = String::from_utf8_lossy(&request.body);
        assert!(body.contains(&format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nspeech-model\r\n"
        )));
        assert!(body.contains("name=\"language\"\r\n\r\nen\r\n"), "{body}");
        assert!(body.contains("name=\"response_format\"\r\n\r\njson\r\n"));
        assert!(body.contains("filename=\"recording.webm\"\r\nContent-Type: video/webm\r\n"));
        assert!(body.ends_with(&format!("\r\n--{boundary}--\r\n")));
        // The audio is sent byte for byte.
        let start = request
            .body
            .windows(audio.len())
            .position(|window| window == audio.as_slice());
        assert!(start.is_some(), "the recording is in the body");
    }

    #[tokio::test]
    async fn off_and_broken_settings_are_refused_before_any_request() {
        let (_dir, service) = service();
        let audio = webm_bytes();
        assert!(matches!(
            service.transcribe(&audio, "video/webm").await,
            Err(DictationError::Off)
        ));
        let invalid = service.transcribe(&[], "video/webm").await.unwrap_err();
        assert!(matches!(invalid, DictationError::InvalidAudio(_)));
        assert_eq!(invalid.into_proto().hint.as_deref(), Some("Record again."));
        assert!(matches!(
            service.transcribe(&audio, "image/png").await,
            Err(DictationError::InvalidAudio(_))
        ));

        let anthropic = add_generator(
            &service,
            TextGeneratorKind::Anthropic,
            "https://api.example.com",
            None,
        )
        .await;
        assert!(matches!(
            service
                .set_dictation_settings(settings(&anthropic, "speech"))
                .await,
            Err(TextGenerationError::InvalidRequest(_))
        ));
        let openai = add_generator(
            &service,
            TextGeneratorKind::OpenAiCompatible,
            "https://api.example.com/v1",
            None,
        )
        .await;
        // A generator with no transcription model is not enough.
        assert!(matches!(
            service
                .set_dictation_settings(DictationSettings {
                    model: Some("   ".into()),
                    ..settings(&openai, "x")
                })
                .await,
            Err(TextGenerationError::InvalidRequest(_))
        ));
        assert!(matches!(
            service
                .set_dictation_settings(DictationSettings {
                    language: Some("english please".into()),
                    ..settings(&openai, "speech")
                })
                .await,
            Err(TextGenerationError::InvalidRequest(_))
        ));
        assert!(matches!(
            service
                .set_dictation_settings(settings(&TextGeneratorId::new("gone"), "speech"))
                .await,
            Err(TextGenerationError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn removing_the_generator_turns_dictation_off_and_it_survives_a_restart() {
        let dir = tempfile::tempdir().expect("tempdir");
        let service = TextGenerationService::open_in(dir.path(), false)
            .expect("open")
            .with_file_keys()
            .expect("file keys");
        let id = add_generator(
            &service,
            TextGeneratorKind::OpenAiCompatible,
            "https://api.example.com/v1",
            None,
        )
        .await;
        service
            .set_dictation_settings(settings(&id, "speech"))
            .await
            .expect("save");
        drop(service);

        let reopened = TextGenerationService::open_in(dir.path(), false)
            .expect("reopen")
            .with_file_keys()
            .expect("file keys");
        assert_eq!(reopened.dictation_settings().await, settings(&id, "speech"));
        reopened.remove_generator(&id).await.expect("remove");
        assert!(!reopened.dictation_settings().await.enabled());
    }

    #[tokio::test]
    async fn provider_failures_are_reported_without_the_key() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let key = fake_key();
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(400).set_body_string(format!("bad model; you sent {key}")),
            )
            .mount(&server)
            .await;
        let (_dir, service) = service();
        let id = add_generator(
            &service,
            TextGeneratorKind::OpenAiCompatible,
            &server.uri(),
            Some(&key),
        )
        .await;
        service
            .set_dictation_settings(settings(&id, "speech"))
            .await
            .expect("save");
        let error = service
            .transcribe(&webm_bytes(), "video/webm")
            .await
            .expect_err("400");
        let message = error.to_string();
        assert!(message.contains("400"), "{message}");
        assert!(!message.contains(&key), "{message}");

        let unauthorized = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&unauthorized)
            .await;
        service
            .update_generator(
                &id,
                rein_protocol::TextGeneratorPatch {
                    base_url: Some(unauthorized.uri()),
                    ..Default::default()
                },
            )
            .await
            .expect("point at the 401 server");
        assert!(matches!(
            service.transcribe(&webm_bytes(), "video/webm").await,
            Err(DictationError::Unauthorized)
        ));
    }

    #[tokio::test]
    async fn sending_and_reading_share_one_deadline() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // A provider that answers its headers after 300 ms and its body
        // 400 ms later: each half fits a 500 ms budget, the whole does not.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let address = listener.local_addr().expect("address");
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let mut buffer = vec![0u8; 64 * 1024];
            let _ = socket.read(&mut buffer).await;
            let body = br#"{"text":"too late"}"#;
            tokio::time::sleep(Duration::from_millis(300)).await;
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n",
                body.len()
            );
            let _ = socket.write_all(head.as_bytes()).await;
            let _ = socket.flush().await;
            tokio::time::sleep(Duration::from_millis(400)).await;
            let _ = socket.write_all(body).await;
            let _ = socket.flush().await;
            tokio::time::sleep(Duration::from_millis(200)).await;
        });

        let (_dir, service) = service();
        let id = add_generator(
            &service,
            TextGeneratorKind::OpenAiCompatible,
            &format!("http://{address}"),
            None,
        )
        .await;
        service
            .set_dictation_settings(settings(&id, "speech"))
            .await
            .expect("save");
        let result = service
            .transcribe_within(
                &webm_bytes(),
                "video/webm",
                None,
                Duration::from_millis(500),
                Some(&service.dictation_destination().await),
                || true,
            )
            .await;
        assert!(
            matches!(result, Err(DictationError::Timeout)),
            "a provider slower than the budget is a timeout, got {result:?}"
        );
        server.abort();
    }

    #[test]
    fn a_projects_words_go_out_as_the_prompt() {
        let body = |hint| {
            let bytes = multipart_body("b", "speech", None, hint, "webm", "audio/webm", b"x");
            String::from_utf8(bytes).expect("text")
        };
        assert!(
            body(Some("PostgreSQL, rein")).contains("name=\"prompt\"\r\n\r\nPostgreSQL, rein\r\n")
        );
        assert!(!body(None).contains("prompt"));
    }

    #[test]
    fn recordings_are_named_by_the_format_the_endpoint_reads() {
        assert_eq!(audio_extension("audio/webm;codecs=opus"), Some("webm"));
        assert_eq!(audio_extension("video/webm"), Some("webm"));
        assert_eq!(audio_extension("audio/mp4"), Some("mp4"));
        assert_eq!(audio_extension("audio/ogg"), Some("ogg"));
        assert_eq!(audio_extension("audio/x-wav"), Some("wav"));
        assert_eq!(audio_extension("application/octet-stream"), None);
        assert_eq!(audio_extension("image/png"), None);
    }
}
