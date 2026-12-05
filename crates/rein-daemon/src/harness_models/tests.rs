//! Model cache tests: detection, persistence, proxy routing and agents.

use rein_harness::FakeHarness;

use super::*;
use crate::harnesses::StaticHarnessCatalog;

async fn next_settled(
    events: &mut broadcast::Receiver<HarnessModelCatalog>,
) -> HarnessModelCatalog {
    loop {
        let catalog = tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("an event")
            .expect("open channel");
        if !catalog.refreshing {
            return catalog;
        }
    }
}

fn service_with(harness: FakeHarness, path: Option<PathBuf>) -> Arc<HarnessModelService> {
    Arc::new(HarnessModelService::new(
        Arc::new(StaticHarnessCatalog::with(Arc::new(harness))),
        None,
        None,
        path,
    ))
}

#[tokio::test]
async fn an_unread_harness_answers_detecting_then_the_event_carries_the_list() {
    let harness = FakeHarness::new();
    let gate = harness.models().hold();
    let service = service_with(harness, None);
    let mut events = service.subscribe();

    let first = service.list(false, None, None, true);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].status, HarnessModelStatus::Detecting);
    assert!(first[0].models.is_empty());
    assert!(first[0].refreshing);

    gate.release();
    let settled = next_settled(&mut events).await;
    assert_eq!(settled.status, HarnessModelStatus::Ready);
    assert_eq!(settled.models.len(), 1, "no placeholder entry");
    assert_eq!(settled.models[0].id, "fake-model");
    assert!(settled.models[0].is_default);
    assert_eq!(settled.source, HarnessModelSource::Harness);
}

#[tokio::test]
async fn a_cached_list_from_an_older_daemon_is_dropped_and_detected_again() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join(MODELS_FILE);
    std::fs::write(
        &path,
        serde_json::json!({"harnesses": [{
            "harness": "claude_code",
            "fetched_at": "2026-11-28T00:00:00Z",
            "models": [
                {"id": "default", "display_name": "Default (Opus)", "description": null,
                 "is_default": true, "efforts": []},
                {"id": "opus", "display_name": "Opus", "description": null,
                 "is_default": false, "efforts": []}
            ]
        }]})
        .to_string(),
    )
    .expect("write cache");
    let harness = FakeHarness::new();
    let gate = harness.models().hold();
    let service = service_with(harness, Some(path));
    let mut events = service.subscribe();
    // The old list (whose default lived on the placeholder) is not served:
    // the harness is read again, as if never cached.
    let first = service.list(false, None, None, true);
    assert_eq!(first[0].status, HarnessModelStatus::Detecting);
    assert!(first[0].models.is_empty());
    gate.release();
    let settled = next_settled(&mut events).await;
    assert_eq!(settled.status, HarnessModelStatus::Ready);
    assert_eq!(settled.models[0].id, "fake-model");
    assert!(settled.models[0].is_default);
}

#[tokio::test]
async fn concurrent_refreshes_probe_once() {
    let harness = FakeHarness::new();
    let models = harness.models();
    let gate = models.hold();
    let service = service_with(harness, None);
    let mut events = service.subscribe();
    service.refresh(None, true);
    service.refresh(None, true);
    service.list(true, Some(HarnessKind::ClaudeCode), None, true);
    gate.release();
    next_settled(&mut events).await;
    assert_eq!(models.probes(), 1);
}

#[tokio::test]
async fn the_cache_survives_a_restart_and_a_failed_probe_keeps_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join(MODELS_FILE);
    {
        let service = service_with(FakeHarness::new(), Some(path.clone()));
        let mut events = service.subscribe();
        service.refresh(None, true);
        next_settled(&mut events).await;
        service.persisted().await;
    }
    assert!(path.is_file());

    // A restart answers at once from disk, before any probe has run.
    let harness = FakeHarness::new();
    let models = harness.models();
    models.fail("signed out");
    let service = service_with(harness, Some(path.clone()));
    let mut events = service.subscribe();
    let cached = service.list(false, None, None, true);
    assert_eq!(cached[0].status, HarnessModelStatus::Ready);
    assert_eq!(cached[0].models.len(), 1);
    assert_eq!(models.probes(), 0, "a cached read never probes");

    // A failed refresh records the error and keeps the old list.
    service.refresh(None, true);
    let failed = next_settled(&mut events).await;
    assert_eq!(failed.status, HarnessModelStatus::Error);
    assert_eq!(failed.models.len(), 1);
    assert!(
        failed
            .error
            .as_deref()
            .is_some_and(|e| e.contains("signed out"))
    );

    // A later success clears it and is persisted.
    models.set(vec![HarnessModel {
        id: "only".into(),
        display_name: None,
        description: None,
        is_default: false,
        efforts: Vec::new(),
        effort_unsupported: false,
        default_effort: None,
    }]);
    service.refresh(Some(HarnessKind::ClaudeCode), true);
    let ready = next_settled(&mut events).await;
    assert_eq!(ready.status, HarnessModelStatus::Ready);
    assert_eq!(ready.error, None);
    service.persisted().await;
    let on_disk = std::fs::read_to_string(&path).expect("file");
    assert!(on_disk.contains("\"only\""));
}

