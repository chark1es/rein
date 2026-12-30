//! Daemon-side publishing of agent alerts (ADR-051).
//!
//! The switch is off until the person turns it on in Settings → Notifications.
//! While it is on, and only while the relay socket is attached, this service
//! observes the thread event stream and publishes a fixed transition for the
//! moments a phone should know about: a turn started, a turn finished, a turn
//! failed, an approval is waiting, an agent asked a question, or a turn stopped
//! at a limit that will not resume by itself.
//!
//! Nothing else leaves the machine. The payload has fields for the thread id,
//! its title, the project name, the state, a transition id and the time — no
//! prompt text, tool output, file path or credential can be carried. The
//! `working` transition is published once per turn start, not for the events
//! inside the turn, so an Android Live Update is not refreshed per token or
//! tool call (ADR-053).
//!
//! An alert that cannot be handed to the relay because the socket is down is
//! not lost: the latest one per thread waits in a small outbox (at most
//! [`OUTBOX_LIMIT`] threads, each for at most [`OUTBOX_TTL`]) and is sent once
//! when the relay reconnects (ADR-090).
//!
//! What the phones show live is kept across a restart ([`shown`]), so the end
//! of it can still be told.

mod shown;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use rein_protocol::{
    AgentActivity, AgentAlertSettings, AgentAlertState, Event, ThreadId, ThreadSummary, TurnId,
    TurnStatus,
};
use tokio::sync::{Mutex, RwLock, broadcast, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{Duration, Instant};

/// How many threads may have an alert waiting for the relay.
pub const OUTBOX_LIMIT: usize = 50;

/// How long an alert may wait for the relay before it is too stale to send.
pub const OUTBOX_TTL: Duration = Duration::from_secs(600);

/// How long a finished or failed turn may wait. rein-connect drops a
/// completion older than two minutes by default (`push_completion_max_age`),
/// and an older relay without that check would buzz the phone about a turn
/// long done, so the daemon applies the same window itself.
pub const COMPLETION_TTL: Duration = Duration::from_secs(120);

/// How often held alerts are retried while the socket is attached, for one
/// held because the outbound queue was momentarily full.
pub const OUTBOX_RETRY: Duration = Duration::from_secs(30);

/// How long a handed-over alert waits for its write receipt before it is
/// held for the next flush instead. A late write then repeats its
/// transition id, which connect treats as a replay.
pub const ALERT_WRITE_WAIT: Duration = Duration::from_secs(5);

/// How long after a start the threads the phones still show are looked at
/// ([`AgentAlertService::end_what_a_restart_cut`]): by then turns the restart
/// cut short go on (ADR-117) and waits are worked out again (ADR-078).
const RESTART_SETTLE: Duration = Duration::from_secs(10);

/// How long a turn rein means to continue after a restart may take to start
/// before the phones are told it did not.
const RESTART_CONTINUE_WAIT: Duration = Duration::from_secs(120);

use crate::journal::WireEvent;
use crate::remote::SessionIdentity;
use crate::threads::ThreadManager;

/// Persisted switch for this machine.
#[derive(Debug)]
pub struct AgentAlertSettingsStore {
    path: PathBuf,
    value: RwLock<AgentAlertSettings>,
}

impl AgentAlertSettingsStore {
    /// Opens `<data_dir>/agent-alerts.json`; a bad file falls back to off.
    pub fn open(data_dir: &Path) -> Self {
        let path = data_dir.join("agent-alerts.json");
        let value = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice::<AgentAlertSettings>(&bytes).unwrap_or_else(
                |error| {
                    tracing::warn!(%error, path = %path.display(), "ignoring unreadable agent alert settings");
                    AgentAlertSettings::default()
                },
            ),
            Err(_) => AgentAlertSettings::default(),
        };
        Self {
            path,
            value: RwLock::new(value),
        }
    }

    /// An in-memory store for tests.
    pub fn in_memory() -> Self {
        Self {
            path: PathBuf::new(),
            value: RwLock::new(AgentAlertSettings::default()),
        }
    }

    /// The current value.
    pub async fn get(&self) -> AgentAlertSettings {
        *self.value.read().await
    }

    /// Saves and returns the new value.
    pub async fn set(&self, settings: AgentAlertSettings) -> Result<AgentAlertSettings, String> {
        if !self.path.as_os_str().is_empty() {
            let bytes = serde_json::to_vec_pretty(&settings)
                .map_err(|error| format!("could not serialise alert settings: {error}"))?;
            std::fs::write(&self.path, bytes)
                .map_err(|error| format!("could not save alert settings: {error}"))?;
        }
        *self.value.write().await = settings;
        Ok(settings)
    }
}

/// The fields an alert needs from one thread, before it becomes a payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivityThread {
    /// Thread id.
    pub id: ThreadId,
    /// Human title.
    pub title: String,
    /// Project display name.
    pub project: String,
}

impl ActivityThread {
    /// Reads the fields the payload may carry from a summary.
    ///
    /// A thread running in a worktree lives under `<location>/<project>/
    /// <branch>`, so its own folder is the branch, not the project. Naming the
    /// branch folder would tell the person the wrong project, so the folder
    /// under a known worktree location is used; without one the workspace's own
    /// folder is the best answer available.
    pub fn from_summary(summary: &ThreadSummary, worktree_roots: &[PathBuf]) -> Self {
        let path = summary
            .project_path
            .as_deref()
            .unwrap_or(&summary.workspace_path);
        let project = project_name(path, worktree_roots);
        Self {
            id: summary.thread_id.clone(),
            title: summary.title.clone(),
            project,
        }
    }
}

/// Where this daemon may have put worktree checkouts.
///
/// The location is a live setting (Settings → Worktrees), so it is resolved
/// when an alert is built rather than captured once at startup. The default
/// `<data_dir>/worktrees` stays in the list as well, because a thread created
/// before the location changed still lives under it.
#[derive(Clone)]
pub struct WorktreeRoots {
    settings: Option<Arc<crate::worktrees::settings::WorktreeSettingsStore>>,
    data_dir: Option<PathBuf>,
    /// A fixed list, used by tests instead of the live settings.
    roots: Option<Arc<Vec<PathBuf>>>,
}

impl WorktreeRoots {
    /// Reads the configured location and keeps the default root as a fallback.
    pub fn configured(
        settings: Arc<crate::worktrees::settings::WorktreeSettingsStore>,
        data_dir: PathBuf,
    ) -> Self {
        Self {
            settings: Some(settings),
            data_dir: Some(data_dir),
            roots: None,
        }
    }

    /// A fixed list for tests.
    pub fn fixed(roots: Vec<PathBuf>) -> Self {
        Self {
            settings: None,
            data_dir: None,
            roots: Some(Arc::new(roots)),
        }
    }

    fn roots_list(&self) -> Vec<PathBuf> {
        if let Some(roots) = &self.roots {
            return roots.to_vec();
        }
        let mut roots = Vec::new();
        if let Some(settings) = &self.settings
            && let Some(location) = settings.get().location
        {
            let home = dirs::home_dir();
            if let Ok(path) =
                crate::worktrees::settings::expand_location(&location, home.as_deref())
            {
                roots.push(path);
            }
        }
        if let Some(data_dir) = &self.data_dir {
            roots.push(data_dir.join("worktrees"));
        }
        roots
    }
}

/// The project folder to show for a thread's checkout.
///
/// `project_path` (an import or fork) already names the project, so the caller
/// resolves that first. A worktree checkout is identified by living directly
/// below one of the daemon's worktree locations with a project folder and a
/// branch folder under it, and by being a linked checkout (its `.git` is a
/// file). The location is the configured one, so a custom Settings → Worktrees
/// location names the project too, while an ordinary checkout that merely sits
/// two folders below a broad location (`~/code/acme/api`) keeps its own name.
/// Everything else keeps today's behaviour: the workspace's own folder name.
fn project_name(path: &str, worktree_roots: &[PathBuf]) -> String {
    if !Path::new(path).join(".git").is_file() {
        return folder_name(path);
    }
    for root in worktree_roots {
        let Ok(relative) = Path::new(path).strip_prefix(root) else {
            continue;
        };
        let mut parts = relative.components().filter_map(|part| match part {
            std::path::Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
            _ => None,
        });
        let project = parts.next();
        let branch = parts.next();
        if let (Some(project), Some(_), None) = (project, branch, parts.next()) {
            return project;
        }
    }
    folder_name(path)
}

fn folder_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Which alertable state a finished turn is, if any.
///
/// The turn's own status is the truth, not the agent state it lands in: a
/// person's Stop also becomes `AgentState::Error`, and a usage limit lands in
/// Done without meaning the work finished. A turn the person stopped says
/// nothing new, so it does not alert.
pub fn completion_alert(status: TurnStatus) -> Option<AgentAlertState> {
    match status {
        TurnStatus::Completed => Some(AgentAlertState::Completed),
        TurnStatus::Failed => Some(AgentAlertState::Failed),
        TurnStatus::Interrupted => None,
        TurnStatus::TokenLimit | TurnStatus::TurnLimit => Some(AgentAlertState::Limit),
    }
}

/// Whether a thread whose turn ended is waiting on something rather than
/// finished (ADR-078).
pub fn is_waiting(summary: &ThreadSummary) -> bool {
    summary.active_turn_id.is_none() && summary.lifecycle.working && !summary.waits.is_empty()
}

/// How the last turn of a thread that runs none ended, as far as its state
/// still says so. A turn toward a goal that goes on is no end (ADR-144), and a
/// limit that resumes on its own is none either.
fn ended(summary: &ThreadSummary) -> Option<AgentAlertState> {
    use rein_protocol::{AgentState, GoalStatus};
    let goes_on = summary
        .goal
        .as_ref()
        .is_some_and(|goal| goal.status == GoalStatus::Active);
    match summary.agent_state {
        AgentState::Done if !goes_on => Some(AgentAlertState::Completed),
        AgentState::Error => Some(AgentAlertState::Failed),
        AgentState::RateLimited => limit_alert(false),
        _ => None,
    }
}

/// Whether a thread with no turn running still waits on the person: a
/// subagent's card or approval it shows outlives its turns (ADR-151), and
/// the daemon's one model of open waits keeps its hand up.
pub fn holds_a_hand(summary: &ThreadSummary) -> bool {
    summary.active_turn_id.is_none()
        && summary.agent_state == rein_protocol::AgentState::AwaitingApproval
}

/// Whether a snooze hides the thread at `now`. The summary carries no snooze
/// while a raised hand shows the thread early.
fn snoozed(summary: &ThreadSummary, now: DateTime<Utc>) -> bool {
    summary.snoozed_until.is_some_and(|until| until > now)
}

/// Which alertable state a provider pause is, if any.
///
/// Auto-resume means the daemon will continue by itself, so the person is not
/// needed; without it the thread waits for the person and the phone says so.
pub fn limit_alert(auto_resume: bool) -> Option<AgentAlertState> {
    if auto_resume {
        None
    } else {
        Some(AgentAlertState::Limit)
    }
}

/// A secret card waits for the person like a question does (ADR-151), so it
/// alerts as "needs input" and settles like an answered one. Only the state
/// leaves the daemon, never the card's text. The second value is whether the
/// hand is a subagent's shown on this thread, a card or a forwarded approval
/// or question: one that outlives the thread's own turns.
fn secret_card_as_hand(event: Event) -> (Event, bool) {
    let shown = match &event {
        Event::SecretRequested { request, .. } => request.asked_in.is_some(),
        // Only a subagent's thread has a subagent id, and only a parent's
        // mirror of its hand names one on a thread that alerts.
        Event::ApprovalRequested { subagent_id, .. } => subagent_id.is_some(),
        _ => false,
    };
    let event = match event {
        Event::SecretRequested {
            thread_id,
            turn_id,
            request,
        } => Event::ApprovalRequested {
            thread_id,
            turn_id,
            approval_id: request.request_id,
            subagent_id: None,
            kind: rein_protocol::ApprovalKind::Question,
            prompt: String::new(),
            options: Vec::new(),
            native_subagent: None,
            questions: Vec::new(),
        },
        Event::SecretRequestResolved {
            thread_id,
            request_id,
            ..
        } => Event::ApprovalResolved {
            thread_id,
            approval_id: request_id,
            option_id: None,
            public_answer: None,
            by_device: None,
        },
        other => other,
    };
    (event, shown)
}

/// Which alertable state an approval hand is.
pub fn approval_state(kind: rein_protocol::ApprovalKind) -> AgentAlertState {
    if kind == rein_protocol::ApprovalKind::Question {
        AgentAlertState::Input
    } else {
        AgentAlertState::Approval
    }
}

/// Whether the phone keeps showing this state until a later one replaces it:
/// a Live Update's `working`, or a hand waiting for the person (ADR-053).
fn stays_shown(state: AgentAlertState) -> bool {
    matches!(
        state,
        AgentAlertState::Working | AgentAlertState::Approval | AgentAlertState::Input
    )
}

/// How a transition leaves the daemon. Tests replace the relay with a recorder.
#[async_trait::async_trait]
pub trait ActivityPublisher: Send + Sync {
    /// Hands one activity to the relay socket `session` authenticated,
    /// without waiting. The receipt fires once its frame is written; `None`
    /// means it could not be queued (not connected, another session's
    /// socket, a full queue).
    fn send(
        &self,
        activity: AgentActivity,
        session: Option<&SessionIdentity>,
    ) -> Option<oneshot::Receiver<()>>;

    /// The signed-in session alerts are published for. `None` means there is
    /// nobody to deliver to, so nothing is held.
    fn session(&self) -> Option<SessionIdentity> {
        None
    }

    /// Changes each time the relay reconnects, so held alerts can be sent.
    /// `None` means there is nothing to wait for.
    fn reconnects(&self) -> Option<watch::Receiver<u64>> {
        None
    }
}

#[async_trait::async_trait]
impl ActivityPublisher for crate::remote::RelayDialer {
    fn send(
        &self,
        activity: AgentActivity,
        session: Option<&SessionIdentity>,
    ) -> Option<oneshot::Receiver<()>> {
        self.send_activity(activity, session)
    }

    fn session(&self) -> Option<SessionIdentity> {
        crate::remote::RelayDialer::session(self)
    }

    fn reconnects(&self) -> Option<watch::Receiver<u64>> {
        Some(self.watch_reconnects())
    }
}

/// An alert waiting for the relay.
struct HeldAlert {
    activity: AgentActivity,
    held_at: Instant,
    /// Hold order, so alerts held in the same instant still flush in order.
    order: u64,
    /// The session it was raised under; it is only ever sent on a socket that
    /// session authenticated.
    session: SessionIdentity,
    /// Handed to the socket; its write receipt is awaited.
    in_flight: bool,
}

impl HeldAlert {
    /// Whether it is still worth sending: a finished or failed turn for
    /// [`COMPLETION_TTL`], like the relay's own freshness check, anything
    /// else for [`OUTBOX_TTL`].
    fn fresh(&self, now: Instant, wall: DateTime<Utc>) -> bool {
        let ttl = if self.activity.state.is_terminal() {
            COMPLETION_TTL
        } else {
            OUTBOX_TTL
        };
        let wall_age = wall
            .signed_duration_since(self.activity.at)
            .to_std()
            .unwrap_or_default();
        now.duration_since(self.held_at) < ttl && wall_age < ttl
    }
}

/// Where an alert reads the thread's title and project from.
///
/// The daemon's [`ThreadManager`] is the real answer; tests inject a small
/// table so the observation rules can be exercised without a full manager.
#[async_trait::async_trait]
pub trait ThreadLookup: Send + Sync {
    /// The thread's summary, or `None` when it no longer exists.
    async fn thread_summary(&self, thread_id: &ThreadId) -> Option<ThreadSummary>;
    /// A held thread keeps its outstanding phone update through repair.
    fn quarantined(&self, _thread_id: &ThreadId) -> bool {
        false
    }
    /// The thread event stream the watcher follows.
    fn subscribe(&self) -> broadcast::Receiver<WireEvent>;
    /// Whether the person ended the thread's wait with Stop since this was
    /// last asked; asking clears it (ADR-078).
    fn take_wait_stopped(&self, _thread_id: &ThreadId) -> bool {
        false
    }
    /// Whether the person's own Stop interrupted the thread's last turn,
    /// rather than rein (a restart, a message sent in the middle of it).
    async fn stopped_by_person(&self, _thread_id: &ThreadId) -> bool {
        true
    }
    /// Whether rein goes on by itself with the turn a restart cut short
    /// (ADR-117), or `None` when no such turn is left on the thread.
    async fn restart_continues(&self, _thread_id: &ThreadId) -> Option<bool> {
        None
    }
}

