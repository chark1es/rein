//! Expo Simulators: cloud simulators and emulators (ADR-153).
//!
//! rein uses Expo's documented REST API
//! (<https://docs.expo.dev/eas/simulators/reference/rest-api>) with an access
//! token a person saved, and the preview host each session runs. A session is
//! billed until it stops, so:
//!
//! - every session has the person's own time limits, which Expo enforces even
//!   when rein is gone;
//! - each is written to a file by its unique name *before* Expo is asked for
//!   it, so whatever happens next, a later rein finds it;
//! - one whose creation got no clear answer is looked for by that name and
//!   stopped;
//! - that one is to be stopped is in the file too, before Expo is asked to:
//!   a later rein goes on stopping it and never takes it up again;
//! - it counts against the limit until Expo says it ended;
//! - until then the provider can't be removed, nor its token replaced unless
//!   Expo keeps refusing that for every session there is: a later rein needs
//!   both to stop them.
//!
//! rein never touches a session it did not start.
//!
//! A device's id is a slot (`ios-1`): it stays the same from off to running,
//! and is offered again once its session has ended.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use image::DynamicImage;
use rein_protocol::{
    DeviceInput, DeviceKey, DeviceKind, DeviceLease, DevicePlatform, DeviceState, DeviceSummary,
    ProtoError, ProtoErrorCode,
};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Notify, oneshot, watch};
use url::Url;

use super::http::{self, Api, ApiError, Call};
use super::{Ended, Listed, RemoteDaemon, decode_image, input_socket, next_run, not_running};
use crate::devices::command::InputError;
use crate::devices::{InputOrigin, input_error, not_found, proto, tool_failed};

/// Expo's API.
pub const API: &str = "https://api.expo.dev";
/// The path of its session endpoints.
const SESSIONS: [&str; 2] = ["v2", "device-run-sessions"];
/// How often a starting session is read, as Expo asks.
pub const STARTING_POLL: Duration = Duration::from_secs(5);
/// How often a running session is checked: it ends on its own at its limits.
const RUNNING_POLL: Duration = Duration::from_secs(15);
/// How long a session may take to start, its wait in Expo's queue included.
const START_LIMIT: Duration = Duration::from_secs(30 * 60);
/// How long a session Expo calls ready may go without showing a screen: it
/// is billed by then.
const READY_LIMIT: Duration = Duration::from_secs(3 * 60);
/// The code of an answer that will not change.
const NO_SCREEN: &str = "no_screen";
/// How long the reason a session failed is shown.
const FAILURE_SHOWN: Duration = Duration::from_secs(10 * 60);
/// How long after its creation an unlisted session was never made.
const NEVER_MADE_AFTER: Duration = Duration::from_secs(5 * 60);
/// How long a stop waits for Expo to say the session ended.
const STOP_WAIT: Duration = Duration::from_secs(25);
/// How long an agent waits after a failed start before it may start another.
const AGENT_RETRY: Duration = Duration::from_secs(2 * 60);
/// How long one still may take.
const STILL_TIMEOUT: Duration = Duration::from_secs(20);
/// The stream first repeats a still it kept; the one after it is new.
const FRESH_STILL: Duration = Duration::from_millis(500);

/// The limits and project a person set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Setup {
    /// The Expo project.
    pub app_id: String,
    /// The longest a session runs, in minutes.
    pub max_minutes: u32,
    /// The longest it runs without input, in minutes.
    pub idle_minutes: u32,
    /// How many may run at once.
    pub max_sessions: u32,
    /// Whether an agent may start one on its own.
    pub agents_may_start: bool,
}

/// One session rein asked for, as the file holds it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    slot: String,
    platform: DevicePlatform,
    /// Its name at Expo, unlike any other.
    name: String,
    app_id: String,
    /// Expo's id; absent while its creation has no answer.
    #[serde(default)]
    session_id: Option<String>,
    /// Milliseconds since 1970.
    created_at: i64,
    /// It is to be stopped, and stays so until Expo says it ended.
    #[serde(default)]
    stopping: bool,
}

impl Record {
    fn age(&self) -> Duration {
        let now = chrono::Utc::now().timestamp_millis();
        Duration::from_millis(u64::try_from(now - self.created_at).unwrap_or(0))
    }
}

/// A session that runs.
pub struct Session {
    platform: DevicePlatform,
    preview: Api,
    /// The device's id on the preview host (iOS).
    udid: String,
    /// The simulator model Expo says it is.
    model: Option<String>,
    daemon: Option<(String, String)>,
    landscape: AtomicBool,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("platform", &self.platform)
            .finish_non_exhaustive()
    }
}

struct Slot {
    /// Tells this session from the slot's others.
    run: u64,
    record: Record,
    running: Option<Arc<Session>>,
    /// When Expo first called it ready.
    ready: Option<Instant>,
    /// Its task is in a [`Round`], whose answers are not in `refused` yet.
    asking: bool,
    /// When Expo first and last refused the saved token for this session.
    /// Absent once the token worked for it again, or was replaced.
    refused: Option<(Instant, Instant)>,
    /// Wakes the slot's task.
    wake: Arc<Notify>,
}

impl Slot {
    fn new(record: Record) -> Self {
        Self {
            run: next_run(),
            record,
            running: None,
            ready: None,
            asking: false,
            refused: None,
            wake: Arc::default(),
        }
    }

    /// Whether the saved token is no use for this session: Expo went on
    /// refusing it for at least `settled`, and nothing under way can still
    /// say otherwise. One refusal may be a passing fault of Expo's.
    fn out_of_reach(&self, settled: Duration) -> bool {
        !self.asking
            && self
                .refused
                .is_some_and(|(first, last)| last.duration_since(first) >= settled)
    }
}