#[tokio::test]
async fn an_uninstalled_harness_is_unavailable() {
    let service = service_with(FakeHarness::undetected(), None);
    let mut events = service.subscribe();
    service.refresh(None, true);
    let settled = next_settled(&mut events).await;
    assert_eq!(settled.status, HarnessModelStatus::Unavailable);
    assert!(settled.models.is_empty());
}

#[tokio::test]
async fn an_uninstalled_harness_is_not_persisted() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join(MODELS_FILE);
    {
        let service = service_with(FakeHarness::new(), Some(path.clone()));
        let mut events = service.subscribe();
        service.refresh(None, true);
        next_settled(&mut events).await;
        service.persisted().await;
    }
    assert!(
        std::fs::read_to_string(&path)
            .expect("file")
            .contains("fake-model")
    );

    // The CLI is gone on the next run: its old list leaves the file.
    let service = service_with(FakeHarness::undetected(), Some(path.clone()));
    let mut events = service.subscribe();
    service.refresh(None, true);
    let settled = next_settled(&mut events).await;
    assert_eq!(settled.status, HarnessModelStatus::Unavailable);
    service.persisted().await;
    let on_disk = std::fs::read_to_string(&path).expect("file");
    assert!(!on_disk.contains("fake-model"), "{on_disk}");
    let reopened = service_with(FakeHarness::undetected(), Some(path));
    let state = reopened.lock();
    assert!(!state.native.contains_key(&HarnessKind::ClaudeCode));
}

#[tokio::test]
async fn a_routed_harness_lists_the_proxy_catalogue() {
    let dir = tempfile::tempdir().expect("tempdir");
    let proxy = Arc::new(
        rein_proxy::ProxyService::open(
            dir.path(),
            Arc::new(rein_proxy::MemorySecretStore::new()),
            rein_proxy::DEFAULT_CAPABILITY_TTL,
        )
        .expect("proxy"),
    );
    // Nothing listens on this port, so the catalogue read fails fast.
    let profile = proxy
        .add_profile(rein_protocol::ProxyProfileDraft {
            name: "local".into(),
            base_url: "http://127.0.0.1:9".into(),
            management_key: None,
            api_key: None,
            access_keys: Vec::new(),
            default: true,
        })
        .await
        .expect("profile");
    proxy
        .set_harness_override(&profile.id, HarnessKind::ClaudeCode, true, None)
        .await
        .expect("toggle");
    let harness = FakeHarness::new();
    let models = harness.models();
    let service = Arc::new(HarnessModelService::new(
        Arc::new(StaticHarnessCatalog::with(Arc::new(harness))),
        Some(Arc::clone(&proxy)),
        None,
        None,
    ));
    let mut events = service.subscribe();
    let first = service.list(false, None, None, true);
    assert_eq!(
        first[0].source,
        HarnessModelSource::Proxy {
            profile_id: profile.id.clone(),
            access_key: None,
        }
    );
    assert_eq!(first[0].status, HarnessModelStatus::Detecting);
    let settled = next_settled(&mut events).await;
    assert_eq!(settled.status, HarnessModelStatus::Error);
    assert!(settled.error.is_some());
    assert_eq!(models.probes(), 0, "a routed harness is not probed");
}

