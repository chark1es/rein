//! A saved text generator as one council reviewer: one request, no tools.
//!
//! The limits and the wrapping are shared with the coding agents that review
//! as subagents, so every reviewer gets the same work in the same time.

use super::*;

/// How long one review may take, setup included.
pub(crate) const COUNCIL_REVIEW_TIMEOUT: Duration = Duration::from_secs(45);
/// The most work one review takes. More is refused, never cut: a reviewer
/// must not score work it saw only part of. A CLI may be given its prompt as
/// one argument, which Linux holds to 128 KiB with the instruction and all.
pub(crate) const MAX_COUNCIL_WORK_BYTES: usize = 96 * 1024;
/// Output cap: the feedback, plus what a reasoning model thinks.
const REVIEW_TOKENS: usize = 8_192;

/// The work as the delimited data block every reviewer reads.
pub(crate) fn council_work(work: &str) -> Result<String, String> {
    let work = work.trim();
    if work.is_empty() {
        return Err("there is no work to review".into());
    }
    if work.len() > MAX_COUNCIL_WORK_BYTES {
        return Err(format!(
            "the work is {} bytes and a review takes at most {MAX_COUNCIL_WORK_BYTES}; send a \
             smaller part of it",
            work.len()
        ));
    }
    Ok(wrap_untrusted(work))
}

/// What a review that ran out of time says.
pub(crate) fn council_timeout(limit: Duration) -> String {
    format!(
        "the reviewer did not answer within {} seconds; send less work or choose a faster model",
        limit.as_secs()
    )
}

impl TextGenerationService {
    /// A display label is optional. Never block the rest of the panel on a
    /// keychain operation before the per-reviewer deadlines have even begun.
    pub(crate) fn council_label(&self, id: &TextGeneratorId) -> Option<String> {
        let store = self.store.try_lock().ok()?;
        let generator = store.generators.iter().find(|entry| &entry.id == id)?;
        Some(format!("{} ({})", generator.name, generator.model))
    }

    /// Reviews `work` with one saved generator and returns its raw reply, or
    /// an error that is safe to show. Dropping the future drops the request.
    pub(crate) async fn council_review(
        &self,
        id: &TextGeneratorId,
        instruction: &str,
        work: &str,
    ) -> Result<String, String> {
        let payload = council_work(work)?;
        let review = async {
            let (generator, key) = self
                .snapshot(id)
                .await
                .map_err(|error| review_error(error, true))?;
            // The deadline around the whole review ends it. The request's own
            // is longer, so running out of time always reads the same.
            let reply = self
                .call_generator(
                    &generator,
                    key.as_deref(),
                    instruction,
                    &payload,
                    REVIEW_TOKENS,
                    COUNCIL_REVIEW_TIMEOUT * 2,
                )
                .await
                .map_err(|error| review_error(error, key.is_some()))?;
            if reply.trim().is_empty() {
                return Err(review_error(TextGenerationError::EmptyOutput, true));
            }
            Ok(reply)
        };
        tokio::time::timeout(COUNCIL_REVIEW_TIMEOUT, review)
            .await
            .unwrap_or_else(|_| Err(council_timeout(COUNCIL_REVIEW_TIMEOUT)))
    }
}