/// One Expo Simulators provider.
pub struct Eas {
    setup: RwLock<Setup>,
    /// Absent until a token is saved.
    api: RwLock<Option<Api>>,
    base: Url,
    client: reqwest::Client,
    ledger: PathBuf,
    /// The file lacks something `slots` has: it could not be written.
    unwritten: AtomicBool,
    /// The provider is being removed or its token replaced, so no session
    /// starts and no [`Round`] begins. Read and changed under `slots`.
    frozen: AtomicBool,
    slots: Mutex<BTreeMap<String, Slot>>,
    /// Why the newest session of a slot failed, and when.
    failures: Mutex<HashMap<String, (Instant, String)>>,
    /// Bumped whenever a slot changes.
    changed: watch::Sender<u64>,
    poll: Duration,
    ended: Ended,
}

/// What a slot's task does next.
enum Next {
    After(Duration),
    Done,
}

/// What Expo made of the token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    Works,
    Refused,
}

/// What a slot's task asks Expo in one go, about its one session and with one
/// token.
struct Round {
    api: Api,
    /// The first answer that says whether the token is any use for the
    /// session; absent when none did, as while Expo can't be reached. A stop
    /// is asked for before anything else, so a token that may read a session
    /// but not stop it counts as refused.
    verdict: Option<Verdict>,
}

impl Round {
    fn heard(&mut self, verdict: Verdict) {
        self.verdict.get_or_insert(verdict);
    }

    async fn ask(&mut self, call: Call<'_>) -> Result<Value, ApiError> {
        let answer = self.api.json(call).await;
        match &answer {
            Ok(_) => self.heard(Verdict::Works),
            Err(error) if matches!(error.status, Some(401 | 403)) => self.heard(Verdict::Refused),
            Err(_) => {}
        }
        answer
    }
}

/// `ios-2` as its platform and number.
fn parse_slot(slot: &str) -> Option<(DevicePlatform, u32)> {
    let (platform, number) = slot.split_once('-')?;
    let platform = match platform {
        "ios" => DevicePlatform::Ios,
        "android" => DevicePlatform::Android,
        _ => return None,
    };
    let number: u32 = number.parse().ok()?;
    // Only the form `slot_id` gives.
    (number > 0 && slot_id(platform, number) == slot).then_some((platform, number))
}

fn slot_id(platform: DevicePlatform, number: u32) -> String {
    match platform {
        DevicePlatform::Ios => format!("ios-{number}"),
        DevicePlatform::Android => format!("android-{number}"),
    }
}

/// Whether Expo says that `session` ended.
fn is_over(session: &Value) -> bool {
    matches!(session["status"].as_str(), Some("stopped" | "errored"))
}

fn text(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)?
        .as_str()
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