#[tokio::test]
async fn every_change_raises_the_revision() {
    let harness = FakeHarness::new();
    let gate = harness.models().hold();
    let service = service_with(harness, None);
    let mut events = service.subscribe();

    let reply = service.list(false, None, None, true).remove(0);
    assert!(reply.refreshing);
    gate.release();
    let settled = next_settled(&mut events).await;
    assert!(
        settled.revision > reply.revision,
        "the settled event ({}) must outrank the earlier reply ({})",
        settled.revision,
        reply.revision
    );

    // A refresh reply is newer than the last event, and its result newer
    // still, so a client keeping the higher copy never goes backwards.
    let refreshed = service.list(true, None, None, true).remove(0);
    assert!(refreshed.revision > settled.revision);
    let again = next_settled(&mut events).await;
    assert!(again.revision > refreshed.revision);
}

#[tokio::test]
async fn revisions_keep_rising_across_a_restart() {
    let first = service_with(FakeHarness::new(), None).list(false, None, None, true)[0].revision;
    tokio::time::sleep(Duration::from_millis(2)).await;
    let second = service_with(FakeHarness::new(), None).list(false, None, None, true)[0].revision;
    assert!(second > first);
}

#[tokio::test]
async fn a_toggle_flipped_mid_probe_detects_again_from_the_proxy() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"data": [{"id": "proxied-model"}]})),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1beta/models"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().expect("tempdir");
    let proxy = Arc::new(
        rein_proxy::ProxyService::open(
            dir.path(),
            Arc::new(rein_proxy::MemorySecretStore::new()),
            rein_proxy::DEFAULT_CAPABILITY_TTL,
        )
        .expect("proxy"),
    );
    let profile = proxy
        .add_profile(rein_protocol::ProxyProfileDraft {
            name: "local".into(),
            base_url: server.uri(),
            management_key: None,
            api_key: None,
            access_keys: Vec::new(),
            default: true,
        })
        .await
        .expect("profile");
    let harness = FakeHarness::new();
    let models = harness.models();
    let gate = models.hold();
    let service = Arc::new(HarnessModelService::new(
        Arc::new(StaticHarnessCatalog::with(Arc::new(harness))),
        Some(Arc::clone(&proxy)),
        None,
        None,
    ));
    let mut events = service.subscribe();

    // A native probe starts and is held.
    service.start();
    let first = service.list(false, None, None, true).remove(0);
    assert_eq!(first.source, HarnessModelSource::Harness);
    assert!(first.refreshing);

    // The toggle flips while it runs, then the probe finishes.
    proxy
        .set_harness_override(&profile.id, HarnessKind::ClaudeCode, true, None)
        .await
        .expect("toggle");
    gate.release();

    let routed = HarnessModelSource::Proxy {
        profile_id: profile.id.clone(),
        access_key: None,
    };
    let settled = loop {
        let catalog = next_settled(&mut events).await;
        if catalog.source == routed && catalog.status == HarnessModelStatus::Ready {
            break catalog;
        }
    };
    assert_eq!(settled.models[0].id, "proxied-model");
    assert_eq!(models.probes(), 1, "the native probe ran once");
    let now = service.list(false, None, None, true).remove(0);
    assert_eq!(now.source, routed);
    assert_eq!(now.status, HarnessModelStatus::Ready);
    assert!(!now.refreshing);
}

async fn models_server(id: &str) -> wiremock::MockServer {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"data": [{"id": id}]})),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1beta/models"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    server
}

fn proxy_in(dir: &std::path::Path) -> Arc<rein_proxy::ProxyService> {
    Arc::new(
        rein_proxy::ProxyService::open(
            dir,
            Arc::new(rein_proxy::MemorySecretStore::new()),
            rein_proxy::DEFAULT_CAPABILITY_TTL,
        )
        .expect("proxy"),
    )
}

fn draft(name: &str, base_url: String, default: bool) -> rein_protocol::ProxyProfileDraft {
    rein_protocol::ProxyProfileDraft {
        name: name.into(),
        base_url,
        management_key: None,
        api_key: None,
        access_keys: Vec::new(),
        default,
    }
}

fn routed_service(proxy: &Arc<rein_proxy::ProxyService>) -> Arc<HarnessModelService> {
    Arc::new(HarnessModelService::new(
        Arc::new(StaticHarnessCatalog::with(Arc::new(FakeHarness::new()))),
        Some(Arc::clone(proxy)),
        None,
        None,
    ))
}