#[async_trait::async_trait]
impl ThreadLookup for ThreadManager {
    fn quarantined(&self, id: &ThreadId) -> bool {
        ThreadManager::quarantined(self, id)
    }
    async fn thread_summary(&self, thread_id: &ThreadId) -> Option<ThreadSummary> {
        ThreadManager::thread_summary(self, thread_id).await
    }

    fn subscribe(&self) -> broadcast::Receiver<WireEvent> {
        ThreadManager::subscribe(self)
    }

    fn take_wait_stopped(&self, thread_id: &ThreadId) -> bool {
        ThreadManager::take_wait_stopped(self, thread_id)
    }

    async fn stopped_by_person(&self, thread_id: &ThreadId) -> bool {
        // A daemon on its way out ends every turn itself (ADR-117).
        !self.is_closing() && ThreadManager::stopped_by_person(self, thread_id).await
    }

    async fn restart_continues(&self, thread_id: &ThreadId) -> Option<bool> {
        self.restart_continuation(thread_id)
            .await
            .map(|(_, continues)| continues)
    }
}

/// What the daemon remembers about one thread between events.
#[derive(Default)]
struct ThreadAlerts {
    /// The state of the last frame it published.
    published: Option<AgentAlertState>,
    /// A usage limit was published for the turn now finishing, so its Failed
    /// completion is the same stop and must not alert again.
    limit_alerted: bool,
    /// The turn whose start already published `working`.
    ///
    /// A turn start is one transition even when the daemon sees the event more
    /// than once, so the id stops a repeat from resetting the phone's ongoing
    /// notification to "Working" (ADR-053).
    working_turn: Option<TurnId>,
    /// A turn started and has not completed yet, as seen in event order.
    running: bool,
    /// Hands raised in the running turn that nobody has answered yet.
    open_hands: HashSet<String>,
    /// Subagents' cards, approvals and questions this thread shows that
    /// nobody has answered yet (ADR-151). They outlive the thread's own
    /// turns, so a turn boundary keeps them: the thread is neither working
    /// nor done while one is open.
    shown_hands: HashSet<String>,
    /// The phone was told this turn is waiting on the person, so answering
    /// the last open hand must tell it the agent is working again.
    told_waiting: bool,
    /// The last turn finished into a wait (ADR-078): its `completed` alert is
    /// held until the wait ends with no new turn, because the thread is not
    /// done while it waits.
    deferred_finish: bool,
}

impl ThreadAlerts {
    /// Forgets the per-turn hand tracking at a turn boundary. A subagent's
    /// hand shown here is not the turn's and stays; while one is open the
    /// phone keeps waiting on the person, so the last answer is what puts a
    /// running turn back to working.
    fn reset_turn(&mut self, running: bool) {
        self.running = running;
        self.open_hands.clear();
        self.told_waiting = !self.shown_hands.is_empty();
    }
}

/// Watches the thread stream and publishes while the switch is on.
pub struct AgentAlertService {
    settings: Arc<AgentAlertSettingsStore>,
    manager: Option<Arc<dyn ThreadLookup>>,
    publisher: Arc<dyn ActivityPublisher>,
    /// Where this daemon may have put worktree checkouts, when known.
    worktree_roots: Option<WorktreeRoots>,
    /// The host switches from Connect, when this daemon has an inventory. A
    /// thread on a switched-off host alerts no one (ADR-057).
    hosts: Option<Arc<crate::hosts::HostInventory>>,
    published: Arc<Mutex<HashMap<ThreadId, ThreadAlerts>>>,
    /// The threads whose last frame says they work or wait for the person, so
    /// only an end takes them off the phone. Survives a restart.
    shown: Arc<shown::ShownThreads>,
    /// The latest alert per thread not yet written to the relay, in flight or
    /// held. Every hand-over happens under this lock, which is never held
    /// across a wait for the network, so a flush and a fresh publish for the
    /// same thread can never interleave and the watcher never stalls.
    outbox: Arc<Mutex<HashMap<ThreadId, HeldAlert>>>,
    /// The session `published` describes; a change clears it.
    seen_session: std::sync::Mutex<Option<Option<SessionIdentity>>>,
    watcher: Mutex<Option<JoinHandle<()>>>,
    flusher: Mutex<Option<JoinHandle<()>>>,
}

impl std::fmt::Debug for AgentAlertService {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AgentAlertService")
            .finish_non_exhaustive()
    }
}

/// The many events of a turn at work, none of which an alert is made from.
fn is_stream_detail(event: &Event) -> bool {
    matches!(event, Event::MessageDelta { .. } | Event::ToolCall { .. })
}

impl AgentAlertService {
    /// Builds the service; call [`Self::start`] to observe events.
    pub fn new(
        settings: Arc<AgentAlertSettingsStore>,
        manager: Option<Arc<dyn ThreadLookup>>,
        publisher: Arc<dyn ActivityPublisher>,
        worktree_roots: Option<WorktreeRoots>,
    ) -> Self {
        Self {
            shown: Arc::new(shown::ShownThreads::beside(&settings.path)),
            settings,
            manager,
            publisher,
            worktree_roots,
            hosts: None,
            published: Arc::new(Mutex::new(HashMap::new())),
            outbox: Arc::new(Mutex::new(HashMap::new())),
            seen_session: std::sync::Mutex::new(None),
            watcher: Mutex::new(None),
            flusher: Mutex::new(None),
        }
    }

    /// Mutes threads on hosts the account owner switched off in Connect.
    pub fn with_hosts(mut self, hosts: Arc<crate::hosts::HostInventory>) -> Self {
        self.hosts = Some(hosts);
        self
    }

    /// The current switch.
    pub async fn settings(&self) -> AgentAlertSettings {
        self.settings.get().await
    }

    /// Saves the switch. Turning it off also clears the dedupe memory, so the
    /// next time it is on, the current state can alert again.
    pub async fn set_enabled(&self, enabled: bool) -> Result<AgentAlertSettings, String> {
        let settings = self.settings.set(AgentAlertSettings { enabled }).await?;
        if !enabled {
            self.published.lock().await.clear();
            self.outbox.lock().await.clear();
            self.shown.clear();
        }
        Ok(settings)
    }

