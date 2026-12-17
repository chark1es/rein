//! Model catalogue shape selection and alias merging (ADR-015).

use rein_protocol::{ProxyModelShape, ProxyModelSource};
use rein_proxy::{MemorySecretStore, ProfileStore, list_models};
use serde_json::json;
use std::sync::Arc;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

struct WithoutHeader(&'static str);

impl wiremock::Match for WithoutHeader {
    fn matches(&self, request: &Request) -> bool {
        !request.headers.contains_key(self.0)
    }
}

async fn profile(
    server: &MockServer,
    management_key: Option<&str>,
) -> (tempfile::TempDir, rein_proxy::ResolvedProfile) {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = ProfileStore::open(dir.path(), Arc::new(MemorySecretStore::new())).expect("store");
    let resolved = store
        .add(rein_protocol::ProxyProfileDraft {
            name: "mock".into(),
            base_url: server.uri(),
            management_key: management_key.map(str::to_owned),
            api_key: Some("sk-client".into()),
            access_keys: Vec::new(),
            default: true,
        })
        .expect("add");
    (dir, resolved)
}

#[tokio::test]
async fn all_three_response_shapes_merge_into_one_catalogue() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(WithoutHeader("anthropic-version"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [
                {"id": "gpt-6.1-sol", "display_name": "GPT 6.1 Sol", "max_context_length": 400000,
                 "max_output_length": 128000, "reasoning_parameters": {"effort": "high"}}
            ]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(header("anthropic-version", "2023-06-01"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [
                {"id": "claude-sonnet-5", "type": "model", "display_name": "Sonnet 5",
                 "max_input_tokens": 200000, "max_tokens": 64000}
            ]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1beta/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "models": [
                {"name": "models/gemini-3-pro", "displayName": "Gemini 3 Pro",
                 "inputTokenLimit": 1000000, "outputTokenLimit": 65536}
            ]
        })))
        .mount(&server)
        .await;

    let (_dir, profile) = profile(&server, None).await;
    let catalog = list_models(&reqwest::Client::new(), &profile, None)
        .await
        .expect("catalogue");
    assert!(!catalog.aliases_merged);

    let ids: Vec<&str> = catalog
        .models
        .iter()
        .map(|model| model.id.as_str())
        .collect();
    assert_eq!(ids, vec!["claude-sonnet-5", "gemini-3-pro", "gpt-6.1-sol"]);

    let gpt = catalog
        .models
        .iter()
        .find(|model| model.id == "gpt-6.1-sol")
        .expect("gpt");
    assert_eq!(gpt.shape, ProxyModelShape::OpenAi);
    assert_eq!(gpt.context_length, Some(400_000));
    assert_eq!(gpt.max_output_tokens, Some(128_000));
    assert!(gpt.fork_enriched);

    let claude = catalog
        .models
        .iter()
        .find(|model| model.id == "claude-sonnet-5")
        .expect("claude");
    assert_eq!(claude.shape, ProxyModelShape::Claude);
    assert_eq!(claude.context_length, Some(200_000));

    let gemini = catalog
        .models
        .iter()
        .find(|model| model.id == "gemini-3-pro")
        .expect("gemini");
    assert_eq!(gemini.shape, ProxyModelShape::Gemini);
    assert_eq!(gemini.source, ProxyModelSource::Gemini);
}

