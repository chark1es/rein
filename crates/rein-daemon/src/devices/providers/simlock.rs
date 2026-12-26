//! Simlock: devices leased from a pool the person runs (ADR-153).
//!
//! rein uses Simlock's documented HTTP API
//! (<https://incubator.callstack.com/simlock/docs/using-devices/http-api>) with
//! an agent token a person saved. Starting a device asks for a lease; stopping
//! it gives the device back, and Simlock deletes it. rein renews a lease while
//! it holds one, for as long as the person allowed. If rein goes away the lease
//! ends by itself within [`TTL`], so nothing has to be remembered.
//!
//! An agent token is shell access to the worker, so it never leaves the daemon:
//! an agent's own command gets a *handover*, a secret Simlock makes for that one
//! lease.
//!
//! | rein | Simlock |
//! | --- | --- |
//! | list | `GET /v1/catalog` |
//! | start | `POST /v1/lease-requests`, then `GET` it until granted |
//! | keep | `POST /v1/leases/<id>/renew` |
//! | stop | `DELETE /v1/leases/<id>` |
//! | Android screen and input | `adb` through `POST /v1/leases/<id>/exec` |
//! | iOS screen | `simctl io … screenshot <file>` through `exec`, then `GET …/files/<file>` |
//! | iOS input | the socket at `/v1/leases/<id>/input` |
//! | iOS rotate | `POST /v1/leases/<id>/rotate` |

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use base64::Engine;
use image::DynamicImage;
use rein_protocol::{
    DeviceInput, DeviceKind, DeviceLease, DevicePlatform, DeviceState, DeviceSummary, ProtoError,
    ProtoErrorCode,
};
use reqwest::Method;
use serde_json::{Value, json};
use tokio::sync::{Notify, OnceCell, oneshot, watch};
use url::Url;

use super::http::{Api, ApiError, Call};
use super::{Ended, Listed, RemoteDaemon, decode_image, input_socket, next_run, not_running};
use crate::devices::command::{self, ToolOutput};
use crate::devices::{agent_cli, input_error, not_found, parse, proto, tool_failed};

/// The lease time asked for: how long a device stays taken once rein is gone.
const TTL: Duration = Duration::from_secs(5 * 60);
/// How long a listing of the pool is used.
const CATALOG_FRESH: Duration = Duration::from_secs(60);
/// How long a pool that failed is left alone.
const CATALOG_RETRY: Duration = Duration::from_secs(20);
/// How long listing the pool may take.
const CATALOG_TIMEOUT: Duration = Duration::from_secs(12);
/// How long one read of a lease request waits for a change, in seconds.
const REQUEST_WAIT: &str = "20";
/// How long a device may be waited for: the queue, its creation and boot.
const GRANT_LIMIT: Duration = Duration::from_secs(20 * 60);
/// How long a stop waits for the device to be given back.
const STOP_WAIT: Duration = Duration::from_secs(25);
/// How long connecting an agent's command may take: the first one on an iOS
/// worker builds a test runner.
const LINK_TIMEOUT: Duration = Duration::from_secs(7 * 60);
/// The screenshot's name in the lease's folder on the worker.
const SHOT: &str = "rein-screen.jpg";
/// How long the reason a lease failed is shown.
const FAILURE_SHOWN: Duration = Duration::from_secs(10 * 60);

/// The limits a person set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Setup {
    /// The worker's or gateway's address.
    pub url: Url,
    /// How long one lease is renewed, in minutes.
    pub max_minutes: u32,
    /// How many devices may be leased at once.
    pub max_leases: u32,
}

/// One device model the pool offers.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Model {
    platform: DevicePlatform,
    name: String,
    os: Option<String>,
}

/// The pool's models by the slug their devices' ids have.
type Catalog = BTreeMap<String, Model>;

#[derive(Default)]
struct Known {
    catalog: Catalog,
    error: Option<String>,
    tried: Option<Instant>,
}

/// A device rein holds.
pub struct Lease {
    id: String,
    platform: DevicePlatform,
    /// The `adb` serial or the Simulator's UDID, on its worker.
    address: String,
    api: Api,
    landscape: AtomicBool,
    /// The agents' own way to the device, made when one first opens it.
    link: OnceCell<RemoteDaemon>,
}

