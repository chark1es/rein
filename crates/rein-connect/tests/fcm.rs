//! FCM HTTP v1 sender tests against a mock server (ADR-051).
//!
//! The service-account key is generated at runtime and never committed. The
//! token endpoint and FCM endpoint are the configurable URLs, so every test
//! exercises the real signing, caching and retry code without Google.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rein_connect::config::Config;
use rein_connect::push::{FcmClient, PushMessage, PushPlatform, SendError};
use rsa::RsaPrivateKey;
use rsa::pkcs8::{EncodePrivateKey, LineEnding};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

fn service_account(server: &MockServer, project: &str) -> String {
    let key = RsaPrivateKey::new(&mut rand_core::OsRng, 2048).expect("generate RSA key");
    let pem = key.to_pkcs8_pem(LineEnding::LF).expect("encode PKCS#8 PEM");
    serde_json::json!({
        "project_id": project,
        "client_email": format!("relay@{project}.iam.gserviceaccount.example"),
        "private_key": pem.as_str(),
        "token_uri": format!("{}/token", server.uri()),
    })
    .to_string()
}

fn client(server: &MockServer, account: Option<String>, project: &str) -> FcmClient {
    let config = Config {
        public_base_url: "http://localhost:8787".to_string(),
        database_url: "postgres://localhost/rein".to_string(),
        kek: rein_connect::crypto::random_b64(32),
        signing_key: Some(rein_connect::crypto::random_b64(32)),
        allow_insecure: true,
        fcm_service_account: account.map(|_| service_account(server, project)),
        fcm_token_url: format!("{}/token", server.uri()),
        fcm_url: server.uri(),
        ..Config::default()
    };
    FcmClient::new(&config, reqwest::Client::new())
}

fn data() -> BTreeMap<String, String> {
    BTreeMap::from([
        ("rein_alert".to_string(), "agent".to_string()),
        ("state".to_string(), "completed".to_string()),
        ("thread_id".to_string(), "th_one".to_string()),
        ("title".to_string(), "Fix the thing".to_string()),
        ("body".to_string(), "rein · Finished".to_string()),
        ("count".to_string(), "1".to_string()),
    ])
}

async fn token_mock(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "test-access-token",
            "expires_in": 3600,
        })))
        .mount(server)
        .await;
}

#[tokio::test]
async fn a_correct_message_shape_is_sent_with_a_cached_token() {
    let server = MockServer::start().await;
    token_mock(&server).await;
    Mock::given(method("POST"))
        .and(path("/v1/projects/demo/messages:send"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"name": "x"})))
        .mount(&server)
        .await;
    let client = client(&server, Some(String::new()), "demo");
    assert!(client.configured());
    let message = PushMessage {
        token: "device-token-one",
        platform: PushPlatform::Android,
        package_name: Some("dev.spwnd.rein"),
        data: data(),
    };
    client.send(&message).await.expect("first send");
    client.send(&message).await.expect("second send");

    let requests: Vec<Request> = server
        .received_requests()
        .await
        .expect("requests")
        .into_iter()
        .filter(|request| request.url.path().ends_with("messages:send"))
        .collect();
    assert_eq!(requests.len(), 2);
    let body: serde_json::Value = serde_json::from_slice(&requests[0].body).expect("json");
    assert_eq!(body["message"]["token"], "device-token-one");
    assert_eq!(body["message"]["data"]["state"], "completed");
    assert_eq!(
        body["message"]["android"]["restricted_package_name"],
        "dev.spwnd.rein"
    );
    assert_eq!(body["message"]["android"]["priority"], "HIGH");

    // One token request for both sends: the token is cached.
    let tokens = server
        .received_requests()
        .await
        .expect("all requests")
        .into_iter()
        .filter(|request| request.url.path() == "/token")
        .count();
    assert_eq!(tokens, 1);
}