    /// Starts the one observation loop. Repeated calls are ignored.
    pub async fn start(self: &Arc<Self>) {
        self.start_flusher().await;
        let mut slot = self.watcher.lock().await;
        if slot.is_some() {
            return;
        }
        let Some(manager) = self.manager.clone() else {
            return;
        };
        let service = Arc::clone(self);
        *slot = Some(tokio::spawn(async move {
            let mut events = manager.subscribe();
            // Handling one event can wait for a thread's lock or the disk, and
            // the channel holds only so many: an approval that fell out of it
            // never reached a phone. So it is emptied here at once, and only
            // what can matter waits its turn.
            let (matters, mut waiting) = tokio::sync::mpsc::unbounded_channel();
            let handle = async {
                while let Some(event) = waiting.recv().await {
                    service.observe(event).await;
                }
            };
            let sort = async move {
                loop {
                    match events.recv().await {
                        Ok(event) if is_stream_detail(&event.event) => {}
                        Ok(event) => {
                            if matters.send(event).is_err() {
                                return;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(missed)) => {
                            tracing::warn!(missed, "agent alert watcher skipped thread events");
                        }
                        Err(broadcast::error::RecvError::Closed) => return,
                    }
                }
            };
            tokio::join!(sort, handle);
        }));
    }

    /// Sends held alerts each time the relay reconnects or the session
    /// changes, and every [`OUTBOX_RETRY`] while any wait.
    async fn start_flusher(self: &Arc<Self>) {
        let mut slot = self.flusher.lock().await;
        if slot.is_some() {
            return;
        }
        let Some(mut reconnects) = self.publisher.reconnects() else {
            return;
        };
        // The service holds this task's handle, so the task holds the service
        // weakly: dropping the service ends the loop at its next wake.
        let service = Arc::downgrade(self);
        *slot = Some(tokio::spawn(async move {
            let mut retry = tokio::time::interval(OUTBOX_RETRY);
            retry.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut watching = true;
            let started = Instant::now();
            let mut cut_short = true;
            loop {
                tokio::select! {
                    changed = reconnects.changed(), if watching => watching = changed.is_ok(),
                    // An alert held because the queue was momentarily full,
                    // not because the socket was gone, goes out on its own.
                    _ = retry.tick() => {}
                }
                let Some(service) = service.upgrade() else {
                    return;
                };
                service.flush().await;
                if cut_short && started.elapsed() >= RESTART_SETTLE {
                    let waited = started.elapsed() >= RESTART_CONTINUE_WAIT;
                    cut_short = !service.end_what_a_restart_cut(waited).await;
                }
            }
        }));
    }

    /// Tells the phones the end of what they still show from before a restart,
    /// where nothing else will: a wait that ended with the old process owes
    /// its `completed` (ADR-078), and a turn the restart cut short that rein
    /// does not go on with (ADR-117) has failed until the person continues
    /// it. A thread that works again ends by itself.
    ///
    /// Returns whether it is done: `false` while nobody is signed in yet, or a
    /// turn is about to be continued. With `waited`, one that never was is
    /// told as failed too.
    async fn end_what_a_restart_cut(&self, waited: bool) -> bool {
        let Some(manager) = self.manager.as_ref() else {
            return true;
        };
        if !self.settings.get().await.enabled {
            return true;
        }
        let Some(session) = self.publisher.session() else {
            return false;
        };
        let mut done = true;
        for (thread_id, finish_owed) in self.shown.all(Some(&session)) {
            if manager.quarantined(&thread_id) {
                continue;
            }
            let Some(summary) = manager.thread_summary(&thread_id).await else {
                self.shown.forget(&thread_id);
                continue;
            };
            if summary.active_turn_id.is_some() {
                continue;
            }
            let ended = ended(&summary);
            match manager.restart_continues(&thread_id).await {
                Some(true) if !waited => done = false,
                Some(_) => {
                    if let Some(thread) = self.alertable_thread(&thread_id, false).await {
                        self.publish(&thread, AgentAlertState::Failed, Utc::now())
                            .await;
                    }
                }
                // A finish that was owed, or one the relay never took: what
                // waited for it was only in the old process's memory.
                None if finish_owed || ended == Some(AgentAlertState::Completed) => {
                    // From here on it is this process's to release.
                    self.published
                        .lock()
                        .await
                        .entry(thread_id)
                        .or_default()
                        .deferred_finish = true;
                    self.release_deferred_finish(&summary).await;
                }
                None => {
                    if let Some(state) = ended
                        && let Some(thread) = self.alertable_thread(&thread_id, false).await
                    {
                        self.publish(&thread, state, Utc::now()).await;
                    }
                }
            }
        }
        done
    }

    /// Forgets what was published under another session: a new account (or
    /// the same one after a sign-out or revocation) has told the phone
    /// nothing yet, so its first alert must not be taken for a repeat.
    async fn note_session(&self, session: &Option<SessionIdentity>) {
        let changed = {
            let mut seen = self
                .seen_session
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let changed = seen.as_ref().is_some_and(|seen| seen != session);
            *seen = Some(session.clone());
            changed
        };
        if changed {
            self.published.lock().await.clear();
        }
    }

    /// Hands every held alert that is still fresh and belongs to the current
    /// session to the relay, oldest first, without waiting for any of them.
    ///
    /// An alert held under another session (a sign-out, another account, a
    /// revoked computer) is dropped, never sent. One already in flight is
    /// left to its receipt. Each leaves the outbox only once the socket has
    /// written it; the first one the relay cannot take stops the round.
    pub async fn flush(&self) {
        let session = self.publisher.session();
        self.note_session(&session).await;
        let mut receipts = Vec::new();
        // Read before the outbox lock: nothing waits while holding it.
        let enabled = self.settings.get().await.enabled;
        {
            let mut outbox = self.outbox.lock().await;
            if outbox.is_empty() {
                return;
            }
            if !enabled {
                outbox.clear();
                return;
            }
            let now = Instant::now();
            let wall = Utc::now();
            outbox
                .retain(|_, held| Some(&held.session) == session.as_ref() && held.fresh(now, wall));
            let mut waiting: Vec<(ThreadId, u64)> = outbox
                .iter()
                .filter(|(_, held)| !held.in_flight)
                .map(|(thread, held)| (thread.clone(), held.order))
                .collect();
            waiting.sort_by_key(|(_, order)| *order);
            for (thread, _) in waiting {
                let Some(held) = outbox.get_mut(&thread) else {
                    continue;
                };
                let Some(receipt) = self
                    .publisher
                    .send(held.activity.clone(), Some(&held.session))
                else {
                    break;
                };
                held.in_flight = true;
                self.note_handed(Some(&held.session), &thread, held.activity.state);
                receipts.push((
                    Handover {
                        thread,
                        transition: held.activity.transition.clone(),
                        state: held.activity.state,
                        session: Some(held.session.clone()),
                    },
                    receipt,
                ));
            }
        }
        for (handover, receipt) in receipts {
            self.track(handover, receipt).await;
        }
    }

    /// Settles one handed-over alert when its write receipt arrives, without
    /// making the caller wait for the network: a receipt that already fired
    /// is settled at once, any other in a task of its own.
    async fn track(&self, handover: Handover, mut receipt: oneshot::Receiver<()>) {
        let book = Book {
            outbox: Arc::clone(&self.outbox),
            published: Arc::clone(&self.published),
            shown: Arc::clone(&self.shown),
            publisher: Arc::clone(&self.publisher),
        };
        match receipt.try_recv() {
            Ok(()) => book.settle(handover, true).await,
            Err(oneshot::error::TryRecvError::Closed) => book.settle(handover, false).await,
            Err(oneshot::error::TryRecvError::Empty) => {
                tokio::spawn(async move {
                    let written = matches!(
                        tokio::time::timeout(ALERT_WRITE_WAIT, receipt).await,
                        Ok(Ok(()))
                    );
                    book.settle(handover, written).await;
                });
            }
        }
    }

    /// How many alerts wait for the relay, in flight or not.
    pub async fn held(&self) -> usize {
        self.outbox.lock().await.len()
    }

    /// Keeps an alert for `session`, replacing an older one for the same
    /// thread; past [`OUTBOX_LIMIT`] the oldest thread's is dropped.
    /// `in_flight` means its frame was handed over and its receipt is awaited.
    fn hold(
        outbox: &mut HashMap<ThreadId, HeldAlert>,
        activity: AgentActivity,
        session: SessionIdentity,
        in_flight: bool,
    ) {
        let now = Instant::now();
        let wall = Utc::now();
        outbox.retain(|_, held| held.session == session && held.fresh(now, wall));
        let order = outbox
            .values()
            .map(|held| held.order + 1)
            .max()
            .unwrap_or(0);
        outbox.insert(
            activity.thread_id.clone(),
            HeldAlert {
                activity,
                held_at: now,
                order,
                session,
                in_flight,
            },
        );
        while outbox.len() > OUTBOX_LIMIT {
            let Some(oldest) = outbox
                .iter()
                .min_by_key(|(_, held)| held.order)
                .map(|(thread, _)| thread.clone())
            else {
                break;
            };
            outbox.remove(&oldest);
        }
    }

    /// Remembers that the frame just handed over stays on the phone until an
    /// end replaces it. An end counts once it is written ([`Book::settle`]):
    /// one lost with a restart is still owed. Called with the outbox locked.
    fn note_handed(
        &self,
        session: Option<&SessionIdentity>,
        thread_id: &ThreadId,
        state: AgentAlertState,
    ) {
        if stays_shown(state) {
            self.shown.show(session, thread_id);
        }
    }

    /// Whether the phone still shows the thread as working or waiting, with no
    /// end on its way. A frame that says so and has not left yet is dropped,
    /// not counted.
    async fn phone_shows_live(&self, thread_id: &ThreadId) -> bool {
        let session = self.publisher.session();
        let mut outbox = self.outbox.lock().await;
        if let Some(held) = outbox.get(thread_id) {
            if !stays_shown(held.activity.state) {
                return false;
            }
            if !held.in_flight {
                outbox.remove(thread_id);
            }
        }
        self.shown.shows(session.as_ref(), thread_id)
    }

    /// The thread's last open hand was answered: a held approval or question
    /// must not reach the phone any more. With `working` (the turn runs on),
    /// it becomes the state it replaced; otherwise it is dropped.
    async fn retire_held_hand(&self, thread_id: &ThreadId, working: bool) {
        let mut outbox = self.outbox.lock().await;
        let Some(held) = outbox.get_mut(thread_id) else {
            return;
        };
        if !matches!(
            held.activity.state,
            AgentAlertState::Approval | AgentAlertState::Input
        ) {
            return;
        }
        if working {
            // A new transition: if the hand already went out, this puts the
            // phone back to working; if not, it replaces it.
            held.activity.state = AgentAlertState::Working;
            held.activity.at = Utc::now();
            held.activity.transition = uuid::Uuid::now_v7().to_string();
            held.in_flight = false;
        } else {
            outbox.remove(thread_id);
        }
    }

    /// Handles one thread event.
    async fn observe(self: &Arc<Self>, wire: WireEvent) {
        if !self.settings.get().await.enabled {
            return;
        }
        let (event, shown) = secret_card_as_hand(wire.event);
        match event {
            Event::ThreadUpserted(summary) => {
                self.release_deferred_finish(&summary).await;
                if summary.lifecycle.working {
                    // A new turn is a new set of transitions: its result can
                    // alert even when it repeats the previous one. The turn id
                    // stays: it is what keeps one turn start from publishing
                    // `working` twice.
                    let mut published = self.published.lock().await;
                    if let Some(alerts) = published.get_mut(&summary.thread_id) {
                        alerts.published = None;
                        alerts.limit_alerted = false;
                    }
                }
            }
            Event::TurnStarted {
                thread_id, turn_id, ..
            } => {
                // A Live Update is published once per turn start, not for the
                // many thread summaries, deltas and tool calls inside it.
                let first_start = {
                    let mut published = self.published.lock().await;
                    let alerts = published.entry(thread_id.clone()).or_default();
                    alerts.reset_turn(true);
                    // The wait woke the thread: this turn ends with its own
                    // completion, and an older Stop of a wait says nothing
                    // about it.
                    alerts.deferred_finish = false;
                    self.shown.owe_finish(&thread_id, false);
                    if let Some(manager) = self.manager.as_ref() {
                        manager.take_wait_stopped(&thread_id);
                    }
                    if alerts.working_turn.as_ref() == Some(&turn_id) {
                        false
                    } else {
                        alerts.working_turn = Some(turn_id.clone());
                        // A subagent's hand still up here: the phone keeps
                        // asking for the person, and the last answer says
                        // working instead.
                        alerts.shown_hands.is_empty()
                    }
                };
                // A snoozed thread's finish is not announced (see below), so
                // no Live Update starts for it.
                if !first_start || self.is_snoozed(&thread_id).await {
                    return;
                }
                let Some(thread) = self.alertable_thread(&thread_id, false).await else {
                    return;
                };
                self.publish(&thread, AgentAlertState::Working, Utc::now())
                    .await;
            }
            Event::ApprovalRequested {
                thread_id,
                approval_id,
                kind,
                ..
            } => {
                let Some(thread) = self.alertable_thread(&thread_id, true).await else {
                    return;
                };
                {
                    let mut published = self.published.lock().await;
                    let alerts = published.entry(thread_id.clone()).or_default();
                    if shown {
                        alerts.shown_hands.insert(approval_id);
                    } else {
                        alerts.open_hands.insert(approval_id);
                    }
                }
                let state = approval_state(kind);
                if self.publish(&thread, state, Utc::now()).await
                    && let Some(alerts) = self.published.lock().await.get_mut(&thread_id)
                {
                    alerts.told_waiting = true;
                }
            }
            Event::ApprovalResolved {
                thread_id,
                approval_id,
                ..
            } => {
                // Once answered, the same hand can be raised again later in
                // the same turn and should alert again. The turn's own
                // tracking stays, so a repeated start still publishes nothing.
                let (back_to_work, settled, running) = {
                    let mut published = self.published.lock().await;
                    let Some(alerts) = published.get_mut(&thread_id) else {
                        return;
                    };
                    alerts.published = None;
                    alerts.limit_alerted = false;
                    alerts.open_hands.remove(&approval_id);
                    alerts.shown_hands.remove(&approval_id);
                    let settled = alerts.open_hands.is_empty() && alerts.shown_hands.is_empty();
                    let resume = alerts.running && alerts.told_waiting && settled;
                    if resume {
                        alerts.told_waiting = false;
                    }
                    (resume, settled, alerts.running)
                };
                // Answered, a snoozed thread is put away again: the phone
                // hears of it once more when the turn ends.
                let snoozed = self.is_snoozed(&thread_id).await;
                // Answered while the relay was down: the held hand must not
                // ring the phone once it is back.
                if settled {
                    // A side chat never shows working, so its answered hand
                    // is dropped rather than turned back into working.
                    let side_chat = self.is_side_chat(&thread_id).await;
                    self.retire_held_hand(&thread_id, running && !side_chat && !snoozed)
                        .await;
                }
                // The phone still shows "Waiting for approval". While the turn
                // runs on, a fresh `working` transition puts its Live Update
                // back; a hand still open keeps it waiting (ADR-053).
                if back_to_work
                    && !snoozed
                    && let Some(thread) = self.alertable_thread(&thread_id, false).await
                {
                    self.publish(&thread, AgentAlertState::Working, Utc::now())
                        .await;
                }
            }
            Event::UsageLimitHit {
                thread_id,
                auto_resume,
                ..
            } => {
                let Some(state) = limit_alert(auto_resume) else {
                    return;
                };
                let Some(thread) = self.alertable_thread(&thread_id, false).await else {
                    return;
                };
                if self.publish(&thread, state, Utc::now()).await {
                    self.published
                        .lock()
                        .await
                        .entry(thread_id)
                        .or_default()
                        .limit_alerted = true;
                }
            }
            Event::TurnCompleted {
                thread_id,
                status,
                goal_continues,
                ..
            } => {
                let limit_stop = {
                    let mut published = self.published.lock().await;
                    match published.get_mut(&thread_id) {
                        Some(alerts) => {
                            // An answer that arrives after the turn ended must
                            // not restart its Live Update.
                            alerts.reset_turn(false);
                            alerts.limit_alerted
                        }
                        None => false,
                    }
                };
                if limit_stop {
                    if let Some(alerts) = self.published.lock().await.get_mut(&thread_id) {
                        alerts.limit_alerted = false;
                    }
                    // The limit alert already told the person; this completion
                    // is the same stop, not a separate failure or finish.
                    if completion_alert(status) != Some(AgentAlertState::Limit) {
                        return;
                    }
                }
                let Some(state) = completion_alert(status) else {
                    // The person stopped it in the app, which takes the
                    // thread off the phone itself (ADR-053). A turn rein
                    // interrupted (a restart, a message in the middle of it)
                    // goes on: the phone keeps showing it, and is owed its end.
                    let by_the_person = match self.manager.as_ref() {
                        Some(manager) => manager.stopped_by_person(&thread_id).await,
                        None => true,
                    };
                    if by_the_person {
                        self.shown.forget(&thread_id);
                    }
                    return;
                };
                // A turn toward a goal that goes on is not the end of the
                // work: the goal's last turn says it (ADR-144).
                if goal_continues && state == AgentAlertState::Completed {
                    return;
                }
                // A turn that ended into a wait (a watched PR, a background
                // task, a wake-up, a subagent's card still shown here) did
                // not finish the work: say nothing now, and say it once the
                // wait ends without waking the thread.
                if state == AgentAlertState::Completed
                    && (self.shows_a_hand(&thread_id).await
                        || match self.manager.as_ref() {
                            Some(manager) => {
                                manager
                                    .thread_summary(&thread_id)
                                    .await
                                    .is_some_and(|summary| {
                                        is_waiting(&summary) || holds_a_hand(&summary)
                                    })
                            }
                            None => false,
                        })
                {
                    self.shown.owe_finish(&thread_id, true);
                    self.published
                        .lock()
                        .await
                        .entry(thread_id)
                        .or_default()
                        .deferred_finish = true;
                    return;
                }
                // The person put the thread away until later, and a finished
                // turn does not bring it back. What needs them (an approval,
                // a question, a failure, a limit) still alerts, and so does
                // the end of what the phone was told: it would keep showing
                // the thread as working, or waiting, for good.
                if state == AgentAlertState::Completed
                    && self.is_snoozed(&thread_id).await
                    && !self.phone_shows_live(&thread_id).await
                {
                    return;
                }
                let Some(thread) = self.alertable_thread(&thread_id, false).await else {
                    return;
                };
                self.publish(&thread, state, Utc::now()).await;
                if let Some(alerts) = self.published.lock().await.get_mut(&thread_id) {
                    alerts.limit_alerted = false;
                }
            }
            _ => {}
        }
    }

    /// Publishes a held `completed` alert once its thread stops waiting with
    /// no new turn (ADR-078): the last wait was cleared or expired. A thread
    /// the person settled, moved or snoozed meanwhile says nothing, unless the
    /// phone still shows it as working or waiting: that has to end.
    async fn release_deferred_finish(&self, summary: &ThreadSummary) {
        if summary.lifecycle.working || summary.active_turn_id.is_some() || is_waiting(summary) {
            return;
        }
        {
            let mut published = self.published.lock().await;
            let Some(alerts) = published.get_mut(&summary.thread_id) else {
                return;
            };
            // A subagent's card or approval still shown here: the thread
            // waits on it.
            if !alerts.shown_hands.is_empty() || holds_a_hand(summary) {
                return;
            }
            if !std::mem::take(&mut alerts.deferred_finish) {
                return;
            }
        }
        self.shown.owe_finish(&summary.thread_id, false);
        // The person ended the wait with Stop: they know, and nothing finished.
        if self
            .manager
            .as_ref()
            .is_some_and(|manager| manager.take_wait_stopped(&summary.thread_id))
        {
            return;
        }
        if summary.agent_state != rein_protocol::AgentState::Done {
            return;
        }
        let put_away = summary.placed_by_user
            || summary.lifecycle.settled_override == Some(rein_protocol::SettledOverride::Settled)
            || snoozed(summary, Utc::now());
        if put_away && !self.phone_shows_live(&summary.thread_id).await {
            return;
        }
        let Some(thread) = self.alertable_thread(&summary.thread_id, false).await else {
            return;
        };
        self.publish(&thread, AgentAlertState::Completed, Utc::now())
            .await;
    }

    /// Whether a subagent's card is still shown on the thread (ADR-151).
    async fn shows_a_hand(&self, thread_id: &ThreadId) -> bool {
        self.published
            .lock()
            .await
            .get(thread_id)
            .is_some_and(|alerts| !alerts.shown_hands.is_empty())
    }

    /// Whether the thread is snoozed right now.
    async fn is_snoozed(&self, thread_id: &ThreadId) -> bool {
        match self.manager.as_ref() {
            Some(manager) => manager
                .thread_summary(thread_id)
                .await
                .is_some_and(|summary| snoozed(&summary, Utc::now())),
            None => false,
        }
    }

    /// Whether the thread is a side chat (ADR-112).
    async fn is_side_chat(&self, thread_id: &ThreadId) -> bool {
        match self.manager.as_ref() {
            Some(manager) => manager
                .thread_summary(thread_id)
                .await
                .is_some_and(|summary| summary.side_chat_of.is_some()),
            None => false,
        }
    }

    /// The thread an alert may name, or `None` for a subagent's thread or a
    /// thread on a switched-off host.
    ///
    /// A side chat names itself only for a raised hand (`hand`: an approval
    /// or a question), which the person must answer and which opens the side
    /// chat itself. Its progress (working, finished, failed, a limit) never
    /// alerts: the answer shows in its parent's panel (ADR-112).
    async fn alertable_thread(&self, thread_id: &ThreadId, hand: bool) -> Option<ActivityThread> {
        let summary = self.manager.as_ref()?.thread_summary(thread_id).await?;
        if summary.parent_thread_id.is_some() || (!hand && summary.side_chat_of.is_some()) {
            return None;
        }
        if self
            .hosts
            .as_ref()
            .is_some_and(|hosts| !hosts.is_enabled(&summary.host))
        {
            return None;
        }
        let roots = self
            .worktree_roots
            .as_ref()
            .map(WorktreeRoots::roots_list)
            .unwrap_or_default();
        Some(ActivityThread::from_summary(&summary, &roots))
    }

    /// Publishes one transition if the switch is on and it is new.
    ///
    /// Returns whether it was handed to the relay. Nothing here waits for the
    /// network: the alert waits in the outbox, in flight, until the socket
    /// writes it, and stays there to be sent again if it does not.
    pub async fn publish(
        &self,
        thread: &ActivityThread,
        state: AgentAlertState,
        at: DateTime<Utc>,
    ) -> bool {
        if !self.settings.get().await.enabled {
            return false;
        }
        // One reading of the session serves both the send and the hold tag.
        let session = self.publisher.session();
        self.note_session(&session).await;
        let already = |published: &HashMap<ThreadId, ThreadAlerts>| {
            published
                .get(&thread.id)
                .and_then(|alerts| alerts.published)
                == Some(state)
        };
        if already(&*self.published.lock().await) {
            return false;
        }
        let activity = AgentActivity {
            thread_id: thread.id.clone(),
            thread_title: thread.title.clone(),
            project_name: thread.project.clone(),
            state,
            at,
            transition: uuid::Uuid::now_v7().to_string(),
        };
        let handed_session;
        let receipt = {
            let mut outbox = self.outbox.lock().await;
            // A receipt settles under this lock, then records what was sent:
            // ask again now, so the same state is never sent twice.
            if already(&*self.published.lock().await) {
                return false;
            }
            if outbox
                .get(&thread.id)
                .is_some_and(|held| held.activity.state == state)
            {
                // The same transition already waits for, or is on, the relay.
                return false;
            }
            let receipt = self.publisher.send(activity.clone(), session.as_ref());
            if receipt.is_some() {
                self.note_handed(session.as_ref(), &thread.id, state);
            }
            handed_session = session.clone();
            match session {
                // Held until written, under the session it was raised in.
                Some(session) => {
                    Self::hold(&mut outbox, activity.clone(), session, receipt.is_some())
                }
                // Nobody signed in: nothing to keep.
                None if receipt.is_none() => return false,
                None => {}
            }
            receipt
        };
        let Some(receipt) = receipt else {
            return false;
        };
        self.track(
            Handover {
                thread: thread.id.clone(),
                transition: activity.transition,
                state,
                session: handed_session,
            },
            receipt,
        )
        .await;
        true
    }
}

/// One alert handed to the relay, waiting for its write receipt.
struct Handover {
    thread: ThreadId,
    transition: String,
    state: AgentAlertState,
    /// The session whose socket took it.
    session: Option<SessionIdentity>,
}

/// What a receipt settles against, shared with the task that waits for it.
struct Book {
    outbox: Arc<Mutex<HashMap<ThreadId, HeldAlert>>>,
    published: Arc<Mutex<HashMap<ThreadId, ThreadAlerts>>>,
    shown: Arc<shown::ShownThreads>,
    publisher: Arc<dyn ActivityPublisher>,
}

impl Book {
    /// Settles one alert's write receipt.
    ///
    /// Written: it leaves the outbox (unless something newer replaced it)
    /// and counts as published, but only for the session that is still
    /// current: a receipt that lands after a sign-out or another account
    /// signed in must not mark the new session's first alert as a repeat.
    /// Not written: it stays held, out of flight, for the next flush. Lock
    /// order is the outbox, then `published`, as in `publish`.
    async fn settle(&self, handover: Handover, written: bool) {
        let Handover {
            thread,
            transition,
            state,
            session,
        } = handover;
        let mut outbox = self.outbox.lock().await;
        let entry = outbox
            .get(&thread)
            .map(|held| held.activity.transition == transition);
        if !written {
            if entry == Some(true)
                && let Some(held) = outbox.get_mut(&thread)
            {
                held.in_flight = false;
            }
            return;
        }
        match entry {
            Some(true) => {
                outbox.remove(&thread);
            }
            // Something newer for this thread waits: it decides what the
            // phone shows, so this older one is not recorded over it.
            Some(false) => return,
            None => {}
        }
        if self.publisher.session() != session {
            return;
        }
        if !stays_shown(state) {
            self.shown.forget(&thread);
        }
        self.published
            .lock()
            .await
            .entry(thread)
            .or_default()
            .published = Some(state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Recorder {
        sent: Mutex<Vec<AgentActivity>>,
    }

    #[async_trait::async_trait]
    impl ActivityPublisher for Recorder {
        fn send(
            &self,
            activity: AgentActivity,
            _session: Option<&SessionIdentity>,
        ) -> Option<oneshot::Receiver<()>> {
            self.sent.try_lock().expect("sent is free").push(activity);
            Some(written())
        }
    }

    /// A receipt for a frame the socket already wrote.
    fn written() -> oneshot::Receiver<()> {
        let (done, receipt) = oneshot::channel();
        let _ = done.send(());
        receipt
    }

    fn thread() -> ActivityThread {
        ActivityThread {
            id: ThreadId::new("th_test"),
            title: "Fix the thing".into(),
            project: "rein".into(),
        }
    }

    /// A table of threads the observation tests can name.
    #[derive(Default)]
    struct Lookup {
        summaries: HashMap<ThreadId, ThreadSummary>,
        /// Threads whose wait the person ended with Stop.
        stopped: std::sync::Mutex<HashSet<ThreadId>>,
    }

    #[async_trait::async_trait]
    impl ThreadLookup for Lookup {
        async fn thread_summary(&self, thread_id: &ThreadId) -> Option<ThreadSummary> {
            self.summaries.get(thread_id).cloned()
        }

        fn subscribe(&self) -> broadcast::Receiver<WireEvent> {
            // These tests call `observe` directly; no watcher is started.
            broadcast::channel(1).0.subscribe()
        }

        fn take_wait_stopped(&self, thread_id: &ThreadId) -> bool {
            self.stopped.lock().expect("stopped").remove(thread_id)
        }
    }

    fn summary(thread_id: &ThreadId, parent: Option<&str>) -> ThreadSummary {
        use rein_protocol::{AgentState, HarnessKind, HostId, RuntimeMode, ThreadTab, Usage};

        ThreadSummary {
            computer_move: None,
            lifecycle: Box::new(rein_protocol::ThreadLifecycleView {
                working: true,
                ..Default::default()
            }),
            thread_id: thread_id.clone(),
            parent_thread_id: parent.map(ThreadId::new),
            host: HostId::new("host_test"),
            harness: HarnessKind::ClaudeCode,
            imported_from: None,
            agent_id: None,
            title: "Fix the thing".into(),
            workspace_path: "/work/rein".into(),
            project_path: None,
            branch: None,
            model: "test-model".into(),
            reported_model: None,
            runtime_mode: RuntimeMode::ApprovalRequired,
            reasoning_effort: None,
            reasoning_efforts: Vec::new(),
            reasoning_efforts_reported: false,
            models: Vec::new(),
            fast: false,
            fast_models: None,
            fast_available: None,
            tab: ThreadTab::Working,
            placed_by_user: false,
            pinned: false,
            snoozed_until: None,
            last_activity: Utc::now(),
            agent_state: AgentState::Done,
            usage: Usage::default(),
            ttft_ms: None,
            context_window: None,
            context_tokens: None,
            context_fill_percent: None,
            needs_attention: false,
            pending_guest_requests: 0,
            unread: false,
            resume_at: None,
            limit: None,
            queued_count: 0,
            queue_revision: 0,
            active_turn_id: None,
            turn_runtime_mode: None,
            provider_retry: None,
            steer: true,
            turn_controls: None,
            forked_from: None,
            rewind: rein_protocol::RewindMethod::Unsupported,
            file_rewind: false,
            chat: false,
            start_id: None,
            waits: Vec::new(),
            title_generating: false,
            suggested_prompt: None,
            goal: None,
            previous_harnesses: Vec::new(),
            side_chat_of: None,
            pull_request: None,
            restart_interrupted: None,
            continue_after_restart: true,
            group: None,
        }
    }

    /// A service that can name one thread and records what it publishes.
    fn observing_service(recorder: Arc<Recorder>) -> Arc<AgentAlertService> {
        let thread_id = ThreadId::new("th_test");
        let mut lookup = Lookup::default();
        lookup
            .summaries
            .insert(thread_id.clone(), summary(&thread_id, None));
        let store = Arc::new(AgentAlertSettingsStore::in_memory());
        Arc::new(AgentAlertService::new(
            store,
            Some(Arc::new(lookup) as Arc<dyn ThreadLookup>),
            recorder as Arc<dyn ActivityPublisher>,
            None,
        ))
    }

    /// Sends one event through the real observation path.
    async fn observe(service: &Arc<AgentAlertService>, event: Event) {
        let thread_id = match &event {
            Event::ThreadUpserted(summary) => summary.thread_id.clone(),
            _ => ThreadId::new("th_test"),
        };
        service
            .observe(WireEvent {
                seq: 0,
                thread_id,
                event,
            })
            .await;
    }

    fn working_event() -> Event {
        let thread_id = ThreadId::new("th_test");
        Event::ThreadUpserted(summary(&thread_id, None))
    }

    fn turn_started(turn_id: &str) -> Event {
        Event::TurnStarted {
            thread_id: ThreadId::new("th_test"),
            turn_id: rein_protocol::TurnId::new(turn_id),
            started_at: Utc::now(),
            harness: None,
        }
    }

    fn completion(status: TurnStatus) -> Event {
        Event::TurnCompleted {
            thread_id: ThreadId::new("th_test"),
            turn_id: rein_protocol::TurnId::new("turn_1"),
            usage: rein_protocol::Usage::default(),
            status,
            changes: None,
            goal_continues: false,
        }
    }

    fn approval_requested() -> Event {
        Event::ApprovalRequested {
            thread_id: ThreadId::new("th_test"),
            turn_id: rein_protocol::TurnId::new("turn_1"),
            approval_id: "approval_1".into(),
            subagent_id: None,
            native_subagent: None,
            questions: Vec::new(),
            kind: rein_protocol::ApprovalKind::Command,
            prompt: "Run the tests?".into(),
            options: Vec::new(),
        }
    }

    fn approval_resolved() -> Event {
        Event::ApprovalResolved {
            thread_id: ThreadId::new("th_test"),
            approval_id: "approval_1".into(),
            option_id: None,
            public_answer: None,
            by_device: None,
        }
    }

    fn limit_hit(auto_resume: bool) -> Event {
        Event::UsageLimitHit {
            thread_id: ThreadId::new("th_test"),
            reset_at: None,
            auto_resume,
        }
    }

    /// A service with no manager: these tests drive `publish` directly.
    fn service(_settings: AgentAlertSettings, recorder: Arc<Recorder>) -> AgentAlertService {
        let store = Arc::new(AgentAlertSettingsStore::in_memory());
        AgentAlertService::new(store, None, recorder as Arc<dyn ActivityPublisher>, None)
    }

    #[tokio::test]
    async fn nothing_is_published_while_the_switch_is_off() {
        let recorder = Arc::new(Recorder::default());
        let service = service(AgentAlertSettings::default(), Arc::clone(&recorder));
        assert!(
            !service
                .publish(&thread(), AgentAlertState::Completed, Utc::now())
                .await
        );
        assert!(recorder.sent.lock().await.is_empty());
    }

    #[tokio::test]
    async fn the_documented_fields_are_the_only_ones_published() {
        let recorder = Arc::new(Recorder::default());
        let service = service(AgentAlertSettings::default(), Arc::clone(&recorder));
        service.set_enabled(true).await.expect("enable");
        assert!(
            service
                .publish(&thread(), AgentAlertState::Completed, Utc::now())
                .await
        );
        let sent = recorder.sent.lock().await;
        assert_eq!(sent.len(), 1);
        let json = serde_json::to_value(&sent[0]).expect("json");
        let object = json.as_object().expect("object");
        let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
        keys.sort();
        assert_eq!(
            keys,
            vec![
                "at",
                "project_name",
                "state",
                "thread_id",
                "thread_title",
                "transition"
            ]
        );
        assert_eq!(object["thread_title"], "Fix the thing");
        assert_eq!(
            object["transition"].as_str().map(str::len),
            Some(36),
            "each transition carries its own identity"
        );
    }

    #[tokio::test]
    async fn the_same_state_is_not_published_twice() {
        let recorder = Arc::new(Recorder::default());
        let service = service(AgentAlertSettings::default(), Arc::clone(&recorder));
        service.set_enabled(true).await.expect("enable");
        let thread = thread();
        assert!(
            service
                .publish(&thread, AgentAlertState::Approval, Utc::now())
                .await
        );
        assert!(
            !service
                .publish(&thread, AgentAlertState::Approval, Utc::now())
                .await
        );
        assert_eq!(recorder.sent.lock().await.len(), 1);
    }

    #[tokio::test]
    async fn a_different_state_alerts_again() {
        let recorder = Arc::new(Recorder::default());
        let service = service(AgentAlertSettings::default(), Arc::clone(&recorder));
        service.set_enabled(true).await.expect("enable");
        let thread = thread();
        assert!(
            service
                .publish(&thread, AgentAlertState::Approval, Utc::now())
                .await
        );
        assert!(
            service
                .publish(&thread, AgentAlertState::Failed, Utc::now())
                .await
        );
        assert_eq!(recorder.sent.lock().await.len(), 2);
    }

    #[tokio::test]
    async fn settings_default_to_off() {
        let store = AgentAlertSettingsStore::in_memory();
        assert!(!store.get().await.enabled);
    }

    #[test]
    fn only_a_real_finished_turn_alerts() {
        use rein_protocol::TurnStatus;

        assert_eq!(
            completion_alert(TurnStatus::Completed),
            Some(AgentAlertState::Completed)
        );
        assert_eq!(
            completion_alert(TurnStatus::Failed),
            Some(AgentAlertState::Failed)
        );
        // A Stop ends the turn with an error state, but the person did it.
        assert_eq!(completion_alert(TurnStatus::Interrupted), None);
        // A limit stop is a request for the person, not "finished".
        assert_eq!(
            completion_alert(TurnStatus::TokenLimit),
            Some(AgentAlertState::Limit)
        );
        assert_eq!(
            completion_alert(TurnStatus::TurnLimit),
            Some(AgentAlertState::Limit)
        );
    }

    #[test]
    fn a_pause_alerts_only_when_nobody_resumes_it() {
        assert_eq!(limit_alert(true), None);
        assert_eq!(limit_alert(false), Some(AgentAlertState::Limit));
    }

    #[test]
    fn a_question_is_input_and_a_permission_is_approval() {
        use rein_protocol::ApprovalKind;

        assert_eq!(
            approval_state(ApprovalKind::Question),
            AgentAlertState::Input
        );
        assert_eq!(
            approval_state(ApprovalKind::Command),
            AgentAlertState::Approval
        );
        assert_eq!(
            approval_state(ApprovalKind::Plan),
            AgentAlertState::Approval
        );
    }

    #[tokio::test]
    async fn a_turn_start_publishes_working_once_and_never_per_event() {
        let recorder = Arc::new(Recorder::default());
        let service = observing_service(Arc::clone(&recorder));
        service.set_enabled(true).await.expect("enable");

        // The same start seen again — even after a summary reset the published
        // baseline — plus the work inside the turn, must not publish another
        // Live Update. The turn id, not the last state, is what remembers it.
        observe(&service, turn_started("turn_1")).await;
        observe(&service, working_event()).await;
        observe(&service, turn_started("turn_1")).await;
        observe(&service, working_event()).await;
        observe(&service, working_event()).await;

        let sent = recorder.sent.lock().await;
        assert_eq!(sent.len(), 1, "one turn start published more than once");
        assert_eq!(sent[0].state, AgentAlertState::Working);
        assert_eq!(sent[0].thread_id, ThreadId::new("th_test"));
        assert_eq!(sent[0].thread_title, "Fix the thing");
        assert_eq!(sent[0].project_name, "rein");
    }

    #[tokio::test]
    async fn a_goal_turn_that_goes_on_says_nothing_until_the_goal_ends() {
        let recorder = Arc::new(Recorder::default());
        let service = observing_service(Arc::clone(&recorder));
        service.set_enabled(true).await.expect("enable");

        observe(&service, turn_started("turn_1")).await;
        let Event::TurnCompleted {
            thread_id,
            turn_id,
            usage,
            status,
            changes,
            ..
        } = completion(TurnStatus::Completed)
        else {
            unreachable!()
        };
        observe(
            &service,
            Event::TurnCompleted {
                thread_id,
                turn_id,
                usage,
                status,
                changes,
                goal_continues: true,
            },
        )
        .await;
        observe(&service, turn_started("turn_2")).await;
        observe(&service, completion(TurnStatus::Completed)).await;

        let sent = recorder.sent.lock().await;
        let states: Vec<AgentAlertState> = sent.iter().map(|activity| activity.state).collect();
        // The Live Update stays Working across the goal's turns; only the
        // goal's last turn says it finished (ADR-144).
        assert_eq!(
            states
                .iter()
                .filter(|state| **state != AgentAlertState::Working)
                .collect::<Vec<_>>(),
            vec![&AgentAlertState::Completed],
            "a goal's intermediate turn alerted as finished (ADR-144)"
        );
        assert_eq!(states.last(), Some(&AgentAlertState::Completed));
    }

    #[tokio::test]
    async fn a_later_turn_publishes_working_again() {
        let recorder = Arc::new(Recorder::default());
        let service = observing_service(Arc::clone(&recorder));
        service.set_enabled(true).await.expect("enable");

        observe(&service, turn_started("turn_1")).await;
        observe(&service, completion(TurnStatus::Completed)).await;
        observe(&service, turn_started("turn_2")).await;

        let sent = recorder.sent.lock().await;
        let states: Vec<AgentAlertState> = sent.iter().map(|activity| activity.state).collect();
        assert_eq!(
            states,
            vec![
                AgentAlertState::Working,
                AgentAlertState::Completed,
                AgentAlertState::Working
            ],
            "the second turn's start was not its own transition"
        );
    }

    #[tokio::test]
    async fn a_turn_start_in_a_subagent_thread_publishes_nothing() {
        let recorder = Arc::new(Recorder::default());
        let thread_id = ThreadId::new("th_test");
        let mut lookup = Lookup::default();
        lookup
            .summaries
            .insert(thread_id.clone(), summary(&thread_id, Some("th_parent")));
        let store = Arc::new(AgentAlertSettingsStore::in_memory());
        let service = Arc::new(AgentAlertService::new(
            store,
            Some(Arc::new(lookup) as Arc<dyn ThreadLookup>),
            Arc::clone(&recorder) as Arc<dyn ActivityPublisher>,
            None,
        ));
        service.set_enabled(true).await.expect("enable");

        observe(&service, turn_started("turn_1")).await;

        assert!(
            recorder.sent.lock().await.is_empty(),
            "a subagent's own thread named itself instead of its parent"
        );
    }

    /// ADR-151: a secret card alerts as needing input and settles when it
    /// ends, like a question.
    #[tokio::test]
    async fn a_secret_card_alerts_as_needing_input() {
        use rein_protocol::AgentAlertState;

        let recorder = Arc::new(Recorder::default());
        let thread_id = ThreadId::new("th_test");
        let mut lookup = Lookup::default();
        lookup
            .summaries
            .insert(thread_id.clone(), summary(&thread_id, None));
        let store = Arc::new(AgentAlertSettingsStore::in_memory());
        let service = Arc::new(AgentAlertService::new(
            store,
            Some(Arc::new(lookup) as Arc<dyn ThreadLookup>),
            Arc::clone(&recorder) as Arc<dyn ActivityPublisher>,
            None,
        ));
        service.set_enabled(true).await.expect("enable");
        let now = Utc::now();
        observe(
            &service,
            Event::SecretRequested {
                thread_id: thread_id.clone(),
                turn_id: rein_protocol::TurnId::new("turn_1"),
                request: rein_protocol::SecretRequest {
                    request_id: "sr_1".into(),
                    label: "GitHub token".into(),
                    reason: "To push".into(),
                    url: None,
                    fields: Vec::new(),
                    delivery: rein_protocol::SecretDelivery::File,
                    created_at: now,
                    expires_at: now,
                    asked_in: None,
                },
            },
        )
        .await;
        let states: Vec<_> = recorder
            .sent
            .lock()
            .await
            .iter()
            .map(|activity| activity.state)
            .collect();
        assert_eq!(states, vec![AgentAlertState::Input]);
        observe(
            &service,
            Event::SecretRequestResolved {
                thread_id: thread_id.clone(),
                request_id: "sr_1".into(),
                status: rein_protocol::SecretRequestStatus::Saved,
            },
        )
        .await;
        let published = service.published.lock().await;
        assert!(
            published
                .get(&thread_id)
                .is_none_or(|alerts| alerts.open_hands.is_empty()),
            "the card's hand stayed open"
        );
    }

    /// GPT P1 (ADR-151): a subagent's card shown on its parent outlives the
    /// parent's turn. When the parent finishes first, the phone keeps
    /// "needs input" and hears "completed" only once the card is answered.
    #[tokio::test]
    async fn a_parent_that_finishes_under_a_shown_card_completes_after_it() {
        use rein_protocol::AgentAlertState;

        let recorder = Arc::new(Recorder::default());
        let parent = ThreadId::new("th_test");
        let mut lookup = Lookup::default();
        lookup
            .summaries
            .insert(parent.clone(), summary(&parent, None));
        let store = Arc::new(AgentAlertSettingsStore::in_memory());
        let service = Arc::new(AgentAlertService::new(
            store,
            Some(Arc::new(lookup) as Arc<dyn ThreadLookup>),
            Arc::clone(&recorder) as Arc<dyn ActivityPublisher>,
            None,
        ));
        service.set_enabled(true).await.expect("enable");
        let states = || async {
            recorder
                .sent
                .lock()
                .await
                .iter()
                .map(|activity| activity.state)
                .collect::<Vec<_>>()
        };
        let turn = rein_protocol::TurnId::new("turn_1");
        let now = Utc::now();
        observe(&service, turn_started("turn_1")).await;
        observe(
            &service,
            Event::SecretRequested {
                thread_id: parent.clone(),
                turn_id: turn.clone(),
                request: rein_protocol::SecretRequest {
                    request_id: "sr_child".into(),
                    label: "Deploy token".into(),
                    reason: "The deploy needs it".into(),
                    url: None,
                    fields: Vec::new(),
                    delivery: rein_protocol::SecretDelivery::File,
                    created_at: now,
                    expires_at: now,
                    asked_in: Some(ThreadId::new("th_child")),
                },
            },
        )
        .await;
        // The parent's own turn ends first; the child still waits.
        observe(
            &service,
            Event::TurnCompleted {
                thread_id: parent.clone(),
                turn_id: turn,
                usage: rein_protocol::Usage::default(),
                status: TurnStatus::Completed,
                changes: None,
                goal_continues: false,
            },
        )
        .await;
        let mut waiting = summary(&parent, None);
        waiting.lifecycle.working = false;
        waiting.agent_state = rein_protocol::AgentState::AwaitingApproval;
        observe(&service, Event::ThreadUpserted(waiting)).await;
        assert_eq!(
            states().await,
            vec![AgentAlertState::Working, AgentAlertState::Input],
            "the phone heard the parent finish while the child still waits"
        );

        // The child's card is answered: now the parent is done.
        observe(
            &service,
            Event::SecretRequestResolved {
                thread_id: parent.clone(),
                request_id: "sr_child".into(),
                status: rein_protocol::SecretRequestStatus::Saved,
            },
        )
        .await;
        let mut done = summary(&parent, None);
        done.lifecycle.working = false;
        observe(&service, Event::ThreadUpserted(done)).await;
        assert_eq!(
            states().await,
            vec![
                AgentAlertState::Working,
                AgentAlertState::Input,
                AgentAlertState::Completed
            ]
        );
    }

    /// GPT P1 r4 (ADR-151): a subagent's hand shown on its parent outlives
    /// the parent's turns, a forwarded approval as much as a card. A queued
    /// second parent turn that starts under it does not tell the phone
    /// "working": the phone asks for the person until the last answer, then
    /// says working, and completed only when that turn ends.
    #[tokio::test]
    async fn a_queued_parent_turn_under_a_shown_hand_keeps_the_phone_waiting() {
        use rein_protocol::AgentAlertState;

        let now = Utc::now();
        let parent = ThreadId::new("th_test");
        let card = (
            Event::SecretRequested {
                thread_id: parent.clone(),
                turn_id: rein_protocol::TurnId::new("turn_1"),
                request: rein_protocol::SecretRequest {
                    request_id: "sr_child".into(),
                    label: "Deploy token".into(),
                    reason: "The deploy needs it".into(),
                    url: None,
                    fields: Vec::new(),
                    delivery: rein_protocol::SecretDelivery::File,
                    created_at: now,
                    expires_at: now,
                    asked_in: Some(ThreadId::new("th_child")),
                },
            },
            Event::SecretRequestResolved {
                thread_id: parent.clone(),
                request_id: "sr_child".into(),
                status: rein_protocol::SecretRequestStatus::Saved,
            },
            AgentAlertState::Input,
        );
        let forwarded = (
            Event::ApprovalRequested {
                thread_id: parent.clone(),
                turn_id: rein_protocol::TurnId::new("turn_1"),
                approval_id: "apr_child".into(),
                subagent_id: Some(rein_protocol::SubagentId::new("sa_child")),
                kind: rein_protocol::ApprovalKind::Command,
                prompt: "[Subagent] Run the tests?".into(),
                options: Vec::new(),
                native_subagent: None,
                questions: Vec::new(),
            },
            Event::ApprovalResolved {
                thread_id: parent.clone(),
                approval_id: "apr_child".into(),
                option_id: None,
                public_answer: None,
                by_device: None,
            },
            AgentAlertState::Approval,
        );
        for (kind, (raise, answer, hand)) in [("card", card), ("forwarded approval", forwarded)] {
            let recorder = Arc::new(Recorder::default());
            // The manager already runs the queued second turn.
            let mut next = summary(&parent, None);
            next.active_turn_id = Some(rein_protocol::TurnId::new("turn_2"));
            next.agent_state = rein_protocol::AgentState::AwaitingApproval;
            let mut lookup = Lookup::default();
            lookup.summaries.insert(parent.clone(), next);
            let service = Arc::new(AgentAlertService::new(
                Arc::new(AgentAlertSettingsStore::in_memory()),
                Some(Arc::new(lookup) as Arc<dyn ThreadLookup>),
                Arc::clone(&recorder) as Arc<dyn ActivityPublisher>,
                None,
            ));
            service.set_enabled(true).await.expect("enable");
            let states = || async {
                recorder
                    .sent
                    .lock()
                    .await
                    .iter()
                    .map(|activity| activity.state)
                    .collect::<Vec<_>>()
            };

            observe(&service, turn_started("turn_1")).await;
            observe(&service, raise).await;
            observe(&service, completion(TurnStatus::Completed)).await;
            observe(&service, turn_started("turn_2")).await;
            assert_eq!(
                states().await,
                vec![AgentAlertState::Working, hand],
                "{kind}: the queued turn told the phone working over the child's hand"
            );

            observe(&service, answer).await;
            assert_eq!(
                states().await,
                vec![AgentAlertState::Working, hand, AgentAlertState::Working],
                "{kind}: the last answer did not put the running turn back to working"
            );
            observe(&service, completion(TurnStatus::Completed)).await;
            assert_eq!(
                states().await,
                vec![
                    AgentAlertState::Working,
                    hand,
                    AgentAlertState::Working,
                    AgentAlertState::Completed
                ],
                "{kind}"
            );
        }
    }

    /// ADR-151: the daemon keeps a parent's hand up over its finished turn
    /// while a subagent's approval is shown on it. The phone hears
    /// "completed" only once the parent stops waiting.
    #[tokio::test]
    async fn a_parent_still_holding_a_subagents_hand_completes_after_it() {
        use rein_protocol::AgentAlertState;

        let recorder = Arc::new(Recorder::default());
        let parent = ThreadId::new("th_test");
        let mut held = summary(&parent, None);
        held.lifecycle.working = false;
        held.agent_state = rein_protocol::AgentState::AwaitingApproval;
        let mut lookup = Lookup::default();
        lookup.summaries.insert(parent.clone(), held.clone());
        let store = Arc::new(AgentAlertSettingsStore::in_memory());
        let service = Arc::new(AgentAlertService::new(
            store,
            Some(Arc::new(lookup) as Arc<dyn ThreadLookup>),
            Arc::clone(&recorder) as Arc<dyn ActivityPublisher>,
            None,
        ));
        service.set_enabled(true).await.expect("enable");
        observe(&service, turn_started("turn_1")).await;
        observe(&service, completion(TurnStatus::Completed)).await;
        observe(&service, Event::ThreadUpserted(held)).await;
        let states = || async {
            recorder
                .sent
                .lock()
                .await
                .iter()
                .map(|activity| activity.state)
                .collect::<Vec<_>>()
        };
        assert_eq!(states().await, vec![AgentAlertState::Working]);
        let mut done = summary(&parent, None);
        done.lifecycle.working = false;
        observe(&service, Event::ThreadUpserted(done)).await;
        assert_eq!(
            states().await,
            vec![AgentAlertState::Working, AgentAlertState::Completed]
        );
    }

    /// A side chat's answer shows in its parent's panel: its progress never
    /// alerts. A hand it raises still reaches the phone, and answering it
    /// publishes nothing after (ADR-112).
    #[tokio::test]
    async fn a_side_chat_alerts_only_for_a_raised_hand() {
        use rein_protocol::AgentAlertState;

        let recorder = Arc::new(Recorder::default());
        let thread_id = ThreadId::new("th_test");
        let mut side = summary(&thread_id, None);
        side.side_chat_of = Some(ThreadId::new("th_parent"));
        let mut lookup = Lookup::default();
        lookup.summaries.insert(thread_id.clone(), side);
        let store = Arc::new(AgentAlertSettingsStore::in_memory());
        let service = Arc::new(AgentAlertService::new(
            store,
            Some(Arc::new(lookup) as Arc<dyn ThreadLookup>),
            Arc::clone(&recorder) as Arc<dyn ActivityPublisher>,
            None,
        ));
        service.set_enabled(true).await.expect("enable");

        observe(&service, turn_started("turn_1")).await;
        assert!(
            recorder.sent.lock().await.is_empty(),
            "a side chat's turn start published working"
        );

        observe(&service, approval_requested()).await;
        observe(&service, approval_resolved()).await;
        observe(&service, completion(TurnStatus::Completed)).await;
        observe(&service, completion(TurnStatus::Failed)).await;
        let states: Vec<_> = recorder
            .sent
            .lock()
            .await
            .iter()
            .map(|activity| activity.state)
            .collect();
        assert_eq!(
            states,
            vec![AgentAlertState::Approval],
            "a side chat published more than its raised hand"
        );
    }

    #[tokio::test]
    async fn a_thread_on_a_switched_off_host_alerts_no_one() {
        use rein_protocol::{HostId, MachineHost, MachineHostKind};

        let recorder = Arc::new(Recorder::default());
        let thread_id = ThreadId::new("th_test");
        let mut lookup = Lookup::default();
        let mut on_distro = summary(&thread_id, None);
        on_distro.host = crate::hosts::host_id_for("Ubuntu", Some("Ubuntu"));
        lookup.summaries.insert(thread_id.clone(), on_distro);
        let hosts = Arc::new(
            crate::hosts::HostInventory::detect(Arc::new(
                crate::harnesses::StaticHarnessCatalog::new(),
            ))
            .with_local(HostId::new("host_atlas"), "atlas")
            .with_wsl_entry("Ubuntu"),
        );
        let store = Arc::new(AgentAlertSettingsStore::in_memory());
        let service = Arc::new(
            AgentAlertService::new(
                store,
                Some(Arc::new(lookup) as Arc<dyn ThreadLookup>),
                Arc::clone(&recorder) as Arc<dyn ActivityPublisher>,
                None,
            )
            .with_hosts(Arc::clone(&hosts)),
        );
        service.set_enabled(true).await.expect("enable");
        let switch = |enabled| {
            vec![MachineHost {
                id: "h".into(),
                name: "Ubuntu".into(),
                kind: MachineHostKind::Wsl,
                distro: Some("Ubuntu".into()),
                enabled,
            }]
        };

        hosts.apply_switches(&switch(false));
        observe(&service, turn_started("turn_1")).await;
        assert!(recorder.sent.lock().await.is_empty());

        hosts.apply_switches(&switch(true));
        observe(&service, turn_started("turn_2")).await;
        assert_eq!(
            recorder.sent.lock().await.len(),
            1,
            "switched back on, the distro's thread alerts again"
        );
    }

    #[tokio::test]
    async fn a_second_finished_turn_alerts_again() {
        let recorder = Arc::new(Recorder::default());
        let service = observing_service(Arc::clone(&recorder));
        service.set_enabled(true).await.expect("enable");

        observe(&service, working_event()).await;
        observe(&service, completion(TurnStatus::Completed)).await;
        observe(&service, working_event()).await;
        observe(&service, completion(TurnStatus::Completed)).await;

        let sent = recorder.sent.lock().await;
        assert_eq!(
            sent.len(),
            2,
            "a new Working turn clears the baseline so its result can alert"
        );
        assert!(
            sent.iter()
                .all(|activity| activity.state == AgentAlertState::Completed)
        );
    }

    fn waiting_summary() -> ThreadSummary {
        let thread_id = ThreadId::new("th_test");
        let mut waiting = summary(&thread_id, None);
        waiting.waits = vec![rein_protocol::ThreadWait::PullRequest {
            repository: "o/r".into(),
            number: 7,
        }];
        waiting
    }

    fn waiting_service(recorder: Arc<Recorder>) -> Arc<AgentAlertService> {
        let mut lookup = Lookup::default();
        lookup
            .summaries
            .insert(ThreadId::new("th_test"), waiting_summary());
        Arc::new(AgentAlertService::new(
            Arc::new(AgentAlertSettingsStore::in_memory()),
            Some(Arc::new(lookup) as Arc<dyn ThreadLookup>),
            recorder as Arc<dyn ActivityPublisher>,
            None,
        ))
    }

    fn finished_summary() -> ThreadSummary {
        let mut done = summary(&ThreadId::new("th_test"), None);
        done.lifecycle.working = false;
        done
    }

    #[tokio::test]
    async fn a_turn_that_ends_into_a_wait_is_not_announced_as_finished() {
        let recorder = Arc::new(Recorder::default());
        let service = waiting_service(Arc::clone(&recorder));
        service.set_enabled(true).await.expect("enable");

        observe(&service, completion(TurnStatus::Completed)).await;
        observe(&service, Event::ThreadUpserted(waiting_summary())).await;
        assert!(
            recorder.sent.lock().await.is_empty(),
            "the thread waits on its PR, so it is not done"
        );

        // The wait ended with no new turn (the watch was removed): now it is.
        observe(&service, Event::ThreadUpserted(finished_summary())).await;
        observe(&service, Event::ThreadUpserted(finished_summary())).await;
        let sent = recorder.sent.lock().await;
        assert_eq!(sent.len(), 1, "announced once: {sent:?}");
        assert_eq!(sent[0].state, AgentAlertState::Completed);
    }

    fn snoozed_summary() -> ThreadSummary {
        let mut snoozed = finished_summary();
        snoozed.snoozed_until = Some(Utc::now() + chrono::TimeDelta::hours(12));
        snoozed
    }

    fn snoozed_service(recorder: Arc<Recorder>) -> Arc<AgentAlertService> {
        let mut lookup = Lookup::default();
        lookup
            .summaries
            .insert(ThreadId::new("th_test"), snoozed_summary());
        Arc::new(AgentAlertService::new(
            Arc::new(AgentAlertSettingsStore::in_memory()),
            Some(Arc::new(lookup) as Arc<dyn ThreadLookup>),
            recorder as Arc<dyn ActivityPublisher>,
            None,
        ))
    }

    #[tokio::test]
    async fn a_snoozed_thread_that_runs_and_finishes_says_nothing() {
        let recorder = Arc::new(Recorder::default());
        let service = snoozed_service(Arc::clone(&recorder));
        service.set_enabled(true).await.expect("enable");

        observe(&service, turn_started("turn_1")).await;
        observe(&service, completion(TurnStatus::Completed)).await;
        assert!(
            sent_states(&recorder).await.is_empty(),
            "a nightly run in a snoozed thread reached the phone"
        );
    }

    #[tokio::test]
    async fn a_snoozed_thread_still_alerts_for_what_needs_the_person() {
        let recorder = Arc::new(Recorder::default());
        let service = snoozed_service(Arc::clone(&recorder));
        service.set_enabled(true).await.expect("enable");

        observe(&service, turn_started("turn_1")).await;
        observe(&service, approval_requested()).await;
        observe(&service, completion(TurnStatus::Failed)).await;
        assert_eq!(
            sent_states(&recorder).await,
            vec![AgentAlertState::Approval, AgentAlertState::Failed]
        );
    }

    /// The one thread of these tests, snoozed when a test says so.
    #[derive(Default)]
    struct Snoozable {
        damaged: std::sync::atomic::AtomicBool,
        snoozed: std::sync::atomic::AtomicBool,
        /// The daemon, not the person, interrupts turns.
        restarting: std::sync::atomic::AtomicBool,
        /// What the thread says of a turn a restart cut short.
        continues: std::sync::Mutex<Option<bool>>,
        /// The thread waits on something.
        waiting: std::sync::atomic::AtomicBool,
        /// The person settled it, or put it into a section.
        put_away: std::sync::atomic::AtomicBool,
    }

    impl Snoozable {
        fn snooze(&self) {
            self.snoozed
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    #[async_trait::async_trait]
    impl ThreadLookup for Snoozable {
        fn quarantined(&self, _: &ThreadId) -> bool {
            self.damaged.load(std::sync::atomic::Ordering::SeqCst)
        }
        async fn thread_summary(&self, _thread_id: &ThreadId) -> Option<ThreadSummary> {
            Some(if self.waiting.load(std::sync::atomic::Ordering::SeqCst) {
                waiting_summary()
            } else if self.snoozed.load(std::sync::atomic::Ordering::SeqCst) {
                snoozed_summary()
            } else {
                let mut finished = finished_summary();
                finished.placed_by_user = self.put_away.load(std::sync::atomic::Ordering::SeqCst);
                finished
            })
        }

        fn subscribe(&self) -> broadcast::Receiver<WireEvent> {
            broadcast::channel(1).0.subscribe()
        }

        async fn stopped_by_person(&self, _thread_id: &ThreadId) -> bool {
            !self.restarting.load(std::sync::atomic::Ordering::SeqCst)
        }

        async fn restart_continues(&self, _thread_id: &ThreadId) -> Option<bool> {
            *self.continues.lock().unwrap()
        }
    }

    /// The alert service of a daemon that (re)starts on `data_dir`.
    fn started_on(
        data_dir: &Path,
        thread: &Arc<Snoozable>,
        relay: &Arc<FlakyRelay>,
    ) -> Arc<AgentAlertService> {
        Arc::new(AgentAlertService::new(
            Arc::new(AgentAlertSettingsStore::open(data_dir)),
            Some(Arc::clone(thread) as Arc<dyn ThreadLookup>),
            Arc::clone(relay) as Arc<dyn ActivityPublisher>,
            None,
        ))
    }

    /// A thread the phone shows as working, on a relay that is up.
    async fn shown_working(data_dir: &Path) -> (Arc<Snoozable>, Arc<FlakyRelay>) {
        let thread = Arc::new(Snoozable::default());
        let relay = FlakyRelay::down();
        relay.reconnect();
        let service = started_on(data_dir, &thread, &relay);
        service.set_enabled(true).await.expect("enable");
        observe(&service, turn_started("turn_1")).await;
        assert_eq!(relay.states().await, [AgentAlertState::Working]);
        (thread, relay)
    }

    /// The new process knows what the old one told the phone: the finish of
    /// the turn it goes on with is sent though the thread is snoozed, once,
    /// and only for the person who was told.
    #[tokio::test]
    async fn a_restart_still_ends_a_snoozed_threads_live_update() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (thread, relay) = shown_working(dir.path()).await;
        thread.snooze();
        // The old daemon's own shutdown is no Stop of the person's.
        thread
            .restarting
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let stopping = started_on(dir.path(), &thread, &relay);
        observe(&stopping, completion(TurnStatus::Interrupted)).await;

        // Another account's phone was told nothing.
        relay.switch_session(Some(account("b")));
        let service = started_on(dir.path(), &thread, &relay);
        observe(&service, turn_started("turn_2")).await;
        observe(&service, completion(TurnStatus::Completed)).await;
        assert_eq!(relay.states().await, [AgentAlertState::Working]);

        relay.switch_session(Some(account("a")));
        let service = started_on(dir.path(), &thread, &relay);
        observe(&service, turn_started("turn_2")).await;
        observe(&service, completion(TurnStatus::Completed)).await;
        observe(&service, turn_started("turn_3")).await;
        observe(&service, completion(TurnStatus::Completed)).await;
        let told = [AgentAlertState::Working, AgentAlertState::Completed];
        assert_eq!(relay.states().await, told);
        // Nor after one more restart.
        let service = started_on(dir.path(), &thread, &relay);
        observe(&service, turn_started("turn_4")).await;
        observe(&service, completion(TurnStatus::Completed)).await;
        assert_eq!(relay.states().await, told);
    }

    #[tokio::test]
    async fn the_persons_stop_is_remembered_across_a_restart() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (thread, relay) = shown_working(dir.path()).await;
        let service = started_on(dir.path(), &thread, &relay);
        observe(&service, completion(TurnStatus::Interrupted)).await;
        thread.snooze();
        let service = started_on(dir.path(), &thread, &relay);
        observe(&service, turn_started("turn_2")).await;
        observe(&service, completion(TurnStatus::Completed)).await;
        assert_eq!(relay.states().await, [AgentAlertState::Working]);
    }

    /// A turn the restart cut short that nothing goes on with (a snoozed
    /// thread's, for one) never finishes, so the phone hears it failed.
    #[tokio::test]
    async fn a_cut_short_turn_nobody_continues_ends_on_the_phone() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (thread, relay) = shown_working(dir.path()).await;
        let service = started_on(dir.path(), &thread, &relay);
        *thread.continues.lock().unwrap() = Some(true);
        thread
            .damaged
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(service.end_what_a_restart_cut(true).await);
        assert_eq!(relay.states().await, [AgentAlertState::Working]);
        thread
            .damaged
            .store(false, std::sync::atomic::Ordering::SeqCst);
        assert!(
            !service.end_what_a_restart_cut(false).await,
            "about to go on"
        );
        assert_eq!(relay.states().await, [AgentAlertState::Working]);

        *thread.continues.lock().unwrap() = Some(false);
        relay.switch_session(None);
        assert!(!service.end_what_a_restart_cut(false).await, "signed out");
        relay.switch_session(Some(account("a")));
        assert!(service.end_what_a_restart_cut(false).await);
        assert!(service.end_what_a_restart_cut(false).await);
        assert_eq!(
            relay.states().await,
            [AgentAlertState::Working, AgentAlertState::Failed]
        );
    }

    /// A finish held back for a wait is still owed after a restart, once the
    /// wait is over.
    #[tokio::test]
    async fn a_finish_held_for_a_wait_survives_a_restart() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (thread, relay) = shown_working(dir.path()).await;
        let service = started_on(dir.path(), &thread, &relay);
        let waiting = |waits: bool| {
            thread
                .waiting
                .store(waits, std::sync::atomic::Ordering::SeqCst);
        };
        waiting(true);
        observe(&service, completion(TurnStatus::Completed)).await;

        let service = started_on(dir.path(), &thread, &relay);
        assert!(service.end_what_a_restart_cut(false).await);
        assert_eq!(relay.states().await, [AgentAlertState::Working]);
        waiting(false);
        observe(&service, Event::ThreadUpserted(finished_summary())).await;
        assert_eq!(
            relay.states().await,
            [AgentAlertState::Working, AgentAlertState::Completed]
        );
    }