impl std::fmt::Debug for Lease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lease")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        // The handover ended with the lease.
        if let Some(dir) = self.link.get().and_then(|link| link.state_dir.as_ref()) {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

struct Slot {
    /// Tells this lease from the slot's others.
    run: u64,
    model: Model,
    lease: Option<Arc<Lease>>,
    stopping: bool,
    wake: Arc<Notify>,
}

/// One Simlock pool.
pub struct Simlock {
    setup: RwLock<Setup>,
    client: reqwest::Client,
    api: RwLock<Option<Api>>,
    known: Mutex<Known>,
    /// One listing of the pool at a time.
    asking: tokio::sync::Mutex<()>,
    slots: Mutex<BTreeMap<String, Slot>>,
    /// The pool is being removed, so nothing is leased. Read and
    /// changed under `slots`.
    frozen: AtomicBool,
    failures: Mutex<HashMap<String, (Instant, String)>>,
    changed: watch::Sender<u64>,
    ended: Ended,
}

fn word(platform: DevicePlatform) -> &'static str {
    match platform {
        DevicePlatform::Ios => "ios",
        DevicePlatform::Android => "android",
    }
}

fn text(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)?
        .as_str()
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// Reads `GET /v1/catalog`: the phones and tablets some worker can make now.
fn read_catalog(answer: &Value) -> Result<Catalog, String> {
    let platforms = answer["platforms"]
        .as_array()
        .ok_or("the pool sent a catalog rein can't read")?;
    let mut catalog = Catalog::new();
    for entry in platforms {
        let platform = match entry["platform"].as_str() {
            Some("ios") => DevicePlatform::Ios,
            Some("android") => DevicePlatform::Android,
            _ => continue,
        };
        let Some(models) = entry["modelRuntimes"].as_object() else {
            continue;
        };
        for (name, runtimes) in models {
            let Some(newest) = runtimes.as_array().and_then(|list| list.last()) else {
                continue;
            };
            let class = entry["modelClasses"][name].as_str();
            if !matches!(class, None | Some("phone" | "tablet")) {
                continue;
            }
            // Listed, but no connected worker makes it.
            if entry["modelWorkers"][name]
                .as_array()
                .is_some_and(Vec::is_empty)
            {
                continue;
            }
            let mut slug = format!("{}.", word(platform));
            for c in name.chars().map(|c| c.to_ascii_lowercase()) {
                if c.is_ascii_alphanumeric() {
                    slug.push(c);
                } else if !slug.ends_with(['-', '.']) {
                    slug.push('-');
                }
            }
            slug.truncate(80);
            let mut slug = slug.trim_end_matches('-').to_owned();
            while catalog.contains_key(&slug) {
                slug.push('x');
            }
            catalog.insert(
                slug,
                Model {
                    platform,
                    name: name.clone(),
                    os: newest.as_str().map(str::to_owned),
                },
            );
        }
    }
    Ok(catalog)
}

/// A device's id as its model's slug and its number.
fn parse_slot(slot: &str) -> Option<(&str, u32)> {
    let (slug, number) = slot.rsplit_once(':')?;
    let parsed: u32 = number.parse().ok()?;
    (parsed > 0 && parsed.to_string() == number).then_some((slug, parsed))
}

impl Simlock {
    /// Opens the pool. Nothing is asked of it until devices are listed.
    pub fn open(
        client: reqwest::Client,
        setup: Setup,
        token: Option<String>,
        ended: Ended,
    ) -> Arc<Self> {
        let api = token.map(|token| Api::new(client.clone(), setup.url.clone(), token));
        Arc::new(Self {
            setup: RwLock::new(setup),
            client,
            api: RwLock::new(api),
            known: Mutex::default(),
            asking: tokio::sync::Mutex::default(),
            slots: Mutex::default(),
            frozen: AtomicBool::new(false),
            failures: Mutex::default(),
            changed: watch::Sender::new(0),
            ended,
        })
    }