#[tokio::test]
async fn unregistered_tokens_are_reported_for_deletion() {
    let server = MockServer::start().await;
    token_mock(&server).await;
    Mock::given(method("POST"))
        .and(path("/v1/projects/demo/messages:send"))
        .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
            "error": {
                "status": "NOT_FOUND",
                "details": [{
                    "@type": "type.googleapis.com/google.firebase.fcm.v1.FcmError",
                    "errorCode": "UNREGISTERED"
                }]
            }
        })))
        .mount(&server)
        .await;
    let client = client(&server, Some(String::new()), "demo");
    let error = client
        .send(&PushMessage {
            token: "gone",
            platform: PushPlatform::Android,
            package_name: None,
            data: data(),
        })
        .await
        .expect_err("unregistered");
    assert_eq!(error, SendError::Unregistered);
}

fn android() -> PushMessage<'static> {
    PushMessage {
        token: "device-token",
        platform: PushPlatform::Android,
        package_name: None,
        data: data(),
    }
}

async fn message_sends(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .expect("requests")
        .into_iter()
        .filter(|request| request.url.path().ends_with("messages:send"))
        .count()
}

#[tokio::test]
async fn a_429_is_handed_back_with_its_retry_after_and_sent_once() {
    // The alert service retries from its outbox, minutes apart if FCM asks;
    // retrying here a few hundred milliseconds later only spent the quota
    // (ADR-219).
    let server = MockServer::start().await;
    token_mock(&server).await;
    Mock::given(method("POST"))
        .and(path("/v1/projects/demo/messages:send"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("retry-after", "42")
                .set_body_string("quota"),
        )
        .mount(&server)
        .await;
    let client = client(&server, Some(String::new()), "demo");
    let error = client.send(&android()).await.expect_err("429");
    assert!(
        matches!(
            error,
            SendError::Retry { after: Some(after), .. } if after == std::time::Duration::from_secs(42)
        ),
        "{error:?}"
    );
    assert_eq!(message_sends(&server).await, 1);
}

#[tokio::test]
async fn a_5xx_is_worth_another_try_later() {
    let server = MockServer::start().await;
    token_mock(&server).await;
    Mock::given(method("POST"))
        .and(path("/v1/projects/demo/messages:send"))
        .respond_with(ResponseTemplate::new(503).set_body_string("unavailable"))
        .mount(&server)
        .await;
    let client = client(&server, Some(String::new()), "demo");
    let error = client.send(&android()).await.expect_err("503");
    assert!(
        matches!(error, SendError::Retry { after: None, .. }),
        "{error:?}"
    );
    assert_eq!(message_sends(&server).await, 1);
}

#[tokio::test]
async fn a_send_that_timed_out_is_never_sent_again() {
    // FCM may have taken a request whose answer never came back, and it does
    // not drop a second copy: sending it again could show the alert twice.
    let server = MockServer::start().await;
    token_mock(&server).await;
    Mock::given(method("POST"))
        .and(path("/v1/projects/demo/messages:send"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"name": "x"}))
                .set_delay(std::time::Duration::from_secs(3)),
        )
        .mount(&server)
        .await;
    let client = client(&server, Some(String::new()), "demo")
        .with_request_timeout(std::time::Duration::from_millis(300));
    let error = client.send(&android()).await.expect_err("timed out");
    assert!(matches!(error, SendError::Failed(_)), "{error:?}");
    assert_eq!(
        message_sends(&server).await,
        1,
        "a timed-out send was retried"
    );
}

#[tokio::test]
async fn a_connection_that_never_opened_is_worth_another_try() {
    // Nothing reached FCM, so trying again cannot duplicate the alert.
    let config = Config {
        public_base_url: "http://localhost:8787".to_string(),
        database_url: "postgres://localhost/rein".to_string(),
        kek: rein_connect::crypto::random_b64(32),
        signing_key: Some(rein_connect::crypto::random_b64(32)),
        allow_insecure: true,
        fcm_service_account: Some(service_account(&MockServer::start().await, "demo")),
        fcm_token_url: "http://127.0.0.1:1/token".to_string(),
        fcm_url: "http://127.0.0.1:1".to_string(),
        ..Config::default()
    };
    let client = FcmClient::new(
        &config,
        reqwest::Client::builder().no_proxy().build().unwrap(),
    );
    let error = client.send(&android()).await.expect_err("nothing listens");
    assert!(matches!(error, SendError::Retry { .. }), "{error:?}");
}

