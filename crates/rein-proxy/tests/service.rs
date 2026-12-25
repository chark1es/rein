//! Daemon-facing service behaviour: overrides, routing and redaction.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use rein_harness::SessionSpec;
use rein_protocol::{HarnessKind, ProxyProfileDraft, ProxyProfileId, RuntimeMode};
use rein_proxy::{
    AppliedOverride, DEFAULT_CAPABILITY_TTL, MemorySecretStore, ProxyService, harness_kinds,
};

const API_KEY: &str = "sk-client-secret";
const MANAGEMENT_KEY: &str = "mgmt-client-secret";
const MODEL: &str = "deepseek-v4.1-flash";

async fn service() -> (tempfile::TempDir, ProxyService, ProxyProfileId) {
    let dir = tempfile::tempdir().expect("tempdir");
    let service = ProxyService::open(
        dir.path(),
        Arc::new(MemorySecretStore::new()),
        DEFAULT_CAPABILITY_TTL,
    )
    .expect("service");
    let profile = service
        .add_profile(ProxyProfileDraft {
            name: "local".into(),
            base_url: "https://proxy.example/v1".into(),
            management_key: Some(MANAGEMENT_KEY.into()),
            api_key: Some(API_KEY.into()),
            access_keys: Vec::new(),
            default: true,
        })
        .await
        .expect("profile");
    (dir, service, profile.id)
}

async fn enable_all(service: &ProxyService, id: &ProxyProfileId) {
    for kind in harness_kinds() {
        service
            .set_harness_override(id, kind, true, None)
            .await
            .expect("toggle");
    }
}

fn spec_for(applied: &AppliedOverride) -> SessionSpec {
    SessionSpec {
        foreign: false,
        session_instructions: None,
        stable_instructions: None,
        prompt_suggestions: None,
        effort_named: false,
        workspace: PathBuf::from("/tmp"),
        model: applied.model.clone(),
        runtime_mode: RuntimeMode::ApprovalRequired,
        reasoning_effort: None,
        fast: false,
        resume_id: None,
        native_fork: false,
        native_fork_turn: None,
        mcp_endpoint: None,
        env_overrides: applied.env.clone(),
        attachments: Vec::new(),
        agent_id: None,
        rewind: None,
    }
}

#[tokio::test]
async fn claude_recipe_matches_the_golden_environment() {
    let (_dir, service, id) = service().await;
    enable_all(&service, &id).await;
    let applied = service
        .override_for(HarnessKind::ClaudeCode, MODEL)
        .expect("override");

    let expected: BTreeMap<String, String> = [
        ("ANTHROPIC_BASE_URL", "https://proxy.example"),
        ("ANTHROPIC_AUTH_TOKEN", API_KEY),
        ("ANTHROPIC_MODEL", MODEL),
        ("ANTHROPIC_SMALL_FAST_MODEL", MODEL),
        ("CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY", "1"),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_owned(), value.to_owned()))
    .collect();
    assert_eq!(applied.env, expected);
    assert!(applied.verified);
}

#[tokio::test]
async fn codex_recipe_matches_the_golden_environment() {
    let (_dir, service, id) = service().await;
    enable_all(&service, &id).await;
    let applied = service
        .override_for(HarnessKind::Codex, MODEL)
        .expect("override");

    let expected: BTreeMap<String, String> = [
        ("REIN_CODEX_MODEL_PROVIDER", "rein-proxy_0"),
        ("REIN_CODEX_BASE_URL", "https://proxy.example/v1"),
        ("REIN_CODEX_WIRE_API", "responses"),
        ("REIN_CODEX_API_KEY_ENV", "CLIPROXY_API_KEY"),
        ("CLIPROXY_API_KEY", API_KEY),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_owned(), value.to_owned()))
    .collect();
    assert_eq!(applied.env, expected);
}