    fn slots(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Slot>> {
        self.slots.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn known(&self) -> std::sync::MutexGuard<'_, Known> {
        self.known.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn setup(&self) -> Setup {
        self.setup.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn api(&self) -> Option<Api> {
        self.api.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Whether it has an access token.
    pub fn has_token(&self) -> bool {
        self.api().is_some()
    }

    fn bump(&self) {
        self.changed.send_modify(|n| *n += 1);
    }

    /// Changes the limits, address and token. `token` is `None` to keep the
    /// saved one, which the caller has checked belongs to the address. A
    /// lease goes on with the token it was made with.
    pub fn update(&self, setup: Setup, token: Option<String>) {
        let mut api = self.api.write().unwrap_or_else(|p| p.into_inner());
        let token = token.or_else(|| api.as_ref().map(|api| api.token().to_owned()));
        *api = token.map(|token| Api::new(self.client.clone(), setup.url.clone(), token));
        drop(api);
        *self.setup.write().unwrap_or_else(|p| p.into_inner()) = setup;
        *self.known() = Known::default();
    }

    /// Keeps devices from being leased until [`Self::thaw`].
    pub fn freeze(&self) {
        let _slots = self.slots();
        self.frozen.store(true, Ordering::SeqCst);
    }

    /// Lets devices be leased again.
    pub fn thaw(&self) {
        let _slots = self.slots();
        self.frozen.store(false, Ordering::SeqCst);
    }

    /// Whether any device is held or waited for.
    pub fn busy(&self) -> bool {
        !self.slots().is_empty()
    }

    /// Asks the pool what it offers, unless it was asked lately.
    pub async fn refresh(&self) {
        let _asking = self.asking.lock().await;
        let fresh = {
            let known = self.known();
            let keep = if known.error.is_some() {
                CATALOG_RETRY
            } else {
                CATALOG_FRESH
            };
            known.tried.is_some_and(|at| at.elapsed() < keep)
        };
        let Some(api) = self.api() else { return };
        if fresh {
            return;
        }
        let answer = api
            .json(Call {
                timeout: CATALOG_TIMEOUT,
                ..Call::new(Method::GET, &["v1", "catalog"])
            })
            .await
            .map_err(|error| error.message)
            .and_then(|answer| read_catalog(&answer));
        let mut known = self.known();
        known.tried = Some(Instant::now());
        match answer {
            Ok(catalog) => {
                known.catalog = catalog;
                known.error = None;
            }
            Err(error) => known.error = Some(error),
        }
    }

    /// The devices as last heard: each lease, and each model that can be
    /// leased.
    pub fn list(&self) -> Listed {
        let setup = self.setup();
        let mut listed = Listed::default();
        if self.api().is_none() {
            listed.error = Some("it has no agent token; add one in Settings → Labs".into());
        }
        let summary = |id: String, model: &Model, state: DeviceState| DeviceSummary {
            id,
            name: model.name.clone(),
            platform: model.platform,
            kind: match model.platform {
                DevicePlatform::Ios => DeviceKind::Simulator,
                DevicePlatform::Android => DeviceKind::Emulator,
            },
            state,
            os_version: match model.platform {
                DevicePlatform::Ios => model.os.as_ref().map(|os| format!("iOS {os}")),
                DevicePlatform::Android => model.os.clone(),
            },
            accepts_input: state == DeviceState::Running,
            avd: None,
            host: None,
            lease: Some(DeviceLease {
                billed: false,
                max_minutes: setup.max_minutes,
                idle_minutes: None,
            }),
        };
        let slots = self.slots();
        for (id, slot) in slots.iter() {
            let state = match (&slot.lease, slot.stopping) {
                (_, true) => DeviceState::Off,
                (Some(_), false) => DeviceState::Running,
                (None, false) => DeviceState::Booting,
            };
            listed.devices.push(summary(id.clone(), &slot.model, state));
        }
        let known = self.known();
        listed.connecting = known.tried.is_none() && listed.error.is_none();
        if listed.error.is_none() {
            listed.error.clone_from(&known.error);
        }
        for (slug, model) in &known.catalog {
            // One more of each model than runs, so a second can be leased.
            let free = (1..)
                .map(|number| format!("{slug}:{number}"))
                .find(|id| !slots.contains_key(id));
            if let Some(id) = free {
                listed.devices.push(summary(id, model, DeviceState::Off));
            }
        }
        drop(known);
        drop(slots);
        let failures = self.failures.lock().unwrap_or_else(|p| p.into_inner());
        listed.problems.extend(
            failures
                .values()
                .filter(|(at, _)| at.elapsed() < FAILURE_SHOWN)
                .map(|(_, why)| why.clone()),
        );
        listed
    }

    /// Why the newest lease of `slot` failed, within `since`.
    pub fn failure(&self, slot: &str, since: Duration) -> Option<String> {
        self.failures
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(slot)
            .filter(|(at, _)| at.elapsed() < since)
            .map(|(_, reason)| reason.clone())
    }

    /// Asks for a lease on `slot`'s model.
    pub async fn start(self: &Arc<Self>, slot: &str) -> Result<(), ProtoError> {
        let (slug, _) = parse_slot(slot).ok_or_else(|| not_found(slot))?;
        self.refresh().await;
        let api = self.api().ok_or_else(|| {
            proto(
                ProtoErrorCode::Unauthorized,
                "No Simlock agent token is saved",
                "Add one in Settings → Labs → Cloud devices and pools",
            )
        })?;
        let model = self.known().catalog.get(slug).cloned();
        let setup = self.setup();
        {
            let mut slots = self.slots();
            if self.frozen.load(Ordering::SeqCst) {
                return Err(proto(
                    ProtoErrorCode::Conflict,
                    "This pool is being removed",
                    "List the devices again",
                ));
            }
            if let Some(existing) = slots.get(slot) {
                return if existing.stopping {
                    Err(proto(
                        ProtoErrorCode::Conflict,
                        "The last one is still being given back",
                        "Try again in a moment",
                    ))
                } else {
                    Ok(())
                };
            }
            let model = model.ok_or_else(|| not_found(slot))?;
            if slots.len() >= setup.max_leases as usize {
                return Err(proto(
                    ProtoErrorCode::Conflict,
                    "As many devices of this pool are leased as you allowed",
                    "Stop one, or raise the limit in Settings → Labs",
                ));
            }
            slots.insert(
                slot.to_owned(),
                Slot {
                    run: next_run(),
                    model,
                    lease: None,
                    stopping: false,
                    wake: Arc::default(),
                },
            );
        }
        self.failures
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(slot);
        self.bump();
        // Its own task: whoever asked may hang up part-way.
        let (tell, told) = oneshot::channel();
        let limit = Duration::from_secs(u64::from(setup.max_minutes) * 60);
        tokio::spawn(Arc::clone(self).hold(slot.to_owned(), api, limit, tell));
        told.await
            .unwrap_or_else(|_| Err(tool_failed("the lease's task ended".into())))
    }

    /// Forgets a slot whose lease ended.
    fn end(&self, slot: &str, failure: Option<String>) {
        let removed = {
            let mut slots = self.slots();
            let removed = slots.remove(slot);
            if let Some(removed) = removed.as_ref().filter(|removed| !removed.stopping) {
                self.ended.tell(slot, removed.run);
            }
            removed
        };
        if let (Some(reason), Some(removed)) = (failure, removed) {
            self.failures
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(
                    slot.to_owned(),
                    (Instant::now(), format!("{}: {reason}", removed.model.name)),
                );
        }
        self.bump();
    }

    fn stopping(&self, slot: &str) -> bool {
        self.slots().get(slot).is_none_or(|slot| slot.stopping)
    }

    /// Waits, unless the slot is told to stop (now or before).
    async fn pause(&self, slot: &str, wait: Duration) {
        let wake = self.slots().get(slot).map(|slot| Arc::clone(&slot.wake));
        if let Some(wake) = wake {
            let _ = tokio::time::timeout(wait, wake.notified()).await;
        }
    }

    /// One lease from its request to its end.
    async fn hold(
        self: Arc<Self>,
        slot: String,
        api: Api,
        limit: Duration,
        tell: oneshot::Sender<Result<(), ProtoError>>,
    ) {
        let Some(model) = self.slots().get(&slot).map(|slot| slot.model.clone()) else {
            return;
        };
        // The same key again answers with the same request, never a second
        // device.
        let key = uuid::Uuid::now_v7().to_string();
        let body = json!({
            "platform": word(model.platform),
            "device": model.name,
            "ttlMs": TTL.as_millis() as u64,
            "label": "rein",
        });
        let mut tries = 0;
        let request = loop {
            let asked = api
                .json(Call {
                    body: Some(body.clone()),
                    header: Some(("Idempotency-Key", key.as_str())),
                    ..Call::new(Method::POST, &["v1", "lease-requests"])
                })
                .await;
            tries += 1;
            match asked {
                Ok(answer) => break answer["request"].clone(),
                Err(error) if error.refused() || tries >= 3 => {
                    self.end(&slot, None);
                    let _ = tell.send(Err(lease_failed(&error)));
                    return;
                }
                Err(_) => tokio::time::sleep(Duration::from_secs(1)).await,
            }
        };
        let _ = tell.send(Ok(()));
        match self.granted(&slot, &api, request).await {
            Ok(Some(lease)) => {
                let failure = self.keep(&slot, lease, limit).await;
                self.end(&slot, failure);
            }
            Ok(None) => self.end(&slot, None),
            Err(reason) => self.end(&slot, Some(reason)),
        }
    }

    /// Waits for `request` to become a lease. `None` when it was cancelled.
    async fn granted(
        &self,
        slot: &str,
        api: &Api,
        mut request: Value,
    ) -> Result<Option<Lease>, String> {
        let id = text(&request, "id").ok_or("the pool did not say which request it took")?;
        let path = ["v1", "lease-requests", id.as_str()];
        let asked = Instant::now();
        let mut cancel = true;
        loop {
            match request["state"].as_str() {
                Some("granted") => return read_lease(api, &request["lease"]).map(Some),
                Some("cancelled") => return Ok(None),
                Some("failed") => {
                    return Err(text(&request["error"], "message")
                        .unwrap_or_else(|| "the pool could not lease it".into()));
                }
                _ => {}
            }
            let late = asked.elapsed() > GRANT_LIMIT;
            if cancel && (late || self.stopping(slot)) {
                match api.json(Call::new(Method::DELETE, &path)).await {
                    Ok(_) if late => return Err("no device was free in time".into()),
                    Ok(_) => return Ok(None),
                    Err(error) if error.gone() => return Ok(None),
                    // Being made already: it is granted, then given back.
                    Err(error) if error.refused() => cancel = false,
                    Err(_) => {}
                }
            }
            let query = [("wait", REQUEST_WAIT)];
            let read = api.json(Call {
                query: &query,
                timeout: Duration::from_secs(40),
                ..Call::new(Method::GET, &path)
            });
            // A stop does not wait out the poll.
            let wake = self.slots().get(slot).map(|slot| Arc::clone(&slot.wake));
            let answer = match wake {
                Some(wake) if cancel => tokio::select! {
                    answer = read => answer,
                    () = wake.notified() => continue,
                },
                _ => read.await,
            };
            match answer {
                Ok(answer) => request = answer["request"].clone(),
                Err(error) if error.gone() => {
                    return Err("the pool forgot the request".into());
                }
                Err(error) if error.refused() => return Err(error.message),
                // The request goes on without us; ask again.
                Err(_) => self.pause(slot, Duration::from_secs(5)).await,
            }
        }
    }

    /// Renews `lease` until it is stopped, ends, or reaches `limit`. Says
    /// why, when nobody asked for it.
    async fn keep(&self, slot: &str, lease: Lease, limit: Duration) -> Option<String> {
        let lease = Arc::new(lease);
        if let Some(slot) = self.slots().get_mut(slot) {
            slot.lease = Some(Arc::clone(&lease));
        }
        self.bump();
        let started = Instant::now();
        let mut held_until = Instant::now() + TTL;
        let renew = ["v1", "leases", lease.id.as_str(), "renew"];
        loop {
            let left = limit.saturating_sub(started.elapsed());
            if self.stopping(slot) || left.is_zero() {
                break;
            }
            self.pause(slot, (TTL / 3).min(left)).await;
            if self.stopping(slot) {
                break;
            }
            match lease.api.json(Call::new(Method::POST, &renew)).await {
                Ok(_) => held_until = Instant::now() + TTL,
                Err(error) if error.gone() => return Some("the pool ended the lease".into()),
                Err(error) if Instant::now() > held_until => {
                    return Some(format!("the lease could not be renewed: {error}"));
                }
                Err(error) => tracing::debug!(%error, "a Simlock lease was not renewed"),
            }
        }
        let asked = self.stopping(slot);
        self.stop_later(slot, None);
        let release = ["v1", "leases", lease.id.as_str()];
        loop {
            match lease.api.json(Call::new(Method::DELETE, &release)).await {
                Ok(_) => break,
                Err(error) if error.gone() => break,
                // Not renewed any more, so by now it has ended.
                Err(_) if Instant::now() > held_until => break,
                Err(error) => {
                    tracing::warn!(%error, "a Simlock lease could not be given back yet");
                    tokio::time::sleep(Duration::from_secs(10)).await;
                }
            }
        }
        (!asked).then(|| "it was given back at the time limit you set".to_owned())
    }

    /// Has `slot`'s lease given back by its task, and answers its number.
    /// With `run`, only while that is the slot's lease. Whatever held the
    /// device has lost it once the lock is let go.
    fn stop_later(&self, slot: &str, run: Option<u64>) -> Option<u64> {
        let mut slots = self.slots();
        let entry = slots
            .get_mut(slot)
            .filter(|entry| run.is_none_or(|run| run == entry.run))?;
        let run = entry.run;
        let wake = Arc::clone(&entry.wake);
        if !std::mem::replace(&mut entry.stopping, true) {
            self.ended.tell(slot, run);
        }
        drop(slots);
        wake.notify_one();
        self.bump();
        Some(run)
    }

    /// Gives `slot`'s device back, or stops waiting for one. With `run`,
    /// only that lease's.
    pub async fn stop(&self, slot: &str, run: Option<u64>) -> Result<(), ProtoError> {
        let mut changed = self.changed.subscribe();
        let run = self.stop_later(slot, run).ok_or_else(not_running)?;
        let gone = async {
            // The slot may have its next lease by the time this looks.
            while self.slots().get(slot).is_some_and(|now| now.run == run) {
                if changed.changed().await.is_err() {
                    return;
                }
            }
        };
        tokio::time::timeout(STOP_WAIT, gone).await.map_err(|_| {
            proto(
                ProtoErrorCode::Internal,
                "The pool has not confirmed that it took the device back",
                "rein keeps trying; the lease ends by itself within five minutes",
            )
        })
    }

    /// Gives every device back.
    pub fn stop_all(&self) {
        let slots: Vec<String> = self.slots().keys().cloned().collect();
        for slot in slots {
            self.stop_later(&slot, None);
        }
    }

    /// The lease that runs in `slot`, and its number.
    pub fn running(&self, slot: &str) -> Option<(u64, Arc<Lease>)> {
        self.slots()
            .get(slot)
            .filter(|slot| !slot.stopping)
            .and_then(|slot| Some((slot.run, slot.lease.clone()?)))
    }
}

fn read_lease(api: &Api, lease: &Value) -> Result<Lease, String> {
    let missing = || "the pool granted a lease rein can't read".to_owned();
    let id = text(lease, "id").ok_or_else(missing)?;
    let platform = match lease["platform"].as_str() {
        Some("ios") => DevicePlatform::Ios,
        Some("android") => DevicePlatform::Android,
        _ => return Err(missing()),
    };
    let address = match platform {
        DevicePlatform::Ios => text(lease, "udid").or_else(|| text(lease, "address")),
        DevicePlatform::Android => text(lease, "address"),
    }
    // It becomes an argument of `adb` and `simctl`.
    .filter(|address| parse::plausible_id(address))
    .ok_or_else(missing)?;
    Ok(Lease {
        id,
        platform,
        address,
        api: api.clone(),
        landscape: AtomicBool::new(false),
        link: OnceCell::new(),
    })
}

fn lease_failed(error: &ApiError) -> ProtoError {
    let (code, hint) = match (error.status, error.code.as_deref()) {
        (Some(401 | 403), _) => (
            ProtoErrorCode::Unauthorized,
            "Save a new agent token for this pool in Settings → Labs",
        ),
        (_, Some("REQUESTER_ALREADY_LEASED")) => (
            ProtoErrorCode::Conflict,
            "A token holds one device at a time unless the pool's lease.maxPerRequester is higher",
        ),
        _ => (
            ProtoErrorCode::InvalidRequest,
            "Check the pool with simlock status, then try again",
        ),
    };
    proto(code, format!("The pool did not lease it: {error}"), hint)
}

/// Reads the Server-Sent Events of an `exec` that ended: what the command
/// wrote, or why it failed.
fn read_exec(tool: &str, body: &[u8]) -> Result<Vec<u8>, String> {
    let body = String::from_utf8_lossy(body);
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut event = "";
    for line in body.lines() {
        if let Some(name) = line.strip_prefix("event:") {
            event = name.trim();
            continue;
        }
        let Some(data) = line.strip_prefix("data:") else {
            continue;
        };
        let data: Value = serde_json::from_str(data.trim())
            .map_err(|_| format!("{tool}: the pool's answer can't be read"))?;
        match event {
            "output" => {
                let chunk = data["chunk"].as_str().unwrap_or_default();
                let bytes = if data["encoding"] == "base64" {
                    base64::engine::general_purpose::STANDARD
                        .decode(chunk)
                        .map_err(|_| format!("{tool}: the pool's answer can't be read"))?
                } else {
                    chunk.as_bytes().to_vec()
                };
                if data["stream"] == "stderr" {
                    stderr.extend(bytes);
                } else {
                    stdout.extend(bytes);
                }
            }
            "exit" if data["exitCode"] == 0 => return Ok(stdout),
            "exit" => {
                let words = String::from_utf8_lossy(&stderr);
                let last = words.lines().map(str::trim).rfind(|line| !line.is_empty());
                return Err(match last {
                    Some(last) => format!("{tool}: {}", last.chars().take(300).collect::<String>()),
                    None => format!("{tool} failed ({})", data["exitCode"]),
                });
            }
            "error" => {
                let message = data["error"]["message"].as_str().unwrap_or("it failed");
                return Err(format!(
                    "{tool}: {}",
                    message.chars().take(300).collect::<String>()
                ));
            }
            _ => {}
        }
    }
    Err(format!("{tool}: the pool stopped answering"))
}

impl Lease {
    /// What the pool runs it on.
    pub fn platform(&self) -> DevicePlatform {
        self.platform
    }

    /// Its `adb` serial or UDID, as `exec` accepts it.
    pub fn address(&self) -> &str {
        &self.address
    }

    /// Runs `adb` (or `simctl`, as `xcrun simctl …`) against the device, on
    /// its worker.
    pub async fn exec(
        &self,
        program: &Path,
        args: &[String],
        timeout: Duration,
    ) -> Result<ToolOutput, String> {
        let (tool, args) = match (program.to_str(), args.split_first()) {
            (Some("adb"), _) => ("adb", args),
            (Some("xcrun"), Some((first, rest))) if first == "simctl" => ("simctl", rest),
            _ => return Err("a pool only runs adb and simctl".into()),
        };
        let path = ["v1", "leases", self.id.as_str(), "exec"];
        let body = self
            .api
            .bytes(Call {
                body: Some(json!({"tool": tool, "args": args, "output": "bytes"})),
                // On top of the tool's own time: the way there and back.
                timeout: timeout + Duration::from_secs(10),
                ..Call::new(Method::POST, &path)
            })
            .await
            .map_err(|error| error.message)?;
        read_exec(tool, &body).map(|stdout| ToolOutput { stdout })
    }

    /// An iOS Simulator's screen now. `simctl` only writes to a file, so it
    /// goes through the lease's folder.
    pub async fn still(&self) -> Result<DynamicImage, String> {
        let args = [
            "simctl",
            "io",
            &self.address,
            "screenshot",
            "--type=jpeg",
            SHOT,
        ]
        .map(str::to_owned);
        self.exec(Path::new("xcrun"), &args, Duration::from_secs(15))
            .await?;
        let path = ["v1", "leases", self.id.as_str(), "files", SHOT];
        let bytes = self
            .api
            .bytes(Call::new(Method::GET, &path))
            .await
            .map_err(|error| error.message)?;
        decode_image(bytes).await
    }

    /// Sends one input to an iOS Simulator.
    pub async fn input(&self, input: &DeviceInput) -> Result<(), ProtoError> {
        let id = self.id.as_str();
        if matches!(input, DeviceInput::Rotate) {
            let landscape = !self.landscape.load(Ordering::SeqCst);
            let to = if landscape {
                "landscape_left"
            } else {
                "portrait"
            };
            self.api
                .json(Call {
                    body: Some(json!({"orientation": to})),
                    ..Call::new(Method::POST, &["v1", "leases", id, "rotate"])
                })
                .await
                .map_err(|error| tool_failed(error.message))?;
            self.landscape.store(landscape, Ordering::SeqCst);
            return Ok(());
        }
        let steps = input_socket::steps(input, false).map_err(input_error)?;
        let url = self.api.socket_url(&["v1", "leases", id, "input"], &[]);
        input_socket::send(&url, self.api.token(), &steps)
            .await
            .map_err(|error| {
                proto(
                    ProtoErrorCode::Internal,
                    error,
                    "The pool's operator has to turn on capabilities.input.enabled",
                )
            })
    }

    /// The way an agent's own command reaches the device. Made once, with
    /// `program`, the `agent-device` here. It is one session in one state
    /// folder, bound to the lease: closing it would give the device back. So
    /// the lease keeps it, and the hub hands it to one thread at a time.
    pub async fn link(&self, program: PathBuf, dir: PathBuf) -> Result<RemoteDaemon, String> {
        self.link
            .get_or_try_init(|| self.make_link(&program, &dir))
            .await
            .cloned()
    }

    /// Asks for a handover, a secret for this lease alone, and connects
    /// `program` with it as Simlock documents: `connect proxy`, then `open`.
    async fn make_link(&self, program: &Path, dir: &Path) -> Result<RemoteDaemon, String> {
        let path = ["v1", "leases", self.id.as_str(), "handovers"];
        let answer = self
            .api
            .json(Call::new(Method::POST, &path))
            .await
            .map_err(|error| error.message)?;
        let token = text(&answer, "secret").ok_or("the pool gave no handover")?;
        agent_cli::private_dir(dir).map_err(|error| error.to_string())?;
        let daemon = RemoteDaemon {
            // `connect` keeps the address in the state folder.
            url: None,
            token,
            bound: Vec::new(),
            session: Some("rein".into()),
            state_dir: Some(dir.to_owned()),
            holds_lease: true,
        };
        let farm = self.api.url(&["v1", "agent-device"], &[]).to_string();
        let calls: [&[&str]; 2] = [
            &["connect", "proxy", "--daemon-base-url", &farm],
            // On a handed-over lease it takes no device.
            &["open"],
        ];
        for call in calls {
            let mut run = tokio::process::Command::new(program);
            run.args(call).args(["--session", "rein"]);
            agent_cli::remote_environment(&mut run, &daemon, dir);
            if let Err(error) = command::output(run, LINK_TIMEOUT).await {
                let _ = std::fs::remove_dir_all(dir);
                return Err(error);
            }
        }
        Ok(daemon)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_catalog_offers_phones_and_tablets_a_worker_can_make() {
        let catalog = read_catalog(&json!({"platforms": [
            {
                "platform": "ios",
                "modelRuntimes": {
                    "iPhone 17 Pro": ["26.0", "27.0"],
                    "Apple TV 4K": ["27.0"],
                    "iPhone 12": []
                },
                "modelClasses": {"iPhone 17 Pro": "phone", "Apple TV 4K": "tv"}
            },
            {
                "platform": "android",
                "modelRuntimes": {"Pixel 9": ["36"], "Pixel 8": ["36"]},
                "modelWorkers": {"Pixel 9": ["worker-a"], "Pixel 8": []}
            },
            {"platform": "harmony", "modelRuntimes": {"X": ["1"]}}
        ]}))
        .unwrap();
        let ids: Vec<_> = catalog.keys().map(String::as_str).collect();
        assert_eq!(ids, ["android.pixel-9", "ios.iphone-17-pro"]);
        assert_eq!(catalog["ios.iphone-17-pro"].os.as_deref(), Some("27.0"));
        assert!(
            catalog
                .keys()
                .all(|id| parse::plausible_id(&format!("{id}:1")))
        );
        assert!(read_catalog(&json!({})).is_err());
    }

    #[test]
    fn a_slot_is_a_model_and_a_plain_number() {
        assert_eq!(
            parse_slot("ios.iphone-17-pro:2"),
            Some(("ios.iphone-17-pro", 2))
        );
        for bad in ["ios.iphone", "ios.iphone:0", "ios.iphone:02", "ios.iphone:"] {
            assert_eq!(parse_slot(bad), None, "{bad}");
        }
    }

    #[test]
    fn an_exec_gives_its_bytes_or_the_tools_last_words() {
        let ok = "event: output\ndata: {\"chunk\":\"iVBO\",\"stream\":\"stdout\",\"encoding\":\"base64\"}\n\nevent: exit\ndata: {\"exitCode\":0}\n\n";
        assert_eq!(read_exec("adb", ok.as_bytes()).unwrap(), [0x89, b'P', b'N']);
        let failed = "event: output\ndata: {\"chunk\":\"error: closed\\n\",\"stream\":\"stderr\"}\n\nevent: exit\ndata: {\"exitCode\":1}\n\n";
        assert_eq!(
            read_exec("adb", failed.as_bytes()).unwrap_err(),
            "adb: error: closed"
        );
        let refused = "event: error\ndata: {\"error\":{\"code\":\"EXEC_TIMEOUT\",\"message\":\"too long\"}}\n\n";
        assert_eq!(
            read_exec("adb", refused.as_bytes()).unwrap_err(),
            "adb: too long"
        );
        // Cut short: never taken for a whole picture.
        assert!(read_exec("adb", &ok.as_bytes()[..60]).is_err());
        assert!(read_exec("adb", b"").is_err());
    }
}
