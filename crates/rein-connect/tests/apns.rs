//! APNs sender tests against a mock server (ADR-052).
//!
//! The signing key is generated at runtime and never committed. The endpoint
//! is configuration, so every test exercises the real ES256 signing, caching
//! and retry code without Apple.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use p256::ecdsa::SigningKey;
use p256::pkcs8::{EncodePrivateKey, LineEnding};

use rein_connect::apns::{ApnsClient, ApnsHeaders};
use rein_connect::config::Config;
use rein_connect::push::PushMessage;
use rein_connect::push::PushPlatform;
use rein_connect::push::SendError;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

fn key_pem() -> String {
    let key = SigningKey::random(&mut rand_core::OsRng);
    key.to_pkcs8_pem(LineEnding::LF)
        .expect("encode PKCS#8 PEM")
        .to_string()
}

fn client(server: &MockServer, configured: bool) -> ApnsClient {
    let key = if configured { Some(key_pem()) } else { None };
    let config = Config {
        public_base_url: "http://localhost:8787".to_string(),
        database_url: "postgres://localhost/rein".to_string(),
        kek: rein_connect::crypto::random_b64(32),
        signing_key: Some(rein_connect::crypto::random_b64(32)),
        allow_insecure: true,
        apns_key: key,
        apns_key_id: configured.then(|| "KEYID12345".to_string()),
        apns_team_id: configured.then(|| "TEAM123456".to_string()),
        apns_url: server.uri(),
        apns_topic: "dev.spwnd.rein".to_string(),
        ..Config::default()
    };
    ApnsClient::new(&config, reqwest::Client::new())
}

fn message() -> PushMessage<'static> {
    PushMessage {
        token: "apns-device-token",
        platform: PushPlatform::Ios,
        package_name: None,
        data: std::collections::BTreeMap::from([
            ("rein_alert".to_string(), "agent".to_string()),
            ("state".to_string(), "completed".to_string()),
            ("thread_id".to_string(), "th_one".to_string()),
            ("title".to_string(), "Fix the thing".to_string()),
            ("body".to_string(), "rein · Finished".to_string()),
            ("count".to_string(), "1".to_string()),
        ]),
    }
}

#[tokio::test]
async fn an_alert_is_sent_as_an_apns_alert_with_a_cached_provider_token() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/3/device/apns-device-token"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let client = client(&server, true);
    assert!(client.configured());
    let message = message();

    client
        .send(message.token, &message.apns_payload())
        .await
        .expect("first send");
    client
        .send(message.token, &message.apns_payload())
        .await
        .expect("second send");

    let requests = server.received_requests().await.expect("requests");
    assert_eq!(requests.len(), 2);
    let first = &requests[0];
    assert_eq!(
        first
            .headers
            .get("apns-topic")
            .and_then(|value| value.to_str().ok()),
        Some("dev.spwnd.rein")
    );
    assert_eq!(
        first
            .headers
            .get("apns-push-type")
            .and_then(|value| value.to_str().ok()),
        Some("alert")
    );
    assert_eq!(
        first
            .headers
            .get("apns-priority")
            .and_then(|value| value.to_str().ok()),
        Some("10")
    );
    let authorization = first
        .headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .expect("authorization");
    assert!(authorization.starts_with("bearer "));
    assert_eq!(
        authorization.split('.').count(),
        3,
        "the provider token must be a JWT"
    );

    let body: serde_json::Value = serde_json::from_slice(&first.body).expect("json");
    assert_eq!(body["aps"]["alert"]["title"], "Fix the thing");
    assert_eq!(body["aps"]["alert"]["body"], "rein · Finished");
    assert_eq!(body["aps"]["mutable-content"], 1);
    assert_eq!(body["thread_id"], "th_one");

    // Both sends reuse one provider token: Apple's token was signed once.
    // ES256 is deterministic, so equal strings alone would also pass if the
    // client re-signed identical claims; the counter proves the cache hit.
    let tokens = requests
        .iter()
        .filter_map(|request| {
            request
                .headers
                .get("authorization")
                .and_then(|value| value.to_str().ok())
        })
        .collect::<Vec<_>>();
    assert_eq!(tokens[0], tokens[1], "the provider token was not cached");
    assert_eq!(
        client.signings(),
        1,
        "the second send signed a new provider token"
    );
}

