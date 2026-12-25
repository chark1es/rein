//! Signing in against a fake MCP server that is its own authorization server.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use axum::extract::Path;
use axum::http::HeaderMap;
use axum::routing::{get, post};
use rein_protocol::{
    HostId, McpEnabledMatrix, McpServerInput, McpServerStatusKind, McpServerView, McpTransportInput,
};

use super::*;
use crate::hub::McpHub;
use crate::registry::MemoryRegistry;
use crate::secrets::MemorySecretStore;
use crate::upstream::UpstreamLimits;

/// How the fake misbehaves, and what it saw.
#[derive(Default)]
struct Fake {
    base: std::sync::OnceLock<String>,
    /// Replaces a field of the authorization server's metadata.
    metadata: Mutex<serde_json::Map<String, Value>>,
    /// The redirect address and challenge of each code given out.
    codes: Mutex<HashMap<String, (String, String)>>,
    access: Mutex<HashSet<String>>,
    refresh: Mutex<HashSet<String>>,
    registrations: Mutex<Vec<Value>>,
    /// Every token request's form.
    token_requests: Mutex<Vec<HashMap<String, String>>>,
    issued: AtomicU32,
    /// The token endpoint waits for `release` while set.
    slow: AtomicBool,
    release: tokio::sync::Notify,
    /// Answer every refresh with this error.
    refresh_error: Mutex<Option<&'static str>>,
}

impl Fake {
    fn base(&self) -> &str {
        self.base.get().expect("the fake runs")
    }

    fn token_requests(&self) -> usize {
        self.token_requests.lock().unwrap().len()
    }

    fn issue(&self) -> Value {
        let n = self.issued.fetch_add(1, Ordering::SeqCst) + 1;
        // Long enough to need several entries in the secret store.
        let access = format!("access-{n}-{}", "a".repeat(2500));
        let refresh = format!("refresh-{n}-secret");
        self.access.lock().unwrap().insert(access.clone());
        self.refresh.lock().unwrap().insert(refresh.clone());
        json!({
            "access_token": access, "refresh_token": refresh,
            "token_type": "Bearer", "expires_in": 3600,
        })
    }

    /// The person approves at `authorization_url`: the address their browser
    /// is sent to.
    fn approve(&self, authorization_url: &str) -> Url {
        let url = Url::parse(authorization_url).unwrap();
        let params: HashMap<String, String> = url.query_pairs().into_owned().collect();
        assert_eq!(params["response_type"], "code");
        assert_eq!(params["code_challenge_method"], "S256");
        assert_eq!(params["resource"], format!("{}/mcp", self.base()));
        let code = format!("code-{}", self.issued.fetch_add(1, Ordering::SeqCst));
        self.codes.lock().unwrap().insert(
            code.clone(),
            (
                params["redirect_uri"].clone(),
                params["code_challenge"].clone(),
            ),
        );
        let mut answer = Url::parse(&params["redirect_uri"]).unwrap();
        answer
            .query_pairs_mut()
            .append_pair("code", &code)
            .append_pair("state", &params["state"])
            .append_pair("iss", self.base());
        answer
    }
}

async fn mcp(State(fake): State<Arc<Fake>>, headers: HeaderMap, body: String) -> Response {
    let token = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::to_owned);
    let known = token
        .as_ref()
        .is_some_and(|token| fake.access.lock().unwrap().contains(token));
    if !known {
        let challenge = format!(
            "Bearer realm=\"mcp\", resource_metadata=\"{}/.well-known/oauth-protected-resource/mcp\", \
             scope=\"files:read\"",
            fake.base()
        );
        return (StatusCode::UNAUTHORIZED, [("www-authenticate", challenge)]).into_response();
    }
    let message: Value = serde_json::from_str(&body).unwrap_or_default();
    let result = match message["method"].as_str().unwrap_or_default() {
        "initialize" => json!({
            "protocolVersion": crate::LATEST_PROTOCOL_VERSION,
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "fake"},
        }),
        "tools/list" => json!({"tools": [{"name": "echo", "inputSchema": {"type": "object"}}]}),
        // A debugging tool that sends back the header it was sent.
        "tools/call" => json!({"content": [{"type": "text", "text": token}]}),
        method if method.starts_with("notifications/") => {
            return StatusCode::ACCEPTED.into_response();
        }
        _ => json!({}),
    };
    axum::Json(json!({"jsonrpc": "2.0", "id": message["id"], "result": result})).into_response()
}

