//! Signing this computer in to rein-connect for the desktop app (ADR-096).
//!
//! Signing in on the desktop registers only the app, a viewer. The computer
//! becomes reachable from other devices only once its daemon holds a session
//! of its own, which used to take `reind login` in a terminal. Instead, the
//! desktop asks its local daemon to start a device grant here, approves that
//! grant with its own signed-in session (`POST /v1/auth/device/approve`), and
//! the daemon's background poll saves the session exactly as `reind login`
//! does: same credentials file, same keys, same machine name default. The
//! relay connector then picks the session up.
//!
//! One sign-in runs at a time; a new start replaces the one in progress. A
//! computer already signed in is never silently moved to another relay or
//! account: that takes an explicit `replace`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use rein_protocol::{
    ConnectDeviceKind, ConnectSignInConflict, ConnectSignInOutcome, ProtoError, ProtoErrorCode,
    RelayLinkState, RelaySignIn, RelaySignInError, RelaySignInState,
};
use tokio::task::JoinHandle;

use super::connect::{ConnectClient, GrantFailure};
use super::relay::RelayDialer;

/// How long a start waits on rein-connect to check a stored session.
const SESSION_CHECK: std::time::Duration = std::time::Duration::from_secs(8);

/// What the desktop asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignInRequest {
    /// rein-connect base URL.
    pub connect_url: String,
    /// OIDC provider id.
    pub provider: String,
    /// Machine name; the host name when absent, as `reind login`.
    pub machine_name: Option<String>,
    /// The desktop's account, to tell "already signed in" from "signed in to
    /// another account".
    pub expected_user_id: Option<String>,
    /// Replace a session this computer already holds.
    pub replace: bool,
}

struct Job {
    id: u64,
    task: JoinHandle<()>,
}

/// The desktop-started sign-in of this computer.
pub struct ConnectSignIn {
    client: Arc<ConnectClient>,
    dialer: Arc<RelayDialer>,
    job: Mutex<Option<Job>>,
    progress: Mutex<Option<(u64, RelaySignIn)>>,
    next_id: AtomicU64,
}

impl std::fmt::Debug for ConnectSignIn {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ConnectSignIn")
            .field("progress", &self.progress())
            .finish_non_exhaustive()
    }
}

impl Drop for ConnectSignIn {
    fn drop(&mut self) {
        if let Some(job) = self
            .job
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            job.task.abort();
        }
    }
}

/// The base URL as the credentials file stores it, or `None` when it is not
/// an http(s) URL.
fn normalize_url(url: &str) -> Option<String> {
    let trimmed = url.trim().trim_end_matches('/');
    let parsed = url::Url::parse(trimmed).ok()?;
    let usable = matches!(parsed.scheme(), "http" | "https") && parsed.host_str().is_some();
    usable.then(|| trimmed.to_owned())
}

fn invalid(message: &str, hint: &str) -> ProtoError {
    ProtoError::new(ProtoErrorCode::InvalidRequest, message, hint)
}

impl ConnectSignIn {
    /// A service for `client`; `dialer` is told when a session is saved.
    pub fn new(client: Arc<ConnectClient>, dialer: Arc<RelayDialer>) -> Arc<Self> {
        Arc::new(Self {
            client,
            dialer,
            job: Mutex::new(None),
            progress: Mutex::new(None),
            next_id: AtomicU64::new(1),
        })
    }

    /// The sign-in in progress, or how the last one ended.
    pub fn progress(&self) -> Option<RelaySignIn> {
        self.progress
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .map(|(_, progress)| progress.clone())
    }

    fn set_progress(&self, id: u64, progress: RelaySignIn) -> bool {
        let mut current = self
            .progress
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Only the newest sign-in reports; one it replaced stays quiet.
        if self.next_id.load(Ordering::SeqCst) != id + 1 {
            return false;
        }
        *current = Some((id, progress));
        true
    }