#[tokio::test]
async fn a_token_from_another_firebase_project_is_a_strike() {
    let server = MockServer::start().await;
    token_mock(&server).await;
    Mock::given(method("POST"))
        .and(path("/v1/projects/demo/messages:send"))
        .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
            "error": {
                "code": 403,
                "status": "PERMISSION_DENIED",
                "details": [{"errorCode": "SENDER_ID_MISMATCH"}],
            }
        })))
        .mount(&server)
        .await;
    let client = client(&server, Some(String::new()), "demo");
    let error = client.send(&android()).await.expect_err("mismatch");
    assert!(matches!(error, SendError::BadToken(_)), "{error:?}");
}

#[tokio::test]
async fn without_a_service_account_nothing_is_requested() {
    let server = MockServer::start().await;
    let client = client(&server, None, "demo");
    assert!(!client.configured());
    let error = client
        .send(&PushMessage {
            token: "device-token",
            platform: PushPlatform::Android,
            package_name: None,
            data: data(),
        })
        .await
        .expect_err("push is off");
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
async fn an_expired_token_is_refreshed() {
    let server = MockServer::start().await;
    let tokens = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&tokens);
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(move |_request: &Request| {
            let number = counter.fetch_add(1, Ordering::SeqCst) + 1;
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": format!("test-access-token-{number}"),
                "expires_in": 30,
            }))
        })
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/projects/demo/messages:send"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let client = client(&server, Some(String::new()), "demo");
    let message = PushMessage {
        token: "device-token",
        platform: PushPlatform::Android,
        package_name: None,
        data: data(),
    };
    client.send(&message).await.expect("first");
    // `expires_in: 30` is inside the sixty-second refresh margin, so the next
    // send asks for another token rather than using an almost-expired one.
    client.send(&message).await.expect("second");
    assert_eq!(tokens.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn concurrent_sends_exchange_the_oauth_token_once() {
    let server = MockServer::start().await;
    let tokens = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&tokens);
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(move |_request: &Request| {
            counter.fetch_add(1, Ordering::SeqCst);
            ResponseTemplate::new(200)
                .set_delay(std::time::Duration::from_millis(50))
                .set_body_json(serde_json::json!({
                    "access_token": "shared-access-token",
                    "expires_in": 3600,
                }))
        })
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/projects/demo/messages:send"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let client = Arc::new(client(&server, Some(String::new()), "demo"));
    let mut joins = Vec::new();
    for index in 0..8 {
        let client = Arc::clone(&client);
        joins.push(tokio::spawn(async move {
            let message = PushMessage {
                token: &format!("device-token-{index}"),
                platform: PushPlatform::Android,
                package_name: None,
                data: data(),
            };
            client.send(&message).await.expect("send");
        }));
    }
    for join in joins {
        join.await.expect("join");
    }
    assert_eq!(
        tokens.load(Ordering::SeqCst),
        1,
        "concurrent sends should share a single OAuth2 token exchange"
    );
}