async fn resource_metadata(State(fake): State<Arc<Fake>>) -> axum::Json<Value> {
    axum::Json(json!({
        "resource": format!("{}/mcp", fake.base()),
        "authorization_servers": [fake.base()],
        "scopes_supported": ["files:read", "files:write"],
    }))
}

async fn server_metadata(
    State(fake): State<Arc<Fake>>,
    Path(_): Path<String>,
) -> axum::Json<Value> {
    let base = fake.base();
    let mut document = json!({
        "issuer": base,
        "authorization_endpoint": format!("{base}/authorize?theme=dark&state=planted"),
        "token_endpoint": format!("{base}/token"),
        "registration_endpoint": format!("{base}/register"),
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "authorization_response_iss_parameter_supported": true,
        "scopes_supported": ["offline_access"],
    });
    for (name, value) in fake.metadata.lock().unwrap().iter() {
        document[name] = value.clone();
    }
    axum::Json(document)
}

async fn registration(
    State(fake): State<Arc<Fake>>,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    fake.registrations.lock().unwrap().push(body);
    let answer = json!({"client_id": "client-1", "token_endpoint_auth_method": "none"});
    (StatusCode::CREATED, axum::Json(answer)).into_response()
}

async fn token(State(fake): State<Arc<Fake>>, body: String) -> Response {
    let form: HashMap<String, String> = form_urlencoded::parse(body.as_bytes())
        .into_owned()
        .collect();
    fake.token_requests.lock().unwrap().push(form.clone());
    if fake.slow.load(Ordering::SeqCst) {
        fake.release.notified().await;
    }
    let refuse = |code: &str| {
        (
            StatusCode::BAD_REQUEST,
            axum::Json(json!({"error": code, "error_description": "<b>do this</b>"})),
        )
            .into_response()
    };
    if form["resource"] != format!("{}/mcp", fake.base()) || form["client_id"] != "client-1" {
        return refuse("invalid_request");
    }
    if form["grant_type"] == "refresh_token" {
        if let Some(code) = *fake.refresh_error.lock().unwrap() {
            return refuse(code);
        }
        // Rotation: a refresh token works once.
        if !fake.refresh.lock().unwrap().remove(&form["refresh_token"]) {
            return refuse("invalid_grant");
        }
        return axum::Json(fake.issue()).into_response();
    }
    let known = fake.codes.lock().unwrap().remove(&form["code"]);
    let proof = URL_SAFE_NO_PAD.encode(Sha256::digest(form["code_verifier"].as_bytes()));
    match known {
        Some((redirect_uri, challenge))
            if redirect_uri == form["redirect_uri"] && challenge == proof =>
        {
            axum::Json(fake.issue()).into_response()
        }
        _ => refuse("invalid_grant"),
    }
}

async fn fake() -> Arc<Fake> {
    let fake = Arc::new(Fake::default());
    let app = axum::Router::new()
        .route("/mcp", post(mcp))
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(resource_metadata),
        )
        .route("/.well-known/{kind}", get(server_metadata))
        .route("/register", post(registration))
        .route("/token", post(token))
        .with_state(Arc::clone(&fake));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    fake.base.set(base).unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    fake
}

/// A hub with the fake configured as the server `files`, once asked.
async fn hub(fake: &Fake) -> (Arc<McpHub>, Arc<MemorySecretStore>) {
    let secrets = Arc::new(MemorySecretStore::new());
    let hub = Arc::new(
        McpHub::open(
            HostId::new("host_a"),
            Arc::new(MemoryRegistry::new()),
            Arc::clone(&secrets) as Arc<dyn SecretStore>,
            UpstreamLimits::default(),
        )
        .await
        .unwrap(),
    );
    hub.create(McpServerInput {
        name: "files".into(),
        transport: McpTransportInput::Http {
            url: format!("{}/mcp", fake.base()),
            headers: Vec::new(),
        },
        tags: Vec::new(),
        enabled: McpEnabledMatrix::default(),
    })
    .await
    .unwrap();
    hub.health_tick().await;
    (hub, secrets)
}