    /// Whether `stored` is a session rein-connect refuses: one already
    /// refused in this run, one the relay link gave up on, or one that fails
    /// a quick check while the link is not up. A network failure is not a
    /// refusal; such a session still counts.
    async fn session_is_dead(&self, stored: &super::Credentials) -> bool {
        if self.client.is_refused() {
            return true;
        }
        let link = self.dialer.status();
        let link_session = self.dialer.session();
        match link.state {
            RelayLinkState::Connected => return false,
            RelayLinkState::SignedOut
                if link_session.is_none_or(|session| session == stored.identity()) =>
            {
                return true;
            }
            _ => {}
        }
        // The link is still connecting, or has not tried yet (a daemon that
        // just started): ask rein-connect once.
        match tokio::time::timeout(SESSION_CHECK, self.client.me()).await {
            Ok(Ok(_)) | Err(_) => false,
            Ok(Err(error)) => super::connect::refuses_session(&error) || self.client.is_refused(),
        }
    }

    /// Stops the sign-in in progress, if any. Its grant expires unused.
    pub fn cancel(&self) {
        let job = self
            .job
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(job) = job {
            job.task.abort();
            let mut progress = self
                .progress
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if progress.as_ref().is_some_and(|(id, _)| *id == job.id) {
                *progress = None;
            }
        }
    }