impl Eas {
    /// Opens the provider and goes on with the sessions a previous rein
    /// left in `ledger`: they are watched again, or stopped when `wanted` is
    /// false or a stop was under way.
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        client: reqwest::Client,
        base: Url,
        ledger: PathBuf,
        setup: Setup,
        token: Option<String>,
        wanted: bool,
        poll: Duration,
        ended: Ended,
    ) -> Arc<Self> {
        let records: Vec<Record> = match std::fs::read(&ledger) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
                tracing::warn!(%error, path = %ledger.display(), "the record of Expo sessions can't be read; Expo stops them at their limits");
                Vec::new()
            }),
            Err(_) => Vec::new(),
        };
        let this = Arc::new(Self {
            setup: RwLock::new(setup),
            api: RwLock::new(token.map(|token| Api::new(client.clone(), base.clone(), token))),
            base,
            client,
            ledger,
            unwritten: AtomicBool::new(false),
            frozen: AtomicBool::new(false),
            slots: Mutex::new(BTreeMap::new()),
            failures: Mutex::new(HashMap::new()),
            changed: watch::Sender::new(0),
            poll,
            ended,
        });
        if tokio::runtime::Handle::try_current().is_ok() && !records.is_empty() {
            let mut slots = this.slots();
            for mut record in records {
                // Nobody was told a session without an id started.
                record.stopping |= !wanted || record.session_id.is_none();
                slots.insert(record.slot.clone(), Slot::new(record));
            }
            // Which ones are to stop is written before Expo is asked.
            this.write_or_log(&slots);
            let ids: Vec<String> = slots.keys().cloned().collect();
            drop(slots);
            for slot in ids {
                tokio::spawn(Arc::clone(&this).follow(slot));
            }
        }
        this
    }

    fn slots(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Slot>> {
        self.slots.lock().unwrap_or_else(|p| p.into_inner())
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

    /// Changes the limits, project and token for the sessions started next.
    /// Running ones keep their own. A token needs [`Self::freeze_for`] first.
    pub fn update(&self, setup: Setup, token: Option<String>) {
        *self.setup.write().unwrap_or_else(|p| p.into_inner()) = setup;
        let mut slots = self.slots();
        if let Some(token) = token.filter(|token| !self.uses(token)) {
            *self.api.write().unwrap_or_else(|p| p.into_inner()) =
                Some(Api::new(self.client.clone(), self.base.clone(), token));
            // What Expo refused was the old one.
            for slot in slots.values_mut() {
                slot.refused = None;
            }
        }
        // A session that could not be stopped may be stoppable now.
        for slot in slots.values() {
            slot.wake.notify_one();
        }
    }

    /// Keeps sessions from starting until [`Self::thaw`], for a change that
    /// must not meet one. Fails, and changes nothing, while Expo has not
    /// confirmed that every session ended; one whose creation is under way
    /// counts too.
    pub fn freeze(&self) -> bool {
        let slots = self.slots();
        let idle = slots.is_empty();
        if idle {
            self.frozen.store(true, Ordering::SeqCst);
        }
        idle
    }

    /// [`Self::freeze`] for taking `token` into use. Fails, and changes
    /// nothing, when that would replace one that may still stop a session:
    /// the session may be out of the new one's reach, and a later rein only
    /// has the new one.
    ///
    /// Until [`Self::thaw`] nothing is asked with the old token either. So
    /// what this went by stays true until the new one is in its place, and
    /// no late answer to the old one is held against the new one.
    pub fn freeze_for(&self, token: &str) -> bool {
        let slots = self.slots();
        let free = !self.has_token()
            || self.uses(token)
            || slots.values().all(|slot| slot.out_of_reach(self.poll));
        if free {
            self.frozen.store(true, Ordering::SeqCst);
        }
        free
    }

    /// Lets sessions start, and their tasks ask Expo, again.
    pub fn thaw(&self) {
        let slots = self.slots();
        self.frozen.store(false, Ordering::SeqCst);
        for slot in slots.values() {
            slot.wake.notify_one();
        }
    }

    /// Whether `token` is the saved one.
    fn uses(&self, token: &str) -> bool {
        self.api().is_some_and(|api| api.token() == token)
    }

    /// Ends the round of `slot`'s task that began in [`Self::step`].
    fn settle(&self, slot: &str, run: u64, verdict: Option<Verdict>) {
        let mut slots = self.slots();
        let Some(entry) = slots.get_mut(slot).filter(|entry| entry.run == run) else {
            return;
        };
        entry.asking = false;
        match verdict {
            Some(Verdict::Works) => entry.refused = None,
            Some(Verdict::Refused) => {
                let now = Instant::now();
                entry.refused.get_or_insert((now, now)).1 = now;
            }
            None => {}
        }
    }

    /// Writes the sessions rein is responsible for. Takes them locked, so the
    /// file never gets an older state after a newer one, and nobody acts on
    /// a change before it is written.
    fn write(&self, slots: &BTreeMap<String, Slot>) -> Result<(), String> {
        let written = self.write_file(slots);
        self.unwritten.store(written.is_err(), Ordering::SeqCst);
        written
    }

    fn write_file(&self, slots: &BTreeMap<String, Slot>) -> Result<(), String> {
        let records: Vec<&Record> = slots.values().map(|slot| &slot.record).collect();
        if records.is_empty() {
            return match std::fs::remove_file(&self.ledger) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    Err(error.to_string())
                }
                _ => Ok(()),
            };
        }
        let bytes = serde_json::to_vec_pretty(&records).map_err(|error| error.to_string())?;
        crate::rewind::write_atomic(&self.ledger, &bytes)
    }

    /// [`Self::write`], where the work goes on without the file: a session
    /// is stopped all the same, and its task writes again before each step.
    fn write_or_log(&self, slots: &BTreeMap<String, Slot>) {
        if let Err(error) = self.write(slots) {
            tracing::warn!(%error, "the record of Expo sessions could not be written");
        }
    }

    fn fail(&self, slot: &str, reason: &str) {
        self.failures
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(slot.to_owned(), (Instant::now(), reason.to_owned()));
    }

    /// Why the newest session of `slot` failed, within `since`.
    pub fn failure(&self, slot: &str, since: Duration) -> Option<String> {
        self.failures
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(slot)
            .filter(|(at, _)| at.elapsed() < since)
            .map(|(_, reason)| reason.clone())
    }

    /// The devices it has now: each session, and one that can be started for
    /// each platform while there is room. Asks nothing of Expo.
    pub fn list(&self) -> Listed {
        let setup = self.setup();
        let mut listed = Listed::default();
        let slots = self.slots();
        if self.api().is_none() && slots.is_empty() {
            listed.error = Some("it has no access token; add one in Settings → Labs".into());
            return listed;
        }
        let summary = |id: &str,
                       platform: DevicePlatform,
                       state: DeviceState,
                       model: Option<&str>| DeviceSummary {
            id: id.to_owned(),
            name: match (platform, model) {
                (DevicePlatform::Ios, None) => "Expo iPhone".to_owned(),
                (DevicePlatform::Android, None) => "Expo Android".to_owned(),
                (_, Some(model)) => format!("{} (Expo)", model.replace('_', " ")),
            },
            platform,
            kind: match platform {
                DevicePlatform::Ios => DeviceKind::Simulator,
                DevicePlatform::Android => DeviceKind::Emulator,
            },
            state,
            os_version: None,
            accepts_input: state == DeviceState::Running,
            avd: None,
            host: None,
            lease: Some(DeviceLease {
                billed: true,
                max_minutes: setup.max_minutes,
                idle_minutes: Some(setup.idle_minutes),
            }),
        };
        for (id, slot) in slots.iter() {
            let state = match (&slot.running, slot.record.stopping) {
                (_, true) => DeviceState::Off,
                (Some(_), false) => DeviceState::Running,
                (None, false) => DeviceState::Booting,
            };
            let model = slot.running.as_ref().and_then(|run| run.model.as_deref());
            listed
                .devices
                .push(summary(id, slot.record.platform, state, model));
            if slot.record.stopping {
                listed.problems.push(format!(
                    "{} may still run and be billed until Expo confirms it stopped",
                    slot.record.name
                ));
            }
        }
        for platform in [DevicePlatform::Android, DevicePlatform::Ios] {
            let free = (1..=setup.max_sessions)
                .map(|number| slot_id(platform, number))
                .find(|id| !slots.contains_key(id));
            if let Some(id) = free.filter(|_| slots.len() < setup.max_sessions as usize) {
                listed
                    .devices
                    .push(summary(&id, platform, DeviceState::Off, None));
            }
        }
        drop(slots);
        let failures = self.failures.lock().unwrap_or_else(|p| p.into_inner());
        listed.problems.extend(
            failures
                .iter()
                .filter(|(_, (at, _))| at.elapsed() < FAILURE_SHOWN)
                .map(|(slot, (_, why))| format!("{slot}: {why}")),
        );
        listed
    }

    /// Starts a session for `slot`. `approved` is the time limit a person
    /// agreed to pay for, `agent_version` the `agent-device` installed here,
    /// whose protocol the session's has to match.
    pub async fn start(
        self: &Arc<Self>,
        slot: &str,
        origin: InputOrigin,
        approved: Option<u32>,
        agent_version: Option<String>,
    ) -> Result<(), ProtoError> {
        let setup = self.setup();
        let (platform, number) = parse_slot(slot)
            .filter(|(_, number)| *number <= setup.max_sessions)
            .ok_or_else(|| not_found(slot))?;
        if let Some(existing) = self.slots().get(slot) {
            return if existing.record.stopping {
                Err(proto(
                    ProtoErrorCode::Conflict,
                    "The last session is still being stopped",
                    "Try again in a moment",
                ))
            } else {
                Ok(())
            };
        }
        match (approved, origin) {
            (Some(minutes), _) if minutes >= setup.max_minutes => {}
            (Some(_), _) => {
                return Err(proto(
                    ProtoErrorCode::Conflict,
                    "The time limit of these sessions was raised since you were asked",
                    "Start it again and check the new limit",
                ));
            }
            (None, InputOrigin::Agent) if setup.agents_may_start => {}
            (None, InputOrigin::Agent) => {
                return Err(proto(
                    ProtoErrorCode::Forbidden,
                    "This device is billed to the person's Expo account, so an agent can't start it",
                    "Ask the person to start it in the Device tab, then call device_open again",
                ));
            }
            (None, InputOrigin::Person) => {
                return Err(proto(
                    ProtoErrorCode::Conflict,
                    "This device is billed to your Expo account",
                    "Update this app, then start it and agree to the cost",
                ));
            }
        }
        if origin == InputOrigin::Agent
            && let Some(reason) = self.failure(slot, AGENT_RETRY)
        {
            // An agent that calls again and again must not pay each time.
            return Err(proto(
                ProtoErrorCode::RateLimited,
                format!("The last session failed: {reason}"),
                "Tell the person; it can be started again in two minutes",
            ));
        }
        let record = Record {
            slot: slot.to_owned(),
            platform,
            name: format!(
                "rein {} {:08x}",
                slot_id(platform, number),
                rand::random::<u32>()
            ),
            app_id: setup.app_id.clone(),
            session_id: None,
            created_at: chrono::Utc::now().timestamp_millis(),
            stopping: false,
        };
        let (api, recorded) = {
            let mut slots = self.slots();
            if self.frozen.load(Ordering::SeqCst) {
                return Err(proto(
                    ProtoErrorCode::Conflict,
                    "This provider is being changed or removed",
                    "List the devices again",
                ));
            }
            // Read here, so the token that makes a session is the one a
            // later [`Self::freeze_for`] keeps for it.
            let api = self.api().ok_or_else(no_token)?;
            if slots.len() >= setup.max_sessions as usize || slots.contains_key(slot) {
                return Err(proto(
                    ProtoErrorCode::Conflict,
                    "As many Expo sessions run as you allowed",
                    "Stop one, or raise the limit in Settings → Labs",
                ));
            }
            slots.insert(slot.to_owned(), Slot::new(record.clone()));
            let recorded = self.write(&slots);
            if recorded.is_err() {
                // One rein can't keep track of is never started.
                slots.remove(slot);
            }
            (api, recorded)
        };
        self.failures
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(slot);
        if let Err(error) = recorded {
            return Err(proto(
                ProtoErrorCode::Internal,
                format!("the session could not be recorded, so it was not started: {error}"),
                "Check that rein can write its data folder, then try again",
            ));
        }
        self.bump();
        let mut body = json!({
            "appId": record.app_id,
            "platform": match platform {
                DevicePlatform::Ios => "ios",
                DevicePlatform::Android => "android",
            },
            "type": "agent-device",
            "name": record.name,
            "maxDurationMinutes": setup.max_minutes,
            "maxIdleTimeMinutes": setup.idle_minutes,
            // Expo names the preview host's address only when some page may
            // call it. This one never does: rein calls it itself.
            "corsOrigins": ["http://localhost"],
        });
        if let Some(version) = agent_version {
            body["packageVersion"] = json!(version);
        }
        // Its own task: whoever asked may hang up part-way.
        let (tell, told) = oneshot::channel();
        tokio::spawn(Arc::clone(self).create(slot.to_owned(), api, body, tell));
        told.await
            .unwrap_or_else(|_| Err(tool_failed("the session's task ended".into())))
    }

    async fn create(
        self: Arc<Self>,
        slot: String,
        api: Api,
        body: Value,
        tell: oneshot::Sender<Result<(), ProtoError>>,
    ) {
        let unwanted = |slot: &Slot| slot.record.stopping;
        if self.slots().get(&slot).is_none_or(unwanted) {
            // Stopped before Expo was asked: there is nothing to pay for.
            self.end(&slot, None);
            let _ = tell.send(Err(not_running()));
            return;
        }
        let answer = api
            .json(Call {
                body: Some(body),
                timeout: Duration::from_secs(30),
                ..Call::new(Method::POST, &SESSIONS)
            })
            .await;
        let created = answer.and_then(|answer| {
            text(&answer["data"], "id").ok_or_else(|| ApiError {
                status: None,
                code: None,
                message: "Expo did not say which session it started".into(),
            })
        });
        match created {
            Ok(id) => {
                self.identify(&slot, id);
                let _ = tell.send(Ok(()));
            }
            Err(error) if error.refused() => {
                // Expo did nothing: there is nothing to look for.
                self.end(&slot, None);
                let _ = tell.send(Err(api_failed(&error)));
                return;
            }
            Err(error) => {
                self.stop_later(&slot, None);
                let _ = tell.send(Err(proto(
                    ProtoErrorCode::Internal,
                    format!("{error}, so rein can't tell whether the session started"),
                    "rein looks for it and stops it if it did",
                )));
            }
        }
        self.follow(slot).await;
    }

    /// Remembers the id Expo gave `slot`'s session.
    fn identify(&self, slot: &str, id: String) {
        let mut slots = self.slots();
        if let Some(slot) = slots.get_mut(slot) {
            slot.record.session_id = Some(id);
        }
        self.write_or_log(&slots);
    }

    /// Has `slot`'s session stopped by its task, and answers its number.
    /// With `run`, only while that is the slot's session. The intent is in
    /// the file, and whatever held the device has lost it, before the lock
    /// is let go and so before Expo is asked.
    fn stop_later(&self, slot: &str, run: Option<u64>) -> Option<u64> {
        let mut slots = self.slots();
        let entry = slots
            .get_mut(slot)
            .filter(|entry| run.is_none_or(|run| run == entry.run))?;
        let run = entry.run;
        let wake = Arc::clone(&entry.wake);
        if !std::mem::replace(&mut entry.record.stopping, true) {
            self.write_or_log(&slots);
            self.ended.tell(slot, run);
        }
        drop(slots);
        wake.notify_one();
        self.bump();
        Some(run)
    }

    /// Forgets a slot whose session ended.
    fn end(&self, slot: &str, failure: Option<&str>) {
        if let Some(reason) = failure {
            self.fail(slot, reason);
        }
        let mut slots = self.slots();
        if let Some(ended) = slots.remove(slot)
            && !ended.record.stopping
        {
            self.ended.tell(slot, ended.run);
        }
        self.write_or_log(&slots);
        drop(slots);
        self.bump();
    }

    /// Looks after one session until it has ended.
    async fn follow(self: Arc<Self>, slot: String) {
        loop {
            let Some(wake) = self.slots().get(&slot).map(|slot| Arc::clone(&slot.wake)) else {
                return;
            };
            match self.step(&slot).await {
                Next::Done => return,
                Next::After(wait) => {
                    tokio::select! {
                        () = tokio::time::sleep(wait) => {}
                        () = wake.notified() => {}
                    }
                }
            }
        }
    }

    async fn step(&self, slot: &str) -> Next {
        let slow = self.poll.max(RUNNING_POLL.min(self.poll * 3));
        let (mut round, run, record, running) = {
            let mut slots = self.slots();
            if self.unwritten.load(Ordering::SeqCst) {
                self.write_or_log(&slots);
            }
            let Some(entry) = slots.get_mut(slot) else {
                return Next::Done;
            };
            if self.frozen.load(Ordering::SeqCst) {
                // [`Self::thaw`] wakes it.
                return Next::After(self.poll);
            }
            let Some(api) = self.api() else {
                // Expo stops it at its limits.
                return Next::After(slow);
            };
            // In one step with reading the token, so [`Self::freeze_for`]
            // either sees this round or keeps it from beginning.
            entry.asking = true;
            let round = Round { api, verdict: None };
            let running = entry.running.is_some();
            (round, entry.run, entry.record.clone(), running)
        };
        let next = self
            .look_after(&mut round, slot, &record, running, slow)
            .await;
        self.settle(slot, run, round.verdict);
        next
    }

    /// Does what `slot`'s session needs now.
    async fn look_after(
        &self,
        round: &mut Round,
        slot: &str,
        record: &Record,
        running: bool,
        slow: Duration,
    ) -> Next {
        let Some(id) = &record.session_id else {
            return self.find(round, slot, record, slow).await;
        };
        let path = [SESSIONS[0], SESSIONS[1], id.as_str()];
        if record.stopping {
            return self.cancel(round, slot, record, id, slow).await;
        }
        let answer = match round.ask(Call::new(Method::GET, &path)).await {
            Ok(answer) => answer,
            Err(error) if error.gone() => {
                return self.missing(round, slot, record, slow).await;
            }
            Err(error) => {
                tracing::debug!(%error, "an Expo session could not be read");
                return Next::After(slow);
            }
        };
        let session = &answer["data"];
        match session["status"].as_str() {
            Some("stopped" | "errored") => {
                let reason = text(&session["errors"][0], "message")
                    .unwrap_or_else(|| "the session ended before the device was ready".to_owned());
                self.end(slot, (!running).then_some(reason.as_str()));
                Next::Done
            }
            _ if running => Next::After(slow),
            Some("in-progress") if session["remoteConfig"].is_object() => {
                match self.connect(record, session).await {
                    Ok(session) => {
                        if let Some(slot) = self.slots().get_mut(slot) {
                            slot.running = Some(Arc::new(session));
                        }
                        self.bump();
                        Next::After(slow)
                    }
                    Err(error) => {
                        let waited = self
                            .slots()
                            .get_mut(slot)
                            .map(|slot| slot.ready.get_or_insert_with(Instant::now).elapsed());
                        let hopeless = error.code.as_deref() == Some(NO_SCREEN)
                            || waited.is_none_or(|waited| waited > READY_LIMIT);
                        if hopeless {
                            self.give_up(slot, &error.message)
                        } else {
                            Next::After(self.poll)
                        }
                    }
                }
            }
            _ if record.age() > START_LIMIT => self.give_up(slot, "it did not start in time"),
            _ => Next::After(self.poll),
        }
    }

    /// Asks Expo to stop a session. It is let go only once Expo says that it
    /// ended: that a stop was accepted, or refused, does not say so.
    async fn cancel(
        &self,
        round: &mut Round,
        slot: &str,
        record: &Record,
        id: &str,
        slow: Duration,
    ) -> Next {
        let stop = [SESSIONS[0], SESSIONS[1], id, "stop"];
        let again = match round.ask(Call::new(Method::POST, &stop)).await {
            Ok(answer) if is_over(&answer["data"]) => {
                self.end(slot, None);
                return Next::Done;
            }
            Ok(_) => self.poll,
            Err(error) => {
                tracing::warn!(%error, "an Expo session could not be stopped yet");
                slow
            }
        };
        // One that ended on its own may refuse to be stopped.
        match round.ask(Call::new(Method::GET, &stop[..3])).await {
            Ok(answer) if is_over(&answer["data"]) => {
                self.end(slot, None);
                Next::Done
            }
            Err(error) if error.gone() => self.missing(round, slot, record, slow).await,
            _ => Next::After(again),
        }
    }

    /// Expo does not find a session by its id. It says the same when the
    /// token is for another account by now, so the session is let go only
    /// when its project can be listed and has it no more.
    async fn missing(
        &self,
        round: &mut Round,
        slot: &str,
        record: &Record,
        slow: Duration,
    ) -> Next {
        match self.look_up(round, record).await {
            Ok(None) => {}
            Ok(Some(session)) if is_over(&session) => {}
            Ok(Some(_)) => return Next::After(slow),
            Err(error) => {
                tracing::warn!(%error, "an Expo session can't be found, and its project can't be read");
                return Next::After(slow);
            }
        }
        let failure = (!record.stopping).then_some("Expo no longer has the session");
        self.end(slot, failure);
        Next::Done
    }

    /// The session is of no use: it is stopped, and `reason` shown.
    fn give_up(&self, slot: &str, reason: &str) -> Next {
        self.fail(slot, reason);
        self.stop_later(slot, None);
        Next::After(Duration::ZERO)
    }

    /// The session Expo has under `record`'s name, if it has one.
    async fn look_up(&self, round: &mut Round, record: &Record) -> Result<Option<Value>, ApiError> {
        let query = [
            ("appId", record.app_id.as_str()),
            ("name", record.name.as_str()),
            ("limit", "10"),
        ];
        let listed = round
            .ask(Call {
                query: &query,
                ..Call::new(Method::GET, &SESSIONS)
            })
            .await;
        // Whichever way Expo says that the token can't see the project;
        // being too fast is not one.
        if let Err(error) = &listed
            && error.refused()
            && error.status != Some(429)
        {
            round.heard(Verdict::Refused);
        }
        let listed = listed?;
        let sessions = listed["data"]["sessions"]
            .as_array()
            // Not the same as a list without it.
            .ok_or_else(|| ApiError {
                status: None,
                code: None,
                message: "Expo sent a list of sessions rein can't read".into(),
            })?;
        Ok(sessions
            .iter()
            // The filter finds names that contain this one.
            .find(|session| session["name"] == record.name.as_str())
            .cloned())
    }

    /// Looks for a session whose creation got no answer, by its name.
    async fn find(&self, round: &mut Round, slot: &str, record: &Record, slow: Duration) -> Next {
        let Ok(found) = self.look_up(round, record).await else {
            return Next::After(slow);
        };
        if let Some(id) = found.and_then(|session| text(&session, "id")) {
            self.identify(slot, id);
            return Next::After(Duration::ZERO);
        }
        if record.age() > NEVER_MADE_AFTER {
            self.end(slot, None);
            return Next::Done;
        }
        Next::After(slow)
    }

    /// Reads where a ready session can be reached.
    async fn connect(&self, record: &Record, session: &Value) -> Result<Session, ApiError> {
        let missing = |message: &str| ApiError {
            status: None,
            code: Some(NO_SCREEN.into()),
            message: message.to_owned(),
        };
        let remote = &session["remoteConfig"];
        let (Some(address), Some(token)) = (
            text(remote, "previewApiUrl"),
            text(remote, "webPreviewToken"),
        ) else {
            return Err(missing("Expo gave the session no screen rein can show"));
        };
        let address = http::check_url(&address).map_err(missing)?;
        let preview = Api::new(self.client.clone(), address, token);
        let udid = match record.platform {
            DevicePlatform::Android => String::new(),
            DevicePlatform::Ios => {
                let state = preview.json(Call::new(Method::GET, &["api"])).await?;
                text(&state, "device").ok_or_else(|| ApiError {
                    status: None,
                    code: None,
                    message: "the session's screen is not ready".into(),
                })?
            }
        };
        let daemon = text(remote, "agentDeviceRemoteSessionUrl")
            .filter(|url| http::check_url(url).is_ok())
            .zip(text(remote, "agentDeviceRemoteSessionToken"));
        Ok(Session {
            platform: record.platform,
            preview,
            udid,
            model: text(session, "deviceIdentifier"),
            daemon,
            landscape: AtomicBool::new(false),
        })
    }

    /// Stops `slot`'s session, also one that is still starting, and waits
    /// for Expo to say it ended. With `run`, only that one.
    pub async fn stop(&self, slot: &str, run: Option<u64>) -> Result<(), ProtoError> {
        let mut changed = self.changed.subscribe();
        let run = self.stop_later(slot, run).ok_or_else(not_running)?;
        let gone = async {
            // The slot may have its next session by the time this looks.
            while self.slots().get(slot).is_some_and(|now| now.run == run) {
                if changed.changed().await.is_err() {
                    return;
                }
            }
        };
        tokio::time::timeout(STOP_WAIT, gone).await.map_err(|_| {
            proto(
                ProtoErrorCode::Internal,
                "Expo has not confirmed that the session stopped, so it may still be billed",
                "rein keeps trying; you can also stop it on expo.dev",
            )
        })
    }

    /// Stops every session.
    pub fn stop_all(&self) {
        let slots: Vec<String> = self.slots().keys().cloned().collect();
        for slot in slots {
            self.stop_later(&slot, None);
        }
    }

    /// The session that runs in `slot`, and its number.
    pub fn running(&self, slot: &str) -> Option<(u64, Arc<Session>)> {
        self.slots()
            .get(slot)
            .filter(|slot| !slot.record.stopping)
            .and_then(|slot| Some((slot.run, slot.running.clone()?)))
    }
}