#[tokio::test]
async fn sends_waiting_on_a_failed_token_exchange_share_its_failure() {
    let server = MockServer::start().await;
    let tokens = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&tokens);
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(move |_request: &Request| {
            counter.fetch_add(1, Ordering::SeqCst);
            ResponseTemplate::new(503).set_delay(std::time::Duration::from_millis(300))
        })
        .mount(&server)
        .await;
    let client = Arc::new(client(&server, Some(String::new()), "demo"));
    let started = std::time::Instant::now();
    let mut joins = Vec::new();
    for index in 0..8 {
        let client = Arc::clone(&client);
        joins.push(tokio::spawn(async move {
            let message = PushMessage {
                token: &format!("device-token-{index}"),
                platform: PushPlatform::Android,
                package_name: None,
                data: data(),
            };
            client.send(&message).await
        }));
    }
    for join in joins {
        // Google's token endpoint answered 503 before any alert left, so the
        // alert service may try again later (ADR-219).
        assert!(matches!(
            join.await.expect("join"),
            Err(SendError::Retry { .. })
        ));
    }
    // One exchange failed and every send waiting on it got that answer, so
    // the burst took one endpoint delay, not eight in a row.
    assert_eq!(tokens.load(Ordering::SeqCst), 1);
    assert!(started.elapsed() < std::time::Duration::from_millis(1_500));

    // A send that starts after the failure tries again.
    let message = PushMessage {
        token: "device-token-late",
        platform: PushPlatform::Android,
        package_name: None,
        data: data(),
    };
    assert!(client.send(&message).await.is_err());
    assert_eq!(tokens.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn concurrent_401s_share_one_failed_refresh() {
    let server = MockServer::start().await;
    let tokens = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&tokens);
    // The first exchange works; every refresh after it fails slowly.
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(move |_request: &Request| {
            if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "access_token": "soon-refused-token",
                    "expires_in": 3600,
                }))
            } else {
                ResponseTemplate::new(503).set_delay(std::time::Duration::from_millis(300))
            }
        })
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/projects/demo/messages:send"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    let client = Arc::new(client(&server, Some(String::new()), "demo"));
    let started = std::time::Instant::now();
    let mut joins = Vec::new();
    for index in 0..4 {
        let client = Arc::clone(&client);
        joins.push(tokio::spawn(async move {
            let message = PushMessage {
                token: &format!("device-token-{index}"),
                platform: PushPlatform::Android,
                package_name: None,
                data: data(),
            };
            client.send(&message).await
        }));
    }
    for join in joins {
        assert!(join.await.expect("join").is_err());
    }
    // One exchange for the first token, then the 401s share one failed
    // refresh instead of each running its own in turn.
    assert_eq!(tokens.load(Ordering::SeqCst), 2);
    assert!(started.elapsed() < std::time::Duration::from_millis(1_000));
}

/// A token endpoint that answers 200 with a body cut short the first time,
/// then a whole one.
async fn token_endpoint_cut_short_once() -> String {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let url = format!("http://{}/token", listener.local_addr().expect("address"));
    tokio::spawn(async move {
        for answer in 0..2 {
            let (mut socket, _) = listener.accept().await.expect("accept");
            // Read the whole request, so closing early is not a reset.
            let mut request = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let read = socket.read(&mut chunk).await.expect("read");
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..read]);
                let text = String::from_utf8_lossy(&request);
                if let Some(end) = text.find("\r\n\r\n") {
                    let length = text[..end]
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    if request.len() >= end + 4 + length {
                        break;
                    }
                }
            }
            let body = r#"{"access_token":"test-access-token","expires_in":3600}"#;
            let response = if answer == 0 {
                // Promises the whole body, sends half of it, and hangs up.
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{}",
                    body.len(),
                    &body[..body.len() / 2]
                )
            } else {
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                )
            };
            socket.write_all(response.as_bytes()).await.expect("write");
            let _ = socket.shutdown().await;
        }
    });
    url
}

#[tokio::test]
async fn a_token_response_cut_short_is_worth_another_try() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/projects/demo/messages:send"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"name": "x"})))
        .mount(&server)
        .await;
    let config = Config {
        public_base_url: "http://localhost:8787".to_string(),
        database_url: "postgres://localhost/rein".to_string(),
        kek: rein_connect::crypto::random_b64(32),
        signing_key: Some(rein_connect::crypto::random_b64(32)),
        allow_insecure: true,
        fcm_service_account: Some(service_account(&server, "demo")),
        fcm_token_url: token_endpoint_cut_short_once().await,
        fcm_url: server.uri(),
        ..Config::default()
    };
    let client = FcmClient::new(&config, reqwest::Client::new());

    // No alert left: the exchange failed while reading Google's answer.
    let first = client.send(&android()).await;
    assert!(
        matches!(first, Err(SendError::Retry { .. })),
        "a token answer cut short was a permanent failure: {first:?}"
    );
    assert_eq!(message_sends(&server).await, 0);
    // The next attempt exchanges again and delivers.
    assert_eq!(client.send(&android()).await, Ok(()));
    assert_eq!(message_sends(&server).await, 1);
}