#[tokio::test]
async fn a_gone_device_token_is_reported_for_deletion() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/3/device/gone"))
        .respond_with(ResponseTemplate::new(410).set_body_json(serde_json::json!({
            "reason": "Unregistered",
            "timestamp": 1_700_000_000_000_i64,
        })))
        .mount(&server)
        .await;
    let client = client(&server, true);
    let error = client
        .send("gone", &message().apns_payload())
        .await
        .expect_err("unregistered");
    assert_eq!(error, SendError::Unregistered);
}

#[tokio::test]
async fn a_bad_device_token_is_a_strike_not_a_deletion() {
    // A development build pointed at the production host answers these for
    // a token that is still valid elsewhere, so one answer only counts
    // against the row (ADR-219).
    for reason in ["BadDeviceToken", "DeviceTokenNotForTopic"] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/3/device/mismatch"))
            .respond_with(ResponseTemplate::new(400).set_body_json(serde_json::json!({
                "reason": reason,
            })))
            .mount(&server)
            .await;
        let client = client(&server, true);
        let error = client
            .send("mismatch", &message().apns_payload())
            .await
            .expect_err("bad device token");
        assert!(
            matches!(error, SendError::BadToken(ref described) if described.contains(reason)),
            "{error:?}"
        );
    }
}

async fn device_sends(server: &MockServer, token: &str) -> usize {
    let wanted = format!("/3/device/{token}");
    server
        .received_requests()
        .await
        .expect("requests")
        .iter()
        .filter(|request| request.url.path() == wanted)
        .count()
}

#[tokio::test]
async fn a_429_is_handed_back_with_its_retry_after_and_sent_once() {
    // The alert service retries from its outbox, as late as Apple asks
    // (ADR-219).
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/3/device/busy"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("retry-after", "7")
                .set_body_json(serde_json::json!({"reason": "TooManyRequests"})),
        )
        .mount(&server)
        .await;
    let client = client(&server, true);
    let error = client
        .send("busy", &message().apns_payload())
        .await
        .expect_err("429");
    assert!(
        matches!(
            error,
            SendError::Retry { after: Some(after), .. } if after == Duration::from_secs(7)
        ),
        "{error:?}"
    );
    assert_eq!(device_sends(&server, "busy").await, 1);
}

#[tokio::test]
async fn a_send_that_timed_out_is_never_sent_again() {
    // Apple may have taken it, and it does not drop a second copy (ADR-219).
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/3/device/slow"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(3)))
        .mount(&server)
        .await;
    let client = client(&server, true).with_request_timeout(Duration::from_millis(300));
    let error = client
        .send("slow", &message().apns_payload())
        .await
        .expect_err("timed out");
    assert!(matches!(error, SendError::Failed(_)), "{error:?}");
    assert_eq!(
        device_sends(&server, "slow").await,
        1,
        "a timed-out send was retried"
    );
}

#[tokio::test]
async fn an_alert_carries_its_collapse_id_and_apns_id() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/3/device/collapse"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let client = client(&server, true);
    let id = uuid::Uuid::now_v7();
    client
        .send_alert(
            "collapse",
            None,
            &message().apns_payload(),
            &ApnsHeaders {
                collapse_id: Some("t0123456789abcdef".to_string()),
                apns_id: Some(id),
            },
        )
        .await
        .expect("sent");
    let requests = server.received_requests().await.expect("requests");
    assert_eq!(requests[0].headers["apns-collapse-id"], "t0123456789abcdef");
    assert_eq!(requests[0].headers["apns-id"], id.to_string().as_str());

    // Without them, neither header is sent.
    client
        .send("collapse", &message().apns_payload())
        .await
        .expect("sent");
    let requests = server.received_requests().await.expect("requests");
    assert!(requests[1].headers.get("apns-collapse-id").is_none());
    assert!(requests[1].headers.get("apns-id").is_none());
}