#[tokio::test]
async fn cloaked_claude_list_ids_fold_into_the_real_models() {
    // The CLIProxyAPI fork lists every non-Claude model in its Claude-shape
    // list as `claude-fable-5-dd-<id reversed>`.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(WithoutHeader("anthropic-version"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [
                {"id": "glm-5.3-flash", "max_context_length": 200000},
                {"id": "opencode-go/deepseek-v4.1-flash"}
            ]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(header("anthropic-version", "2023-06-01"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [
                {"id": "claude-fable-5-dd-hsalf-3.5-mlg", "type": "model"},
                {"id": "claude-fable-5-dd-hsalf-1.4v-keespeed/og-edocnepo", "type": "model"},
                {"id": "claude-fable-5-dd-hsalF-3.5-MLG/gro-iaz:fh", "type": "model"},
                {"id": "claude-sonnet-5", "type": "model"}
            ]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1beta/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"models": []})))
        .mount(&server)
        .await;

    let (_dir, profile) = profile(&server, None).await;
    let catalog = list_models(&reqwest::Client::new(), &profile, None)
        .await
        .expect("catalogue");
    let ids: Vec<&str> = catalog
        .models
        .iter()
        .map(|model| model.id.as_str())
        .collect();
    assert_eq!(
        ids,
        vec![
            "claude-sonnet-5",
            "glm-5.3-flash",
            "hf:zai-org/GLM-5.3-Flash",
            "opencode-go/deepseek-v4.1-flash",
        ]
    );
    let glm = &catalog.models[1];
    assert_eq!(glm.shape, ProxyModelShape::OpenAi);
    assert_eq!(glm.context_length, Some(200_000));
}

#[tokio::test]
async fn management_aliases_are_merged_without_copying_credentials() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(WithoutHeader("anthropic-version"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{"id": "gpt-6.1-sol"}]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(header("anthropic-version", "2023-06-01"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": []})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1beta/models"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v0/management/config"))
        .and(header("authorization", "Bearer mgmt-secret"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "oauth": {
                "model-alias": {
                    "claude": [
                        {"name": "claude-sonnet-5", "alias": "sonnet", "display-name": "Sonnet"}
                    ]
                }
            },
            "openai-compatibility": [
                {"models": [{"name": "gpt-6.1-sol", "alias": "gpt"}]}
            ],
            "api-keys": {
                "gemini": [
                    // The key is never copied into the catalogue.
                    {"api-key": "super-secret-key", "models": [{"name": "gemini-3-pro"}]}
                ]
            }
        })))
        .mount(&server)
        .await;

    let (_dir, profile) = profile(&server, Some("mgmt-secret")).await;
    let catalog = list_models(&reqwest::Client::new(), &profile, None)
        .await
        .expect("catalogue");
    assert!(catalog.aliases_merged);

    let sonnet = catalog
        .models
        .iter()
        .find(|model| model.id == "sonnet")
        .expect("alias");
    assert_eq!(sonnet.alias_of.as_deref(), Some("claude-sonnet-5"));
    assert_eq!(sonnet.source, ProxyModelSource::Alias);
    assert_eq!(sonnet.shape, ProxyModelShape::Claude);

    let gpt = catalog
        .models
        .iter()
        .find(|model| model.id == "gpt")
        .expect("compatibility alias");
    assert_eq!(gpt.source, ProxyModelSource::Compatibility);

    let gemini = catalog
        .models
        .iter()
        .find(|model| model.id == "gemini-3-pro")
        .expect("credential model");
    assert_eq!(gemini.source, ProxyModelSource::Credential);

    let serialized = serde_json::to_string(&catalog).expect("serialize");
    assert!(!serialized.contains("super-secret-key"));
    assert!(!serialized.contains("mgmt-secret"));
    assert!(!serialized.contains("sk-client"));
}

#[tokio::test]
async fn a_rejected_client_key_is_an_unauthorized_error() {
    let server = MockServer::start().await;
    for route in ["/v1/models", "/v1beta/models"] {
        Mock::given(method("GET"))
            .and(path(route))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
    }
    let (_dir, profile) = profile(&server, None).await;
    let error = list_models(&reqwest::Client::new(), &profile, None)
        .await
        .expect_err("unauthorized");
    assert_eq!(error.kind, rein_proxy::ProxyErrorKind::Unauthorized);
    assert!(!error.to_string().contains("sk-client"));
}

#[tokio::test]
async fn an_empty_proxy_is_an_upstream_error_with_a_hint() {
    let server = MockServer::start().await;
    for route in ["/v1/models", "/v1beta/models"] {
        Mock::given(method("GET"))
            .and(path(route))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"data": [], "models": []})),
            )
            .mount(&server)
            .await;
    }
    let (_dir, profile) = profile(&server, None).await;
    let error = list_models(&reqwest::Client::new(), &profile, None)
        .await
        .expect_err("empty");
    assert_eq!(error.kind, rein_proxy::ProxyErrorKind::Upstream);
    assert!(error.hint.is_some());
}