    /// An end the relay never took was only in the old process's memory. The
    /// thread still says how it ended, so the phone hears it after a restart,
    /// once; a new turn, or the person's Stop, decides otherwise.
    #[tokio::test]
    async fn an_end_the_relay_never_took_is_sent_after_a_restart() {
        let told = [AgentAlertState::Working, AgentAlertState::Completed];
        let dir = tempfile::tempdir().expect("tempdir");
        let (thread, relay) = shown_working(dir.path()).await;
        let service = started_on(dir.path(), &thread, &relay);
        relay.disconnect();
        observe(&service, completion(TurnStatus::Completed)).await;
        assert_eq!(service.held().await, 1, "waits for the relay");

        // Still offline: it waits in this process now.
        let service = started_on(dir.path(), &thread, &relay);
        assert!(service.end_what_a_restart_cut(false).await);
        assert_eq!(relay.states().await, [AgentAlertState::Working]);

        // And once more, with the relay back.
        relay.reconnect();
        let service = started_on(dir.path(), &thread, &relay);
        assert!(service.end_what_a_restart_cut(false).await);
        assert_eq!(relay.states().await, told);
        let service = started_on(dir.path(), &thread, &relay);
        assert!(service.end_what_a_restart_cut(false).await);
        assert_eq!(relay.states().await, told, "once");
    }