/// Waits for a settled event from `profile` with `status`.
async fn settled_from(
    events: &mut broadcast::Receiver<HarnessModelCatalog>,
    profile: &rein_protocol::ProxyProfileId,
    status: HarnessModelStatus,
) -> HarnessModelCatalog {
    loop {
        let catalog = next_settled(events).await;
        let from = matches!(
            &catalog.source,
            HarnessModelSource::Proxy { profile_id, .. } if profile_id == profile
        );
        if from && catalog.status == status {
            return catalog;
        }
    }
}

#[tokio::test]
async fn fixing_a_failed_profile_reads_its_models_again_unasked() {
    let dir = tempfile::tempdir().expect("tempdir");
    let proxy = proxy_in(dir.path());
    // Nothing listens on this port, so the first read fails.
    let profile = proxy
        .add_profile(draft("local", "http://127.0.0.1:9".into(), true))
        .await
        .expect("profile");
    proxy
        .set_harness_override(&profile.id, HarnessKind::ClaudeCode, true, None)
        .await
        .expect("toggle");
    let service = routed_service(&proxy);
    let mut events = service.subscribe();
    service.start();
    let failed = settled_from(&mut events, &profile.id, HarnessModelStatus::Error).await;
    assert!(failed.error.is_some());

    let server = models_server("fixed-model").await;
    proxy
        .update_profile(
            &profile.id,
            rein_protocol::ProxyProfilePatch {
                base_url: Some(server.uri()),
                ..rein_protocol::ProxyProfilePatch::empty()
            },
        )
        .await
        .expect("update");
    let ready = settled_from(&mut events, &profile.id, HarnessModelStatus::Ready).await;
    assert_eq!(ready.models[0].id, "fixed-model");
    assert_eq!(ready.error, None);
}

#[tokio::test]
async fn a_failed_read_that_overlaps_an_edit_reads_the_new_settings() {
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    // The old URL fails, but only after the edit has landed.
    let old = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500).set_delay(Duration::from_millis(400)))
        .mount(&old)
        .await;
    let new = models_server("edited-model").await;

    let dir = tempfile::tempdir().expect("tempdir");
    let proxy = proxy_in(dir.path());
    let profile = proxy
        .add_profile(draft("local", old.uri(), true))
        .await
        .expect("profile");
    proxy
        .set_harness_override(&profile.id, HarnessKind::ClaudeCode, true, None)
        .await
        .expect("toggle");
    let service = routed_service(&proxy);
    let mut events = service.subscribe();
    service.start();
    tokio::time::sleep(Duration::from_millis(100)).await;
    proxy
        .update_profile(
            &profile.id,
            rein_protocol::ProxyProfilePatch {
                base_url: Some(new.uri()),
                ..rein_protocol::ProxyProfilePatch::empty()
            },
        )
        .await
        .expect("update");

    let ready = settled_from(&mut events, &profile.id, HarnessModelStatus::Ready).await;
    assert_eq!(ready.models[0].id, "edited-model");
    assert_eq!(ready.error, None);
    let now = service.list(false, None, None, true).remove(0);
    assert_eq!(now.status, HarnessModelStatus::Ready);
    assert_eq!(now.error, None);
}

#[tokio::test]
async fn another_profiles_error_neither_shows_nor_blocks_a_read() {
    let dir = tempfile::tempdir().expect("tempdir");
    let proxy = proxy_in(dir.path());
    let failing = proxy
        .add_profile(draft("a", "http://127.0.0.1:9".into(), true))
        .await
        .expect("profile a");
    let server = models_server("b-model").await;
    let working = proxy
        .add_profile(draft("b", server.uri(), false))
        .await
        .expect("profile b");
    proxy
        .set_harness_override(&failing.id, HarnessKind::ClaudeCode, true, None)
        .await
        .expect("toggle a");
    let service = routed_service(&proxy);
    let mut events = service.subscribe();
    service.start();
    settled_from(&mut events, &failing.id, HarnessModelStatus::Error).await;

    proxy
        .set_harness_override(&failing.id, HarnessKind::ClaudeCode, false, None)
        .await
        .expect("untoggle a");
    proxy
        .set_harness_override(&working.id, HarnessKind::ClaudeCode, true, None)
        .await
        .expect("toggle b");
    let ready = settled_from(&mut events, &working.id, HarnessModelStatus::Ready).await;
    assert_eq!(ready.models[0].id, "b-model");
    assert_eq!(ready.error, None);
    let now = service.list(false, None, None, true).remove(0);
    assert_eq!(now.status, HarnessModelStatus::Ready);
    assert_eq!(now.error, None);
}