fn no_token() -> ProtoError {
    proto(
        ProtoErrorCode::Unauthorized,
        "No Expo access token is saved",
        "Add one in Settings → Labs → Cloud devices and pools",
    )
}

fn api_failed(error: &ApiError) -> ProtoError {
    let (code, hint) = match error.status {
        Some(401 | 403) => (
            ProtoErrorCode::Unauthorized,
            "Save a token whose user has the Runner role on the project's account",
        ),
        Some(404) => (
            ProtoErrorCode::NotFound,
            "Check the project id in Settings → Labs",
        ),
        Some(429) => (ProtoErrorCode::RateLimited, "Wait a moment, then try again"),
        _ => (
            ProtoErrorCode::InvalidRequest,
            "Check that the account's plan includes Expo Simulators",
        ),
    };
    proto(code, format!("Expo did not start it: {error}"), hint)
}

/// Reads whole JPEGs out of a `multipart/x-mixed-replace` stream.
#[derive(Default)]
struct Parts {
    buffer: Vec<u8>,
}

impl Parts {
    /// Adds bytes and takes out the next whole image.
    fn next(&mut self, bytes: &[u8]) -> Result<Option<Vec<u8>>, String> {
        self.buffer.extend_from_slice(bytes);
        let Some(head) = self.buffer.windows(4).position(|w| w == b"\r\n\r\n") else {
            return if self.buffer.len() > 4096 {
                Err("the screen is not sent as images".into())
            } else {
                Ok(None)
            };
        };
        let length = String::from_utf8_lossy(&self.buffer[..head])
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.trim().eq_ignore_ascii_case("content-length"))
            .and_then(|(_, value)| value.trim().parse::<usize>().ok())
            .filter(|length| *length <= http::BODY_MAX)
            .ok_or("the screen is not sent as images")?;
        let start = head + 4;
        if self.buffer.len() < start + length {
            return Ok(None);
        }
        let image = self.buffer[start..start + length].to_vec();
        self.buffer.drain(..start + length);
        Ok(Some(image))
    }
}