    /// The person put the thread away before the relay was back: the phone, which
    /// shows it as working, hears of the end all the same. One it does not show
    /// says nothing.
    #[tokio::test]
    async fn a_thread_put_away_still_ends_on_the_phone_that_shows_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (thread, relay) = shown_working(dir.path()).await;
        let service = started_on(dir.path(), &thread, &relay);
        relay.disconnect();
        observe(&service, completion(TurnStatus::Completed)).await;
        thread
            .put_away
            .store(true, std::sync::atomic::Ordering::SeqCst);

        relay.reconnect();
        let told = [AgentAlertState::Working, AgentAlertState::Completed];
        for _ in 0..2 {
            let service = started_on(dir.path(), &thread, &relay);
            assert!(service.end_what_a_restart_cut(false).await);
            assert_eq!(relay.states().await, told);
        }
    }

    /// A finish released after its wait is owed until the relay took it.
    #[tokio::test]
    async fn a_released_finish_survives_a_second_restart() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (thread, relay) = shown_working(dir.path()).await;
        let service = started_on(dir.path(), &thread, &relay);
        thread
            .waiting
            .store(true, std::sync::atomic::Ordering::SeqCst);
        observe(&service, completion(TurnStatus::Completed)).await;
        thread
            .waiting
            .store(false, std::sync::atomic::Ordering::SeqCst);