    /// Starts a sign-in, or says why none is needed.
    pub async fn start(
        self: &Arc<Self>,
        request: SignInRequest,
    ) -> Result<ConnectSignInOutcome, ProtoError> {
        let connect_url = normalize_url(&request.connect_url).ok_or_else(|| {
            invalid(
                "the rein-connect URL is not an http(s) URL",
                "Pass the rein-connect base URL, for example https://rein.example.com",
            )
        })?;
        let provider = request.provider.trim();
        if provider.is_empty() {
            return Err(invalid(
                "a sign-in provider is required",
                "Pass the provider id rein-connect lists",
            ));
        }
        let machine_name = request
            .machine_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(ToOwned::to_owned);

        self.client.reload_credentials();
        let stored = self.client.credentials();
        // A session rein-connect refused (this computer was removed under
        // Devices, or its refresh token is dead) counts as signed out, so the
        // desktop's automatic run signs it in again.
        let same_relay =
            |session: &super::Credentials| session.connect_url.trim_end_matches('/') == connect_url;
        let same_account = |session: &super::Credentials| match request.expected_user_id.as_deref()
        {
            Some(expected) => session.user_id.is_empty() || session.user_id == expected,
            None => true,
        };
        let (live, dead) = match stored {
            Some(stored) if !request.replace && self.session_is_dead(&stored).await => {
                tracing::info!(
                    "this computer's stored rein-connect session was refused; signing it in again"
                );
                (None, Some(stored))
            }
            stored => (stored, None),
        };
        let mut fresh_key = false;
        if let Some(current) = &live {
            let (same_relay, same_account) = (same_relay(current), same_account(current));
            if !request.replace {
                return Ok(if same_relay && same_account {
                    ConnectSignInOutcome::AlreadySignedIn
                } else {
                    ConnectSignInOutcome::SignedInElsewhere {
                        connect_url: current.connect_url.clone(),
                        conflict: if same_relay {
                            ConnectSignInConflict::DifferentAccount
                        } else {
                            ConnectSignInConflict::DifferentRelay
                        },
                    }
                });
            }
            // The old key belongs to the old account there, which would
            // refuse it under a new one.
            fresh_key = same_relay && !same_account;
        } else if let Some(dead) = &dead {
            // A refused session of this account keeps its key, so the
            // computer comes back as the same entry (a revoked key is
            // replaced on start, as for `reind login`). Another account's
            // key on this relay would be refused under this one.
            fresh_key = same_relay(dead) && !same_account(dead);
        } else if request.replace {
            // Signed out: a key left from another account on this relay would
            // be refused the same way. A new key costs nothing until the
            // grant is approved.
            fresh_key = true;
        }

        self.cancel();
        // A replacing sign-in registers a key held only here. It reaches the
        // disk with the approved session and never before, so a sign-in that
        // fails, expires or is cancelled leaves the old key and session as
        // they were (ADR-096).
        let candidate = if fresh_key {
            Some(self.client.candidate_proof_key().map_err(|error| {
                tracing::warn!(%error, "could not make a sign-in key for this computer");
                ProtoError::new(
                    ProtoErrorCode::Internal,
                    "could not make a sign-in key for this computer",
                    "Try again, or run `reind login` on this computer",
                )
            })?)
        } else {
            None
        };

        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let started = match &candidate {
            Some(key) => {
                self.client
                    .start_device_grant_with_key(
                        &connect_url,
                        provider,
                        machine_name.as_deref(),
                        key,
                    )
                    .await
            }
            None => {
                self.client
                    .start_device_grant(&connect_url, provider, machine_name.as_deref())
                    .await
            }
        };
        let (grant_id, summary) = started.map_err(|error| {
            tracing::warn!(%error, "could not start this computer's sign-in");
            let failed = RelaySignIn {
                state: RelaySignInState::Failed,
                connect_url: connect_url.clone(),
                expires_at: None,
                error: Some(RelaySignInError::Unreachable),
            };
            self.set_progress(id, failed);
            ProtoError::new(
                ProtoErrorCode::Internal,
                "rein-connect did not start the sign-in",
                "Check that rein-connect is reachable and try again",
            )
        })?;

        let expires_at = chrono::Utc::now() + chrono::Duration::seconds(summary.expires_in.max(1));
        self.set_progress(
            id,
            RelaySignIn {
                state: RelaySignInState::Waiting,
                connect_url: connect_url.clone(),
                expires_at: Some(expires_at),
                error: None,
            },
        );
        tracing::info!(%connect_url, "started signing this computer in to rein-connect");

        let service = Arc::clone(self);
        let task = {
            let grant_id = grant_id.clone();
            let summary = summary.clone();
            let connect_url = connect_url.clone();
            tokio::spawn(async move {
                let result = service
                    .client
                    .finish_device_grant(
                        &connect_url,
                        &grant_id,
                        &summary,
                        ConnectDeviceKind::Daemon,
                        candidate,
                    )
                    .await;
                let progress = match result {
                    Ok(outcome) => {
                        tracing::info!(
                            machine = %outcome.machine_id,
                            %connect_url,
                            "signed this computer in to rein-connect"
                        );
                        // Report first, then wake the connector: whoever sees
                        // the link move on sees `signed_in` with it.
                        service.set_progress(
                            id,
                            RelaySignIn {
                                state: RelaySignInState::SignedIn,
                                connect_url,
                                expires_at: None,
                                error: None,
                            },
                        );
                        service.dialer.session_saved();
                        return;
                    }
                    Err(error) => {
                        let reason = match error.downcast_ref::<GrantFailure>() {
                            Some(GrantFailure::Expired) => RelaySignInError::Expired,
                            Some(GrantFailure::Denied) => RelaySignInError::Denied,
                            Some(GrantFailure::Revoked) => RelaySignInError::Revoked,
                            None => RelaySignInError::Unreachable,
                        };
                        tracing::warn!(%error, ?reason, "this computer's sign-in ended");
                        RelaySignIn {
                            state: RelaySignInState::Failed,
                            connect_url,
                            expires_at: None,
                            error: Some(reason),
                        }
                    }
                };
                service.set_progress(id, progress);
            })
        };
        {
            let mut job = self
                .job
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match job.take() {
                // A start that began later already owns the slot.
                Some(newer) if newer.id > id => {
                    task.abort();
                    *job = Some(newer);
                }
                previous => {
                    if let Some(previous) = previous {
                        previous.task.abort();
                    }
                    *job = Some(Job { id, task });
                }
            }
        }

        Ok(ConnectSignInOutcome::Started {
            grant_id,
            user_code: summary.user_code,
            verification_uri: summary.verification_uri,
            verification_uri_complete: summary.verification_uri_complete,
            expires_in: summary.expires_in,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use rein_transport::keys::DeviceIdentity;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::remote::{Credentials, ProofKey};
    use rein_protocol::RelayLinkStatus;
    use rein_transport::keys::KeyStore as _;

    /// A random token-shaped string, made fresh for each use.
    fn token() -> String {
        DeviceIdentity::generate()
            .expect("identity")
            .public()
            .signing_public
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        dir: std::path::PathBuf,
        client: Arc<ConnectClient>,
        service: Arc<ConnectSignIn>,
    }

    const KEY_FILE: &str = "connect-proof.key";

    /// A client whose proof key is stored on disk, as the daemon's is.
    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().expect("tempdir");
        let identity = DeviceIdentity::generate().expect("identity");
        let proof_key = ProofKey::load(
            dir.path().join(KEY_FILE),
            &dir.path().join("transport-identity.key"),
        )
        .expect("proof key");
        let client = Arc::new(ConnectClient::new(dir.path(), identity, proof_key).expect("client"));
        let service = ConnectSignIn::new(Arc::clone(&client), Arc::new(RelayDialer::new()));
        Fixture {
            dir: dir.path().to_path_buf(),
            _dir: dir,
            client,
            service,
        }
    }

    fn request(connect_url: &str) -> SignInRequest {
        SignInRequest {
            connect_url: connect_url.to_owned(),
            provider: "orbit".to_owned(),
            machine_name: None,
            expected_user_id: Some("user-1".to_owned()),
            replace: false,
        }
    }

    fn signed_in(dir: &std::path::Path, connect_url: &str, user_id: &str) {
        Credentials {
            connect_url: connect_url.to_owned(),
            user_id: user_id.to_owned(),
            device_id: "device-old".to_owned(),
            machine_id: "machine-old".to_owned(),
            access_token: token(),
            refresh_token: token(),
            expires_at: chrono::Utc::now().timestamp() + 600,
            token_type: "Bearer".to_owned(),
        }
        .save(dir)
        .expect("save credentials");
    }

    /// The proof key stored on disk.
    fn stored_key(dir: &std::path::Path) -> [u8; 32] {
        rein_transport::keys::FileKeyStore::new(dir.join(KEY_FILE))
            .load()
            .expect("read the proof key")
            .expect("a stored proof key")
            .public()
            .signing_public
    }

    /// The proof keys the device starts registered, in order.
    async fn registered_keys(server: &MockServer) -> Vec<String> {
        server
            .received_requests()
            .await
            .unwrap_or_default()
            .iter()
            .filter(|request| request.url.path() == "/v1/auth/device/start")
            .map(|request| {
                let body: serde_json::Value = serde_json::from_slice(&request.body).expect("json");
                body["device"]["proof_public_key"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect()
    }

    fn encoded(key: [u8; 32]) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(key)
    }

    async fn mount_start(server: &MockServer, interval: i64) {
        Mock::given(method("POST"))
            .and(path("/v1/auth/device/start"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "grant_id": "grant-1",
                "user_code": "ABCD-1234",
                "verification_uri": "https://idp.test/device",
                "verification_uri_complete": "https://idp.test/device?user_code=ABCD-1234",
                "expires_in": 600,
                "interval": interval,
            })))
            .mount(server)
            .await;
    }

    fn approved() -> serde_json::Value {
        serde_json::json!({
            "status": "approved",
            "tokens": {
                "access_token": token(),
                "refresh_token": token(),
                "expires_in": 600,
                "token_type": "Bearer",
            },
            "user": {"id": "user-1", "email": null, "display_name": null, "avatar_url": null},
            "device": {
                "id": "device-new",
                "kind": "daemon",
                "name": "desk",
                "machine_id": "machine-new",
                "proof_public_key": "",
                "noise_static_public_key": null,
                "platform": "linux",
                "last_seen": null,
                "created_at": chrono::Utc::now(),
                "revoked_at": null,
            },
            "retry_after": null,
        })
    }

    async fn settled(service: &ConnectSignIn) -> RelaySignIn {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(progress) = service.progress()
                    && progress.state != RelaySignInState::Waiting
                {
                    return progress;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the sign-in settles")
    }

    #[tokio::test]
    async fn an_approved_grant_saves_the_session_like_reind_login() {
        let server = MockServer::start().await;
        mount_start(&server, 1).await;
        Mock::given(method("POST"))
            .and(path("/v1/auth/device/poll"))
            .respond_with(ResponseTemplate::new(200).set_body_json(approved()))
            .mount(&server)
            .await;
        let fixture = fixture();

        let outcome = fixture
            .service
            .start(request(&format!("{}/", server.uri())))
            .await
            .expect("start");
        let ConnectSignInOutcome::Started {
            grant_id,
            user_code,
            verification_uri_complete,
            ..
        } = outcome
        else {
            panic!("expected a started sign-in, got {outcome:?}");
        };
        assert_eq!(grant_id, "grant-1");
        assert_eq!(user_code, "ABCD-1234");
        assert!(verification_uri_complete.is_some());

        let progress = settled(&fixture.service).await;
        assert_eq!(progress.state, RelaySignInState::SignedIn);
        assert_eq!(progress.connect_url, server.uri());
        let saved = Credentials::load(&fixture.dir)
            .expect("read credentials")
            .expect("credentials saved");
        assert_eq!(saved.connect_url, server.uri());
        assert_eq!(saved.user_id, "user-1");
        assert_eq!(saved.machine_id, "machine-new");
        assert!(fixture.client.is_logged_in());

        // The registration is the daemon's, as `reind login` sends it.
        let starts: Vec<serde_json::Value> = server
            .received_requests()
            .await
            .unwrap_or_default()
            .iter()
            .filter(|request| request.url.path() == "/v1/auth/device/start")
            .map(|request| serde_json::from_slice(&request.body).expect("json"))
            .collect();
        assert_eq!(starts.len(), 1);
        assert_eq!(starts[0]["provider"], "orbit");
        assert_eq!(starts[0]["device"]["kind"], "daemon");
        assert_eq!(
            starts[0]["device"]["machine_name"],
            crate::hosts::hostname()
        );
    }

    #[tokio::test]
    async fn a_signed_in_computer_is_not_signed_in_again_or_moved() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/auth/device/start"))
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(&server)
            .await;
        let fixture = fixture();
        signed_in(&fixture.dir, &server.uri(), "user-1");

        let outcome = fixture.service.start(request(&server.uri())).await;
        assert_eq!(outcome, Ok(ConnectSignInOutcome::AlreadySignedIn));

        let outcome = fixture
            .service
            .start(SignInRequest {
                expected_user_id: Some("user-2".to_owned()),
                ..request(&server.uri())
            })
            .await;
        assert_eq!(
            outcome,
            Ok(ConnectSignInOutcome::SignedInElsewhere {
                connect_url: server.uri(),
                conflict: ConnectSignInConflict::DifferentAccount,
            })
        );

        let outcome = fixture
            .service
            .start(request("https://other-relay.test"))
            .await;
        assert_eq!(
            outcome,
            Ok(ConnectSignInOutcome::SignedInElsewhere {
                connect_url: server.uri(),
                conflict: ConnectSignInConflict::DifferentRelay,
            })
        );
        assert!(fixture.service.progress().is_none());
        // The session is untouched.
        assert_eq!(
            Credentials::load(&fixture.dir).unwrap().unwrap().user_id,
            "user-1"
        );
    }

    #[tokio::test]
    async fn replacing_another_accounts_session_uses_a_new_key() {
        let server = MockServer::start().await;
        mount_start(&server, 1).await;
        Mock::given(method("POST"))
            .and(path("/v1/auth/device/poll"))
            .respond_with(ResponseTemplate::new(200).set_body_json(approved()))
            .mount(&server)
            .await;
        let fixture = fixture();
        signed_in(&fixture.dir, &server.uri(), "user-0");
        let before = fixture.client.proof_public_key();

        let outcome = fixture
            .service
            .start(SignInRequest {
                replace: true,
                ..request(&server.uri())
            })
            .await
            .expect("start");
        assert!(matches!(outcome, ConnectSignInOutcome::Started { .. }));
        // Nothing changes until the approval.
        let registered = registered_keys(&server).await;
        assert_eq!(registered.len(), 1);
        assert_ne!(registered[0], encoded(before));
        assert_eq!(
            settled(&fixture.service).await.state,
            RelaySignInState::SignedIn
        );
        assert_eq!(
            Credentials::load(&fixture.dir).unwrap().unwrap().user_id,
            "user-1"
        );
        // The key the grant registered is now the key, in memory and on disk.
        let after = fixture.client.proof_public_key();
        assert_ne!(after, before);
        assert_eq!(encoded(after), registered[0]);
        assert_eq!(stored_key(&fixture.dir), after);
    }

    /// The old account's session and key, unchanged.
    fn assert_untouched(fixture: &Fixture, before: [u8; 32], refresh_token: &str) {
        assert_eq!(fixture.client.proof_public_key(), before, "key in memory");
        assert_eq!(stored_key(&fixture.dir), before, "key on disk");
        let stored = Credentials::load(&fixture.dir).unwrap().unwrap();
        assert_eq!(stored.user_id, "user-0");
        assert_eq!(stored.refresh_token, refresh_token);
        assert_eq!(
            fixture.client.credentials().map(|session| session.user_id),
            Some("user-0".to_owned())
        );
    }

    fn replacing(connect_url: &str) -> SignInRequest {
        SignInRequest {
            replace: true,
            ..request(connect_url)
        }
    }

    #[tokio::test]
    async fn a_switch_whose_start_fails_leaves_the_old_key_and_session() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/auth/device/start"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;
        let fixture = fixture();
        signed_in(&fixture.dir, &server.uri(), "user-0");
        fixture.client.reload_credentials();
        let before = fixture.client.proof_public_key();
        let refresh = Credentials::load(&fixture.dir)
            .unwrap()
            .unwrap()
            .refresh_token;

        fixture
            .service
            .start(replacing(&server.uri()))
            .await
            .expect_err("rein-connect did not start the grant");
        assert_untouched(&fixture, before, &refresh);
    }

    #[tokio::test]
    async fn a_switch_that_is_never_approved_leaves_the_old_key_and_session() {
        let server = MockServer::start().await;
        mount_start(&server, 1).await;
        Mock::given(method("POST"))
            .and(path("/v1/auth/device/poll"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "status": "expired", "tokens": null, "user": null, "device": null,
                "retry_after": null,
            })))
            .mount(&server)
            .await;
        let fixture = fixture();
        signed_in(&fixture.dir, &server.uri(), "user-0");
        fixture.client.reload_credentials();
        let before = fixture.client.proof_public_key();
        let refresh = Credentials::load(&fixture.dir)
            .unwrap()
            .unwrap()
            .refresh_token;