impl Session {
    /// The screen now.
    ///
    /// A Simulator's comes from the preview's image stream. An emulator's
    /// preview only streams H.264, which rein doesn't decode, so it comes from
    /// the screenshot route, and Expo keeps each one with the session's
    /// artifacts: [`Self::idle_interval`] keeps them few.
    pub async fn still(&self) -> Result<DynamicImage, String> {
        let bytes = match self.platform {
            DevicePlatform::Ios => self.stream_still().await?,
            DevicePlatform::Android => self
                .preview
                .bytes(Call {
                    timeout: STILL_TIMEOUT,
                    ..Call::new(Method::POST, &["vendor", "serve-emu", "api", "screenshot"])
                })
                .await
                .map_err(|error| error.message)?,
        };
        decode_image(bytes).await
    }

    async fn stream_still(&self) -> Result<Vec<u8>, String> {
        let path = ["helper", self.udid.as_str(), "stream.mjpeg"];
        let mut response = self
            .preview
            .open(Call {
                timeout: STILL_TIMEOUT,
                ..Call::new(Method::GET, &path)
            })
            .await
            .map_err(|error| match error.status {
                Some(409) => "this Expo session only sends video rein can't show".to_owned(),
                _ => error.message,
            })?;
        let mut parts = Parts::default();
        let mut newest: Option<Vec<u8>> = None;
        let mut fresh_by = None;
        loop {
            // Whatever is buffered already comes out first.
            while let Some(image) = parts.next(&[])? {
                if newest.replace(image).is_some() {
                    return newest.ok_or_else(|| "the screen sent no image".to_owned());
                }
                fresh_by = Some(tokio::time::Instant::now() + FRESH_STILL);
            }
            let chunk = match fresh_by {
                None => response.chunk().await,
                Some(by) => match tokio::time::timeout_at(by, response.chunk()).await {
                    Ok(chunk) => chunk,
                    // The screen does not change: the kept still is it.
                    Err(_) => break,
                },
            };
            match chunk {
                Ok(Some(bytes)) => parts.buffer.extend_from_slice(&bytes),
                Ok(None) | Err(_) => break,
            }
        }
        newest.ok_or_else(|| "the screen sent no image".to_owned())
    }