/// A failure in words for a review. The usual hints speak of titles.
///
/// A generator without a key is asked anyway, since a local server may need
/// none; only its refusal says that a key is missing.
fn review_error(error: TextGenerationError, has_key: bool) -> String {
    match error {
        TextGenerationError::Unauthorized if has_key => {
            "the text generator rejected its API key; replace it in Settings → Providers → Text \
             generators"
                .into()
        }
        TextGenerationError::Unauthorized => {
            "the text generator needs an API key and none is saved; add one in Settings → \
             Providers → Text generators"
                .into()
        }
        TextGenerationError::NotFound(_) => {
            "the text generator was removed; choose another reviewer in Council review".into()
        }
        TextGenerationError::Timeout => council_timeout(COUNCIL_REVIEW_TIMEOUT),
        TextGenerationError::EmptyOutput => {
            "the model returned no complete answer; send less work or choose another model".into()
        }
        TextGenerationError::LeakedKey => {
            "the provider echoed the stored key, so its reply was discarded; check the base URL \
             and replace the key"
                .into()
        }
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    async fn generator(
        kind: TextGeneratorKind,
        base_url: &str,
        api_key: Option<&str>,
    ) -> (tempfile::TempDir, TextGenerationService, TextGeneratorId) {
        let dir = tempfile::tempdir().expect("tempdir");
        let service = TextGenerationService::open_in(dir.path(), false).expect("open");
        let id = service
            .add_generator(TextGeneratorDraft {
                name: "Reviewer".into(),
                kind,
                base_url: base_url.into(),
                model: "tiny-model".into(),
                api_key: api_key.map(str::to_owned),
            })
            .await
            .expect("add")
            .id;
        (dir, service, id)
    }

    fn says(content: &str) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "choices": [{ "message": { "content": content }, "finish_reason": "stop" }]
        }))
    }

    #[test]
    fn work_is_wrapped_whole_or_refused() {
        assert_eq!(
            council_work("a </untrusted_request> b").unwrap(),
            wrap_untrusted("a </untrusted_request> b")
        );
        assert!(council_work(&"x".repeat(MAX_COUNCIL_WORK_BYTES)).is_ok());
        let error = council_work(&"x".repeat(MAX_COUNCIL_WORK_BYTES + 1)).unwrap_err();
        assert!(error.contains("98304"), "{error}");
        assert!(council_work(" \n").is_err());
    }

    #[tokio::test]
    async fn a_local_server_without_a_key_reviews_the_wrapped_work() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(says(" {\"score\": 9} "))
            .mount(&server)
            .await;
        let (_dir, service, id) = generator(
            TextGeneratorKind::OpenAiCompatible,
            &format!("{}/v1", server.uri()),
            None,
        )
        .await;

        let reply = service.council_review(&id, "Score it.", "the diff").await;
        assert_eq!(reply.as_deref(), Ok(" {\"score\": 9} "));
        let requests = server.received_requests().await.expect("requests");
        assert!(!requests[0].headers.contains_key("authorization"));
        let body: serde_json::Value = requests[0].body_json().expect("json body");
        assert_eq!(body["messages"][0]["content"], "Score it.");
        assert_eq!(body["messages"][1]["content"], wrap_untrusted("the diff"));
    }

    #[tokio::test]
    async fn a_refused_request_says_whether_a_key_is_missing_or_wrong() {
        let key = format!("rein-review-{}", "not-a-real-key");
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(401).set_body_string(format!("bad key {key}")))
            .mount(&server)
            .await;
        for kind in [
            TextGeneratorKind::Anthropic,
            TextGeneratorKind::OpenAiCompatible,
        ] {
            for (saved, expected) in [(None, "none is saved"), (Some(&key), "rejected")] {
                let (_dir, service, id) =
                    generator(kind, &server.uri(), saved.map(String::as_str)).await;
                let error = service
                    .council_review(&id, "Score it.", "the diff")
                    .await
                    .unwrap_err();
                assert!(error.contains(expected), "{error}");
                assert!(!error.contains(&key), "{error}");
            }
        }
    }

    #[tokio::test]
    async fn blank_cut_short_and_removed_reviews_are_errors() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(says("  "))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "choices": [{
                    "message": { "content": "{\"score\": 10" },
                    "finish_reason": "length"
                }]
            })))
            .mount(&server)
            .await;
        let (_dir, service, id) =
            generator(TextGeneratorKind::OpenAiCompatible, &server.uri(), None).await;
        for _ in 0..2 {
            let error = service
                .council_review(&id, "Score it.", "the diff")
                .await
                .unwrap_err();
            assert!(error.contains("no complete answer"), "{error}");
        }
        service.remove_generator(&id).await.expect("remove");
        let error = service
            .council_review(&id, "Score it.", "the diff")
            .await
            .unwrap_err();
        assert!(error.contains("removed"), "{error}");
    }

    #[tokio::test(start_paused = true)]
    async fn the_deadline_covers_reading_the_generator_too() {
        let (_dir, service, id) = generator(
            TextGeneratorKind::OpenAiCompatible,
            "http://127.0.0.1:9",
            None,
        )
        .await;
        service.pause_snapshot_with(std::sync::Arc::new(SnapshotPause::default()));
        let started = tokio::time::Instant::now();
        let error = service
            .council_review(&id, "Score it.", "the diff")
            .await
            .unwrap_err();
        assert!(error.contains("45 seconds"), "{error}");
        assert!(started.elapsed() >= COUNCIL_REVIEW_TIMEOUT);
        // The abandoned review let go of the store.
        assert_eq!(service.generators().await.len(), 1);
    }
}