mod cached {
    use std::sync::Arc;
    use std::time::Duration;

    use rein_protocol::ProxyProfileDraft;
    use rein_proxy::{DEFAULT_CAPABILITY_TTL, MemorySecretStore, ProxyService};
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn key() -> String {
        // Built at runtime so no credential-shaped literal sits in the tree.
        ["client", "key", "fixture"].join("-")
    }

    async fn delayed_models(server: &MockServer, delay: Duration) {
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(delay)
                    .set_body_json(json!({"data": [{"id": "served-model"}]})),
            )
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1beta/models"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(delay)
                    .set_body_json(json!({"models": [{"name": "models/gemini-served"}]})),
            )
            .mount(server)
            .await;
    }

    /// A service over `dir`. Its secret store outlives the service, as a
    /// keychain outlives a daemon restart.
    fn open(dir: &std::path::Path) -> ProxyService {
        static STORES: std::sync::OnceLock<
            std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, Arc<MemorySecretStore>>>,
        > = std::sync::OnceLock::new();
        let secrets = STORES
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry(dir.to_path_buf())
            .or_default()
            .clone();
        ProxyService::open(dir, secrets, DEFAULT_CAPABILITY_TTL).expect("service")
    }

    #[tokio::test]
    async fn the_three_shapes_are_read_concurrently() {
        let server = MockServer::start().await;
        let delay = Duration::from_millis(400);
        delayed_models(&server, delay).await;
        let dir = tempfile::tempdir().expect("tempdir");
        let service = open(dir.path());
        let id = service
            .add_profile(ProxyProfileDraft {
                name: "mock".into(),
                base_url: server.uri(),
                management_key: None,
                api_key: Some(key()),
                access_keys: Vec::new(),
                default: true,
            })
            .await
            .expect("profile")
            .id;
        let started = std::time::Instant::now();
        let catalog = service.models(&id, None).await.expect("models");
        // Three sequential reads would take at least 3 × the delay.
        assert!(
            started.elapsed() < delay * 5 / 2,
            "took {:?}",
            started.elapsed()
        );
        assert!(
            catalog
                .models
                .iter()
                .any(|model| model.id == "served-model")
        );
    }

    #[tokio::test]
    async fn the_catalogue_survives_a_restart_and_is_served_from_cache() {
        let server = MockServer::start().await;
        delayed_models(&server, Duration::ZERO).await;
        let dir = tempfile::tempdir().expect("tempdir");
        let id = {
            let service = open(dir.path());
            let id = service
                .add_profile(ProxyProfileDraft {
                    name: "mock".into(),
                    base_url: server.uri(),
                    management_key: None,
                    api_key: Some(key()),
                    access_keys: Vec::new(),
                    default: true,
                })
                .await
                .expect("profile")
                .id;
            service.models(&id, None).await.expect("models");
            service.catalogs_persisted().await;
            id
        };
        let on_disk = std::fs::read_to_string(dir.path().join("proxy-models.json")).expect("file");
        assert!(on_disk.contains("served-model"));
        assert!(!on_disk.contains(&key()));

        // A restarted service answers from disk without touching the proxy.
        server.reset().await;
        let service = open(dir.path());
        let cached = service
            .models_cached(&id, None, false)
            .await
            .expect("cached");
        assert!(cached.models.iter().any(|model| model.id == "served-model"));
        assert!(
            server
                .received_requests()
                .await
                .unwrap_or_default()
                .is_empty()
        );

        // A refresh that fails keeps the last catalogue.
        assert!(service.models_cached(&id, None, true).await.is_err());
        assert!(service.cached_models(&id, None).is_some());

        // Renaming a profile keeps the same endpoint and key.
        service
            .update_profile(
                &id,
                rein_protocol::ProxyProfilePatch {
                    name: Some("renamed".into()),
                    base_url: None,
                    ..rein_protocol::ProxyProfilePatch::empty()
                },
            )
            .await
            .expect("update");
        assert!(service.cached_models(&id, None).is_some());
        service.catalogs_persisted().await;
        let reopened = open(dir.path());
        assert!(reopened.cached_models(&id, None).is_some());
    }

    fn draft(base_url: String) -> ProxyProfileDraft {
        ProxyProfileDraft {
            name: "mock".into(),
            base_url,
            management_key: None,
            api_key: Some(key()),
            access_keys: Vec::new(),
            default: true,
        }
    }

    async fn serving(server: &MockServer, model: &str, delay: Duration) {
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(delay)
                    .set_body_json(json!({"data": [{"id": model}]})),
            )
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1beta/models"))
            .respond_with(ResponseTemplate::new(404))
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn concurrent_reads_of_one_profile_share_one_request() {
        let server = MockServer::start().await;
        serving(&server, "served-model", Duration::from_millis(300)).await;
        let dir = tempfile::tempdir().expect("tempdir");
        let service = open(dir.path());
        let id = service
            .add_profile(draft(server.uri()))
            .await
            .expect("profile")
            .id;
        let mut events = service.subscribe();

        let (first, second, third) = tokio::join!(
            service.models(&id, None),
            service.models(&id, None),
            service.models(&id, None)
        );
        for catalog in [first, second, third] {
            assert_eq!(catalog.expect("models").models[0].id, "served-model");
        }
        let gemini_reads = server
            .received_requests()
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|request| request.url.path() == "/v1beta/models")
            .count();
        assert_eq!(gemini_reads, 1, "one network read for three callers");

        // And one change event, not three.
        let mut changes = 0;
        while let Ok(event) = events.try_recv() {
            if matches!(event, rein_protocol::ProxyEvent::ModelsChanged { .. }) {
                changes += 1;
            }
        }
        assert_eq!(changes, 1);
    }

    #[tokio::test]
    async fn a_read_that_overlaps_a_profile_edit_is_never_cached() {
        let old = MockServer::start().await;
        serving(&old, "old-model", Duration::from_millis(400)).await;
        let new = MockServer::start().await;
        serving(&new, "new-model", Duration::ZERO).await;
        let dir = tempfile::tempdir().expect("tempdir");
        let service = Arc::new(open(dir.path()));
        let id = service
            .add_profile(draft(old.uri()))
            .await
            .expect("profile")
            .id;
        let mut events = service.subscribe();

        let read = tokio::spawn({
            let service = Arc::clone(&service);
            let id = id.clone();
            async move { service.models(&id, None).await }
        });
        // Edit the profile while the read against the old proxy is running.
        tokio::time::sleep(Duration::from_millis(100)).await;
        service
            .update_profile(
                &id,
                rein_protocol::ProxyProfilePatch {
                    name: None,
                    base_url: Some(new.uri()),
                    ..rein_protocol::ProxyProfilePatch::empty()
                },
            )
            .await
            .expect("update");

        let catalog = read.await.expect("join").expect("models");
        assert_eq!(catalog.models[0].id, "new-model", "the read restarted");
        let cached = service.cached_models(&id, None).expect("cached");
        assert!(cached.models.iter().all(|model| model.id != "old-model"));
        service.catalogs_persisted().await;
        let on_disk = std::fs::read_to_string(dir.path().join("proxy-models.json")).expect("file");
        assert!(!on_disk.contains("old-model"));
        while let Ok(event) = events.try_recv() {
            if let rein_protocol::ProxyEvent::ModelsChanged { catalog, .. } = event {
                assert!(catalog.models.iter().all(|model| model.id != "old-model"));
            }
        }
    }

    #[tokio::test]
    async fn a_failed_read_that_overlaps_a_profile_edit_reads_the_new_settings() {
        let old = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(500).set_delay(Duration::from_millis(400)))
            .mount(&old)
            .await;
        let new = MockServer::start().await;
        serving(&new, "new-model", Duration::ZERO).await;
        let dir = tempfile::tempdir().expect("tempdir");
        let service = Arc::new(open(dir.path()));
        let id = service
            .add_profile(draft(old.uri()))
            .await
            .expect("profile")
            .id;

        let read = tokio::spawn({
            let service = Arc::clone(&service);
            let id = id.clone();
            async move { service.models(&id, None).await }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        service
            .update_profile(
                &id,
                rein_protocol::ProxyProfilePatch {
                    name: None,
                    base_url: Some(new.uri()),
                    ..rein_protocol::ProxyProfilePatch::empty()
                },
            )
            .await
            .expect("update");

        let catalog = read
            .await
            .expect("join")
            .expect("the old URL's error is not reported");
        assert_eq!(catalog.models[0].id, "new-model");
    }

    fn two_key_draft(base_url: String, main: &str, cheap: &str) -> ProxyProfileDraft {
        ProxyProfileDraft {
            name: "home".into(),
            base_url,
            management_key: None,
            api_key: None,
            access_keys: vec![
                rein_protocol::ProxyAccessKeyDraft {
                    label: "main".into(),
                    key: main.into(),
                },
                rein_protocol::ProxyAccessKeyDraft {
                    label: "cheap".into(),
                    key: cheap.into(),
                },
            ],
            default: true,
        }
    }

    /// Serves `model` on `/v1/models` only to `key`.
    async fn serving_to(server: &MockServer, key: &str, model: &str) {
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .and(wiremock::matchers::header(
                "authorization",
                format!("Bearer {key}").as_str(),
            ))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"data": [{"id": model}]})),
            )
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn each_access_key_has_its_own_catalogue() {
        let main = ["main", "-access-", "key"].concat();
        let cheap = ["cheap", "-access-", "key"].concat();
        let server = MockServer::start().await;
        serving_to(&server, &main, "main-model").await;
        serving_to(&server, &cheap, "cheap-model").await;
        Mock::given(method("GET"))
            .and(path("/v1beta/models"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let id = {
            let service = open(dir.path());
            let id = service
                .add_profile(two_key_draft(server.uri(), &main, &cheap))
                .await
                .expect("profile")
                .id;
            let first = service.models(&id, None).await.expect("first key");
            assert_eq!(first.access_key.as_deref(), Some("k0"));
            assert_eq!(first.models[0].id, "main-model");
            let second = service.models(&id, Some("k1")).await.expect("second key");
            assert_eq!(second.access_key.as_deref(), Some("k1"));
            assert_eq!(second.models[0].id, "cheap-model");
            // Both are cached, separately.
            assert_eq!(service.model_ids(&id, Some("k0")), ["main-model"]);
            assert_eq!(service.model_ids(&id, Some("k1")), ["cheap-model"]);
            // A request naming an unknown key is refused, cached or not.
            for refresh in [false, true] {
                let error = service
                    .models_cached(&id, Some("k9"), refresh)
                    .await
                    .expect_err("unknown key");
                assert_eq!(error.kind, rein_proxy::ProxyErrorKind::InvalidRequest);
            }
            service.catalogs_persisted().await;
            id
        };
        let on_disk = std::fs::read_to_string(dir.path().join("proxy-models.json")).expect("file");
        assert!(!on_disk.contains(&main));
        assert!(!on_disk.contains(&cheap));

        // Both survive a restart; removing a key drops only its catalogue.
        let service = open(dir.path());
        assert_eq!(service.model_ids(&id, Some("k1")), ["cheap-model"]);
        assert_eq!(service.model_ids(&id, None), ["main-model"]);
        service
            .update_profile(
                &id,
                rein_protocol::ProxyProfilePatch {
                    remove_access_keys: vec!["k1".into()],
                    ..rein_protocol::ProxyProfilePatch::empty()
                },
            )
            .await
            .expect("remove key");
        assert!(service.cached_models(&id, Some("k1")).is_none());
        assert_eq!(service.model_ids(&id, None), ["main-model"]);
    }

    #[tokio::test]
    async fn a_failover_picks_from_the_catalogue_of_the_named_key() {
        let main = ["main", "-access-", "key"].concat();
        let cheap = ["cheap", "-access-", "key"].concat();
        let server = MockServer::start().await;
        for (key, models) in [
            (&main, ["claude-main-a", "claude-main-b"]),
            (&cheap, ["claude-cheap-a", "claude-cheap-b"]),
        ] {
            Mock::given(method("GET"))
                .and(path("/v1/models"))
                .and(wiremock::matchers::header(
                    "authorization",
                    format!("Bearer {key}").as_str(),
                ))
                .respond_with(ResponseTemplate::new(200).set_body_json(
                    json!({"data": models.iter().map(|id| json!({"id": id})).collect::<Vec<_>>()}),
                ))
                .mount(&server)
                .await;
        }
        Mock::given(method("GET"))
            .and(path("/v1beta/models"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let service = open(dir.path());
        let id = service
            .add_profile(two_key_draft(server.uri(), &main, &cheap))
            .await
            .expect("profile")
            .id;
        let policy = rein_protocol::ProxyFailoverPolicy::default();
        let cheap_pick = service
            .pick_failover(&id, Some("k1"), "claude-cheap-a", &policy)
            .await
            .expect("pick")
            .expect("a choice");
        assert_eq!(cheap_pick.model, "claude-cheap-b");
        let first_pick = service
            .pick_failover(&id, None, "claude-main-a", &policy)
            .await
            .expect("pick")
            .expect("a choice");
        assert_eq!(first_pick.model, "claude-main-b");
        let error = service
            .pick_failover(&id, Some("k9"), "claude-main-a", &policy)
            .await
            .expect_err("unknown key");
        assert_eq!(error.kind, rein_proxy::ProxyErrorKind::InvalidRequest);
    }

    #[tokio::test]
    async fn a_catalogue_file_from_before_access_keys_is_kept_for_the_first_key() {
        let dir = tempfile::tempdir().expect("tempdir");
        let id = {
            let service = open(dir.path());
            service
                .add_profile(draft("https://proxy.example".into()))
                .await
                .expect("profile")
                .id
        };
        // The pre-change layout: one catalogue per profile, no key.
        let legacy = json!({
            "catalogs": {
                id.as_str(): {
                    "profile_id": id.as_str(),
                    "models": [{
                        "id": "legacy-model", "display_name": null, "shape": "open_ai",
                        "source": "open_ai", "alias_of": null, "owned_by": null,
                        "context_length": null, "max_output_tokens": null,
                        "fork_enriched": false
                    }],
                    "aliases_merged": false,
                    "fetched_at": "2026-11-01T00:00:00Z"
                },
                "proxy_gone": {
                    "profile_id": "proxy_gone",
                    "models": [],
                    "aliases_merged": false,
                    "fetched_at": "2026-11-01T00:00:00Z"
                }
            }
        });
        std::fs::write(
            dir.path().join("proxy-models.json"),
            serde_json::to_vec(&legacy).expect("json"),
        )
        .expect("write");
        let service = open(dir.path());
        let cached = service.cached_models(&id, None).expect("migrated");
        assert_eq!(cached.access_key.as_deref(), Some("k0"));
        assert_eq!(cached.models[0].id, "legacy-model");
    }

    #[tokio::test]
    async fn a_restricted_key_is_not_offered_an_alias_it_cannot_use() {
        let restricted = ["restricted", "-access-", "key"].concat();
        let management = ["mgmt", "-fixture"].concat();
        let server = MockServer::start().await;
        serving_to(&server, &restricted, "gpt-6.1-sol").await;
        Mock::given(method("GET"))
            .and(path("/v1beta/models"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v0/management/config"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "client-keys": [{"name": "cheap", "key": restricted, "models": ["gpt-*"]}],
                "oauth": {"model-alias": {"claude": [
                    {"name": "claude-sonnet-5", "alias": "sonnet"},
                    {"name": "gpt-6.1-sol", "alias": "gpt-fast"}
                ]}}
            })))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let service = open(dir.path());
        let id = service
            .add_profile(ProxyProfileDraft {
                management_key: Some(management),
                api_key: Some(restricted.clone()),
                ..draft(server.uri())
            })
            .await
            .expect("profile")
            .id;
        let catalog = service.models(&id, None).await.expect("models");
        let ids: Vec<&str> = catalog
            .models
            .iter()
            .map(|model| model.id.as_str())
            .collect();
        assert_eq!(ids, ["gpt-6.1-sol", "gpt-fast"]);
        assert!(
            !serde_json::to_string(&catalog)
                .expect("json")
                .contains(&restricted)
        );
    }
}