        relay.disconnect();
        let service = started_on(dir.path(), &thread, &relay);
        assert!(service.end_what_a_restart_cut(false).await);
        assert_eq!(service.held().await, 1, "released, and not taken");
        relay.reconnect();
        let service = started_on(dir.path(), &thread, &relay);
        assert!(service.end_what_a_restart_cut(false).await);
        assert_eq!(
            relay.states().await,
            [AgentAlertState::Working, AgentAlertState::Completed]
        );
    }

    #[test]
    fn only_a_turn_that_is_over_has_an_end() {
        let ends = |state| {
            let mut thread = finished_summary();
            thread.agent_state = state;
            ended(&thread)
        };
        use rein_protocol::AgentState;
        assert_eq!(ends(AgentState::Done), Some(AgentAlertState::Completed));
        assert_eq!(ends(AgentState::Error), Some(AgentAlertState::Failed));
        assert_eq!(ends(AgentState::RateLimited), Some(AgentAlertState::Limit));
        for state in [
            AgentState::Idle,
            AgentState::Scheduled,
            AgentState::AwaitingApproval,
        ] {
            assert_eq!(ends(state), None, "{state:?}");
        }
    }

    async fn snoozable_service(
        publisher: Arc<impl ActivityPublisher + 'static>,
    ) -> (Arc<AgentAlertService>, Arc<Snoozable>) {
        let thread = Arc::new(Snoozable::default());
        let service = Arc::new(AgentAlertService::new(
            Arc::new(AgentAlertSettingsStore::in_memory()),
            Some(Arc::clone(&thread) as Arc<dyn ThreadLookup>),
            publisher as Arc<dyn ActivityPublisher>,
            None,
        ));
        service.set_enabled(true).await.expect("enable");
        (service, thread)
    }

    #[tokio::test]
    async fn a_thread_snoozed_mid_turn_still_ends_its_live_update() {
        let recorder = Arc::new(Recorder::default());
        let (service, thread) = snoozable_service(Arc::clone(&recorder)).await;

        observe(&service, turn_started("turn_1")).await;
        thread.snooze();
        observe(&service, completion(TurnStatus::Completed)).await;
        // The next run was never shown, so its end is quiet.
        observe(&service, turn_started("turn_2")).await;
        observe(&service, completion(TurnStatus::Completed)).await;
        assert_eq!(
            sent_states(&recorder).await,
            vec![AgentAlertState::Working, AgentAlertState::Completed]
        );
    }

    #[tokio::test]
    async fn a_hand_answered_while_snoozed_shows_no_working_and_ends() {
        let recorder = Arc::new(Recorder::default());
        let (service, thread) = snoozable_service(Arc::clone(&recorder)).await;
        thread.snooze();

        observe(&service, turn_started("turn_1")).await;
        observe(&service, approval_requested()).await;
        observe(&service, approval_resolved()).await;
        assert_eq!(
            sent_states(&recorder).await,
            vec![AgentAlertState::Approval]
        );
        observe(&service, completion(TurnStatus::Completed)).await;
        assert_eq!(
            sent_states(&recorder).await,
            vec![AgentAlertState::Approval, AgentAlertState::Completed]
        );
    }

    /// What the phone never heard needs no end: the alert waiting for the
    /// relay goes instead.
    #[tokio::test]
    async fn a_snoozed_finish_drops_an_alert_that_never_left() {
        let relay = FlakyRelay::down();
        let (service, thread) = snoozable_service(Arc::clone(&relay)).await;

        observe(&service, turn_started("turn_1")).await;
        assert_eq!(service.held().await, 1);
        thread.snooze();
        observe(&service, completion(TurnStatus::Completed)).await;
        assert_eq!(service.held().await, 0);
        relay.reconnect();
        service.flush().await;
        assert!(relay.sent.lock().await.is_empty());
    }

    #[tokio::test]
    async fn a_live_update_ends_when_a_snoozed_threads_wait_does() {
        let recorder = Arc::new(Recorder::default());
        let service = waiting_service(Arc::clone(&recorder));
        service.set_enabled(true).await.expect("enable");

        observe(&service, turn_started("turn_1")).await;
        observe(&service, completion(TurnStatus::Completed)).await;
        observe(&service, Event::ThreadUpserted(snoozed_summary())).await;
        assert_eq!(
            sent_states(&recorder).await,
            vec![AgentAlertState::Working, AgentAlertState::Completed]
        );
    }

    #[tokio::test]
    async fn a_stopped_turn_leaves_a_later_snoozed_finish_quiet() {
        let recorder = Arc::new(Recorder::default());
        let (service, thread) = snoozable_service(Arc::clone(&recorder)).await;

        observe(&service, turn_started("turn_1")).await;
        observe(&service, completion(TurnStatus::Interrupted)).await;
        thread.snooze();
        observe(&service, turn_started("turn_2")).await;
        observe(&service, completion(TurnStatus::Completed)).await;
        assert_eq!(sent_states(&recorder).await, vec![AgentAlertState::Working]);
    }

    #[tokio::test]
    async fn a_wait_that_ends_in_a_snoozed_thread_is_not_announced() {
        let recorder = Arc::new(Recorder::default());
        let service = waiting_service(Arc::clone(&recorder));
        service.set_enabled(true).await.expect("enable");

        observe(&service, completion(TurnStatus::Completed)).await;
        observe(&service, Event::ThreadUpserted(snoozed_summary())).await;
        // Nor once the snooze ends: the finish is old news by then.
        observe(&service, Event::ThreadUpserted(finished_summary())).await;
        assert!(sent_states(&recorder).await.is_empty());
    }

    #[tokio::test]
    async fn a_wait_that_wakes_the_thread_leaves_the_new_turn_to_announce() {
        let recorder = Arc::new(Recorder::default());
        let service = waiting_service(Arc::clone(&recorder));
        service.set_enabled(true).await.expect("enable");

        observe(&service, completion(TurnStatus::Completed)).await;
        observe(&service, turn_started("turn_2")).await;
        observe(&service, Event::ThreadUpserted(finished_summary())).await;
        let sent = recorder.sent.lock().await;
        assert!(
            sent.iter()
                .all(|activity| activity.state == AgentAlertState::Working),
            "the held finish was dropped for the woken turn: {sent:?}"
        );
    }

    #[tokio::test]
    async fn a_wait_the_person_stopped_is_not_announced_as_finished() {
        let recorder = Arc::new(Recorder::default());
        let mut lookup = Lookup::default();
        lookup
            .summaries
            .insert(ThreadId::new("th_test"), waiting_summary());
        let lookup = Arc::new(lookup);
        let service = Arc::new(AgentAlertService::new(
            Arc::new(AgentAlertSettingsStore::in_memory()),
            Some(Arc::clone(&lookup) as Arc<dyn ThreadLookup>),
            Arc::clone(&recorder) as Arc<dyn ActivityPublisher>,
            None,
        ));
        service.set_enabled(true).await.expect("enable");

        observe(&service, completion(TurnStatus::Completed)).await;
        // The person pressed Stop on the waiting thread, which released it.
        lookup
            .stopped
            .lock()
            .expect("stopped")
            .insert(ThreadId::new("th_test"));
        observe(&service, Event::ThreadUpserted(finished_summary())).await;
        assert!(
            recorder.sent.lock().await.is_empty(),
            "they ended it themselves; nothing finished"
        );
    }

    #[tokio::test]
    async fn a_failed_turn_still_alerts_while_waiting() {
        let recorder = Arc::new(Recorder::default());
        let service = waiting_service(Arc::clone(&recorder));
        service.set_enabled(true).await.expect("enable");
        observe(&service, completion(TurnStatus::Failed)).await;
        let sent = recorder.sent.lock().await;
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].state, AgentAlertState::Failed);
    }

    fn approval(id: &str) -> Event {
        Event::ApprovalRequested {
            thread_id: ThreadId::new("th_test"),
            turn_id: rein_protocol::TurnId::new("turn_1"),
            approval_id: id.into(),
            subagent_id: None,
            native_subagent: None,
            questions: Vec::new(),
            kind: rein_protocol::ApprovalKind::Command,
            prompt: "Run the tests?".into(),
            options: Vec::new(),
        }
    }

    fn answered(id: &str) -> Event {
        Event::ApprovalResolved {
            thread_id: ThreadId::new("th_test"),
            approval_id: id.into(),
            option_id: None,
            public_answer: None,
            by_device: None,
        }
    }

    async fn sent_states(recorder: &Recorder) -> Vec<AgentAlertState> {
        recorder
            .sent
            .lock()
            .await
            .iter()
            .map(|activity| activity.state)
            .collect()
    }

    #[tokio::test]
    async fn answering_a_hand_mid_turn_puts_the_phone_back_to_working() {
        let recorder = Arc::new(Recorder::default());
        let service = observing_service(Arc::clone(&recorder));
        service.set_enabled(true).await.expect("enable");

        observe(&service, turn_started("turn_1")).await;
        observe(&service, approval_requested()).await;
        observe(&service, approval_resolved()).await;

        assert_eq!(
            sent_states(&recorder).await,
            vec![
                AgentAlertState::Working,
                AgentAlertState::Approval,
                AgentAlertState::Working
            ],
            "the phone kept \"Waiting for approval\" after the hand was answered"
        );
        let sent = recorder.sent.lock().await;
        assert_ne!(
            sent[0].transition, sent[2].transition,
            "Connect drops a repeated transition, so the return needs its own"
        );
    }

    #[tokio::test]
    async fn a_hand_still_open_keeps_the_phone_waiting() {
        let recorder = Arc::new(Recorder::default());
        let service = observing_service(Arc::clone(&recorder));
        service.set_enabled(true).await.expect("enable");

        observe(&service, turn_started("turn_1")).await;
        observe(&service, approval("approval_1")).await;
        observe(&service, approval("approval_2")).await;
        observe(&service, answered("approval_1")).await;
        assert_eq!(
            sent_states(&recorder).await.last(),
            Some(&AgentAlertState::Approval),
            "one answer of two cleared the wait"
        );

        observe(&service, answered("approval_2")).await;
        assert_eq!(
            sent_states(&recorder).await.last(),
            Some(&AgentAlertState::Working)
        );
    }

    #[tokio::test]
    async fn an_answer_after_the_turn_ended_starts_nothing() {
        let recorder = Arc::new(Recorder::default());
        let service = observing_service(Arc::clone(&recorder));
        service.set_enabled(true).await.expect("enable");

        observe(&service, turn_started("turn_1")).await;
        observe(&service, approval_requested()).await;
        observe(&service, completion(TurnStatus::Completed)).await;
        observe(&service, approval_resolved()).await;

        assert_eq!(
            sent_states(&recorder).await,
            vec![
                AgentAlertState::Working,
                AgentAlertState::Approval,
                AgentAlertState::Completed
            ],
            "a finished turn's late answer restarted its Live Update"
        );
    }

    #[tokio::test]
    async fn a_second_approval_in_the_same_turn_alerts_again() {
        let recorder = Arc::new(Recorder::default());
        let service = observing_service(Arc::clone(&recorder));
        service.set_enabled(true).await.expect("enable");

        observe(&service, approval_requested()).await;
        observe(&service, approval_resolved()).await;
        observe(&service, approval_requested()).await;

        let sent = recorder.sent.lock().await;
        assert_eq!(
            sent.len(),
            2,
            "answering a hand clears the baseline so the next hand alerts"
        );
        assert!(
            sent.iter()
                .all(|activity| activity.state == AgentAlertState::Approval)
        );
    }

    #[tokio::test]
    async fn a_limit_stop_alerts_once_and_its_completion_stays_quiet() {
        let recorder = Arc::new(Recorder::default());
        let service = observing_service(Arc::clone(&recorder));
        service.set_enabled(true).await.expect("enable");

        observe(&service, limit_hit(false)).await;
        observe(&service, completion(TurnStatus::Failed)).await;

        let sent = recorder.sent.lock().await;
        assert_eq!(
            sent.len(),
            1,
            "the limit alert is the person's cue; the Failed completion is the same stop"
        );
        assert_eq!(sent[0].state, AgentAlertState::Limit);
    }

    #[tokio::test]
    async fn a_turn_the_person_stopped_publishes_nothing() {
        let recorder = Arc::new(Recorder::default());
        let service = observing_service(Arc::clone(&recorder));
        service.set_enabled(true).await.expect("enable");

        observe(&service, working_event()).await;
        observe(&service, completion(TurnStatus::Interrupted)).await;

        assert!(recorder.sent.lock().await.is_empty());
    }

    /// A linked checkout at `<root>/<project>/<branch>`: its `.git` is a file.
    fn linked_checkout(root: &Path, project: &str, branch: &str) -> String {
        let checkout = root.join(project).join(branch);
        std::fs::create_dir_all(&checkout).expect("checkout");
        std::fs::write(checkout.join(".git"), "gitdir: /elsewhere\n").expect("gitdir file");
        checkout.to_string_lossy().into_owned()
    }

    #[test]
    fn a_worktree_thread_alerts_with_its_project_name() {
        let data = tempfile::tempdir().expect("data");
        let root = data.path().join("worktrees");
        let mut summary = summary(&ThreadId::new("th_worktree"), None);
        summary.workspace_path = linked_checkout(&root, "rein", "fix-the-login");
        let roots = vec![root];

        let worktree = ActivityThread::from_summary(&summary, &roots);
        assert_eq!(
            worktree.project, "rein",
            "the alert named the branch folder instead of the project"
        );

        // A project_path (an import or fork) is already the checkout itself.
        summary.project_path = Some("/code/rein".into());
        assert_eq!(
            ActivityThread::from_summary(&summary, &roots).project,
            "rein"
        );

        // Without a known root there is nothing better than the folder name.
        summary.project_path = None;
        assert_eq!(
            ActivityThread::from_summary(&summary, &[]).project,
            "fix-the-login"
        );
    }

    #[test]
    fn a_custom_worktree_location_still_names_the_project() {
        // Settings → Worktrees can put checkouts anywhere; the alert must read
        // the configured location rather than the default data folder.
        let fast = tempfile::tempdir().expect("location");
        let mut summary = summary(&ThreadId::new("th_worktree"), None);
        summary.workspace_path = linked_checkout(fast.path(), "rein", "fix-the-login");
        let roots = WorktreeRoots::fixed(vec![fast.path().to_path_buf()]);
        let roots = roots.roots_list();

        assert_eq!(
            ActivityThread::from_summary(&summary, &roots).project,
            "rein",
            "a custom location made the alert name the branch folder"
        );
    }

    #[test]
    fn an_ordinary_checkout_under_a_broad_location_keeps_its_name() {
        // A location such as `~/code` also holds ordinary clones two folders
        // down (`~/code/acme/api`). Only a linked checkout is a worktree.
        let code = tempfile::tempdir().expect("location");
        let api = code.path().join("acme").join("api");
        std::fs::create_dir_all(api.join(".git")).expect("a clone's .git directory");
        let mut summary = summary(&ThreadId::new("th_clone"), None);
        summary.workspace_path = api.to_string_lossy().into_owned();
        let roots = vec![code.path().to_path_buf()];

        assert_eq!(
            ActivityThread::from_summary(&summary, &roots).project,
            "api",
            "an ordinary clone was named after its parent folder"
        );
    }

    #[test]
    fn the_configured_location_is_read_when_the_alert_is_built() {
        let settings = Arc::new(crate::worktrees::settings::WorktreeSettingsStore::in_memory());
        let roots = WorktreeRoots::configured(Arc::clone(&settings), PathBuf::from("/data"));
        assert_eq!(
            roots.roots_list(),
            vec![PathBuf::from("/data/worktrees")],
            "the default root is the fallback before a location is set"
        );

        let fast = tempfile::tempdir().expect("location");
        settings
            .set(rein_protocol::WorktreeSettings {
                location: Some(fast.path().to_string_lossy().into_owned()),
                ..Default::default()
            })
            .expect("save the location");

        let mut summary = summary(&ThreadId::new("th_worktree"), None);
        summary.workspace_path = linked_checkout(fast.path(), "rein", "fix-the-login");
        let roots = roots.roots_list();
        assert_eq!(roots.first(), Some(&fast.path().to_path_buf()));
        assert_eq!(
            ActivityThread::from_summary(&summary, &roots).project,
            "rein"
        );
    }

    fn account(user: &str) -> SessionIdentity {
        SessionIdentity {
            sign_in_id: "sign-in-1".into(),
            connect_url: "https://connect.invalid".into(),
            user_id: user.into(),
            device_id: format!("device-{user}"),
            machine_id: "machine-1".into(),
        }
    }

    /// A relay that can go down, with the session and reconnect signal the
    /// dialer gives. `sent` records which session's socket took each alert.
    struct FlakyRelay {
        up: std::sync::atomic::AtomicBool,
        session: std::sync::Mutex<Option<SessionIdentity>>,
        sent: Mutex<Vec<AgentActivity>>,
        sent_on: Mutex<Vec<SessionIdentity>>,
        reconnects: watch::Sender<u64>,
        /// Queue frames but never write them, like a socket that stopped.
        stalled: std::sync::atomic::AtomicBool,
        unwritten: std::sync::Mutex<Vec<oneshot::Sender<()>>>,
    }

    impl FlakyRelay {
        fn down() -> Arc<Self> {
            Arc::new(Self {
                up: std::sync::atomic::AtomicBool::new(false),
                session: std::sync::Mutex::new(Some(account("a"))),
                sent: Mutex::new(Vec::new()),
                sent_on: Mutex::new(Vec::new()),
                reconnects: watch::Sender::new(0),
                stalled: std::sync::atomic::AtomicBool::new(false),
                unwritten: std::sync::Mutex::new(Vec::new()),
            })
        }

        fn reconnect(&self) {
            self.up.store(true, std::sync::atomic::Ordering::SeqCst);
            self.reconnects.send_modify(|generation| *generation += 1);
        }

        fn disconnect(&self) {
            self.up.store(false, std::sync::atomic::Ordering::SeqCst);
        }

        async fn states(&self) -> Vec<AgentAlertState> {
            self.sent
                .lock()
                .await
                .iter()
                .map(|sent| sent.state)
                .collect()
        }

        /// A sign-out (`None`) or another account signing in.
        fn switch_session(&self, session: Option<SessionIdentity>) {
            *self.session.lock().unwrap() = session;
            self.reconnects.send_modify(|generation| *generation += 1);
        }
    }

    #[async_trait::async_trait]
    impl ActivityPublisher for FlakyRelay {
        fn send(
            &self,
            activity: AgentActivity,
            session: Option<&SessionIdentity>,
        ) -> Option<oneshot::Receiver<()>> {
            let current = self.session.lock().unwrap().clone();
            if !self.up.load(std::sync::atomic::Ordering::SeqCst)
                || current.is_none()
                || session != current.as_ref()
            {
                return None;
            }
            self.sent.try_lock().expect("sent is free").push(activity);
            self.sent_on
                .try_lock()
                .expect("sent_on is free")
                .push(current.unwrap());
            if self.stalled.load(std::sync::atomic::Ordering::SeqCst) {
                // Queued, but the socket never writes it.
                let (done, receipt) = oneshot::channel();
                self.unwritten.lock().unwrap().push(done);
                return Some(receipt);
            }
            Some(written())
        }

        fn session(&self) -> Option<SessionIdentity> {
            self.session.lock().unwrap().clone()
        }

        fn reconnects(&self) -> Option<watch::Receiver<u64>> {
            Some(self.reconnects.subscribe())
        }
    }

    fn named(id: &str) -> ActivityThread {
        ActivityThread {
            id: ThreadId::new(id),
            title: "Fix the thing".into(),
            project: "rein".into(),
        }
    }

    async fn flaky_service(relay: &Arc<FlakyRelay>) -> Arc<AgentAlertService> {
        let service = Arc::new(AgentAlertService::new(
            Arc::new(AgentAlertSettingsStore::in_memory()),
            None,
            Arc::clone(relay) as Arc<dyn ActivityPublisher>,
            None,
        ));
        service.set_enabled(true).await.expect("enable");
        service.start().await;
        service
    }

    /// Lets the flusher task run.
    async fn settle() {
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn alerts_held_while_the_relay_is_down_are_sent_once_on_reconnect() {
        let relay = FlakyRelay::down();
        let service = flaky_service(&relay).await;
        let first = named("th_a");
        let second = named("th_b");
        assert!(
            !service
                .publish(&first, AgentAlertState::Working, Utc::now())
                .await
        );
        // The latest per thread wins: working is superseded by the approval.
        assert!(
            !service
                .publish(&first, AgentAlertState::Approval, Utc::now())
                .await
        );
        // The same transition is not held twice.
        assert!(
            !service
                .publish(&first, AgentAlertState::Approval, Utc::now())
                .await
        );
        assert!(
            !service
                .publish(&second, AgentAlertState::Completed, Utc::now())
                .await
        );
        assert_eq!(service.held().await, 2);

        relay.reconnect();
        settle().await;
        let sent = relay.sent.lock().await.clone();
        let states: Vec<_> = sent
            .iter()
            .map(|activity| (activity.thread_id.as_str().to_owned(), activity.state))
            .collect();
        assert_eq!(
            states,
            vec![
                ("th_a".to_owned(), AgentAlertState::Approval),
                ("th_b".to_owned(), AgentAlertState::Completed),
            ],
            "oldest first, one per thread"
        );
        assert_eq!(service.held().await, 0);

        // A second reconnect sends nothing again, and the flushed state now
        // counts as published.
        relay.reconnect();
        settle().await;
        assert_eq!(relay.sent.lock().await.len(), 2);
        assert!(
            !service
                .publish(&first, AgentAlertState::Approval, Utc::now())
                .await
        );
    }

    #[tokio::test(start_paused = true)]
    async fn held_alerts_expire_and_the_outbox_is_bounded() {
        let relay = FlakyRelay::down();
        let service = flaky_service(&relay).await;
        service
            .publish(&named("th_stale"), AgentAlertState::Completed, Utc::now())
            .await;
        tokio::time::advance(OUTBOX_TTL + Duration::from_secs(1)).await;
        for index in 0..(OUTBOX_LIMIT + 10) {
            service
                .publish(
                    &named(&format!("th_{index}")),
                    AgentAlertState::Failed,
                    Utc::now(),
                )
                .await;
            tokio::time::advance(Duration::from_millis(1)).await;
        }
        assert_eq!(service.held().await, OUTBOX_LIMIT);

        relay.reconnect();
        settle().await;
        let sent = relay.sent.lock().await.clone();
        assert_eq!(sent.len(), OUTBOX_LIMIT);
        assert!(
            sent.iter()
                .all(|activity| activity.thread_id.as_str() != "th_stale"),
            "an alert older than the TTL is dropped"
        );
        assert_eq!(
            sent[0].thread_id.as_str(),
            "th_10",
            "the oldest ten were evicted"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_direct_send_supersedes_a_held_alert_and_switching_off_clears_them() {
        let relay = FlakyRelay::down();
        let service = flaky_service(&relay).await;
        let thread = named("th_a");
        service
            .publish(&thread, AgentAlertState::Working, Utc::now())
            .await;
        // The relay comes back but the flush has not run yet; a newer state
        // goes out directly and the held one must never follow it.
        relay.up.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(
            service
                .publish(&thread, AgentAlertState::Completed, Utc::now())
                .await
        );
        service.flush().await;
        let sent = relay.sent.lock().await.clone();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].state, AgentAlertState::Completed);

        relay.up.store(false, std::sync::atomic::Ordering::SeqCst);
        service
            .publish(&named("th_b"), AgentAlertState::Failed, Utc::now())
            .await;
        assert_eq!(service.held().await, 1);
        service.set_enabled(false).await.expect("disable");
        assert_eq!(service.held().await, 0);
    }

    #[tokio::test(start_paused = true)]
    async fn alerts_held_for_one_account_never_reach_another() {
        // A loses the relay, signs out, B signs in within the TTL: A's thread
        // titles must not go out over B's socket.
        let relay = FlakyRelay::down();
        let service = flaky_service(&relay).await;
        assert!(
            !service
                .publish(&named("th_a"), AgentAlertState::Approval, Utc::now())
                .await
        );
        assert_eq!(service.held().await, 1);

        relay.switch_session(None);
        settle().await;
        assert_eq!(
            service.held().await,
            0,
            "a sign-out drops what the session held"
        );

        relay.switch_session(Some(account("b")));
        relay.reconnect();
        settle().await;
        assert!(relay.sent.lock().await.is_empty());

        // Straight from A to B, without a sign-out in between, too.
        let relay = FlakyRelay::down();
        let service = flaky_service(&relay).await;
        service
            .publish(&named("th_a"), AgentAlertState::Completed, Utc::now())
            .await;
        relay.switch_session(Some(account("b")));
        relay.reconnect();
        settle().await;
        assert!(
            relay.sent.lock().await.is_empty(),
            "B's socket carries none of A's alerts"
        );
        assert_eq!(service.held().await, 0);
        // B's own alerts still flow.
        assert!(
            service
                .publish(&named("th_b"), AgentAlertState::Completed, Utc::now())
                .await
        );
        assert_eq!(relay.sent_on.lock().await.clone(), vec![account("b")]);
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_is_held_while_nobody_is_signed_in() {
        let relay = FlakyRelay::down();
        relay.switch_session(None);
        let service = flaky_service(&relay).await;
        service
            .publish(&named("th_a"), AgentAlertState::Failed, Utc::now())
            .await;
        assert_eq!(service.held().await, 0);
    }

    #[tokio::test(start_paused = true)]
    async fn an_alert_held_on_a_full_queue_goes_out_without_a_reconnect() {
        let relay = FlakyRelay::down();
        let service = flaky_service(&relay).await;
        service
            .publish(&named("th_a"), AgentAlertState::Input, Utc::now())
            .await;
        // The socket was attached all along; only the queue was full.
        relay.up.store(true, std::sync::atomic::Ordering::SeqCst);
        tokio::time::sleep(OUTBOX_RETRY + Duration::from_millis(1)).await;
        assert_eq!(relay.sent.lock().await.len(), 1);
        assert_eq!(service.held().await, 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_held_completion_expires_at_two_minutes_and_an_approval_does_not() {
        let relay = FlakyRelay::down();
        let service = flaky_service(&relay).await;
        service
            .publish(&named("th_done"), AgentAlertState::Completed, Utc::now())
            .await;
        service
            .publish(&named("th_ask"), AgentAlertState::Approval, Utc::now())
            .await;
        tokio::time::advance(Duration::from_secs(180)).await;
        relay.reconnect();
        settle().await;
        let sent = relay.sent.lock().await.clone();
        assert_eq!(
            sent.len(),
            1,
            "a relay without its own freshness check gets no stale finish"
        );
        assert_eq!(sent[0].thread_id.as_str(), "th_ask");

        // The window also counts from the alert's own time, as the relay does.
        let relay = FlakyRelay::down();
        let service = flaky_service(&relay).await;
        service
            .publish(
                &named("th_old"),
                AgentAlertState::Failed,
                Utc::now() - chrono::Duration::minutes(3),
            )
            .await;
        relay.reconnect();
        settle().await;
        assert!(relay.sent.lock().await.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_hand_answered_during_the_outage_never_rings_the_phone() {
        let relay = FlakyRelay::down();
        let thread_id = ThreadId::new("th_test");
        let mut lookup = Lookup::default();
        lookup
            .summaries
            .insert(thread_id.clone(), summary(&thread_id, None));
        let service = Arc::new(AgentAlertService::new(
            Arc::new(AgentAlertSettingsStore::in_memory()),
            Some(Arc::new(lookup) as Arc<dyn ThreadLookup>),
            Arc::clone(&relay) as Arc<dyn ActivityPublisher>,
            None,
        ));
        service.set_enabled(true).await.expect("enable");
        service.start().await;

        // No turn running: the answered approval is simply dropped.
        observe(&service, approval_requested()).await;
        assert_eq!(service.held().await, 1);
        observe(&service, approval_resolved()).await;
        assert_eq!(service.held().await, 0);

        // A running turn: the phone learns it is working, not that it waits.
        observe(&service, turn_started("turn_1")).await;
        observe(&service, approval_requested()).await;
        observe(&service, approval_resolved()).await;
        relay.reconnect();
        settle().await;
        let states: Vec<_> = relay.sent.lock().await.iter().map(|a| a.state).collect();
        assert_eq!(states, vec![AgentAlertState::Working]);
    }

    /// A side chat never shows working (ADR-112): its hand, held while the
    /// relay was down and answered while its turn runs on, is dropped rather
    /// than turned into the `working` a thread's would become.
    #[tokio::test(start_paused = true)]
    async fn a_side_chat_hand_answered_during_the_outage_is_dropped_not_turned_into_working() {
        let relay = FlakyRelay::down();
        let thread_id = ThreadId::new("th_test");
        let mut side = summary(&thread_id, None);
        side.side_chat_of = Some(ThreadId::new("th_parent"));
        let mut lookup = Lookup::default();
        lookup.summaries.insert(thread_id.clone(), side);
        let service = Arc::new(AgentAlertService::new(
            Arc::new(AgentAlertSettingsStore::in_memory()),
            Some(Arc::new(lookup) as Arc<dyn ThreadLookup>),
            Arc::clone(&relay) as Arc<dyn ActivityPublisher>,
            None,
        ));
        service.set_enabled(true).await.expect("enable");
        service.start().await;

        observe(&service, turn_started("turn_1")).await;
        assert_eq!(service.held().await, 0, "a side chat's start held working");
        observe(&service, approval_requested()).await;
        assert_eq!(service.held().await, 1, "a side chat's hand is held");
        observe(&service, approval_resolved()).await;
        assert_eq!(
            service.held().await,
            0,
            "the answered hand stayed held (as working)"
        );

        relay.reconnect();
        settle().await;
        assert!(
            relay.sent.lock().await.is_empty(),
            "the phone heard about an answered side-chat hand"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_alert_in_flight_is_sent_once_by_flushes_and_publishes_alike() {
        let relay = FlakyRelay::down();
        let service = flaky_service(&relay).await;
        let thread = named("th_a");
        service
            .publish(&thread, AgentAlertState::Approval, Utc::now())
            .await;
        // The socket is back but stopped writing: the held approval goes out
        // and waits, in flight, for its receipt.
        relay
            .stalled
            .store(true, std::sync::atomic::Ordering::SeqCst);
        relay.up.store(true, std::sync::atomic::Ordering::SeqCst);
        service.flush().await;
        assert_eq!(relay.sent.lock().await.len(), 1);
        // Neither a fresh publish nor another flush sends it again.
        assert!(
            !service
                .publish(&thread, AgentAlertState::Approval, Utc::now())
                .await
        );
        service.flush().await;
        assert_eq!(relay.sent.lock().await.len(), 1);
        // The socket writes it: it counts as published and leaves the outbox.
        for done in relay.unwritten.lock().unwrap().drain(..) {
            let _ = done.send(());
        }
        settle().await;
        assert_eq!(service.held().await, 0);
        assert!(
            !service
                .publish(&thread, AgentAlertState::Approval, Utc::now())
                .await
        );
        assert_eq!(relay.sent.lock().await.len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn an_alert_never_written_is_held_again_after_the_receipt_wait() {
        let relay = FlakyRelay::down();
        relay
            .stalled
            .store(true, std::sync::atomic::Ordering::SeqCst);
        relay.up.store(true, std::sync::atomic::Ordering::SeqCst);
        let service = flaky_service(&relay).await;
        let thread = named("th_a");
        assert!(
            service
                .publish(&thread, AgentAlertState::Input, Utc::now())
                .await
        );
        assert_eq!(service.held().await, 1, "kept until written");
        // The socket died with the frame unwritten.
        relay.unwritten.lock().unwrap().clear();
        settle().await;
        // Back and writing again: the next round sends it, same transition.
        relay
            .stalled
            .store(false, std::sync::atomic::Ordering::SeqCst);
        tokio::time::sleep(OUTBOX_RETRY + Duration::from_millis(1)).await;
        let sent = relay.sent.lock().await.clone();
        assert_eq!(sent.len(), 2);
        assert_eq!(
            sent[0].transition, sent[1].transition,
            "a replay connect recognises"
        );
        assert_eq!(service.held().await, 0);
    }

    /// A thread table whose event stream is a real, bounded broadcast, like
    /// the thread manager's.
    struct StreamLookup {
        summaries: HashMap<ThreadId, ThreadSummary>,
        events: broadcast::Sender<WireEvent>,
    }

    #[async_trait::async_trait]
    impl ThreadLookup for StreamLookup {
        async fn thread_summary(&self, thread_id: &ThreadId) -> Option<ThreadSummary> {
            self.summaries.get(thread_id).cloned()
        }

        fn subscribe(&self) -> broadcast::Receiver<WireEvent> {
            self.events.subscribe()
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_stalled_relay_never_makes_the_watcher_miss_a_completion() {
        let relay = FlakyRelay::down();
        relay
            .stalled
            .store(true, std::sync::atomic::Ordering::SeqCst);
        relay.up.store(true, std::sync::atomic::Ordering::SeqCst);
        let thread_id = ThreadId::new("th_test");
        let mut summaries = HashMap::new();
        summaries.insert(thread_id.clone(), summary(&thread_id, None));
        // The thread manager's capacity.
        let (events, _) = broadcast::channel(512);
        let lookup = Arc::new(StreamLookup {
            summaries,
            events: events.clone(),
        });
        let service = Arc::new(AgentAlertService::new(
            Arc::new(AgentAlertSettingsStore::in_memory()),
            Some(lookup as Arc<dyn ThreadLookup>),
            Arc::clone(&relay) as Arc<dyn ActivityPublisher>,
            None,
        ));
        service.set_enabled(true).await.expect("enable");
        service.start().await;
        // Let the watcher subscribe.
        settle().await;
        let wire = |event| WireEvent {
            seq: 0,
            thread_id: thread_id.clone(),
            event,
        };
        // A turn starts (its `working` goes to a socket that never writes),
        // finishes, and the thread keeps streaming: far more events than the
        // channel holds, each one yielded to the watcher as the manager does.
        events.send(wire(turn_started("turn_1"))).expect("send");
        tokio::task::yield_now().await;
        events
            .send(wire(completion(TurnStatus::Completed)))
            .expect("send");
        tokio::task::yield_now().await;
        for _ in 0..600 {
            events
                .send(wire(Event::ThreadUpserted(summary(&thread_id, None))))
                .expect("send");
            tokio::task::yield_now().await;
        }
        settle().await;
        let states: Vec<_> = relay.sent.lock().await.iter().map(|a| a.state).collect();
        assert!(
            states.contains(&AgentAlertState::Completed),
            "the completion was seen and handed over (sent {states:?})"
        );
        assert_eq!(
            service.held().await,
            1,
            "and kept until the socket writes it"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_account_gets_its_first_alert_even_if_the_old_one_had_it() {
        let relay = FlakyRelay::down();
        relay.up.store(true, std::sync::atomic::Ordering::SeqCst);
        let service = flaky_service(&relay).await;
        let thread = named("th_a");
        // A's phone shows the turn working.
        assert!(
            service
                .publish(&thread, AgentAlertState::Working, Utc::now())
                .await
        );
        // B signs in while the thread is still on a turn; the next turn's
        // start is the same state, but B's phone has never been told.
        relay.switch_session(Some(account("b")));
        settle().await;
        assert!(
            service
                .publish(&thread, AgentAlertState::Working, Utc::now())
                .await
        );
        assert_eq!(
            relay.sent_on.lock().await.clone(),
            vec![account("a"), account("b")]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_session_is_read_once_per_publish() {
        // The hold tag and the send use the same reading: an alert raised
        // under A is never held as B's.
        let relay = FlakyRelay::down();
        let service = flaky_service(&relay).await;
        service
            .publish(&named("th_a"), AgentAlertState::Failed, Utc::now())
            .await;
        relay.switch_session(Some(account("b")));
        relay.reconnect();
        settle().await;
        assert!(relay.sent.lock().await.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_receipt_landing_after_a_new_sign_in_never_mutes_its_first_alert() {
        let relay = FlakyRelay::down();
        relay
            .stalled
            .store(true, std::sync::atomic::Ordering::SeqCst);
        relay.up.store(true, std::sync::atomic::Ordering::SeqCst);
        let service = flaky_service(&relay).await;
        let thread = named("th_a");
        // A's `working` is on the socket, its receipt not back yet.
        assert!(
            service
                .publish(&thread, AgentAlertState::Working, Utc::now())
                .await
        );
        relay.switch_session(Some(account("b")));
        settle().await;
        // A's frame is written only now, after B signed in.
        for done in relay.unwritten.lock().unwrap().drain(..) {
            let _ = done.send(());
        }
        settle().await;
        relay
            .stalled
            .store(false, std::sync::atomic::Ordering::SeqCst);
        assert!(
            service
                .publish(&thread, AgentAlertState::Working, Utc::now())
                .await,
            "B's first alert is not taken for A's repeat"
        );
        assert_eq!(relay.sent_on.lock().await.last(), Some(&account("b")));
    }
}
