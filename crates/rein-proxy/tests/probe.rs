//! Probe outcomes against a mock CLIProxyAPI (ADR-015).
//!
//! Every capability is decided by what the endpoints answer, so these tests
//! drive each path: an upstream build without management routes, a fork with
//! headers and v8 routes, disabled management, an open (misconfigured) plane
//! and rejected keys.

use rein_proxy::{ProbeTarget, probe};
use serde_json::json;
use wiremock::matchers::{header, method, path, path_regex};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

/// Matches when the request does *not* carry `name`.
struct WithoutHeader(&'static str);

impl wiremock::Match for WithoutHeader {
    fn matches(&self, request: &Request) -> bool {
        !request.headers.contains_key(self.0)
    }
}

async fn probe_at(target: ProbeTarget) -> rein_protocol::ProxyTestReport {
    probe(&reqwest::Client::new(), &target).await
}

fn target(server: &MockServer) -> ProbeTarget {
    ProbeTarget::new(
        server.uri(),
        Some("mgmt-secret".into()),
        Some("sk-client".into()),
    )
}

fn openai_models() -> serde_json::Value {
    json!({"object": "list", "data": [
        {"id": "gpt-6.1-sol", "object": "model", "owned_by": "openai"}
    ]})
}

fn claude_models() -> serde_json::Value {
    json!({"data": [
        {"id": "claude-sonnet-5", "type": "model", "max_input_tokens": 200000}
    ]})
}

#[tokio::test]
async fn an_upstream_build_without_management_routes_is_usable() {
    let server = MockServer::start().await;
    Mock::given(method("HEAD"))
        .and(path("/healthz"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v0/management/debug"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(WithoutHeader("anthropic-version"))
        .respond_with(ResponseTemplate::new(200).set_body_json(openai_models()))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1beta/models"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;

    let report = probe_at(target(&server)).await;
    let caps = &report.capabilities;
    assert!(caps.reachable);
    assert_eq!(
        caps.management,
        rein_protocol::ProxyManagementAccess::Disabled
    );
    assert!(caps.openai_models);
    assert!(!caps.claude_models);
    assert!(!caps.gemini_models);
    assert!(!caps.v8_config);
    assert!(caps.version.is_none());
    assert!(
        report
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "management_disabled")
    );
}

#[tokio::test]
async fn a_fork_reports_headers_v8_routes_and_header_selected_shapes() {
    let server = MockServer::start().await;
    Mock::given(method("HEAD"))
        .and(path("/healthz"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v0/management/debug"))
        .and(header("authorization", "Bearer mgmt-secret"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-cpa-version", "private-6ae18171")
                .insert_header("x-cpa-commit", "6ae18171")
                .insert_header("x-cpa-support-plugin", "1"),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v0/management/debug"))
        .and(WithoutHeader("authorization"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    for route in [
        "/v0/management/usage-queue",
        "/v0/management/api-key-usage",
        "/v0/management/auth-files",
    ] {
        Mock::given(method("GET"))
            .and(path(route))
            .and(header("authorization", "Bearer mgmt-secret"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"files": []})))
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/v0/management/quota/providers"))
        .and(header("authorization", "Bearer mgmt-secret"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"providers": ["claude"]})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v8/management/config"))
        .and(header("authorization", "Bearer mgmt-secret"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("etag", "\"v1\"")
                .set_body_json(json!({})),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v8/management/performance"))
        .and(header("authorization", "Bearer mgmt-secret"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"rows": []})))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v8/management/credentials/verify"))
        .and(header("authorization", "Bearer mgmt-secret"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;

    // `/v1/models` returns the Claude shape only when `Anthropic-Version` is
    // present, and the OpenAI shape with fork enrichment otherwise.
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(header("anthropic-version", "2023-06-01"))
        .respond_with(ResponseTemplate::new(200).set_body_json(claude_models()))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(WithoutHeader("anthropic-version"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{
                "id": "deepseek-v4.1-flash",
                "max_output_length": 8192,
                "reasoning_parameters": {"effort": "high"}
            }]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1beta/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "models": [{"name": "models/gemini-3-pro"}]
        })))
        .mount(&server)
        .await;

    let report = probe_at(target(&server)).await;
    let caps = &report.capabilities;
    assert!(caps.reachable);
    assert_eq!(
        caps.management,
        rein_protocol::ProxyManagementAccess::Available
    );
    assert_eq!(caps.version.as_deref(), Some("private-6ae18171"));
    assert_eq!(caps.commit.as_deref(), Some("6ae18171"));
    assert!(caps.plugin_support);
    assert!(caps.usage_queue);
    assert!(!caps.legacy_usage);
    assert!(caps.api_key_usage);
    assert!(caps.v8_config);
    assert_eq!(caps.v8_etag.as_deref(), Some("\"v1\""));
    assert!(caps.performance);
    assert!(!caps.credentials_verify);
    assert!(caps.cooldowns);
    assert!(caps.quota_providers);
    assert!(caps.openai_models);
    assert!(caps.claude_models);
    assert!(caps.gemini_models);
    assert!(caps.fork_model_enrichment);
}

#[tokio::test]
async fn a_missing_management_key_is_a_warning_not_a_failure() {
    let server = MockServer::start().await;
    Mock::given(method("HEAD"))
        .and(path("/healthz"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v0/management/debug"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(openai_models()))
        .mount(&server)
        .await;

    let mut target = target(&server);
    target.management_key = None;
    let report = probe_at(target).await;
    assert_eq!(
        report.capabilities.management,
        rein_protocol::ProxyManagementAccess::NeedsKey
    );
    assert!(
        report
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "management_key_missing")
    );
}

#[tokio::test]
async fn an_open_management_plane_is_reported_as_a_misconfiguration() {
    let server = MockServer::start().await;
    Mock::given(method("HEAD"))
        .and(path("/healthz"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v0/management/debug"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(openai_models()))
        .mount(&server)
        .await;

    let report = probe_at(target(&server)).await;
    assert_eq!(
        report.capabilities.management,
        rein_protocol::ProxyManagementAccess::Open
    );
    assert!(
        report
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "management_open")
    );
}

#[tokio::test]
async fn a_rejected_management_key_is_an_error_with_a_hint() {
    let server = MockServer::start().await;
    Mock::given(method("HEAD"))
        .and(path("/healthz"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v0/management/debug"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v0/management/usage-queue"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(openai_models()))
        .mount(&server)
        .await;

    let report = probe_at(target(&server)).await;
    let diagnostic = report
        .diagnostics
        .iter()
        .find(|diagnostic| diagnostic.code == "management_key_rejected")
        .expect("rejected diagnostic");
    assert_eq!(diagnostic.level, rein_protocol::ProxyDiagnosticLevel::Error);
    assert!(
        diagnostic
            .hint
            .as_deref()
            .is_some_and(|hint| hint.contains("remote-management"))
    );
    assert_eq!(
        report.capabilities.management,
        rein_protocol::ProxyManagementAccess::NeedsKey
    );
}

#[tokio::test]
async fn a_rejected_client_key_does_not_echo_the_key() {
    let server = MockServer::start().await;
    Mock::given(method("HEAD"))
        .and(path("/healthz"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v0/management/debug"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(401).set_body_string("nope"))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1beta/models"))
        .respond_with(ResponseTemplate::new(401).set_body_string("nope"))
        .mount(&server)
        .await;

    let report = probe_at(target(&server)).await;
    assert!(
        report
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "client_key_rejected")
    );
    let serialized = serde_json::to_string(&report).expect("serialize");
    assert!(!serialized.contains("sk-client"));
    assert!(!serialized.contains("mgmt-secret"));
}

#[tokio::test]
async fn a_proxy_that_is_not_running_is_named_as_such() {
    // Port 9 is the discard protocol: nothing listens for HTTP there.
    let target = ProbeTarget::new("http://127.0.0.1:9", None, None);
    let report = probe_at(target).await;
    assert!(!report.capabilities.reachable);
    assert_eq!(
        report
            .diagnostics
            .first()
            .map(|diagnostic| diagnostic.code.as_str()),
        Some("connection_refused")
    );
}

#[tokio::test]
async fn every_access_key_is_probed_and_a_rejected_one_is_named() {
    let good = ["good", "-client-", "key"].concat();
    let bad = ["bad", "-client-", "key"].concat();
    let server = MockServer::start().await;
    Mock::given(method("HEAD"))
        .and(path("/healthz"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v0/management/debug"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(header("authorization", format!("Bearer {good}").as_str()))
        .and(WithoutHeader("anthropic-version"))
        .respond_with(ResponseTemplate::new(200).set_body_json(openai_models()))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(header("authorization", format!("Bearer {good}").as_str()))
        .and(header("anthropic-version", "2023-06-01"))
        .respond_with(ResponseTemplate::new(200).set_body_json(claude_models()))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(header("authorization", format!("Bearer {bad}").as_str()))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1beta/models"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;

    // The rejected key comes first: a later key still counts.
    let target = ProbeTarget::new(server.uri(), None, None).with_access_keys(vec![
        rein_proxy::ProbeKey {
            label: Some("cheap".into()),
            secret: Some(bad.clone()),
            unreadable: false,
        },
        rein_proxy::ProbeKey {
            label: Some("main".into()),
            secret: Some(good.clone()),
            unreadable: false,
        },
    ]);
    assert!(!format!("{target:?}").contains(&good));
    let report = probe_at(target).await;
    assert!(report.capabilities.openai_models);
    assert!(report.capabilities.claude_models);
    let rejected: Vec<_> = report
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.code == "client_key_rejected")
        .collect();
    assert_eq!(rejected.len(), 1, "{:?}", report.diagnostics);
    assert!(rejected[0].message.contains("“cheap”"));
    let rendered = serde_json::to_string(&report).expect("json");
    assert!(!rendered.contains(&good));
    assert!(!rendered.contains(&bad));
}

/// A healthy proxy whose model routes list nothing, with management open to
/// `mgmt-secret` and a config of `config`.
async fn empty_proxy(config: serde_json::Value) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("HEAD"))
        .and(path("/healthz"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v0/management/debug"))
        .and(WithoutHeader("authorization"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v0/management/debug"))
        .and(header("authorization", "Bearer mgmt-secret"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v0/management/config"))
        .and(header("authorization", "Bearer mgmt-secret"))
        .respond_with(ResponseTemplate::new(200).set_body_json(config))
        .mount(&server)
        .await;
    for route in ["/v1/models", "/v1beta/models"] {
        Mock::given(method("GET"))
            .and(path(route))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"data": [], "models": []})),
            )
            .mount(&server)
            .await;
    }
    server
}

fn labelled(server: &MockServer, secret: &str) -> ProbeTarget {
    ProbeTarget::new(server.uri(), Some("mgmt-secret".into()), None).with_access_keys(vec![
        rein_proxy::ProbeKey {
            label: Some("cheap".into()),
            secret: Some(secret.into()),
            unreadable: false,
        },
    ])
}

#[tokio::test]
async fn an_empty_list_blames_the_key_only_when_its_allowlist_restricts_it() {
    let restricted = ["restricted", "-client-", "key"].concat();
    let server = empty_proxy(json!({
        "client-keys": [{"name": "cheap", "key": restricted, "models": ["nothing-*"]}]
    }))
    .await;
    let report = probe_at(labelled(&server, &restricted)).await;
    let diagnostic = report
        .diagnostics
        .iter()
        .find(|diagnostic| diagnostic.code == "client_key_no_models")
        .expect("diagnostic");
    assert!(
        diagnostic.message.contains("client-keys"),
        "{}",
        diagnostic.message
    );
    assert!(
        !serde_json::to_string(&report)
            .expect("json")
            .contains(&restricted)
    );

    // The same empty proxy without an allowlist for this key: a neutral
    // message that does not blame the key.
    let open = ["open", "-client-", "key"].concat();
    let server = empty_proxy(json!({})).await;
    let report = probe_at(labelled(&server, &open)).await;
    let diagnostic = report
        .diagnostics
        .iter()
        .find(|diagnostic| diagnostic.code == "client_key_no_models")
        .expect("diagnostic");
    assert_eq!(
        diagnostic.message,
        "the proxy lists no models for the access key “cheap”"
    );
}

#[tokio::test]
async fn a_key_without_a_readable_secret_is_reported_not_probed() {
    let good = ["good", "-client-", "key"].concat();
    let server = MockServer::start().await;
    Mock::given(method("HEAD"))
        .and(path("/healthz"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v0/management/debug"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(header("authorization", format!("Bearer {good}").as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(openai_models()))
        .mount(&server)
        .await;
    // Anything without that key would be rejected.
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    let target = ProbeTarget::new(server.uri(), None, None).with_access_keys(vec![
        rein_proxy::ProbeKey {
            label: Some("locked".into()),
            secret: None,
            unreadable: true,
        },
        rein_proxy::ProbeKey {
            label: Some("gone".into()),
            secret: None,
            unreadable: false,
        },
        rein_proxy::ProbeKey {
            label: Some("main".into()),
            secret: Some(good.clone()),
            unreadable: false,
        },
    ]);
    let report = probe_at(target).await;
    let codes: Vec<(&str, &str)> = report
        .diagnostics
        .iter()
        .map(|diagnostic| (diagnostic.code.as_str(), diagnostic.message.as_str()))
        .collect();
    assert!(codes.contains(&(
        "client_key_unreadable",
        "the secret for key “locked” could not be read on this host"
    )));
    assert!(codes.contains(&(
        "client_key_missing",
        "no secret is stored for key “gone” on this host"
    )));
    assert!(
        !codes.iter().any(|(code, _)| *code == "client_key_rejected"),
        "{codes:?}"
    );
    assert!(
        report.capabilities.openai_models,
        "the readable key was probed"
    );
    // No keyless request reached the proxy.
    let keyless = server
        .received_requests()
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|request| request.url.path().starts_with("/v1"))
        .filter(|request| !request.headers.contains_key("authorization"))
        .count();
    assert_eq!(keyless, 0);
}

/// A healthy proxy without management whose `/v1/models` answers `status`
/// for the given keys and the model list for any other.
async fn models_failing_for(failing: &[(&str, u16)]) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("HEAD"))
        .and(path("/healthz"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v0/management/debug"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    for (key, status) in failing {
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .and(header("authorization", format!("Bearer {key}").as_str()))
            .respond_with(ResponseTemplate::new(*status))
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(openai_models()))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1beta/models"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    server
}

fn three_keys(server: &MockServer, secrets: &[String; 3]) -> ProbeTarget {
    let keys = ["main", "cheap", "spare"]
        .into_iter()
        .zip(secrets)
        .map(|(label, secret)| rein_proxy::ProbeKey {
            label: Some(label.into()),
            secret: Some(secret.clone()),
            unreadable: false,
        })
        .collect();
    ProbeTarget::new(server.uri(), None, None).with_access_keys(keys)
}

#[tokio::test]
async fn a_route_failure_every_key_sees_is_reported_once() {
    let secrets = ["one", "two", "three"].map(|name| [name, "-client-", "key"].concat());
    let server =
        models_failing_for(&[(&secrets[0], 404), (&secrets[1], 404), (&secrets[2], 404)]).await;
    let report = probe_at(three_keys(&server, &secrets)).await;
    let absent: Vec<_> = report
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.code == "client_route_absent")
        .collect();
    assert_eq!(absent.len(), 1, "{:?}", report.diagnostics);
    assert_eq!(absent[0].message, "client model list returned 404");

    // Only one key fails, and not for an auth reason: that key is named.
    let server = models_failing_for(&[(&secrets[1], 502)]).await;
    let report = probe_at(three_keys(&server, &secrets)).await;
    let failed: Vec<_> = report
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.code == "client_route_status")
        .collect();
    assert_eq!(failed.len(), 1, "{:?}", report.diagnostics);
    assert!(
        failed[0].message.contains("“cheap”"),
        "{}",
        failed[0].message
    );
    assert!(report.capabilities.openai_models);
}

/// CLIProxyAPI's own rule: five refused management requests, a request without
/// a key included, lock the address out; one with the right key clears them.
struct Lockout {
    key: &'static str,
    refused: std::sync::atomic::AtomicUsize,
}

impl wiremock::Respond for Lockout {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        use std::sync::atomic::Ordering::SeqCst;
        let error = |status: u16, text: &str| {
            ResponseTemplate::new(status).set_body_json(json!({ "error": text }))
        };
        if self.refused.load(SeqCst) >= 5 {
            return error(
                403,
                "IP banned due to too many failed attempts. Try again in 29m10s",
            );
        }
        let sent = request
            .headers
            .get("authorization")
            .and_then(|value| value.to_str().ok());
        if sent == Some(format!("Bearer {}", self.key).as_str()) {
            self.refused.store(0, SeqCst);
            return ResponseTemplate::new(200).set_body_json(json!({}));
        }
        self.refused.fetch_add(1, SeqCst);
        error(401, "invalid management key")
    }
}

/// A healthy proxy whose management API locks an address out.
async fn guarded_proxy(key: &'static str) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("HEAD"))
        .and(path("/healthz"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    Mock::given(path_regex("^/v(0|8)/management/"))
        .respond_with(Lockout {
            key,
            refused: std::sync::atomic::AtomicUsize::new(0),
        })
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(openai_models()))
        .mount(&server)
        .await;
    server
}

async fn management_requests(server: &MockServer) -> Vec<Request> {
    let mut requests = server.received_requests().await.unwrap_or_default();
    requests.retain(|request| request.url.path().contains("/management/"));
    requests
}

fn codes(report: &rein_protocol::ProxyTestReport) -> Vec<&str> {
    report
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.code.as_str())
        .collect()
}

#[tokio::test]
async fn a_wrong_management_key_costs_one_try() {
    let server = guarded_proxy("another-secret").await;
    let report = probe_at(target(&server)).await;
    assert!(codes(&report).contains(&"management_key_rejected"));
    assert_eq!(management_requests(&server).await.len(), 1);
    // The client API is still probed.
    assert!(report.capabilities.openai_models);
}

#[tokio::test]
async fn a_right_management_key_never_uses_up_the_tries() {
    let server = guarded_proxy("mgmt-secret").await;
    for _ in 0..8 {
        let report = probe_at(target(&server)).await;
        assert_eq!(
            report.capabilities.management,
            rein_protocol::ProxyManagementAccess::Available,
            "{:?}",
            report.diagnostics
        );
        assert!(report.capabilities.usage_queue);
    }
}

#[tokio::test]
async fn a_lockout_is_named_with_the_time_left() {
    let server = guarded_proxy("another-secret").await;
    for _ in 0..5 {
        probe_at(target(&server)).await;
    }
    let report = probe_at(target(&server)).await;
    let diagnostic = report
        .diagnostics
        .iter()
        .find(|diagnostic| diagnostic.code == "management_locked_out")
        .expect("locked out");
    assert!(
        diagnostic.message.contains("29m10s"),
        "{}",
        diagnostic.message
    );
    assert!(!codes(&report).contains(&"management_key_rejected"));
}

#[tokio::test]
async fn a_probe_takes_no_usage_records() {
    let server = guarded_proxy("mgmt-secret").await;
    probe_at(target(&server)).await;
    let queue: Vec<_> = management_requests(&server)
        .await
        .into_iter()
        .filter(|request| request.url.path().ends_with("/usage-queue"))
        .map(|request| request.url.query().map(str::to_owned))
        .collect();
    assert_eq!(queue, [Some("count=0".to_owned())]);
}

#[tokio::test]
async fn a_queue_that_refuses_a_count_of_zero_is_still_a_queue() {
    let server = MockServer::start().await;
    Mock::given(method("HEAD"))
        .and(path("/healthz"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v0/management/debug"))
        .and(header("authorization", "Bearer mgmt-secret"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v0/management/usage-queue"))
        .respond_with(ResponseTemplate::new(400))
        .mount(&server)
        .await;
    let report = probe_at(target(&server)).await;
    assert!(report.capabilities.usage_queue);
    assert!(!report.capabilities.legacy_usage);
}

#[tokio::test]
async fn a_management_api_kept_to_its_own_machine_is_not_a_wrong_key() {
    let server = MockServer::start().await;
    Mock::given(method("HEAD"))
        .and(path("/healthz"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v0/management/debug"))
        .respond_with(
            ResponseTemplate::new(403)
                .set_body_json(json!({"error": "remote management disabled"})),
        )
        .mount(&server)
        .await;
    let report = probe_at(target(&server)).await;
    assert!(codes(&report).contains(&"management_local_only"));
    assert!(!codes(&report).contains(&"management_key_rejected"));
    assert_eq!(
        report.capabilities.management,
        rein_protocol::ProxyManagementAccess::Disabled
    );
}

#[tokio::test]
async fn another_service_at_the_address_is_not_called_unhealthy() {
    // Everything answers 404: a web server, not CLIProxyAPI.
    let server = MockServer::start().await;
    let report = probe_at(target(&server)).await;
    assert_eq!(codes(&report), ["not_a_proxy"]);
    assert!(!report.capabilities.reachable);
}

#[tokio::test]
async fn a_slow_proxy_is_asked_everything_at_once() {
    let delay = std::time::Duration::from_millis(400);
    let server = MockServer::start().await;
    Mock::given(path_regex("^/"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(openai_models())
                .set_delay(delay),
        )
        .mount(&server)
        .await;
    let secrets = ["one", "two", "three"].map(|name| [name, "-client-", "key"].concat());
    let mut target = three_keys(&server, &secrets);
    target.management_key = Some("mgmt-secret".into());
    let started = std::time::Instant::now();
    let report = probe_at(target).await;
    let took = started.elapsed();
    let requests = server.received_requests().await.unwrap_or_default().len() as u32;
    assert!(report.capabilities.openai_models);
    assert!(requests >= 18, "{requests} requests");
    // One after another they would take `requests` delays; at once, five.
    assert!(
        took < delay * requests / 2,
        "{took:?} for {requests} requests"
    );
}