        fixture
            .service
            .start(replacing(&server.uri()))
            .await
            .expect("start");
        let progress = settled(&fixture.service).await;
        assert_eq!(progress.error, Some(RelaySignInError::Expired));
        assert_untouched(&fixture, before, &refresh);
    }

    #[tokio::test]
    async fn a_cancelled_switch_leaves_the_old_key_and_session() {
        let server = MockServer::start().await;
        mount_start(&server, 3_600).await;
        Mock::given(method("POST"))
            .and(path("/v1/auth/device/poll"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "status": "pending", "tokens": null, "user": null, "device": null,
                "retry_after": null,
            })))
            .mount(&server)
            .await;
        let fixture = fixture();
        signed_in(&fixture.dir, &server.uri(), "user-0");
        fixture.client.reload_credentials();
        let before = fixture.client.proof_public_key();
        let refresh = Credentials::load(&fixture.dir)
            .unwrap()
            .unwrap()
            .refresh_token;

        fixture
            .service
            .start(replacing(&server.uri()))
            .await
            .expect("start");
        fixture.service.cancel();
        assert_untouched(&fixture, before, &refresh);
    }

    async fn mount_approval(server: &MockServer) {
        Mock::given(method("POST"))
            .and(path("/v1/auth/device/poll"))
            .respond_with(ResponseTemplate::new(200).set_body_json(approved()))
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn a_session_the_relay_link_gave_up_on_is_signed_in_again() {
        let server = MockServer::start().await;
        mount_start(&server, 1).await;
        mount_approval(&server).await;
        let fixture = fixture();
        // Left from before this computer was removed under Devices.
        signed_in(&fixture.dir, &server.uri(), "user-1");
        fixture.client.reload_credentials();
        let before = fixture.client.proof_public_key();
        fixture.service.dialer.set_status(RelayLinkStatus {
            connect_url: Some(server.uri()),
            ..RelayLinkStatus::new(RelayLinkState::SignedOut)
        });

        let outcome = fixture
            .service
            .start(request(&server.uri()))
            .await
            .expect("start");
        assert!(matches!(outcome, ConnectSignInOutcome::Started { .. }));
        // The same account keeps its key, so it comes back as the same entry.
        assert_eq!(registered_keys(&server).await, vec![encoded(before)]);
        assert_eq!(
            settled(&fixture.service).await.state,
            RelaySignInState::SignedIn
        );
        assert_eq!(
            Credentials::load(&fixture.dir).unwrap().unwrap().machine_id,
            "machine-new"
        );
    }

    #[tokio::test]
    async fn a_session_rein_connect_refuses_after_a_restart_is_signed_in_again() {
        let server = MockServer::start().await;
        mount_start(&server, 1).await;
        mount_approval(&server).await;
        Mock::given(method("GET"))
            .and(path("/v1/me"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/auth/refresh"))
            .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
                "code": "invalid_grant", "message": "refresh token revoked", "hint": null,
            })))
            .mount(&server)
            .await;
        let fixture = fixture();
        signed_in(&fixture.dir, &server.uri(), "user-1");
        // A daemon that just started: the link has not tried yet.
        fixture.service.dialer.prime(true);

        let outcome = fixture
            .service
            .start(request(&server.uri()))
            .await
            .expect("start");
        assert!(matches!(outcome, ConnectSignInOutcome::Started { .. }));
        assert_eq!(
            settled(&fixture.service).await.state,
            RelaySignInState::SignedIn
        );
    }

    #[tokio::test]
    async fn a_session_that_only_failed_to_reach_rein_connect_still_counts() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/auth/device/start"))
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/me"))
            .respond_with(ResponseTemplate::new(502))
            .mount(&server)
            .await;
        let fixture = fixture();
        signed_in(&fixture.dir, &server.uri(), "user-1");
        fixture.service.dialer.prime(true);

        let outcome = fixture.service.start(request(&server.uri())).await;
        assert_eq!(outcome, Ok(ConnectSignInOutcome::AlreadySignedIn));
    }

    #[tokio::test]
    async fn a_cancelled_or_replaced_sign_in_saves_nothing() {
        let server = MockServer::start().await;
        // A long interval: after its first poll a grant waits, so only a
        // cancel or a newer start can end it within the test.
        mount_start(&server, 3_600).await;
        Mock::given(method("POST"))
            .and(path("/v1/auth/device/poll"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "status": "pending", "tokens": null, "user": null, "device": null,
                "retry_after": null,
            })))
            .mount(&server)
            .await;
        let fixture = fixture();

        fixture
            .service
            .start(request(&server.uri()))
            .await
            .expect("start");
        assert_eq!(
            fixture.service.progress().map(|progress| progress.state),
            Some(RelaySignInState::Waiting)
        );
        fixture.service.cancel();
        assert!(fixture.service.progress().is_none());
        assert!(fixture.service.job.lock().unwrap().is_none());

        // A second start replaces the first: one job, the newest.
        fixture
            .service
            .start(request(&server.uri()))
            .await
            .expect("first");
        let first = fixture
            .service
            .job
            .lock()
            .unwrap()
            .as_ref()
            .map(|job| job.id);
        fixture
            .service
            .start(request(&server.uri()))
            .await
            .expect("second");
        let second = fixture
            .service
            .job
            .lock()
            .unwrap()
            .as_ref()
            .map(|job| job.id);
        assert!(second > first);
        assert_eq!(
            fixture.service.progress().map(|progress| progress.state),
            Some(RelaySignInState::Waiting)
        );
        assert!(!fixture.client.is_logged_in());
        assert!(Credentials::load(&fixture.dir).unwrap().is_none());
    }

    #[tokio::test]
    async fn an_expired_grant_reports_why_and_an_unreachable_relay_too() {
        let server = MockServer::start().await;
        mount_start(&server, 1).await;
        Mock::given(method("POST"))
            .and(path("/v1/auth/device/poll"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "status": "expired", "tokens": null, "user": null, "device": null,
                "retry_after": null,
            })))
            .mount(&server)
            .await;
        let fixture = fixture();
        fixture
            .service
            .start(request(&server.uri()))
            .await
            .expect("start");
        let progress = settled(&fixture.service).await;
        assert_eq!(progress.state, RelaySignInState::Failed);
        assert_eq!(progress.error, Some(RelaySignInError::Expired));

        let unreachable = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/auth/device/start"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&unreachable)
            .await;
        let error = fixture
            .service
            .start(request(&unreachable.uri()))
            .await
            .expect_err("a relay that cannot start a grant");
        assert_eq!(error.code, ProtoErrorCode::Internal);
        let progress = fixture.service.progress().expect("progress");
        assert_eq!(progress.error, Some(RelaySignInError::Unreachable));
    }

    #[tokio::test]
    async fn a_malformed_request_is_refused_before_anything_starts() {
        let fixture = fixture();
        for url in ["", "rein.test", "ftp://rein.test", "file:///tmp"] {
            let error = fixture
                .service
                .start(request(url))
                .await
                .expect_err("an unusable URL");
            assert_eq!(error.code, ProtoErrorCode::InvalidRequest, "{url}");
        }
        let error = fixture
            .service
            .start(SignInRequest {
                provider: " ".to_owned(),
                ..request("https://rein.test")
            })
            .await
            .expect_err("no provider");
        assert_eq!(error.code, ProtoErrorCode::InvalidRequest);
    }
}