#[tokio::test]
async fn a_routed_harness_lists_the_catalogue_of_its_access_key() {
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let main = ["main", "-access-", "key"].concat();
    let cheap = ["cheap", "-access-", "key"].concat();
    let server = MockServer::start().await;
    for (key, model) in [(&main, "main-model"), (&cheap, "cheap-model")] {
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .and(header("authorization", format!("Bearer {key}").as_str()))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"data": [{"id": model}]})),
            )
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/v1beta/models"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().expect("tempdir");
    let proxy = proxy_in(dir.path());
    let profile = proxy
        .add_profile(rein_protocol::ProxyProfileDraft {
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
            ..draft("home", server.uri(), true)
        })
        .await
        .expect("profile");
    proxy
        .set_harness_override(
            &profile.id,
            HarnessKind::ClaudeCode,
            true,
            Some("k1".into()),
        )
        .await
        .expect("toggle");
    let service = routed_service(&proxy);
    let mut events = service.subscribe();
    service.start();
    let ready = settled_from(&mut events, &profile.id, HarnessModelStatus::Ready).await;
    assert_eq!(ready.models[0].id, "cheap-model");
    assert_eq!(
        ready.source,
        HarnessModelSource::Proxy {
            profile_id: profile.id.clone(),
            access_key: Some("k1".into()),
        },
        "the list names the key it was read with"
    );

    // Choosing the other key lists its catalogue.
    proxy
        .set_harness_override(
            &profile.id,
            HarnessKind::ClaudeCode,
            true,
            Some("k0".into()),
        )
        .await
        .expect("switch key");
    loop {
        let ready = settled_from(&mut events, &profile.id, HarnessModelStatus::Ready).await;
        if ready
            .models
            .first()
            .is_some_and(|model| model.id == "main-model")
        {
            break;
        }
    }
    let now = service.list(false, None, None, true).remove(0);
    assert_eq!(now.models[0].id, "main-model");
}

#[tokio::test]
async fn a_lagged_proxy_subscription_rereads_every_harness() {
    let dir = tempfile::tempdir().expect("tempdir");
    let proxy = proxy_in(dir.path());
    let service = routed_service(&proxy);
    let mut events = service.subscribe();
    service.list(false, None, None, true);
    next_settled(&mut events).await;

    // The toggle flips while nobody follows the proxy; the follower
    // then lags past that change and sees only unrelated events.
    let server = models_server("after-lag").await;
    let profile = proxy
        .add_profile(draft("p", server.uri(), true))
        .await
        .expect("profile");
    proxy
        .set_harness_override(&profile.id, HarnessKind::ClaudeCode, true, None)
        .await
        .expect("toggle");
    let (sender, receiver) = broadcast::channel(1);
    for _ in 0..3 {
        sender
            .send(ProxyEvent::ModelsChanged {
                profile_id: "unrelated".into(),
                catalog: ProxyModelCatalog {
                    profile_id: "unrelated".into(),
                    access_key: None,
                    models: Vec::new(),
                    aliases_merged: false,
                    fetched_at: Utc::now(),
                },
            })
            .expect("send");
    }
    service.follow_proxy(receiver);
    let ready = settled_from(&mut events, &profile.id, HarnessModelStatus::Ready).await;
    assert_eq!(ready.models[0].id, "after-lag");
    drop(sender);
}

/// A configured-agent store whose probes a test controls.
#[derive(Default)]
struct FakeAgents {
    agents: Mutex<Vec<AgentSnapshot>>,
    /// What the next probe of an agent answers: the models to store, or why
    /// it failed.
    answers: Mutex<HashMap<String, Result<Vec<AcpAgentModel>, String>>>,
    probes: std::sync::atomic::AtomicUsize,
    /// How often the whole list was read (each read resolves every command).
    listed: std::sync::atomic::AtomicUsize,
    changes: Mutex<Option<broadcast::Sender<()>>>,
}

impl FakeAgents {
    fn with(agents: Vec<AgentSnapshot>) -> Arc<Self> {
        let (sender, _) = broadcast::channel(8);
        Arc::new(Self {
            agents: Mutex::new(agents),
            changes: Mutex::new(Some(sender)),
            ..Self::default()
        })
    }

    fn answer(&self, id: &str, answer: Result<Vec<AcpAgentModel>, String>) {
        self.answers
            .lock()
            .expect("answers")
            .insert(id.into(), answer);
    }