#[tokio::test]
async fn opencode_recipe_generates_a_provider_config() {
    let (_dir, service, id) = service().await;
    enable_all(&service, &id).await;
    let applied = service
        .override_for(HarnessKind::Opencode, MODEL)
        .expect("override");
    assert_eq!(applied.model, format!("rein-proxy_0/{MODEL}"));
    assert_eq!(
        applied
            .env
            .get("REIN_OPENCODE_BASE_URL")
            .map(String::as_str),
        Some("https://proxy.example/v1")
    );

    let config: serde_json::Value =
        serde_json::from_str(&rein_harness::config_content_for(&spec_for(&applied))).expect("json");
    let provider = &config["providers"]["rein-proxy_0"];
    assert_eq!(provider["settings"]["baseURL"], "https://proxy.example/v1");
    assert_eq!(provider["settings"]["apiKey"], API_KEY);
    assert_eq!(provider["package"], "@ai-sdk/openai-compatible");
    assert!(provider["models"].get(MODEL).is_some());
}

#[tokio::test]
async fn antigravity_recipe_is_present_but_unverified() {
    let (_dir, service, id) = service().await;
    enable_all(&service, &id).await;
    let applied = service
        .override_for(HarnessKind::Antigravity, MODEL)
        .expect("override");
    assert_eq!(
        applied
            .env
            .get("GOOGLE_GEMINI_BASE_URL")
            .map(String::as_str),
        Some("https://proxy.example")
    );
    assert_eq!(
        applied.env.get("GEMINI_API_KEY").map(String::as_str),
        Some(API_KEY)
    );
    assert_eq!(
        applied.env.get("GEMINI_MODEL").map(String::as_str),
        Some(MODEL)
    );
    assert!(!applied.verified);
}

#[tokio::test]
async fn a_profile_without_the_toggle_is_not_applied() {
    let (_dir, service, id) = service().await;
    assert!(
        service
            .override_for(HarnessKind::ClaudeCode, MODEL)
            .is_none()
    );
    service
        .set_harness_override(&id, HarnessKind::ClaudeCode, true, None)
        .await
        .expect("toggle");
    assert!(
        service
            .override_for(HarnessKind::ClaudeCode, MODEL)
            .is_some()
    );
    service
        .set_harness_override(&id, HarnessKind::ClaudeCode, false, None)
        .await
        .expect("untoggle");
    assert!(
        service
            .override_for(HarnessKind::ClaudeCode, MODEL)
            .is_none()
    );
}

#[tokio::test]
async fn the_thread_model_is_never_replaced() {
    let (_dir, service, id) = service().await;
    service
        .set_harness_override(&id, HarnessKind::ClaudeCode, true, None)
        .await
        .expect("toggle");
    let applied = service
        .override_for(HarnessKind::ClaudeCode, MODEL)
        .expect("override");
    assert_eq!(applied.model, MODEL);
    // Nothing is substituted for a missing model; the daemon refuses such a
    // thread before a session starts.
    let applied = service
        .override_for(HarnessKind::ClaudeCode, "")
        .expect("override");
    assert_eq!(applied.model, "");
    assert!(!applied.env.contains_key("ANTHROPIC_MODEL"));
    // The toggle reports no default model at all.
    let profile = serde_json::to_value(service.profile(&id).expect("profile")).expect("json");
    assert!(profile["harnesses"][0].get("default_model").is_none());
}

#[tokio::test]
async fn routed_profile_follows_the_toggle() {
    let (_dir, service, id) = service().await;
    assert_eq!(service.routed_profile(HarnessKind::Codex), None);
    service
        .set_harness_override(&id, HarnessKind::Codex, true, None)
        .await
        .expect("toggle");
    assert_eq!(service.routed_profile(HarnessKind::Codex), Some(id));
}

#[tokio::test]
async fn profiles_and_overrides_never_render_a_secret() {
    let (dir, service, id) = service().await;
    enable_all(&service, &id).await;

    let profile = service.profile(&id).expect("profile");
    let serialized = serde_json::to_string(&profile).expect("serialize");
    assert!(!serialized.contains(API_KEY));
    assert!(!serialized.contains(MANAGEMENT_KEY));
    assert!(profile.has_api_key);
    assert!(profile.has_management_key);

    let applied = service
        .override_for(HarnessKind::ClaudeCode, MODEL)
        .expect("override");
    let debug = format!("{applied:?}");
    assert!(!debug.contains(API_KEY));
    assert!(!debug.contains(MANAGEMENT_KEY));
    assert!(debug.contains("ANTHROPIC_AUTH_TOKEN"));

    // The metadata file on disk is also secret-free.
    let metadata =
        std::fs::read_to_string(dir.path().join("proxy-profiles.json")).expect("metadata");
    assert!(!metadata.contains(API_KEY));
    assert!(!metadata.contains(MANAGEMENT_KEY));
}