    /// How long a screen nobody touches keeps its still, when that is longer
    /// than usual.
    pub fn idle_interval(&self) -> Option<Duration> {
        (self.platform == DevicePlatform::Android).then_some(Duration::from_secs(10))
    }

    /// Sends one input.
    pub async fn input(&self, input: &DeviceInput) -> Result<(), ProtoError> {
        let rotate = matches!(input, DeviceInput::Rotate);
        match self.platform {
            DevicePlatform::Ios => {
                let landscape = !self.landscape.load(Ordering::SeqCst);
                let steps = input_socket::steps(input, landscape).map_err(input_error)?;
                let query = [("device", self.udid.as_str())];
                let url = self.preview.socket_url(&["helper", "ws"], &query);
                input_socket::send(&url, self.preview.token(), &steps)
                    .await
                    .map_err(tool_failed)?;
                if rotate {
                    self.landscape.store(landscape, Ordering::SeqCst);
                }
            }
            DevicePlatform::Android => {
                let calls = if rotate {
                    vec![("orientation", self.turned().await?)]
                } else {
                    android_calls(input).map_err(input_error)?
                };
                for (route, body) in calls {
                    self.preview
                        .json(Call {
                            body: Some(body),
                            ..Call::new(Method::POST, &["vendor", "serve-emu", "api", route])
                        })
                        .await
                        .map_err(|error| tool_failed(error.message))?;
                }
            }
        }
        Ok(())
    }