    fn edit(&self, id: &str, fingerprint: &str) {
        for agent in self.agents.lock().expect("agents").iter_mut() {
            if agent.id == id {
                agent.fingerprint = fingerprint.into();
                agent.models.clear();
            }
        }
        if let Some(sender) = self.changes.lock().expect("changes").as_ref() {
            let _ = sender.send(());
        }
    }

    fn probes(&self) -> usize {
        self.probes.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl AgentModelSource for FakeAgents {
    fn agents(&self) -> Vec<AgentSnapshot> {
        self.listed
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.agents.lock().expect("agents").clone()
    }

    async fn probe(&self, id: &str) -> Result<(), String> {
        self.probes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let answer = self
            .answers
            .lock()
            .expect("answers")
            .get(id)
            .cloned()
            .unwrap_or_else(|| Err("no answer".into()))?;
        for agent in self.agents.lock().expect("agents").iter_mut() {
            if agent.id == id {
                agent.models = answer.clone();
            }
        }
        Ok(())
    }

    fn subscribe(&self) -> broadcast::Receiver<()> {
        self.changes
            .lock()
            .expect("changes")
            .as_ref()
            .expect("sender")
            .subscribe()
    }
}

fn agent(id: &str, installed: bool, models: &[&str]) -> AgentSnapshot {
    AgentSnapshot {
        id: id.into(),
        installed,
        models: models
            .iter()
            .map(|model| AcpAgentModel {
                id: (*model).into(),
                name: model.to_uppercase(),
            })
            .collect(),
        efforts: Vec::new(),
        current_model: None,
        current_effort: None,
        resumes: None,
        fingerprint: format!("{id}-v1"),
    }
}

fn agent_service(agents: &Arc<FakeAgents>) -> Arc<HarnessModelService> {
    Arc::new(HarnessModelService::new(
        Arc::new(StaticHarnessCatalog::with(Arc::new(FakeHarness::new()))),
        None,
        Some(Arc::clone(agents) as Arc<dyn AgentModelSource>),
        None,
    ))
}

async fn next_agent(
    events: &mut broadcast::Receiver<HarnessModelCatalog>,
    id: &str,
) -> HarnessModelCatalog {
    loop {
        let catalog = next_settled(events).await;
        if catalog.agent_id.as_deref() == Some(id) {
            return catalog;
        }
    }
}

#[tokio::test]
async fn each_configured_agent_lists_its_stored_models_with_its_current_one_marked() {
    let mut one = agent("one", true, &["m1", "m2"]);
    one.efforts = vec!["low".into(), "high".into()];
    one.current_model = Some("m2".into());
    one.current_effort = Some("high".into());
    let agents = FakeAgents::with(vec![one, agent("gone", false, &["old"])]);
    let service = agent_service(&agents);

    // Cached reads never start an agent that already has a list.
    let lists = service.list(false, Some(HarnessKind::Acp), None, false);
    assert_eq!(agents.probes(), 0);
    assert_eq!(lists.len(), 2, "one list per configured agent: {lists:?}");
    let one = &lists[0];
    assert_eq!(one.harness, HarnessKind::Acp);
    assert_eq!(one.agent_id.as_deref(), Some("one"));
    assert_eq!(one.status, HarnessModelStatus::Ready);
    let ids: Vec<&str> = one.models.iter().map(|model| model.id.as_str()).collect();
    assert_eq!(ids, ["m1", "m2"]);
    assert!(!one.models[0].is_default);
    assert!(one.models[1].is_default);
    // The probe's thinking levels describe the model its session opened on.
    assert!(one.models[0].efforts.is_empty());
    assert_eq!(one.models[1].efforts, ["low", "high"]);
    assert_eq!(one.models[1].default_effort.as_deref(), Some("high"));
    // The thread manager reads the same answer for a thread on this agent,
    // named or (from an older client) on the `default` placeholder.
    assert_eq!(service.agent_reported_efforts("one", "m2"), ["low", "high"]);
    assert_eq!(
        service.agent_reported_efforts("one", "default"),
        ["low", "high"]
    );
    assert!(service.agent_reported_efforts("one", "m1").is_empty());
    assert!(
        service
            .agent_reported_efforts("missing", "default")
            .is_empty()
    );
    let gone = &lists[1];
    assert_eq!(gone.status, HarnessModelStatus::Unavailable);
    assert!(gone.models.is_empty());

    // The built-in harness list leaves the agents out.
    let builtin = service.list(false, Some(HarnessKind::ClaudeCode), None, false);
    assert!(builtin.iter().all(|catalog| catalog.agent_id.is_none()));
}

#[tokio::test]
async fn a_refresh_probes_agents_only_for_a_caller_that_may_run_them() {
    let agents = FakeAgents::with(vec![agent("one", true, &["m1"])]);
    agents.answer(
        "one",
        Ok(vec![AcpAgentModel {
            id: "fresh".into(),
            name: "Fresh".into(),
        }]),
    );
    let service = agent_service(&agents);
    let mut events = service.subscribe();

    service.list(true, None, None, false);
    next_settled(&mut events).await;
    assert_eq!(
        agents.probes(),
        0,
        "a view-only refresh never starts an agent"
    );

    service.list(true, Some(HarnessKind::Acp), None, true);
    let settled = next_agent(&mut events, "one").await;
    assert_eq!(agents.probes(), 1);
    assert_eq!(settled.status, HarnessModelStatus::Ready);
    assert_eq!(settled.models[0].id, "fresh");
}

#[tokio::test]
async fn startup_probes_only_agents_with_no_stored_models() {
    let agents = FakeAgents::with(vec![
        agent("stored", true, &["kept"]),
        agent("fresh", true, &[]),
        agent("missing", false, &[]),
    ]);
    agents.answer("fresh", Err("handshake failed".into()));
    let service = agent_service(&agents);
    let mut events = service.subscribe();
    service.start();

    let failed = next_agent(&mut events, "fresh").await;
    assert_eq!(failed.status, HarnessModelStatus::Error);
    assert_eq!(failed.error.as_deref(), Some("handshake failed"));
    let missing = next_agent(&mut events, "missing").await;
    assert_eq!(missing.status, HarnessModelStatus::Unavailable);
    assert_eq!(
        agents.probes(),
        1,
        "an agent with a stored list and an uninstalled one are never started"
    );
    let stored = service.list(false, Some(HarnessKind::Acp), Some("stored"), false);
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].status, HarnessModelStatus::Ready);
    assert_eq!(stored[0].models[0].id, "kept");
}