#[tokio::test]
async fn without_a_key_nothing_is_requested() {
    let server = MockServer::start().await;
    let client = client(&server, false);
    assert!(!client.configured());
    let error = client
        .send("apns-device-token", &message().apns_payload())
        .await
        .expect_err("iOS push is off");
    assert_eq!(error, SendError::Disabled);
    assert!(
        server
            .received_requests()
            .await
            .expect("requests")
            .is_empty()
    );
}

#[tokio::test]
async fn a_payload_over_apples_limit_is_refused_before_the_request() {
    let server = MockServer::start().await;
    let client = client(&server, true);
    let mut payload = message().apns_payload();
    payload["thread_id"] = "x".repeat(5000).into();
    let error = client
        .send("apns-device-token", &payload)
        .await
        .expect_err("too large");
    assert!(matches!(error, SendError::Failed(ref reason) if reason.contains("4096")));
    assert!(
        server
            .received_requests()
            .await
            .expect("requests")
            .is_empty()
    );
}

#[tokio::test]
async fn an_expired_provider_token_is_re_signed_once() {
    let server = MockServer::start().await;
    let expired = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&expired);
    Mock::given(method("POST"))
        .and(path("/3/device/renew"))
        .respond_with(move |_request: &Request| {
            if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                ResponseTemplate::new(403).set_body_json(serde_json::json!({
                    "reason": "ExpiredProviderToken",
                }))
            } else {
                ResponseTemplate::new(200)
            }
        })
        .mount(&server)
        .await;
    let client = client(&server, true);
    client
        .send("renew", &message().apns_payload())
        .await
        .expect("re-sign and retry");
    assert_eq!(expired.load(Ordering::SeqCst), 2);
    assert_eq!(
        client.signings(),
        2,
        "the expired provider token was not re-signed"
    );
}

#[tokio::test]
async fn one_relay_serves_the_h4rn_and_the_rein_iphone_app() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    // The relay's defaults: no REIN_CONNECT_APNS_TOPIC(S) set.
    let config = Config {
        public_base_url: "http://localhost:8787".to_string(),
        database_url: "postgres://localhost/rein".to_string(),
        kek: rein_connect::crypto::random_b64(32),
        signing_key: Some(rein_connect::crypto::random_b64(32)),
        allow_insecure: true,
        apns_key: Some(key_pem()),
        apns_key_id: Some("KEYID12345".to_string()),
        apns_team_id: Some("TEAM123456".to_string()),
        apns_url: server.uri(),
        ..Config::default()
    };
    let client = ApnsClient::new(&config, reqwest::Client::new());
    let payload = message().apns_payload();

    // A 2.0 phone registered its bundle id; a 1.x phone registered none.
    client
        .send_to_app("rein-phone", Some("dev.spwnd.rein"), &payload)
        .await
        .expect("rein phone");
    client
        .send_to_app("h4rn-phone", None, &payload)
        .await
        .expect("h4rn phone");
    // An app this relay does not serve is never sent.
    assert!(matches!(
        client
            .send_to_app("other-phone", Some("com.example.other"), &payload)
            .await,
        Err(SendError::Failed(_))
    ));

    let topics: Vec<(String, String)> = server
        .received_requests()
        .await
        .expect("requests")
        .iter()
        .map(|request| {
            (
                request.url.path().to_string(),
                request
                    .headers
                    .get("apns-topic")
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or_default()
                    .to_string(),
            )
        })
        .collect();
    assert_eq!(
        topics,
        vec![
            (
                "/3/device/rein-phone".to_string(),
                "dev.spwnd.rein".to_string()
            ),
            (
                "/3/device/h4rn-phone".to_string(),
                "dev.h4rn.app".to_string()
            ),
        ]
    );
}