#[tokio::test]
async fn the_default_profile_is_first_in_the_list() {
    let (_dir, service, first) = service().await;
    let second = service
        .add_profile(ProxyProfileDraft {
            name: "second".into(),
            base_url: "https://second.example".into(),
            management_key: None,
            api_key: None,
            access_keys: Vec::new(),
            default: true,
        })
        .await
        .expect("second");
    let profiles = service.profiles();
    assert_eq!(profiles[0].id, second.id);
    assert!(profiles[0].default);
    assert!(profiles.iter().any(|profile| profile.id == first));
}

#[tokio::test]
async fn caches_are_invalidated_by_profile_changes() {
    let (_dir, service, id) = service().await;
    // No catalogue has been read yet.
    assert!(service.cached_models(&id, None).is_none());
    assert!(service.model_ids(&id, None).is_empty());
    service.invalidate(&id);
    assert!(
        service
            .profile(&id)
            .expect("profile")
            .capabilities
            .is_none()
    );
}

#[tokio::test]
async fn a_default_or_blank_model_routes_without_a_model() {
    let (_dir, service, id) = service().await;
    enable_all(&service, &id).await;
    for kind in harness_kinds() {
        for model in ["default", "", "  "] {
            let applied = service.override_for(kind, model).expect("override");
            assert!(
                applied.names_no_model(),
                "{kind:?} with {model:?} names no model"
            );
            assert_eq!(applied.profile_name, "local");
        }
        let applied = service.override_for(kind, MODEL).expect("override");
        assert!(!applied.names_no_model(), "{kind:?}");
    }
}

async fn two_keys() -> (
    tempfile::TempDir,
    ProxyService,
    ProxyProfileId,
    String,
    String,
) {
    let main = ["main", "-access-", "key"].concat();
    let cheap = ["cheap", "-access-", "key"].concat();
    let dir = tempfile::tempdir().expect("tempdir");
    let service = ProxyService::open(
        dir.path(),
        Arc::new(MemorySecretStore::new()),
        DEFAULT_CAPABILITY_TTL,
    )
    .expect("service");
    let profile = service
        .add_profile(ProxyProfileDraft {
            name: "home".into(),
            base_url: "https://proxy.example".into(),
            management_key: None,
            api_key: None,
            access_keys: vec![
                rein_protocol::ProxyAccessKeyDraft {
                    label: "main".into(),
                    key: main.clone(),
                },
                rein_protocol::ProxyAccessKeyDraft {
                    label: "cheap".into(),
                    key: cheap.clone(),
                },
            ],
            default: true,
        })
        .await
        .expect("profile");
    (dir, service, profile.id, main, cheap)
}