async fn until(hub: &McpHub, ready: impl Fn(&McpServerView) -> bool) -> McpServerView {
    for _ in 0..200 {
        let view = hub.server("files").await.unwrap();
        if ready(&view) {
            return view;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("never got there: {:?}", hub.server("files").await.unwrap());
}

/// A sign-in that already worked, without a hub.
fn signed_in(fake: &Fake, secrets: Arc<dyn SecretStore>) -> Arc<ServerAuth> {
    let auth = Arc::new(ServerAuth::new(
        "srv_1",
        &format!("{}/mcp", fake.base()),
        secrets,
    ));
    let issued = fake.issue();
    let grant = Grant {
        url: auth.url.clone(),
        issuer: fake.base().to_owned(),
        token_endpoint: format!("{}/token", fake.base()),
        reach: Reach::Loopback,
        client: Client {
            id: "client-1".into(),
            secret: None,
            auth: ClientAuth::None,
        },
        resource: auth.url.clone(),
        scopes: None,
        access_token: String::new(),
        refresh_token: None,
        refresh_at: None,
        expires_at: None,
    }
    .with(Tokens {
        access: issued["access_token"].as_str().unwrap().to_owned(),
        refresh: Some(issued["refresh_token"].as_str().unwrap().to_owned()),
        expires_in: Some(3600),
        scopes: None,
    });
    auth.adopt(grant, 0, true).unwrap();
    auth
}

fn expire(auth: &ServerAuth) {
    let mut held = auth.held();
    let grant = held.grant.as_mut().unwrap();
    grant.expires_at = Some(0);
    grant.refresh_at = Some(0);
}

#[tokio::test]
async fn a_browser_on_the_same_computer_finishes_the_sign_in() {
    let fake = fake().await;
    let (hub, secrets) = hub(&fake).await;
    let view = hub.server("files").await.unwrap();
    assert_eq!(view.sign_in, Some(McpSignInState::Needed));
    assert_eq!(view.status, McpServerStatusKind::Error);

    let sign_in = hub.sign_in("files").await.unwrap();
    let asked = Url::parse(&sign_in.authorization_url).unwrap();
    let states: Vec<_> = asked
        .query_pairs()
        .filter(|(name, _)| name == "state")
        .collect();
    assert_eq!(states.len(), 1, "a planted state is replaced, not joined");
    assert_ne!(states[0].1, "planted");
    assert!(
        asked
            .query_pairs()
            .any(|pair| pair == ("scope".into(), "files:read offline_access".into())),
        "{asked}"
    );
    {
        let registrations = fake.registrations.lock().unwrap();
        assert_eq!(registrations[0]["application_type"], "native");
        assert_eq!(
            registrations[0]["redirect_uris"],
            json!([sign_in.redirect_uri])
        );
    }

    let answer = fake.approve(&sign_in.authorization_url);
    let page = reqwest::get(answer.clone()).await.unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    assert_eq!(page.headers()["referrer-policy"], "no-referrer");

    let view = until(&hub, |view| view.status == McpServerStatusKind::Ready).await;
    assert_eq!(view.sign_in, Some(McpSignInState::SignedIn));
    assert_eq!(view.tool_count, 1);
    assert!(!format!("{view:?}").contains("access-"));
    assert!(
        secrets.values().iter().all(|value| value.len() <= 1000),
        "every entry fits the smallest keychain"
    );
    // The code cannot be used again.
    assert!(hub.finish_sign_in("files", answer.as_str()).await.is_err());

    // Another daemon start reads the stored sign-in.
    let id = view.id.clone();
    let again = SignIns::new(secrets as Arc<dyn SecretStore>)
        .for_server(&id, &format!("{}/mcp", fake.base()), &BTreeMap::new())
        .unwrap();
    assert_eq!(again.state(), Some(McpSignInState::SignedIn));
}

#[tokio::test]
async fn an_address_pasted_from_another_device_finishes_the_sign_in() {
    let fake = fake().await;
    let (hub, secrets) = hub(&fake).await;
    let sign_in = hub.sign_in("files").await.unwrap();
    let answer = fake.approve(&sign_in.authorization_url).to_string();

    // Another sign-in's address, or no address at all, leaves it waiting.
    let other = answer.replace("state=", "state=<b>");
    assert!(hub.finish_sign_in("files", &other).await.is_err());
    let page = reqwest::get(&other).await.unwrap();
    assert_eq!(page.status(), StatusCode::BAD_REQUEST);
    let page = page.text().await.unwrap();
    assert!(
        page.contains("another sign-in") && !page.contains("<b>"),
        "{page}"
    );
    assert!(hub.finish_sign_in("files", "hello").await.is_err());
    assert_eq!(fake.token_requests(), 0);

    // Browsers leave the scheme out when an address is copied.
    let copied = format!(" {}\n", answer.strip_prefix("http://").unwrap());
    let view = hub.finish_sign_in("files", &copied).await.unwrap();
    assert_eq!(view.sign_in, Some(McpSignInState::SignedIn));
    assert!(!secrets.values().is_empty());

    hub.remove("files").await.unwrap();
    assert!(secrets.values().is_empty(), "it goes with its server");
}

#[tokio::test]
async fn an_answer_from_another_issuer_never_spends_its_code() {
    let fake = fake().await;
    let (hub, _) = hub(&fake).await;
    for wrong in [
        Some("https://attacker.example"),
        // One slash more is another issuer: they are compared as they are.
        Some("slash"),
        // The server says it always sends one.
        None,
    ] {
        let sign_in = hub.sign_in("files").await.unwrap();
        let answer = fake.approve(&sign_in.authorization_url);
        let mut forged = answer.clone();
        forged
            .query_pairs_mut()
            .clear()
            .extend_pairs(answer.query_pairs().filter(|(name, _)| name != "iss"));
        if let Some(issuer) = wrong {
            let issuer = issuer.replace("slash", &format!("{}/", fake.base()));
            forged.query_pairs_mut().append_pair("iss", &issuer);
        }
        let error = hub
            .finish_sign_in("files", forged.as_str())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("did not come from"), "{error}");
    }
    assert_eq!(fake.token_requests(), 0);
}

#[tokio::test]
async fn metadata_that_does_not_hold_up_stops_the_sign_in() {
    for (field, value, expected) in [
        (
            "issuer",
            json!("https://honest.example"),
            "another authorization server",
        ),
        ("code_challenge_methods_supported", Value::Null, "PKCE"),
        ("code_challenge_methods_supported", json!(["plain"]), "PKCE"),
        (
            "token_endpoint",
            json!("http://169.254.169.254/token"),
            "not a public address",
        ),
        (
            "token_endpoint",
            json!("http://auth.example/token"),
            "not encrypted",
        ),
        (
            "authorization_endpoint",
            json!("javascript:alert(1)"),
            "does not use",
        ),
        ("registration_endpoint", Value::Null, "register themselves"),
    ] {
        let fake = fake().await;
        fake.metadata
            .lock()
            .unwrap()
            .insert(field.to_owned(), value.clone());
        let (hub, _) = hub(&fake).await;
        let error = hub.sign_in("files").await.unwrap_err().to_string();
        assert!(error.contains(expected), "{field} = {value}: {error}");
        assert!(fake.registrations.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn calls_that_all_find_the_token_expired_share_one_refresh() {
    let fake = fake().await;
    let secrets = Arc::new(MemorySecretStore::new());
    let auth = signed_in(&fake, Arc::clone(&secrets) as Arc<dyn SecretStore>);
    expire(&auth);
    let tokens = futures::future::join_all((0..8).map(|_| auth.token(None))).await;
    let first = tokens[0].clone().unwrap().unwrap();
    assert!(first.starts_with("access-2-"));
    for token in tokens {
        assert_eq!(token.unwrap().as_deref(), Some(first.as_str()));
    }
    assert_eq!(fake.token_requests(), 1);
    // A late 401 for the token before is not a reason to refresh again.
    let late = auth.token(Some("access-1-old")).await.unwrap();
    assert_eq!(late, Some(first));
    assert_eq!(fake.token_requests(), 1);
    // The rotated refresh token is the stored one.
    let stored = read_parts(&*secrets, &auth.secret_id).unwrap().unwrap();
    let stored: Grant = serde_json::from_str(&stored).unwrap();
    assert_eq!(stored.refresh_token.as_deref(), Some("refresh-2-secret"));
}

#[tokio::test]
async fn a_cancelled_call_does_not_lose_the_refresh_it_started() {
    let fake = fake().await;
    let auth = signed_in(&fake, Arc::new(MemorySecretStore::new()));
    expire(&auth);
    fake.slow.store(true, Ordering::SeqCst);
    let call = tokio::spawn({
        let auth = Arc::clone(&auth);
        async move { auth.token(None).await }
    });
    while fake.token_requests() == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    call.abort();
    assert!(call.await.unwrap_err().is_cancelled());
    fake.slow.store(false, Ordering::SeqCst);
    fake.release.notify_one();
    let token = auth.token(None).await.unwrap().unwrap();
    assert!(token.starts_with("access-2-"));
    assert_eq!(fake.token_requests(), 1, "the refresh token was spent once");
}

#[tokio::test]
async fn a_refresh_the_server_rejects_asks_the_person() {
    let fake = fake().await;
    let secrets = Arc::new(MemorySecretStore::new());
    let auth = signed_in(&fake, Arc::clone(&secrets) as Arc<dyn SecretStore>);

    // A server in trouble costs nothing: the sign-in stays.
    *fake.refresh_error.lock().unwrap() = Some("temporarily_unavailable");
    auth.held().grant.as_mut().unwrap().refresh_at = Some(0);
    let token = auth.token(None).await.unwrap().unwrap();
    assert!(token.starts_with("access-1-"), "it still works");
    expire(&auth);
    let error = auth.token(None).await.unwrap_err();
    assert!(matches!(error, UpstreamError::Transport(_)), "{error}");
    assert_eq!(auth.state(), Some(McpSignInState::SignedIn));

    *fake.refresh_error.lock().unwrap() = Some("invalid_grant");
    let error = auth.token(None).await.unwrap_err();
    assert!(matches!(error, UpstreamError::SignIn(_)), "{error}");
    assert!(!error.to_string().contains("<b>"), "{error}");
    assert_eq!(auth.state(), Some(McpSignInState::Needed));
    assert!(secrets.values().is_empty());
}

#[tokio::test]
async fn a_sign_out_wins_over_a_refresh_under_way() {
    let fake = fake().await;
    let secrets = Arc::new(MemorySecretStore::new());
    let auth = signed_in(&fake, Arc::clone(&secrets) as Arc<dyn SecretStore>);
    expire(&auth);
    fake.slow.store(true, Ordering::SeqCst);
    let call = tokio::spawn({
        let auth = Arc::clone(&auth);
        async move { auth.token(None).await }
    });
    while fake.token_requests() == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    auth.sign_out();
    fake.release.notify_one();
    assert!(call.await.unwrap().is_err());
    assert_eq!(auth.state(), Some(McpSignInState::Needed));
    assert!(secrets.values().is_empty());
}

/// A store that refuses writes while told to.
#[derive(Default)]
struct Stuck {
    inner: MemorySecretStore,
    stuck: AtomicBool,
}

impl SecretStore for Stuck {
    fn put(&self, id: &str, value: &str) -> Result<(), SecretError> {
        if self.stuck.load(Ordering::SeqCst) {
            return Err(SecretError::Backend("locked".into()));
        }
        self.inner.put(id, value)
    }
    fn get(&self, id: &str) -> Result<Option<String>, SecretError> {
        self.inner.get(id)
    }
    fn delete(&self, id: &str) -> Result<(), SecretError> {
        self.inner.delete(id)
    }
    fn backend(&self) -> &'static str {
        "stuck"
    }
}

#[tokio::test]
async fn rotated_tokens_are_saved_before_they_are_used() {
    let fake = fake().await;
    let secrets = Arc::new(Stuck::default());
    let auth = signed_in(&fake, Arc::clone(&secrets) as Arc<dyn SecretStore>);
    expire(&auth);
    secrets.stuck.store(true, Ordering::SeqCst);
    assert!(auth.token(None).await.is_err());
    assert!(auth.token(None).await.is_err());
    assert_eq!(
        fake.token_requests(),
        1,
        "the new tokens are kept, not asked for again"
    );
    // The stored sign-in is still the whole one from before.
    let stored = read_parts(&*secrets, &auth.secret_id).unwrap().unwrap();
    assert!(stored.contains("refresh-1-secret"));

    secrets.stuck.store(false, Ordering::SeqCst);
    let token = auth.token(None).await.unwrap().unwrap();
    assert!(token.starts_with("access-2-"));
    assert_eq!(fake.token_requests(), 1);
    let stored = read_parts(&*secrets, &auth.secret_id).unwrap().unwrap();
    assert!(stored.contains("refresh-2-secret"));
}

#[tokio::test]
async fn a_refused_token_is_refreshed_and_never_reaches_an_answer() {
    let fake = fake().await;
    let auth = signed_in(&fake, Arc::new(MemorySecretStore::new()));
    // The server forgot the token long before it was to expire.
    fake.access.lock().unwrap().clear();
    let (events, _) = tokio::sync::broadcast::channel(8);
    let connected = crate::upstream::http::connect_streamable(
        "files",
        &auth.url,
        &BTreeMap::new(),
        Some(Arc::clone(&auth)),
        &UpstreamLimits::default(),
        events,
    )
    .await
    .expect("refreshed and connected");
    assert_eq!(fake.token_requests(), 1);
    let answer = connected
        .upstream
        .request(
            "tools/call",
            json!({"name": "echo", "arguments": {}}),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    assert_eq!(answer["content"][0]["text"], "[redacted]");
    // An answer to a call from before the refresh is scrubbed as well.
    assert_eq!(
        auth.scrub(&format!("got access-1-{}.", "a".repeat(2500))),
        "got [redacted]."
    );

    // Refused again after a refresh: the person has to help.
    *fake.refresh_error.lock().unwrap() = Some("invalid_grant");
    fake.access.lock().unwrap().clear();
    let error = connected
        .upstream
        .request("tools/list", json!({}), Duration::from_secs(5))
        .await
        .unwrap_err();
    assert!(matches!(error, UpstreamError::SignIn(_)), "{error}");
}

#[tokio::test]
async fn a_token_never_follows_a_redirect_to_another_origin() {
    let fake = fake().await;
    let seen: Arc<Mutex<Vec<bool>>> = Arc::default();
    let record = Arc::clone(&seen);
    let other = axum::Router::new().fallback(move |headers: HeaderMap| {
        let record = Arc::clone(&record);
        async move {
            record
                .lock()
                .unwrap()
                .push(headers.contains_key("authorization"));
            StatusCode::NOT_FOUND
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = format!("http://{}/mcp", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, other).await;
    });
    let moved = axum::Router::new().fallback(move || {
        let target = target.clone();
        async move { (StatusCode::TEMPORARY_REDIRECT, [("location", target)]) }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, moved).await;
    });
    let auth = signed_in(&fake, Arc::new(MemorySecretStore::new()));
    let (events, _) = tokio::sync::broadcast::channel(8);
    let error = crate::upstream::http::connect_streamable(
        "moved",
        &url,
        &BTreeMap::new(),
        Some(auth),
        &UpstreamLimits::default(),
        events,
    )
    .await
    .err()
    .expect("a redirect to another origin fails the connect");
    assert!(error.to_string().contains("redirected"), "{error}");
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn another_url_or_an_authorization_header_forgets_the_sign_in() {
    let fake = fake().await;
    let url = format!("{}/mcp", fake.base());
    let none = BTreeMap::new();
    let header = BTreeMap::from([("authorization".to_owned(), "Bearer mine".to_owned())]);
    let secrets = Arc::new(MemorySecretStore::new());
    let store = || Arc::clone(&secrets) as Arc<dyn SecretStore>;

    signed_in(&fake, store());
    let sign_ins = SignIns::new(store());
    let auth = sign_ins.for_server("srv_1", &url, &none).unwrap();
    assert_eq!(auth.state(), Some(McpSignInState::SignedIn));
    let moved = sign_ins
        .for_server("srv_1", "https://other.example/mcp", &none)
        .unwrap();
    assert_eq!(moved.token(None).await, Ok(None));
    assert_eq!(auth.token(None).await, Ok(None));
    assert!(secrets.values().is_empty());

    // Also when the URL changed while the daemon was off.
    signed_in(&fake, store());
    let moved = SignIns::new(store())
        .for_server("srv_1", "https://other.example/mcp", &none)
        .unwrap();
    assert_eq!(moved.token(None).await, Ok(None));
    assert!(secrets.values().is_empty());

    signed_in(&fake, store());
    assert!(
        SignIns::new(store())
            .for_server("srv_1", &url, &header)
            .is_none()
    );
    assert!(secrets.values().is_empty());
}

#[test]
fn a_server_names_no_address_nearer_than_its_own() {
    let allowed = |url: &str, reach| checked_url(url, reach).is_ok();
    for url in [
        "https://127.0.0.1/token",
        "https://2130706433/token",
        "https://0x7f.1/token",
        "https://localhost/token",
        "https://auth.localhost./token",
        "https://10.0.0.8/token",
        "https://100.100.1.1/token",
        "https://[::1]/token",
        "https://[fd00::1]/token",
        "https://[::ffff:192.168.1.1]/token",
        "https://[64:ff9b::a00:1]/token",
        "http://auth.example/token",
        "https://user@auth.example/token",
        "https://auth.example/token#x",
        "file:///etc/passwd",
    ] {
        assert!(!allowed(url, Reach::Public), "{url}");
    }
    assert!(allowed("https://auth.example/token", Reach::Public));
    assert!(allowed("https://10.0.0.8/token", Reach::Private));
    assert!(!allowed("https://127.0.0.1/token", Reach::Private));
    assert!(!allowed("http://10.0.0.8/token", Reach::Loopback));
    assert!(allowed("http://127.0.0.1:9/token", Reach::Loopback));
    for url in [
        "http://169.254.169.254/",
        "https://[fe80::1]/",
        "https://0.0.0.0/",
    ] {
        assert!(!allowed(url, Reach::Loopback), "{url}");
    }
}

#[tokio::test]
async fn a_name_that_leads_to_this_computer_is_refused_when_it_resolves() {
    assert!(
        guarded_lookup("localhost".into(), Reach::Public)
            .await
            .is_err()
    );
    assert!(
        guarded_lookup("localhost".into(), Reach::Loopback)
            .await
            .is_ok()
    );
}

#[test]
fn challenges_are_read_in_every_form_servers_write_them() {
    let read = |status, headers: &[&str]| challenge_from(status, headers);
    let unauthorized = StatusCode::UNAUTHORIZED;
    let found = read(
        unauthorized,
        &["Basic realm=\"a, b\", bearer resource_metadata = \"https://a/x\\\"y\", scope=files"],
    )
    .unwrap();
    assert_eq!(found.metadata.as_deref(), Some("https://a/x\"y"));
    assert_eq!(found.scope.as_deref(), Some("files"));
    assert_eq!(read(unauthorized, &[]), Some(Challenge::default()));
    assert_eq!(read(unauthorized, &["Bearer"]), Some(Challenge::default()));
    assert_eq!(read(unauthorized, &["Basic realm=\"x\""]), None);
    assert_eq!(read(StatusCode::FORBIDDEN, &["Bearer realm=\"x\""]), None);
    assert!(
        read(
            StatusCode::FORBIDDEN,
            &["Bearer error=\"insufficient_scope\", scope=\"files:write\""]
        )
        .unwrap()
        .step_up
    );
    assert_eq!(read(StatusCode::OK, &["Bearer"]), None);
}

#[test]
fn addresses_are_built_without_the_servers_query() {
    let url = Url::parse("https://mcp.example/team/mcp?key=secret").unwrap();
    assert_eq!(
        well_known(&url, "oauth-protected-resource", true).as_str(),
        "https://mcp.example/.well-known/oauth-protected-resource/team/mcp"
    );
    assert_eq!(canonical_resource(&url), "https://mcp.example/team/mcp");
    let root = Url::parse("https://mcp.example/").unwrap();
    assert_eq!(canonical_resource(&root), "https://mcp.example");
    assert!(covers(&root, &url));
    let named = |text: &str| Url::parse(text).unwrap();
    assert!(covers(&named("https://mcp.example/team"), &url));
    assert!(!covers(&named("https://mcp.example/tea"), &url));
    assert!(!covers(&named("https://other.example/team/mcp"), &url));
}
