//! A browser on the computer itself, for when no desktop app has one
//! (ADR-283).
//!
//! The daemon runs a Chromium that is installed on the computer: a new
//! headless process on a private pipe ([`cdp`], [`chrome`]), one for private
//! tabs and one for each profile with a tab open. A person watches a tab as
//! stills from any app with terminal access ([`viewers`]); an agent's
//! `browser_*` calls reach it exactly as they reach a desktop app, through
//! [`crate::browser_agent`], which keeps the rules about whose tab is whose.
//!
//! What keeps it narrow:
//!
//! - It is off until a person with admin access turns it on, and agents also
//!   need Agent browser access. Off closes everything at once.
//! - It never joins a browser that already runs, opens no debugging port, and
//!   uses only folders rein made. Nothing here reads, imports or exports
//!   cookies, passwords or storage: no such command is ever sent.
//! - A private tab's storage is its own and ends with it. A profile starts
//!   empty; its sessions are the ones the person signs in to by hand, and
//!   agents get a tab in it only while the profile says so.
//! - While the person has control of a tab in a profile the agent sees
//!   nothing of it. Scripts run in private tabs the person never used.
//! - Every address goes through [`policy`].

// Only Linux and macOS host it; the rest still compiles for its tests.
#![cfg_attr(not(unix), allow(dead_code))]

mod agents;
mod cdp;
pub mod chrome;
mod keys;
pub mod policy;
pub mod profiles;
mod record;
mod snapshot;
mod tab;
mod viewers;

#[cfg(all(test, unix))]
mod tests;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Duration;

use base64::Engine as _;
use rein_protocol::{
    BROWSER_VIEWPORT_SIDE, BrowserActor, BrowserAppearance, BrowserDialog, BrowserDialogKind,
    BrowserFile, MAX_BROWSER_RECORDING, MAX_BROWSER_UPLOAD, ProtoError, ProtoErrorCode,
    SERVER_BROWSER_TABS_MAX, SERVER_BROWSER_TEXT_MAX, ServerBrowserInput, ServerBrowserPrefs,
    ServerBrowserProfile, ServerBrowserState, ServerBrowserStreamEnd, ServerBrowserTab,
    ServerBrowserView, ServerFrame, ThreadId,
};
use serde_json::{Value, json};
use tokio::sync::{Notify, broadcast, mpsc, oneshot};

use crate::blobs::{BlobStore, UPLOAD_CHUNK_SIZE, UploadOwner};
use crate::browser_agent::BrowserAgentService;
use crate::server::Outbound;
use cdp::{Cdp, Event};
use chrome::{Env, Process};
use policy::{Refusal, ThreadPorts, Verdict};
use profiles::{ProfileError, Profiles};
use record::{Recording, Video};
use tab::{FIRST_SIZE, Named, NewTab, PageError, Signal, Tab};
use viewers::Viewers;

/// For a new page to report to its browser's connection.
const ATTACH_WAIT: Duration = Duration::from_secs(15);

/// For a browser to end by itself, so a profile is written whole.
const CLOSE_WAIT: Duration = Duration::from_secs(5);

/// Largest still sent as it came; a larger one is made smaller first, to fit
/// the secure transport's frame.
const MAX_STILL: usize = rein_protocol::DEVICE_FRAME_MAX_BYTES;

/// Why something could not be done.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trouble {
    /// The switch is off.
    Off,
    /// No browser is installed.
    Missing,
    /// This operating system cannot host it.
    Unsupported,
    /// The browser did not start, in its own words.
    NotStarted(String),
    /// There is no such tab.
    NoTab,
    /// There is no such profile, or agents may not use it.
    NoProfile,
    /// As many tabs are open as may be.
    Full,
    /// The agent has control of the tab.
    AgentHasControl,
    /// The address may not load.
    Refused(Refusal),
    /// The page could not do it.
    Page(PageError),
    /// What was asked is not usable, in words.
    Invalid(String),
    /// Something on the computer failed, in words.
    Failed(String),
}

impl From<PageError> for Trouble {
    fn from(error: PageError) -> Self {
        Self::Page(error)
    }
}

impl From<Refusal> for Trouble {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(refusal)
    }
}

impl From<ProfileError> for Trouble {
    fn from(error: ProfileError) -> Self {
        match error {
            ProfileError::Invalid(words) => Self::Invalid(words),
            ProfileError::Missing => Self::NoProfile,
            ProfileError::Io(words) => Self::Failed(words),
        }
    }
}

impl Trouble {
    /// What happened, in words.
    pub fn words(&self) -> String {
        match self {
            Self::Off => "the browser on this computer is off (Settings → Labs)".into(),
            Self::Missing => "no Chromium, Chrome or Edge was found on this computer".into(),
            Self::Unsupported => "this operating system cannot host the browser".into(),
            Self::NotStarted(words) => format!("the browser did not start: {words}"),
            Self::NoTab => "there is no such tab".into(),
            Self::NoProfile => "there is no such profile".into(),
            Self::Full => {
                format!("{SERVER_BROWSER_TABS_MAX} tabs are open; close one first")
            }
            Self::AgentHasControl => "the agent has control of this tab".into(),
            Self::Refused(refusal) => refusal.words(),
            Self::Page(PageError::Stale) => "that element is gone".into(),
            Self::Page(PageError::Dialog) => "the page has a dialog open".into(),
            Self::Page(PageError::Gone) => "the tab closed".into(),
            Self::Page(PageError::Failed(words)) | Self::Invalid(words) | Self::Failed(words) => {
                words.clone()
            }
        }
    }