#[tokio::test]
async fn a_failed_agent_refresh_keeps_the_last_list() {
    let agents = FakeAgents::with(vec![agent("one", true, &["kept"])]);
    agents.answer("one", Err("handshake failed".into()));
    let service = agent_service(&agents);
    let mut events = service.subscribe();
    service.list(true, Some(HarnessKind::Acp), Some("one"), true);
    let failed = next_agent(&mut events, "one").await;
    assert_eq!(failed.status, HarnessModelStatus::Error);
    assert_eq!(failed.models[0].id, "kept");
}

#[tokio::test]
async fn a_plain_read_starts_an_unread_agent_only_for_a_caller_that_may_run_it() {
    let agents = FakeAgents::with(vec![agent("new", true, &[])]);
    agents.answer(
        "new",
        Ok(vec![AcpAgentModel {
            id: "m".into(),
            name: "M".into(),
        }]),
    );
    let service = agent_service(&agents);
    let mut events = service.subscribe();

    let lists = service.list(false, Some(HarnessKind::Acp), None, false);
    assert_eq!(lists[0].status, HarnessModelStatus::Detecting);
    assert_eq!(agents.probes(), 0, "a view-only read never starts an agent");

    service.list(false, Some(HarnessKind::Acp), None, true);
    let ready = next_agent(&mut events, "new").await;
    assert_eq!(ready.status, HarnessModelStatus::Ready);
    assert_eq!(agents.probes(), 1);
}

#[tokio::test]
async fn a_missing_agent_command_is_recorded_as_unavailable() {
    let agents = FakeAgents::with(vec![agent("gone", false, &[])]);
    let service = agent_service(&agents);
    let mut events = service.subscribe();
    service.list(true, Some(HarnessKind::Acp), None, true);
    let settled = next_agent(&mut events, "gone").await;
    assert_eq!(settled.status, HarnessModelStatus::Unavailable);
    assert_eq!(agents.probes(), 0);
    let state = service.lock();
    let result = state.agents.get("gone").expect("a recorded result");
    assert!(result.unavailable);
    assert_eq!(result.error, None);
}