#[tokio::test]
async fn each_harness_session_carries_its_own_access_key() {
    let (_dir, service, id, main, cheap) = two_keys().await;
    service
        .set_harness_override(&id, HarnessKind::ClaudeCode, true, Some("k1".into()))
        .await
        .expect("claude");
    service
        .set_harness_override(&id, HarnessKind::Codex, true, None)
        .await
        .expect("codex");

    let claude = service
        .override_for(HarnessKind::ClaudeCode, MODEL)
        .expect("claude");
    assert_eq!(
        claude.env.get("ANTHROPIC_AUTH_TOKEN"),
        Some(&cheap),
        "Claude Code uses the key its toggle chose"
    );
    assert_eq!(claude.access_key.as_deref(), Some("k1"));
    assert_eq!(claude.credential_label(), "CLIProxyAPI: home · cheap");
    // The same label without reading a secret, for a subagent's detail.
    assert_eq!(
        service.credential_label(HarnessKind::ClaudeCode).as_deref(),
        Some("CLIProxyAPI: home · cheap")
    );
    assert_eq!(
        service.credential_label(HarnessKind::Codex).as_deref(),
        Some("CLIProxyAPI: home · main")
    );
    assert_eq!(service.credential_label(HarnessKind::Opencode), None);

    let codex = service
        .override_for(HarnessKind::Codex, MODEL)
        .expect("codex");
    assert_eq!(codex.env.get("CLIPROXY_API_KEY"), Some(&main));
    assert_eq!(codex.access_key.as_deref(), Some("k0"));

    let route = service.routed(HarnessKind::ClaudeCode).expect("route");
    assert_eq!(route.access_key.as_deref(), Some("k1"));

    // The public profile lists the keys and the choice, never a secret.
    let profile = service.profile(&id).expect("profile");
    let rendered = serde_json::to_string(&profile).expect("json");
    assert!(!rendered.contains(&main));
    assert!(!rendered.contains(&cheap));
    assert_eq!(
        profile
            .access_keys
            .iter()
            .map(|key| key.label.as_str())
            .collect::<Vec<_>>(),
        ["main", "cheap"]
    );
    let toggle = profile
        .harnesses
        .iter()
        .find(|row| row.harness == HarnessKind::ClaudeCode)
        .expect("toggle");
    assert_eq!(toggle.access_key.as_deref(), Some("k1"));
    assert!(toggle.preview.iter().all(|line| {
        line.value
            .as_deref()
            .is_none_or(|value| !value.contains(&cheap))
    }));

    // An unknown key is refused.
    assert!(
        service
            .set_harness_override(&id, HarnessKind::Codex, true, Some("k9".into()))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_single_key_profile_names_no_key_in_its_credential() {
    let (_dir, service, id) = service().await;
    service
        .set_harness_override(&id, HarnessKind::ClaudeCode, true, None)
        .await
        .expect("toggle");
    let applied = service
        .override_for(HarnessKind::ClaudeCode, MODEL)
        .expect("override");
    assert_eq!(applied.credential_label(), "CLIProxyAPI: local");
    assert_eq!(
        service.credential_label(HarnessKind::ClaudeCode).as_deref(),
        Some("CLIProxyAPI: local")
    );
}

/// A proxy that lists models to anyone and refuses every management key but
/// `key`.
async fn refusing_proxy(key: &str) -> wiremock::MockServer {
    use wiremock::matchers::{header, method, path, path_regex};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let server = MockServer::start().await;
    Mock::given(method("HEAD"))
        .and(path("/healthz"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    Mock::given(path_regex("^/v(0|8)/management/"))
        .and(header("authorization", format!("Bearer {key}").as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"files": []})))
        .mount(&server)
        .await;
    Mock::given(path_regex("^/v(0|8)/management/"))
        .respond_with(ResponseTemplate::new(401))
        .with_priority(10)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [{"id": MODEL, "object": "model"}]
        })))
        .mount(&server)
        .await;
    server
}

async fn management_tries(server: &wiremock::MockServer) -> usize {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|request| request.url.path().contains("/management/"))
        .count()
}

#[tokio::test]
async fn a_refused_management_key_is_not_tried_again_until_something_changes() {
    let right = ["right", "-management-", "key"].concat();
    let server = refusing_proxy(&right).await;
    let (_dir, service, id) = service().await;
    let patch = |values: serde_json::Value| {
        serde_json::from_value::<rein_protocol::ProxyProfilePatch>(values).expect("patch")
    };
    service
        .update_profile(&id, patch(serde_json::json!({ "base_url": server.uri() })))
        .await
        .expect("update");

    let report = service.test(&id).await.expect("probe");
    assert!(
        report
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "management_key_rejected")
    );
    assert_eq!(management_tries(&server).await, 1);

    // What reads in the background says so without asking the proxy again,
    // and the models are still read.
    let limits = service.limits(&id).await.expect("limits");
    assert!(!limits.available);
    let source = service.account_limits(&id).await.expect("accounts");
    assert_eq!(
        source.state,
        rein_protocol::AccountLimitSourceState::ManagementKeyRejected
    );
    let now = chrono::Utc::now();
    assert!(service.performance(&id, now, now, 1).await.is_err());
    let catalog = service.models(&id, None).await.expect("models");
    assert_eq!(catalog.models.len(), 1);
    assert_eq!(management_tries(&server).await, 1);

    // A new key is used at once.
    service
        .update_profile(&id, patch(serde_json::json!({ "management_key": right })))
        .await
        .expect("update");
    assert!(service.limits(&id).await.expect("limits").available);
}