    /// As a client gets it.
    pub fn into_proto(self) -> ProtoError {
        let (code, hint) = match &self {
            Self::Off => (
                ProtoErrorCode::InvalidRequest,
                "Turn it on in Settings → Labs → Browser on this computer",
            ),
            Self::Missing => (
                ProtoErrorCode::Unsupported,
                "Install Chromium or Google Chrome on that computer, then try again",
            ),
            Self::Unsupported => (
                ProtoErrorCode::Unsupported,
                "Use the Browser tab of the rein desktop app there",
            ),
            Self::NoTab | Self::NoProfile | Self::Page(PageError::Gone) => (
                ProtoErrorCode::NotFound,
                "It may have been closed or deleted",
            ),
            Self::AgentHasControl => (ProtoErrorCode::InvalidRequest, "Take control of it first"),
            Self::NotStarted(_) | Self::Failed(_) => (
                ProtoErrorCode::Internal,
                "See the computer's rein log, then try again",
            ),
            Self::Page(PageError::Dialog) => {
                (ProtoErrorCode::InvalidRequest, "Answer the dialog first")
            }
            _ => (ProtoErrorCode::InvalidRequest, "Check it and try again"),
        };
        ProtoError::new(code, self.words(), hint)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One running browser: the private one, or a profile's.
struct Browser {
    /// The profile's id; none for the private one.
    key: Option<String>,
    cdp: Arc<Cdp>,
    process: tokio::sync::Mutex<Option<Process>>,
    /// What to delete when it ends: the private one's folder.
    scratch: Option<PathBuf>,
    /// Pages the browser announced and nobody took yet: target to session.
    arrived: Mutex<HashMap<String, String>>,
    arrival: Notify,
    /// Pages of our own on their way.
    expecting: Mutex<usize>,
    /// Which tab each session belongs to, frames' and workers' included.
    sessions: Mutex<HashMap<String, Arc<Tab>>>,
    gone: AtomicBool,
}

impl Browser {
    /// The session of a page this side asked for.
    async fn session_of(&self, target: &str) -> Option<String> {
        let found = async {
            loop {
                // Asked for before the look, so an arrival in between counts.
                let arrival = self.arrival.notified();
                if let Some(session) = lock(&self.arrived).remove(target) {
                    return session;
                }
                arrival.await;
            }
        };
        tokio::time::timeout(ATTACH_WAIT, found).await.ok()
    }

    fn tab_of(&self, session: Option<&str>) -> Option<Arc<Tab>> {
        lock(&self.sessions).get(session?).cloned()
    }

    fn tab_with_target(&self, target: &str) -> Option<Arc<Tab>> {
        lock(&self.sessions)
            .values()
            .find(|tab| tab.target == target)
            .cloned()
    }

    fn close_target(&self, target: &str) {
        self.cdp
            .tell(None, "Target.closeTarget", json!({"targetId": target}));
    }

    /// Ends the process, giving it time to write its profile.
    async fn end(&self) {
        self.gone.store(true, Ordering::SeqCst);
        if let Some(mut process) = self.process.lock().await.take() {
            self.cdp.tell(None, "Browser.close", json!({}));
            if tokio::time::timeout(CLOSE_WAIT, process.child.wait())
                .await
                .is_err()
            {
                let _ = process.child.kill().await;
            }
        }
        if let Some(scratch) = &self.scratch {
            let _ = std::fs::remove_dir_all(scratch);
        }
    }
}

/// Inputs one connection may have waiting.
const INPUT_QUEUE: usize = 256;

/// One input waiting its turn.
struct Queued {
    permission: Option<crate::server::Permission>,
    tab: String,
    input: ServerBrowserInput,
    done: oneshot::Sender<Result<(), Trouble>>,
}

fn check_caller() -> Result<(), Trouble> {
    crate::server::check_effect().map_err(|e| Trouble::Invalid(e.message))
}

/// The browser on this computer.
pub struct ServerBrowserService {
    env: Env,
    saved: Mutex<Profiles>,
    agents: Arc<BrowserAgentService>,
    blobs: Arc<BlobStore>,
    ports: OnceLock<Arc<dyn ThreadPorts>>,
    tabs: Mutex<Vec<Arc<Tab>>>,
    /// Held while a browser starts, gets a tab or ends.
    browsers: tokio::sync::Mutex<HashMap<Option<String>, Arc<Browser>>>,
    recordings: Mutex<HashMap<String, Recording>>,
    viewers: Viewers,
    /// Each connection's inputs, done one after the other.
    inputs: Mutex<HashMap<u64, mpsc::Sender<Queued>>>,
    revision: AtomicU64,
    changes: broadcast::Sender<u64>,
    /// How [`BrowserAgentService`] knows this browser among the hosts.
    connection: u64,
    calls: mpsc::Sender<Outbound>,
    called: Mutex<Option<mpsc::Receiver<Outbound>>>,
}

impl ServerBrowserService {
    /// The service, with what `data_dir` has saved. Nothing runs yet.
    pub fn new(
        data_dir: &std::path::Path,
        env: Env,
        agents: Arc<BrowserAgentService>,
        blobs: Arc<BlobStore>,
    ) -> Arc<Self> {
        let (calls, called) = mpsc::channel(256);
        Arc::new(Self {
            env,
            saved: Mutex::new(Profiles::load(data_dir)),
            connection: agents.connection_id(),
            agents,
            blobs,
            ports: OnceLock::new(),
            tabs: Mutex::default(),
            browsers: tokio::sync::Mutex::default(),
            recordings: Mutex::default(),
            viewers: Viewers::default(),
            inputs: Mutex::default(),
            revision: AtomicU64::new(0),
            changes: broadcast::channel(32).0,
            calls,
            called: Mutex::new(Some(called)),
        })
    }

    /// Starts serving agents. `ports` says which servers a thread has.
    pub fn start(self: &Arc<Self>, ports: Arc<dyn ThreadPorts>) {
        let _ = self.ports.set(ports);
        let Some(mut called) = lock(&self.called).take() else {
            return;
        };
        // What a daemon that was killed left of its private tabs.
        let _ = std::fs::remove_dir_all(lock(&self.saved).private_root());
        self.agents.watch(self.connection, self.calls.clone());
        self.offer();
        let service = Arc::downgrade(self);
        tokio::spawn(async move {
            while let Some(message) = called.recv().await {
                let Some(service) = service.upgrade() else {
                    return;
                };
                let Outbound::Text(text) = message else {
                    continue;
                };
                match serde_json::from_str::<ServerFrame>(&text) {
                    Ok(ServerFrame::BrowserCall {
                        call_id,
                        thread_id,
                        op,
                    }) => {
                        tokio::spawn(async move {
                            agents::serve(&service, call_id, &thread_id, op).await;
                        });
                    }
                    Ok(ServerFrame::BrowserAgentChanged { settings }) => {
                        if !settings.agent_access {
                            service.close_where(ServerBrowserStreamEnd::TabClosed, |tab| {
                                tab.owner == BrowserActor::Agent
                            });
                        }
                        service.offer();
                    }
                    _ => {}
                }
            }
        });
    }

    /// Offers agents this browser while both switches are on.
    fn offer(&self) {
        if self.state() == ServerBrowserState::Ready && self.agents.enabled() {
            self.agents.host_here(self.connection, self.calls.clone());
        } else {
            self.agents.unhost(self.connection);
        }
    }

    // What it is.

    /// Whether it can run.
    pub fn state(&self) -> ServerBrowserState {
        if !lock(&self.saved).enabled() {
            ServerBrowserState::Off
        } else if !cfg!(unix) {
            ServerBrowserState::Unsupported
        } else if self.env.browser().is_none() {
            ServerBrowserState::Missing
        } else {
            ServerBrowserState::Ready
        }
    }

    /// It, as a connection sees it.
    pub fn view(&self, control: bool, editable: bool) -> ServerBrowserView {
        // A browser installed since the last look is offered from now on.
        self.offer();
        ServerBrowserView {
            // Read first: a change during the rest is announced after it.
            revision: self.revision.load(Ordering::SeqCst),
            state: self.state(),
            program: self
                .env
                .browser()
                .and_then(|file| Some(file.file_name()?.to_string_lossy().into_owned())),
            recorder: self.env.ffmpeg().is_some(),
            profiles: if control || editable {
                lock(&self.saved).list().to_vec()
            } else {
                Vec::new()
            },
            tabs: if control {
                lock(&self.tabs).iter().map(|tab| tab.view()).collect()
            } else {
                Vec::new()
            },
            control,
            editable,
        }
    }

    /// The profiles agents may use.
    pub fn agent_profiles(&self) -> Vec<ServerBrowserProfile> {
        if self.state() != ServerBrowserState::Ready {
            return Vec::new();
        }
        lock(&self.saved)
            .list()
            .iter()
            .filter(|profile| profile.agents)
            .cloned()
            .collect()
    }

    /// Follows the numbers of its changes.
    pub fn subscribe(&self) -> broadcast::Receiver<u64> {
        self.changes.subscribe()
    }

    fn changed(&self) {
        let revision = self.revision.fetch_add(1, Ordering::SeqCst) + 1;
        let _ = self.changes.send(revision);
    }

    // The switch and the profiles.

    /// Turns it on or off. Off closes every tab.
    pub async fn set_enabled(self: &Arc<Self>, enabled: bool) -> Result<(), Trouble> {
        lock(&self.saved).set_enabled(enabled)?;
        self.offer();
        if !enabled {
            self.close_where(ServerBrowserStreamEnd::TurnedOff, |_| true);
            self.retire().await;
        }
        self.changed();
        Ok(())
    }

    /// Makes an empty profile.
    pub fn create_profile(&self, name: &str, prefs: ServerBrowserPrefs) -> Result<String, Trouble> {
        let id = lock(&self.saved).create(name, prefs)?;
        self.changed();
        Ok(id)
    }

    /// Changes a profile. Taking it from agents closes their tabs in it.
    pub fn update_profile(
        self: &Arc<Self>,
        id: &str,
        name: &str,
        prefs: ServerBrowserPrefs,
        agents: bool,
    ) -> Result<(), Trouble> {
        lock(&self.saved).update(id, name, prefs, agents)?;
        if !agents {
            self.close_where(ServerBrowserStreamEnd::TabClosed, |tab| {
                tab.owner == BrowserActor::Agent
                    && tab.profile.as_ref().is_some_and(|profile| profile.id == id)
            });
        }
        self.changed();
        Ok(())
    }

    /// Import while holding the profile lock, preserving concurrent access changes.
    pub fn import_profile_prefs(&self, id: &str, prefs: ServerBrowserPrefs) -> Result<(), Trouble> {
        lock(&self.saved).import_prefs(id, prefs)?;
        self.changed();
        Ok(())
    }

    /// Closes a profile's tabs and deletes everything it kept.
    pub async fn delete_profile(self: &Arc<Self>, id: &str) -> Result<(), Trouble> {
        // Held to the end, so no tab opens in it meanwhile.
        let mut browsers = self.browsers.lock().await;
        check_caller()?;
        self.close_where(ServerBrowserStreamEnd::TabClosed, |tab| {
            tab.profile.as_ref().is_some_and(|profile| profile.id == id)
        });
        if let Some(browser) = browsers.remove(&Some(id.to_owned())) {
            browser.end().await;
        }
        check_caller()?;
        lock(&self.saved).delete(id)?;
        self.changed();
        Ok(())
    }

    // Tabs.

    fn tab(&self, id: &str) -> Result<Arc<Tab>, Trouble> {
        lock(&self.tabs)
            .iter()
            .find(|tab| tab.id == id)
            .cloned()
            .ok_or(Trouble::NoTab)
    }

    /// A tab the person may act on now.
    fn persons(&self, id: &str) -> Result<Arc<Tab>, Trouble> {
        let tab = self.tab(id)?;
        if tab.now().control != BrowserActor::Person {
            return Err(Trouble::AgentHasControl);
        }
        Ok(tab)
    }

    /// Reads `raw` as an address `owner`'s tab beside `thread` may load.
    async fn address(
        &self,
        raw: &str,
        thread: &ThreadId,
        owner: BrowserActor,
    ) -> Result<String, Refusal> {
        let url = policy::read(raw)?;
        let ports = self.ports.get().map(Arc::as_ref);
        policy::allows(&url, owner == BrowserActor::Agent, thread, ports).await?;
        Ok(url.into())
    }

    /// Opens a tab, still empty, and says what it should load. An agent's
    /// profile has to be open to agents.
    async fn open(
        self: &Arc<Self>,
        thread: &ThreadId,
        owner: BrowserActor,
        profile: Option<&str>,
        url: Option<&str>,
    ) -> Result<(Arc<Tab>, Option<String>), Trouble> {
        let url = match url {
            Some(url) => Some(self.address(url, thread, owner).await?),
            None => None,
        };
        let mut browsers = self.browsers.lock().await;
        check_caller()?;
        // Read under the lock: it may have been turned off, or the profile
        // deleted, while another tab opened.
        match self.state() {
            ServerBrowserState::Ready => {}
            ServerBrowserState::Off => return Err(Trouble::Off),
            ServerBrowserState::Missing => return Err(Trouble::Missing),
            ServerBrowserState::Unsupported => return Err(Trouble::Unsupported),
        }
        let profile = match profile {
            Some(id) => {
                let found = lock(&self.saved).get(id).cloned();
                let found = found.ok_or(Trouble::NoProfile)?;
                if owner == BrowserActor::Agent && !found.agents {
                    return Err(Trouble::NoProfile);
                }
                Some(found)
            }
            None => None,
        };
        if lock(&self.tabs).len() >= SERVER_BROWSER_TABS_MAX {
            return Err(Trouble::Full);
        }
        let browser = self.browser(&mut browsers, profile.as_ref()).await?;
        let opened = match check_caller() {
            Ok(()) => {
                self.new_tab(&browser, thread, owner, profile.as_ref())
                    .await
            }
            Err(error) => Err(error),
        };
        drop(browsers);
        let tab = match opened {
            Ok(tab) => tab,
            Err(trouble) => {
                self.retire().await;
                return Err(trouble);
            }
        };
        let home = || profile.and_then(|profile| profile.prefs.home_page);
        Ok((tab, url.or_else(home)))
    }

    /// The running browser for `profile`, started if need be.
    async fn browser(
        self: &Arc<Self>,
        browsers: &mut HashMap<Option<String>, Arc<Browser>>,
        profile: Option<&ServerBrowserProfile>,
    ) -> Result<Arc<Browser>, Trouble> {
        let key = profile.map(|profile| profile.id.clone());
        if let Some(browser) = browsers.get(&key) {
            if !browser.gone.load(Ordering::SeqCst) {
                return Ok(Arc::clone(browser));
            }
            browsers.remove(&key);
        }
        let browser = self.launch(key.clone(), profile).await?;
        browsers.insert(key, Arc::clone(&browser));
        Ok(browser)
    }

    #[cfg(not(unix))]
    async fn launch(
        self: &Arc<Self>,
        _key: Option<String>,
        _profile: Option<&ServerBrowserProfile>,
    ) -> Result<Arc<Browser>, Trouble> {
        Err(Trouble::Unsupported)
    }

    #[cfg(unix)]
    async fn launch(
        self: &Arc<Self>,
        key: Option<String>,
        profile: Option<&ServerBrowserProfile>,
    ) -> Result<Arc<Browser>, Trouble> {
        let program = self.env.browser().ok_or(Trouble::Missing)?;
        let (folder, scratch) = {
            let saved = lock(&self.saved);
            match profile {
                Some(profile) => (saved.folder(&profile.id), None),
                None => {
                    let name = uuid::Uuid::now_v7().simple().to_string();
                    let folder = saved.private_root().join(name);
                    (folder.clone(), Some(folder))
                }
            }
        };
        let language = profile.and_then(|profile| profile.prefs.language.as_deref());
        let (process, pipe) = chrome::launch(&self.env, &program, &folder, language)
            .map_err(|error| Trouble::NotStarted(error.to_string()))?;
        let last_words = Arc::clone(&process.last_words);
        let (reader, writer) = pipe.into_split();
        let (cdp, events) = Cdp::start(reader, writer);
        let browser = Arc::new(Browser {
            key,
            cdp,
            process: tokio::sync::Mutex::new(Some(process)),
            scratch,
            arrived: Mutex::default(),
            arrival: Notify::new(),
            expecting: Mutex::new(0),
            sessions: Mutex::default(),
            gone: AtomicBool::new(false),
        });
        tokio::spawn(hear(Arc::downgrade(self), Arc::clone(&browser), events));
        let set_up = async {
            browser
                .cdp
                .call(None, "Browser.getVersion", json!({}))
                .await?;
            browser.cdp.tell(
                None,
                "Browser.setDownloadBehavior",
                json!({"behavior": "deny"}),
            );
            browser
                .cdp
                .call(None, "Target.setDiscoverTargets", json!({"discover": true}))
                .await?;
            // Every page waits for its rules before it loads anything.
            browser
                .cdp
                .call(
                    None,
                    "Target.setAutoAttach",
                    json!({"autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true}),
                )
                .await
        };
        if let Err(error) = set_up.await {
            browser.end().await;
            let words = lock(&last_words).clone();
            return Err(Trouble::NotStarted(if words.is_empty() {
                error.to_string()
            } else {
                words
            }));
        }
        Ok(browser)
    }

    async fn new_tab(
        self: &Arc<Self>,
        browser: &Arc<Browser>,
        thread: &ThreadId,
        owner: BrowserActor,
        profile: Option<&ServerBrowserProfile>,
    ) -> Result<Arc<Tab>, Trouble> {
        let failed = |error: cdp::CdpError| Trouble::Failed(error.to_string());
        let mut place = json!({
            "url": "about:blank", "width": FIRST_SIZE.0, "height": FIRST_SIZE.1,
            // A window each: a tab behind another one draws nothing.
            "newWindow": true,
        });
        let context = if browser.key.is_none() {
            let made = browser
                .cdp
                .call(
                    None,
                    "Target.createBrowserContext",
                    json!({"disposeOnDetach": true}),
                )
                .await
                .map_err(failed)?;
            let id = made["browserContextId"].as_str().map(str::to_owned);
            let id = id.ok_or_else(|| Trouble::Failed("no private storage was made".into()))?;
            browser.cdp.tell(
                None,
                "Browser.setDownloadBehavior",
                json!({"behavior": "deny", "browserContextId": id}),
            );
            place["browserContextId"] = json!(id);
            Some(id)
        } else {
            None
        };
        *lock(&browser.expecting) += 1;
        let made = browser.cdp.call(None, "Target.createTarget", place).await;
        let target = made
            .ok()
            .and_then(|made| made["targetId"].as_str().map(str::to_owned));
        let session = match &target {
            Some(target) => browser.session_of(target).await,
            None => None,
        };
        let strays: Vec<String> = {
            let mut expecting = lock(&browser.expecting);
            *expecting -= 1;
            // A page nobody asked for that came meanwhile.
            lock(&browser.arrived)
                .drain()
                .map(|(target, _)| target)
                .collect()
        };
        for stray in strays {
            browser.close_target(&stray);
        }
        let (Some(target), Some(session)) = (target, session) else {
            if let Some(context) = context {
                browser.cdp.tell(
                    None,
                    "Target.disposeBrowserContext",
                    json!({"browserContextId": context}),
                );
            }
            return Err(Trouble::Failed("the browser opened no tab".into()));
        };
        self.adopt(browser, thread, owner, profile, target, session, context)
            .await
    }

    /// Makes a page the browser holds back one of our tabs, and lets it go.
    #[allow(clippy::too_many_arguments)]
    async fn adopt(
        self: &Arc<Self>,
        browser: &Arc<Browser>,
        thread: &ThreadId,
        owner: BrowserActor,
        profile: Option<&ServerBrowserProfile>,
        target: String,
        session: String,
        context: Option<String>,
    ) -> Result<Arc<Tab>, Trouble> {
        let prefs = profile.map(|profile| &profile.prefs);
        let tab = Tab::new(
            Arc::clone(&browser.cdp),
            NewTab {
                id: uuid::Uuid::now_v7().simple().to_string(),
                thread: thread.clone(),
                owner,
                profile: profile.map(|profile| Named {
                    id: profile.id.clone(),
                    name: profile.name.clone(),
                }),
                target,
                context,
                session: session.clone(),
                appearance: prefs.map_or(BrowserAppearance::System, |prefs| prefs.appearance),
            },
        );
        lock(&browser.sessions).insert(session, Arc::clone(&tab));
        let zone = prefs.and_then(|prefs| prefs.time_zone.as_deref());
        if let Err(error) = tab.prepare(zone).await {
            tab.shut();
            return Err(error.into());
        }
        if let Err(trouble) = self.register(&tab) {
            tab.shut();
            return Err(trouble);
        }
        self.changed();
        let service = Arc::downgrade(self);
        let mut state = tab.follow();
        tokio::spawn(async move {
            while state.changed().await.is_ok() {
                let Some(service) = service.upgrade() else {
                    return;
                };
                service.changed();
                if state.borrow_and_update().ended.is_some() {
                    return;
                }
                drop(service);
                // A loading page changes in bursts.
                tokio::time::sleep(Duration::from_millis(120)).await;
            }
        });
        Ok(tab)
    }

    /// Lists a tab that is ready, unless what allowed it was taken back while
    /// it got ready. Whoever takes that back saves it first and closes the
    /// listed tabs after, and both locks are held here from the look to the
    /// push: so a tab is either refused here or closed there.
    fn register(&self, tab: &Arc<Tab>) -> Result<(), Trouble> {
        let saved = lock(&self.saved);
        let mut tabs = lock(&self.tabs);
        let agents = tab.owner == BrowserActor::Agent;
        if !saved.enabled() || (agents && !self.agents.enabled()) {
            return Err(Trouble::Off);
        }
        if let Some(named) = &tab.profile {
            let profile = saved.get(&named.id).ok_or(Trouble::NoProfile)?;
            if agents && !profile.agents {
                return Err(Trouble::NoProfile);
            }
        }
        if tab.now().ended.is_some() {
            return Err(PageError::Gone.into());
        }
        tabs.push(Arc::clone(tab));
        Ok(())
    }

    /// Forgets a tab that is over.
    fn finish(&self, tab: &Arc<Tab>, reason: ServerBrowserStreamEnd) {
        // Said first: `register` and `record` look at it under the locks
        // taken next, so neither keeps anything of a tab that is over.
        tab.change(|state| {
            state.ended.get_or_insert(reason);
        });
        lock(&self.tabs).retain(|held| !Arc::ptr_eq(held, tab));
        // Its video is deleted with it.
        lock(&self.recordings).remove(&tab.id);
        let _ = std::fs::remove_dir_all(self.staging(tab));
        self.agents.tab_closed(self.connection, &tab.id);
        self.changed();
    }

    /// Closes the tabs `which` picks. Their browsers end soon after if
    /// nothing else is open in them.
    fn close_where(self: &Arc<Self>, reason: ServerBrowserStreamEnd, which: impl Fn(&Tab) -> bool) {
        let picked: Vec<Arc<Tab>> = lock(&self.tabs)
            .iter()
            .filter(|tab| which(tab))
            .cloned()
            .collect();
        if picked.is_empty() {
            return;
        }
        for tab in &picked {
            tab.shut();
            self.finish(tab, reason);
        }
        let service = Arc::clone(self);
        tokio::spawn(async move { service.retire().await });
    }

    /// Ends the browsers without a tab.
    async fn retire(&self) {
        let mut browsers = self.browsers.lock().await;
        let used: Vec<Option<String>> = lock(&self.tabs)
            .iter()
            .map(|tab| tab.profile.as_ref().map(|profile| profile.id.clone()))
            .collect();
        let idle: Vec<Option<String>> = browsers
            .keys()
            .filter(|key| !used.contains(key))
            .cloned()
            .collect();
        for key in idle {
            if let Some(browser) = browsers.remove(&key) {
                browser.end().await;
            }
        }
    }

    /// Closes everything, for the daemon's own end.
    pub async fn shutdown(self: &Arc<Self>) {
        self.agents.unhost(self.connection);
        self.close_where(ServerBrowserStreamEnd::BrowserGone, |_| true);
        self.retire().await;
    }

    // What a person does.

    /// Opens a person's tab; its page loads after this returns.
    pub async fn person_open(
        self: &Arc<Self>,
        thread: &ThreadId,
        profile: Option<&str>,
        url: Option<&str>,
    ) -> Result<ServerBrowserTab, Trouble> {
        let (tab, url) = self
            .open(thread, BrowserActor::Person, profile, url)
            .await?;
        if let Some(url) = url {
            self.load_later(&tab, url);
        }
        Ok(tab.view())
    }

    fn load_later(&self, tab: &Arc<Tab>, url: String) {
        let tab = Arc::clone(tab);
        let permission = crate::server::current_permission();
        tokio::spawn(async move {
            if permission.is_some_and(|p| p.check().is_err()) {
                return;
            }
            if let Err(PageError::Failed(words)) = tab.load(&url).await {
                tab.change(|state| {
                    state.loading = false;
                    state.problem = Some(words);
                });
            }
        });
    }

    /// Loads an address in a tab the person has.
    pub async fn person_navigate(&self, id: &str, url: &str) -> Result<(), Trouble> {
        let tab = self.persons(id)?;
        let url = self.address(url, &tab.thread, tab.owner).await?;
        check_caller()?;
        self.load_later(&tab, url);
        Ok(())
    }

    /// Back, forward, or the same page again.
    pub async fn person_go(&self, id: &str, step: Option<bool>) -> Result<(), Trouble> {
        let tab = self.persons(id)?;
        match step {
            Some(back) => {
                tab.go(back).await?;
            }
            None => tab.reload().await?,
        }
        Ok(())
    }

    /// Closes any tab.
    pub fn person_close(self: &Arc<Self>, id: &str) -> Result<(), Trouble> {
        self.tab(id)?;
        self.close_where(ServerBrowserStreamEnd::TabClosed, |tab| tab.id == id);
        Ok(())
    }

    /// Takes control of an agent's tab, or gives it back. Taken, it answers
    /// once what the agent was doing is over; nothing of the agent's starts
    /// after that.
    pub async fn person_control(&self, id: &str, take: bool) -> Result<(), Trouble> {
        let tab = self.tab(id)?;
        if tab.owner == BrowserActor::Person {
            return if take {
                Ok(())
            } else {
                Err(Trouble::Invalid("that tab is the person's own".into()))
            };
        }
        tab.hand_to(if take {
            BrowserActor::Person
        } else {
            BrowserActor::Agent
        });
        if take {
            let _ = tokio::time::timeout(CLOSE_WAIT, tab.acting.lock()).await;
        }
        Ok(())
    }

    /// Sets the viewport.
    pub async fn person_resize(&self, id: &str, width: u32, height: u32) -> Result<(), Trouble> {
        if !BROWSER_VIEWPORT_SIDE.contains(&width) || !BROWSER_VIEWPORT_SIDE.contains(&height) {
            return Err(Trouble::Invalid(format!(
                "a viewport is {} to {} on each side",
                BROWSER_VIEWPORT_SIDE.start(),
                BROWSER_VIEWPORT_SIDE.end()
            )));
        }
        self.persons(id)?.resize(width, height).await?;
        Ok(())
    }

    /// Answers a dialog.
    pub async fn person_dialog(
        &self,
        id: &str,
        accept: bool,
        text: Option<&str>,
    ) -> Result<(), Trouble> {
        let tab = self.persons(id)?;
        if tab.now().dialog.is_none() {
            return Err(Trouble::Invalid("the page has no dialog open".into()));
        }
        tab.answer(accept, text).await?;
        Ok(())
    }

    /// Puts an input behind the earlier ones of `connection`, so what is
    /// typed arrives in order, and returns the wait for its end.
    pub fn queue_input(
        self: &Arc<Self>,
        connection: u64,
        tab: String,
        input: ServerBrowserInput,
    ) -> Result<oneshot::Receiver<Result<(), Trouble>>, Trouble> {
        let (done, waits) = oneshot::channel();
        let mut inputs = lock(&self.inputs);
        let queue = inputs.entry(connection).or_insert_with(|| {
            let (queue, mut waiting) = mpsc::channel::<Queued>(INPUT_QUEUE);
            let service = Arc::downgrade(self);
            tokio::spawn(async move {
                while let Some(next) = waiting.recv().await {
                    let Some(service) = service.upgrade() else {
                        return;
                    };
                    let done = crate::server::checked_task(
                        next.permission,
                        service.person_input(&next.tab, next.input),
                    )
                    .await;
                    let _ = next.done.send(done);
                }
            });
            queue
        });
        queue
            .try_send(Queued {
                permission: crate::server::current_permission(),
                tab,
                input,
                done,
            })
            .map_err(|_| Trouble::Invalid("the page is busy; that input was dropped".into()))?;
        Ok(waits)
    }

    /// Does what the person did to the page. A dialog that opens because of
    /// it is not a failure: the tab shows it.
    async fn person_input(&self, id: &str, input: ServerBrowserInput) -> Result<(), Trouble> {
        if let ServerBrowserInput::Text { text } = &input
            && text.0.chars().count() > SERVER_BROWSER_TEXT_MAX
        {
            return Err(Trouble::Invalid(format!(
                "at most {SERVER_BROWSER_TEXT_MAX} characters at a time"
            )));
        }
        let tab = self.persons(id)?;
        let _turn = tab.acting.lock().await;
        check_caller()?;
        // An agent may have got it back while this waited its turn.
        if tab.now().control != BrowserActor::Person {
            return Err(Trouble::AgentHasControl);
        }
        match tab.person(input).await {
            Ok(()) | Err(PageError::Dialog) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    /// Watches a tab for `connection`; `reply` writes the answer.
    pub async fn watch(
        &self,
        connection: u64,
        tx: &mpsc::Sender<Outbound>,
        id: &str,
        reply: impl FnOnce(u32) -> String,
    ) -> Result<(), Trouble> {
        self.watch_with_reply(connection, tx, id, |stream| Outbound::Text(reply(stream)))
            .await
    }

    /// The paired server binds the watch reply to the requesting engine.
    pub(crate) async fn watch_with_reply(
        &self,
        connection: u64,
        tx: &mpsc::Sender<Outbound>,
        id: &str,
        reply: impl FnOnce(u32) -> Outbound,
    ) -> Result<(), Trouble> {
        let tab = self.tab(id)?;
        if self.viewers.open(connection, tx, &tab, reply).await {
            Ok(())
        } else {
            Err(Trouble::Invalid(
                "this app already watches as many tabs as it may".into(),
            ))
        }
    }

    /// Ends one watch.
    pub fn unwatch(&self, connection: u64, stream: u32) {
        self.viewers.stop(connection, stream);
    }

    /// `connection` drew the stills up to `seq`.
    pub fn drew(&self, connection: u64, stream: u32, seq: u64) {
        self.viewers.drew(connection, stream, seq);
    }

    /// A new client has no listeners for the previous client's stills.
    pub(crate) fn end_watches(&self, connection: u64) {
        self.viewers.forget(connection);
    }

    /// `connection` closed.
    pub fn forget(&self, connection: u64) {
        self.end_watches(connection);
        lock(&self.inputs).remove(&connection);
    }

    // Files.

    /// Where the files an agent uploads in `tab` lie while it is open.
    fn staging(&self, tab: &Tab) -> PathBuf {
        lock(&self.saved)
            .private_root()
            .join(format!("files-{}", tab.id))
    }

    /// Copies attachments, which the caller found on the tab's thread, to
    /// where the browser reads them.
    async fn stage(&self, tab: &Tab, files: &[BrowserFile]) -> Result<Vec<String>, Trouble> {
        let failed = |error: String| Trouble::Failed(error);
        let root = self
            .staging(tab)
            .join(uuid::Uuid::now_v7().simple().to_string());
        let mut paths = Vec::with_capacity(files.len());
        for (index, file) in files.iter().enumerate() {
            let (info, bytes) = self
                .blobs
                .read_at_most(&file.id, MAX_BROWSER_UPLOAD)
                .await
                .map_err(|error| failed(error.to_string()))?;
            let name = crate::blobs::sanitize_name(&info.name)
                .map_err(|error| failed(error.to_string()))?;
            // A folder each: two attachments can have one name.
            let folder = root.join(index.to_string());
            profiles::private_dir(&folder).map_err(|error| failed(error.to_string()))?;
            let path = folder.join(name);
            tokio::fs::write(&path, bytes)
                .await
                .map_err(|error| failed(error.to_string()))?;
            paths.push(path.to_string_lossy().into_owned());
        }
        Ok(paths)
    }

    /// Starts recording an agent's tab.
    async fn record(&self, tab: &Arc<Tab>) -> Result<(), String> {
        if lock(&self.recordings).contains_key(&tab.id) {
            return Err("this tab is already being recorded".into());
        }
        let folder = lock(&self.saved).private_root().join("videos");
        let recording = record::start(&self.env, &folder, tab).await?;
        let mut recordings = lock(&self.recordings);
        // It closed meanwhile: dropping the recording deletes its file.
        if tab.now().ended.is_none() {
            recordings.insert(tab.id.clone(), recording);
        }
        Ok(())
    }

    /// Ends a recording and puts the video in the file store.
    async fn recorded(&self, tab: &Tab) -> Result<(BrowserFile, u32), String> {
        let recording = lock(&self.recordings).remove(&tab.id);
        let video = recording
            .ok_or("this tab is not being recorded")?
            .finish()
            .await?;
        // It closed meanwhile, perhaps because the agent may not use its
        // profile any more: the video goes with it.
        if tab.now().ended.is_some() {
            return Err("the tab closed".into());
        }
        let file = self.keep(&video).await?;
        Ok((file, video.seconds))
    }

    async fn keep(&self, video: &Video) -> Result<BrowserFile, String> {
        let words = |error: crate::blobs::BlobError| error.to_string();
        let bytes = tokio::fs::read(&video.path)
            .await
            .map_err(|error| error.to_string())?;
        // `ffmpeg` stops near the limit, not at it.
        if bytes.is_empty() || bytes.len() as u64 > MAX_BROWSER_RECORDING * 2 {
            return Err("the video is empty or too large".into());
        }
        let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
        let name = format!("browser-recording-{stamp}.{}", video.extension);
        let mime = format!("video/{}", video.extension);
        let upload = self
            .blobs
            .begin_upload(UploadOwner::Local, &name, bytes.len() as u64, Some(mime))
            .map_err(words)?;
        for (seq, chunk) in bytes.chunks(UPLOAD_CHUNK_SIZE as usize).enumerate() {
            self.blobs
                .append_chunk(UploadOwner::Local, upload.stream_id, seq as u64, chunk)
                .map_err(words)?;
        }
        let digest = blake3::hash(&bytes).to_hex().to_string();
        let info = self
            .blobs
            .commit_upload(UploadOwner::Local, &upload.upload_id, &digest)
            .await
            .map_err(words)?;
        Ok(BrowserFile {
            id: info.id,
            name: info.name,
            mime: info.mime,
            size: info.size,
        })
    }

    // What the browser says.

    fn heard(self: &Arc<Self>, browser: &Arc<Browser>, event: Event) {
        let Event {
            session,
            method,
            params,
        } = event;
        let tab = browser.tab_of(session.as_deref());
        match (method.as_str(), tab) {
            ("Target.attachedToTarget", tab) => self.attached(browser, tab, &params),
            ("Target.detachedFromTarget", _) => {
                let Some(gone) = params["sessionId"].as_str() else {
                    return;
                };
                let tab = lock(&browser.sessions).remove(gone);
                if let Some(tab) = tab.filter(|tab| tab.session() == gone) {
                    lock(&browser.sessions).retain(|_, held| !Arc::ptr_eq(held, &tab));
                    // Closed by its page, or by us, which said so already.
                    if tab.now().ended.is_none() {
                        self.finish(&tab, ServerBrowserStreamEnd::TabClosed);
                        let service = Arc::clone(self);
                        tokio::spawn(async move { service.retire().await });
                    }
                }
            }
            ("Target.targetInfoChanged", _) => {
                let info = &params["targetInfo"];
                let tab = info["targetId"]
                    .as_str()
                    .and_then(|target| browser.tab_with_target(target));
                if let (Some(tab), Some(title)) = (tab, info["title"].as_str()) {
                    let title: String = title.chars().take(300).collect();
                    if tab.now().title != title {
                        tab.change(|state| state.title = title);
                    }
                }
            }
            ("Fetch.requestPaused", Some(tab)) => {
                self.asked(browser, &tab, session.unwrap_or_default(), &params);
            }
            // The rest is about the tab's own page, not a frame's session.
            (method, Some(tab)) if session.as_deref() == Some(tab.session()) => {
                page_event(&tab, method, params);
            }
            _ => {}
        }
    }

    /// A page, frame or worker appeared. It waits until it is let go.
    fn attached(
        self: &Arc<Self>,
        browser: &Arc<Browser>,
        parent: Option<Arc<Tab>>,
        params: &Value,
    ) {
        let info = &params["targetInfo"];
        let (Some(session), Some(target)) =
            (params["sessionId"].as_str(), info["targetId"].as_str())
        else {
            return;
        };
        let go = |method: &str, params: Value| browser.cdp.tell(Some(session), method, params);
        // A frame or worker of a tab gets the tab's rules.
        if let Some(tab) = parent {
            lock(&browser.sessions).insert(session.to_owned(), tab);
            go(
                "Fetch.enable",
                json!({"patterns": [{"urlPattern": "*", "requestStage": "Request"}]}),
            );
            go(
                "Target.setAutoAttach",
                json!({"autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true}),
            );
            go("Runtime.runIfWaitingForDebugger", json!({}));
            return;
        }
        if info["type"] != "page" {
            // A service or shared worker, which belongs to no one tab.
            go("Runtime.runIfWaitingForDebugger", json!({}));
            browser.cdp.tell(
                None,
                "Target.detachFromTarget",
                json!({"sessionId": session}),
            );
            return;
        }
        let opener = info["openerId"]
            .as_str()
            .and_then(|opener| browser.tab_with_target(opener));
        match opener {
            // The person's page opened a window: another tab of theirs.
            Some(opener) if opener.owner == BrowserActor::Person => {
                let (service, browser) = (Arc::clone(self), Arc::clone(browser));
                let (session, target) = (session.to_owned(), target.to_owned());
                tokio::spawn(async move { service.popup(browser, opener, target, session).await });
            }
            // An agent's page opens none: the agent opens tabs itself.
            Some(_) => browser.close_target(target),
            None if *lock(&browser.expecting) > 0 => {
                lock(&browser.arrived).insert(target.to_owned(), session.to_owned());
                browser.arrival.notify_waiters();
            }
            None => browser.close_target(target),
        }
    }

    async fn popup(
        self: Arc<Self>,
        browser: Arc<Browser>,
        opener: Arc<Tab>,
        target: String,
        session: String,
    ) {
        let profile = opener
            .profile
            .as_ref()
            .and_then(|profile| lock(&self.saved).get(&profile.id).cloned());
        let _browsers = self.browsers.lock().await;
        let room = lock(&self.tabs).len() < SERVER_BROWSER_TABS_MAX;
        if !room || opener.now().ended.is_some() {
            browser.close_target(&target);
            return;
        }
        // The private storage is its opener's, and ends with its opener.
        let opened = self
            .adopt(
                &browser,
                &opener.thread,
                BrowserActor::Person,
                profile.as_ref(),
                target.clone(),
                session,
                None,
            )
            .await;
        if opened.is_err() {
            browser.close_target(&target);
        }
    }

    /// The page asks for an address: the browser waits for a yes or a no.
    fn asked(
        self: &Arc<Self>,
        browser: &Arc<Browser>,
        tab: &Arc<Tab>,
        session: String,
        params: &Value,
    ) {
        let Some(request) = params["requestId"].as_str().map(str::to_owned) else {
            return;
        };
        let url = params["request"]["url"].as_str().unwrap_or_default();
        let verdict = match url::Url::parse(url) {
            Ok(url) if matches!(url.scheme(), "http" | "https") => {
                policy::verdict(&url, tab.owner == BrowserActor::Agent)
            }
            // What a page made itself.
            Ok(url) if matches!(url.scheme(), "data" | "blob" | "about") => Verdict::Yes,
            Ok(_) => Verdict::No(Refusal::Scheme),
            Err(_) => Verdict::No(Refusal::Invalid),
        };
        // Only the page's own address is worth telling about.
        let page = params["resourceType"] == "Document"
            && params["frameId"].as_str() == Some(tab.now().frame.as_str());
        let answer = {
            let (cdp, tab) = (Arc::clone(&browser.cdp), Arc::clone(tab));
            move |refused: Option<Refusal>| match refused {
                None => cdp.tell(
                    Some(&session),
                    "Fetch.continueRequest",
                    json!({"requestId": request}),
                ),
                Some(refusal) => {
                    if page {
                        tab.change(|state| state.problem = Some(refusal.words()));
                    }
                    cdp.tell(
                        Some(&session),
                        "Fetch.failRequest",
                        json!({"requestId": request, "errorReason": "BlockedByClient"}),
                    );
                }
            }
        };
        match verdict {
            Verdict::Yes => answer(None),
            Verdict::No(refusal) => answer(Some(refusal)),
            Verdict::IfListed(port) => {
                let ports = self.ports.get().cloned();
                let thread = tab.thread.clone();
                tokio::spawn(async move {
                    let listed = match ports {
                        Some(ports) => ports.listed(&thread, port).await,
                        None => false,
                    };
                    answer((!listed).then_some(Refusal::NotListed(port)));
                });
            }
        }
    }

    /// A browser's process ended.
    async fn lost(self: &Arc<Self>, browser: &Arc<Browser>) {
        browser.gone.store(true, Ordering::SeqCst);
        let tabs: Vec<Arc<Tab>> = lock(&browser.sessions)
            .drain()
            .map(|(_, tab)| tab)
            .collect();
        for tab in tabs {
            if tab.now().ended.is_none() {
                self.finish(&tab, ServerBrowserStreamEnd::BrowserGone);
            }
        }
        let mut browsers = self.browsers.lock().await;
        if browsers
            .get(&browser.key)
            .is_some_and(|held| Arc::ptr_eq(held, browser))
        {
            browsers.remove(&browser.key);
        }
        drop(browsers);
        browser.end().await;
    }
}

async fn hear(
    service: Weak<ServerBrowserService>,
    browser: Arc<Browser>,
    mut events: mpsc::UnboundedReceiver<Event>,
) {
    while let Some(event) = events.recv().await {
        let Some(service) = service.upgrade() else {
            break;
        };
        service.heard(&browser, event);
    }
    match service.upgrade() {
        Some(service) => service.lost(&browser).await,
        None => browser.end().await,
    }
}

/// What a tab's own page says about itself.
fn page_event(tab: &Arc<Tab>, method: &str, mut params: Value) {
    let own_frame = |params: &Value| params["frameId"].as_str() == Some(tab.now().frame.as_str());
    match method {
        "Page.frameNavigated" => {
            let frame = &params["frame"];
            if frame["parentId"].is_string() {
                return;
            }
            let failed = frame["unreachableUrl"].as_str();
            let url = match failed {
                Some(url) => url.to_owned(),
                None => format!(
                    "{}{}",
                    frame["url"].as_str().unwrap_or_default(),
                    frame["urlFragment"].as_str().unwrap_or_default()
                ),
            };
            tab.forget_refs();
            tab.change(|state| {
                state.url = url;
                state.documents += 1;
                state.loading = true;
                if let Some(id) = frame["id"].as_str() {
                    state.frame = id.to_owned();
                }
                if failed.is_none() {
                    state.problem = None;
                }
            });
        }
        "Page.navigatedWithinDocument" if own_frame(&params) => {
            if let Some(url) = params["url"].as_str() {
                tab.change(|state| state.url = url.to_owned());
            }
        }
        "Page.frameStartedLoading" if own_frame(&params) => {
            tab.change(|state| state.loading = true);
        }
        "Page.frameStoppedLoading" if own_frame(&params) => {
            tab.change(|state| state.loading = false);
        }
        "Page.javascriptDialogOpening" => {
            let kind = match params["type"].as_str() {
                Some("confirm") => BrowserDialogKind::Confirm,
                Some("prompt") => BrowserDialogKind::Prompt,
                Some("beforeunload") => BrowserDialogKind::BeforeUnload,
                _ => BrowserDialogKind::Alert,
            };
            let short = |value: &Value| -> String {
                value
                    .as_str()
                    .unwrap_or_default()
                    .chars()
                    .take(2_000)
                    .collect()
            };
            let dialog = BrowserDialog {
                kind,
                message: short(&params["message"]),
                default_text: (kind == BrowserDialogKind::Prompt)
                    .then(|| short(&params["defaultPrompt"])),
            };
            tab.change(|state| state.dialog = Some(dialog));
        }
        "Page.javascriptDialogClosed" => tab.change(|state| state.dialog = None),
        "Page.fileChooserOpened" => {
            if let Some(node) = params["backendNodeId"].as_i64() {
                tab.signal(Signal::Chooser {
                    node,
                    multiple: params["mode"] == "selectMultiple",
                });
            }
        }
        "Input.dragIntercepted" => tab.signal(Signal::Drag(params["data"].take())),
        "Inspector.targetCrashed" => tab.change(|state| {
            state.loading = false;
            state.problem = Some("the page crashed; load it again".into());
        }),
        "Page.screencastFrame" => {
            let ack = params["sessionId"].take();
            let decoded = params["data"]
                .as_str()
                .and_then(|data| base64::engine::general_purpose::STANDARD.decode(data).ok());
            let Some(jpeg) = decoded else {
                tab.tell("Page.screencastFrameAck", json!({"sessionId": ack}));
                return;
            };
            if jpeg.len() <= MAX_STILL {
                tab.still(jpeg, &ack);
                return;
            }
            let tab = Arc::clone(tab);
            tokio::task::spawn_blocking(move || {
                let smaller = image::load_from_memory(&jpeg)
                    .map_err(|error| error.to_string())
                    .and_then(crate::devices::frame::encode_still);
                match smaller {
                    Ok(still) => tab.still(still.jpeg, &ack),
                    Err(_) => tab.tell("Page.screencastFrameAck", json!({"sessionId": ack})),
                }
            });
        }
        _ => {}
    }
}