#[tokio::test]
async fn refreshing_one_agent_probes_only_that_agent() {
    let agents = FakeAgents::with(vec![agent("one", true, &["a"]), agent("two", true, &["b"])]);
    agents.answer(
        "one",
        Ok(vec![AcpAgentModel {
            id: "a2".into(),
            name: "A2".into(),
        }]),
    );
    let service = agent_service(&agents);
    let mut events = service.subscribe();
    let reply = service.list(true, Some(HarnessKind::Acp), Some("one"), true);
    assert_eq!(reply.len(), 1, "only the asked agent's list: {reply:?}");
    assert_eq!(reply[0].agent_id.as_deref(), Some("one"));
    let ready = next_agent(&mut events, "one").await;
    assert_eq!(ready.models[0].id, "a2");
    assert_eq!(agents.probes(), 1, "the other agent was not started");
}

#[tokio::test]
async fn a_view_only_refresh_inside_the_interval_does_not_detect_again() {
    let harness = FakeHarness::new();
    let models = harness.models();
    let service = service_with(harness, None);
    let mut events = service.subscribe();

    service.list(true, None, None, false);
    next_settled(&mut events).await;
    assert_eq!(models.probes(), 1);

    let again = service.list(true, None, None, false);
    assert_eq!(again[0].status, HarnessModelStatus::Ready);
    assert!(!again[0].refreshing, "answered from the cache");
    assert_eq!(models.probes(), 1, "a refresh inside the window is skipped");

    // A device that may probe agents is not held to the window.
    service.list(true, None, None, true);
    next_settled(&mut events).await;
    assert_eq!(models.probes(), 2);
}

#[tokio::test]
async fn an_edited_agent_is_read_again_unasked() {
    let agents = FakeAgents::with(vec![agent("one", true, &["old"])]);
    let service = agent_service(&agents);
    let mut events = service.subscribe();
    service.start();
    // It has a stored list, so startup leaves it alone.
    let probes = agents.probes();
    assert_eq!(probes, 0);

    agents.answer(
        "one",
        Ok(vec![AcpAgentModel {
            id: "new".into(),
            name: "New".into(),
        }]),
    );
    agents.edit("one", "one-v2");
    let ready = loop {
        let catalog = next_agent(&mut events, "one").await;
        if catalog.status == HarnessModelStatus::Ready {
            break catalog;
        }
    };
    assert_eq!(ready.models[0].id, "new");
    assert_eq!(ready.error, None, "the old configuration's error is gone");
    assert_eq!(agents.probes(), probes + 1);
}

fn model(id: &str, is_default: bool, efforts: &[&str]) -> HarnessModel {
    HarnessModel {
        id: id.into(),
        display_name: None,
        description: None,
        is_default,
        efforts: efforts.iter().map(|effort| (*effort).into()).collect(),
        effort_unsupported: false,
        default_effort: None,
    }
}

#[tokio::test]
async fn reported_efforts_read_the_named_model_or_the_marked_default() {
    let harness = FakeHarness::new();
    harness.models().set(vec![
        model("main", true, &["low", "turbo"]),
        model("big", false, &["low", "ultra"]),
        model("plain", false, &[]),
    ]);
    let service = service_with(harness, None);
    let mut events = service.subscribe();
    service.refresh(None, true);
    next_settled(&mut events).await;

    let kind = HarnessKind::ClaudeCode;
    assert_eq!(service.reported_efforts(kind, "big"), ["low", "ultra"]);
    assert_eq!(service.reported_efforts(kind, "default"), ["low", "turbo"]);
    assert_eq!(service.reported_efforts(kind, ""), ["low", "turbo"]);
    assert!(service.reported_efforts(kind, "plain").is_empty());
    assert!(service.reported_efforts(kind, "unknown").is_empty());
    assert!(
        service
            .reported_efforts(HarnessKind::Codex, "big")
            .is_empty()
    );
}

#[tokio::test]
async fn a_read_takes_one_snapshot_of_the_configured_agents() {
    let agents = FakeAgents::with(vec![
        agent("one", true, &["m1"]),
        agent("two", true, &["m2"]),
        agent("three", false, &[]),
    ]);
    let service = agent_service(&agents);
    let lists = service.list(false, None, None, false);
    assert_eq!(lists.len(), 4, "the harness and three agents: {lists:?}");
    assert_eq!(
        agents.listed.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "one snapshot, not one per lookup"
    );
}