    /// The other orientation than the emulator's own.
    async fn turned(&self) -> Result<Value, ProtoError> {
        let path = ["vendor", "serve-emu", "api", "orientation"];
        let now = self
            .preview
            .json(Call::new(Method::GET, &path))
            .await
            .map_err(|error| tool_failed(error.message))?;
        let landscape = now["orientation"]["orientation"]
            .as_str()
            .is_some_and(|now| now.starts_with("landscape"));
        Ok(json!({"orientation": if landscape { "portrait" } else { "landscape" }}))
    }

    /// How the session's own `agent-device` is reached.
    pub fn daemon(&self) -> Option<RemoteDaemon> {
        let (url, token) = self.daemon.clone()?;
        let platform = match self.platform {
            DevicePlatform::Ios => "ios",
            DevicePlatform::Android => "android",
        };
        Some(RemoteDaemon {
            url: Some(url),
            token,
            bound: vec!["--platform".into(), platform.into()],
            session: None,
            state_dir: None,
            holds_lease: false,
        })
    }
}

/// The `serve-emu` calls for one input: its documented `/api/tap`,
/// `/api/swipe`, `/api/text` and `/api/key`.
fn android_calls(input: &DeviceInput) -> Result<Vec<(&'static str, Value)>, InputError> {
    /// The most bytes one `/api/text` types.
    const TEXT_CHUNK: usize = 300;
    let fraction = |value: f64| {
        if value.is_finite() && (0.0..=1.0).contains(&value) {
            Ok(value)
        } else {
            Err(InputError::OutOfRange)
        }
    };
    // Android's own key codes.
    let key = |code: u32| ("key", json!({"keycode": code}));
    const ENTER: u32 = 66;
    Ok(match input {
        DeviceInput::Tap { x, y } => {
            vec![("tap", json!({"x": fraction(*x)?, "y": fraction(*y)?}))]
        }
        DeviceInput::Swipe {
            from_x,
            from_y,
            to_x,
            to_y,
            duration_ms,
        } => {
            if !(50..=5000).contains(duration_ms) {
                return Err(InputError::Duration);
            }
            vec![(
                "swipe",
                json!({
                    "x1": fraction(*from_x)?,
                    "y1": fraction(*from_y)?,
                    "x2": fraction(*to_x)?,
                    "y2": fraction(*to_y)?,
                    "durationMs": duration_ms,
                }),
            )]
        }
        DeviceInput::Text { text } => {
            if text.chars().count() > rein_protocol::DEVICE_TEXT_MAX {
                return Err(InputError::TooLong);
            }
            if !text.chars().all(|c| c == '\n' || (' '..='~').contains(&c)) {
                return Err(InputError::Text);
            }
            let mut calls = Vec::new();
            for (at, line) in text.split('\n').enumerate() {
                if at > 0 {
                    calls.push(key(ENTER));
                }
                // ASCII, so every byte is a character.
                for chunk in line.as_bytes().chunks(TEXT_CHUNK) {
                    calls.push(("text", json!({"text": String::from_utf8_lossy(chunk)})));
                }
            }
            calls
        }
        DeviceInput::Key { key: pressed } => vec![key(match pressed {
            DeviceKey::Home => 3,
            DeviceKey::Back => 4,
            DeviceKey::Enter => ENTER,
            DeviceKey::Delete => 67,
            DeviceKey::Recents => 187,
        })],
        DeviceInput::Rotate => return Err(InputError::Rotate),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slot_is_only_its_own_form() {
        assert_eq!(parse_slot("ios-2"), Some((DevicePlatform::Ios, 2)));
        for bad in ["ios-0", "ios-02", "ios", "tv-1", "ios--1", "ios-1/x"] {
            assert_eq!(parse_slot(bad), None, "{bad}");
        }
    }

    #[test]
    fn images_come_out_whole_however_the_stream_is_cut() {
        let mut stream = Vec::new();
        for image in [&b"first"[..], &b"second!"[..]] {
            stream.extend_from_slice(
                format!(
                    "--frame\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n",
                    image.len()
                )
                .as_bytes(),
            );
            stream.extend_from_slice(image);
            stream.extend_from_slice(b"\r\n");
        }
        let mut parts = Parts::default();
        let mut got = Vec::new();
        for byte in stream {
            got.extend(parts.next(&[byte]).unwrap());
        }
        assert_eq!(got, vec![b"first".to_vec(), b"second!".to_vec()]);
        assert!(Parts::default().next(&[b'x'; 5000]).is_err());
    }

    #[test]
    fn android_input_uses_fractions_and_splits_long_text() {
        let calls = |input| android_calls(&input);
        assert_eq!(
            calls(DeviceInput::Tap { x: 0.5, y: 0.25 }).unwrap(),
            vec![("tap", json!({"x": 0.5, "y": 0.25}))]
        );
        let long = calls(DeviceInput::Text {
            text: format!("{}\nok", "a".repeat(301)),
        })
        .unwrap();
        let routes: Vec<_> = long.iter().map(|(route, _)| *route).collect();
        assert_eq!(routes, ["text", "text", "key", "text"]);
        assert_eq!(long[2].1, json!({"keycode": 66}));
        assert_eq!(
            calls(DeviceInput::Text { text: "é".into() }),
            Err(InputError::Text)
        );
        assert_eq!(
            calls(DeviceInput::Tap { x: 2.0, y: 0.0 }),
            Err(InputError::OutOfRange)
        );
    }
}
