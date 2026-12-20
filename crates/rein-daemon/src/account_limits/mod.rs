//! How much is left on every account this host's harnesses use (ADR-064).
//!
//! A harness that runs on its own account is read through its CLI (the
//! *local* source); a harness routed through a CLIProxyAPI profile uses that
//! profile's credentials, so each profile is a source of its own. When some
//! harnesses are routed and others are not, the report has both.
//!
//! - The local source covers the installed harnesses no profile routes, plus
//!   OpenCode, whose routing keeps the user's own providers. Only adapters
//!   with a limit read answer (Codex, Claude Code, OpenCode Go and
//!   Antigravity); the source is left out when none of them can report.
//! - Every profile is a source. Its `harnesses` are the installed harnesses
//!   it routes; a profile none routes is still listed, after the others.
//!
//! Publication (returning, broadcasting and pushing a report to connect) and
//! configuration changes exclude each other. A report is checked, pushed and
//! broadcast while holding the proxy's profiles, which every profile edit and
//! routing toggle waits for; under that hold it is checked against the
//! configuration as it is then (each proxy read's profile revision, and the
//! routing plan). A report read under older settings is read again, so an
//! old proxy's accounts, or a harness under the source it used to be routed
//! to, never reach a client or connect. Publications that share (a refresh,
//! a background read) run one at a time, so an older snapshot is never pushed
//! over a newer one.
//!
//! Each source is cached for [`CACHE_TTL`]. Concurrent requests share one
//! read per source, and a `refresh` reads again at most once every
//! [`REFRESH_INTERVAL`] per source, so a view-only device cannot make the
//! daemon spawn CLIs or call providers in a loop. Sources are read side by
//! side; a read runs on its own task, so a client that disconnects does not
//! cancel it for the others waiting on it.
//!
//! Round two (ADR-065) adds three things around those reads:
//!
//! - [`poller`]: every source is read in the background on this machine's
//!   interval, and each read is pushed to subscribed clients as an
//!   `AccountLimitsChanged` frame;
//! - [`remote`]: a signed-in daemon pushes its own sources to rein-connect
//!   and reads every other machine's latest snapshot;
//! - [`merge`]: the answer lists each account once across machines and
//!   sources.

pub mod merge;
pub mod poller;
pub mod remote;
pub mod settings;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use chrono::Utc;
use rein_harness::HarnessError;
use rein_protocol::{
    AccountLimit, AccountLimitSource, AccountLimitSourceKind, AccountLimitSourceState,
    AccountLimitState, AccountLimitsInterval, AccountLimitsMachineSnapshot,
    AccountLimitsRemoteState, AccountLimitsReport, AccountLimitsSettings, HarnessKind, ProxyEvent,
    ProxyProfileId,
};
use rein_proxy::ProxyService;
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use self::remote::{REMOTE_TIMEOUT, REMOTE_TTL, RemoteError, RemoteLimits, UNSUPPORTED_TTL};
use self::settings::AccountLimitsSettingsStore;

use crate::harnesses::{HarnessCatalog, all_harness_kinds};
use crate::hosts::HostInventory;

/// How long a source's last read is served without reading again.
pub const CACHE_TTL: Duration = Duration::from_secs(60);

/// The shortest gap between two reads of one source a `refresh` may cause.
pub const REFRESH_INTERVAL: Duration = Duration::from_secs(10);

/// Backstop over each harness probe's own deadline (detection has its
/// own, [`DETECT_BUDGET`]). Every adapter's read ends by its own deadline
/// before this, keeping what it had: Codex and Claude Code at 20 s,
/// Antigravity at 25 s, OpenCode Go at 5 s.
const LOCAL_BACKSTOP: Duration = Duration::from_secs(30);

/// How long a CLI's detection (`--version`) may take during a read; the
/// startup detection has the same kind of limit. (Unit tests use a short
/// one: a held detection keeps a paused clock from advancing.)
#[cfg(not(test))]
const DETECT_BUDGET: Duration = Duration::from_secs(10);
#[cfg(test)]
const DETECT_BUDGET: Duration = Duration::from_millis(300);

/// How long a CLI's detection is reused before `--version` runs again.
const DETECT_TTL: Duration = Duration::from_secs(60);

/// Backstop over the proxy reader's own budget.
const PROXY_BACKSTOP: Duration = Duration::from_secs(30);

/// The local source's id.
const LOCAL_ID: &str = "local";

/// How many times a caller reads again after profile edits superseded the
/// read it waited on, before it leaves the source out.
const MAX_SUPERSEDED_READS: usize = 3;

/// Stands for a source the configuration gained since a read began.
const NEW_SOURCE: &str = "*";

/// One source's read: `None` for a local source with nothing to report, or
/// a profile that no longer exists.
type SourceRead = Option<AccountLimitSource>;

/// A read and the profile revision it was made under (0 for local).
#[derive(Clone)]
struct Versioned {
    read: SourceRead,
    generation: u64,
    /// Whether the answer came from a read (one this caller started or
    /// waited on), not from the cache.
    read_now: bool,
}

/// What a publication produced.
struct Published {
    /// The merged report.
    report: AccountLimitsReport,
    /// The cache keys of the sources shown failing in a way a retry may fix.
    failed: HashSet<String>,
    /// The cache keys of the sources this publication actually read.
    attempted: HashSet<String>,
}

/// This machine's sources as read, with what publishing them depends on.
struct LocalRead {
    report: AccountLimitsReport,
    /// The cache keys of the sources whose read failed and may succeed on a
    /// retry, whether read now or answered from the cache.
    failed: HashSet<String>,
    /// The cache keys of the sources actually read for this report (not
    /// answered from the cache).
    attempted: HashSet<String>,
    /// Every source read: its plan, its id and the revision its read was
    /// made under (0 for local).
    reads: Vec<(Plan, String, u64)>,
}

/// What one source covers in this report.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Plan {
    /// The harnesses read through their own CLIs.
    Local(Vec<HarnessKind>),
    /// One proxy profile and the harnesses it routes.
    Proxy {
        id: ProxyProfileId,
        harnesses: Vec<HarnessKind>,
    },
}

impl Plan {
    /// The cache key. The local key names its harnesses: routing one
    /// harness elsewhere makes the old read stale.
    fn key(&self) -> String {
        match self {
            Self::Local(kinds) => {
                let kinds: Vec<&str> = kinds.iter().map(|kind| kind.slug()).collect();
                format!("{LOCAL_ID}:{}", kinds.join(","))
            }
            Self::Proxy { id, .. } => format!("proxy:{id}"),
        }
    }
}

struct Cached {
    read: SourceRead,
    at: Instant,
    /// The profile revision the read was made against (0 for local).
    generation: u64,
}

/// A read running for one key; it settles with `Some(read)`.
struct Inflight {
    done: watch::Receiver<Option<SourceRead>>,
    /// The profile revision it reads against (0 for local).
    generation: u64,
}

/// What one detection settled on: the install (`None` when not installed),
/// or `Err` when `--version` did not answer in time and no earlier
/// detection found the CLI.
type Detected = Result<Option<rein_harness::HarnessInstall>, ()>;

/// One harness's detection: the last answer, and the one running.
#[derive(Default)]
struct Detection {
    /// The last finished detection and when it finished.
    done: Option<(Instant, Option<rein_harness::HarnessInstall>)>,
    /// The detection running now, if any; it settles with `Some(answer)`.
    running: Option<watch::Receiver<Option<Detected>>>,
}

#[derive(Default)]
struct State {
    cache: HashMap<String, Cached>,
    /// Each harness's CLI detection: reused for [`DETECT_TTL`], and never
    /// more than one running per harness.
    detections: HashMap<HarnessKind, Detection>,
    /// The read running for each key.
    inflight: HashMap<String, Inflight>,
    /// Each source whose reads keep failing in a way a retry may fix: how
    /// many times in a row, and when it is due for its next retry.
    failing: HashMap<String, (u32, Instant)>,
    /// When this machine's snapshot was last pushed.
    pushed_at: Option<Instant>,
    /// Whether connect refused or missed the last push.
    share_failed: bool,
    /// Whether a trimmed snapshot has been logged, so it is said once.
    trim_logged: bool,
    /// Each local harness's last good read, and how many reads in a row
    /// have failed since.
    local_good: HashMap<HarnessKind, (AccountLimit, u32)>,
}

/// Which sources a report reads again instead of taking from the cache.
#[derive(Clone, Debug)]
enum Refresh {
    /// None: the cache answers while it is fresh.
    None,
    /// Every source (still at most once per [`REFRESH_INTERVAL`]).
    All,
    /// Only these sources (a retry); every other source keeps its last
    /// read, however old, so the retry reads nothing it was not due to.
    Keys(HashSet<String>),
}

impl Refresh {
    /// How old a cached read of `key` may be and still answer.
    fn max_age(&self, key: &str) -> Duration {
        match self {
            Self::None => CACHE_TTL,
            Self::All => REFRESH_INTERVAL,
            Self::Keys(keys) if keys.contains(key) => REFRESH_INTERVAL,
            Self::Keys(_) => Duration::MAX,
        }
    }
}

/// The last read of other machines' snapshots.
struct RemoteRead {
    at: Instant,
    state: AccountLimitsRemoteState,
    /// What the report merges in: the read, or while connect cannot be
    /// reached, the last good one marked stale.
    snapshots: Vec<AccountLimitsMachineSnapshot>,
    /// The last snapshots connect actually returned, kept across failed
    /// reads.
    last_good: Vec<AccountLimitsMachineSnapshot>,
}

/// How long the last good snapshots stand in for an unreachable connect:
/// connect itself serves nothing older.
const LAST_GOOD_MAX_AGE: chrono::Duration = chrono::Duration::hours(24);

/// How many reports a slow subscriber may fall behind; only the newest
/// matters.
const CHANGES_CAPACITY: usize = 8;

/// One connected client, for as long as it is held (see
/// [`AccountLimitService::client_connected`]).
pub struct ClientGuard {
    clients: watch::Sender<usize>,
}

impl Drop for ClientGuard {
    fn drop(&mut self) {
        self.clients
            .send_modify(|count| *count = count.saturating_sub(1));
    }
}

/// Reads and caches account limits for the Usage page.
pub struct AccountLimitService {
    catalog: Arc<dyn HarnessCatalog>,
    hosts: Arc<HostInventory>,
    proxy: Arc<ProxyService>,
    state: Mutex<State>,
    settings: AccountLimitsSettingsStore,
    interval: watch::Sender<AccountLimitsInterval>,
    /// Connected clients: the background reads run only while there is one.
    clients: watch::Sender<usize>,
    changes: broadcast::Sender<AccountLimitsReport>,
    remote: Option<Arc<dyn RemoteLimits>>,
    /// Held across a connect read, so concurrent reports share one.
    remote_read: tokio::sync::Mutex<Option<RemoteRead>>,
    /// Held across a publication that shares (push and broadcast), so two
    /// never interleave.
    publishing: tokio::sync::Mutex<()>,
    /// Held across a settings save and the poller's notification, so the
    /// interval the poller runs on is always the one on disk.
    saving: Mutex<()>,
}

impl std::fmt::Debug for AccountLimitService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountLimitService")
            .finish_non_exhaustive()
    }
}

impl AccountLimitService {
    /// Builds the service and starts dropping cached proxy reads whenever a
    /// profile changes (a new URL or key may name another proxy).
    pub fn new(
        catalog: Arc<dyn HarnessCatalog>,
        hosts: Arc<HostInventory>,
        proxy: Arc<ProxyService>,
        settings: AccountLimitsSettingsStore,
        remote: Option<Arc<dyn RemoteLimits>>,
    ) -> Arc<Self> {
        let (interval, _) = watch::channel(settings.get().refresh_interval);
        let (changes, _) = broadcast::channel(CHANGES_CAPACITY);
        let service = Arc::new(Self {
            catalog,
            hosts,
            proxy: Arc::clone(&proxy),
            state: Mutex::new(State::default()),
            settings,
            interval,
            clients: watch::channel(0).0,
            changes,
            remote,
            remote_read: tokio::sync::Mutex::new(None),
            publishing: tokio::sync::Mutex::new(()),
            saving: Mutex::new(()),
        });
        let mut events = proxy.subscribe();
        let weak: Weak<Self> = Arc::downgrade(&service);
        tokio::spawn(async move {
            loop {
                let event = events.recv().await;
                let Some(service) = weak.upgrade() else {
                    return;
                };
                match event {
                    Ok(ProxyEvent::ProfilesChanged { .. })
                    | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        let mut state = service.lock();
                        state.cache.retain(|key, _| !key.starts_with("proxy:"));
                        // What connect holds describes the old profiles: the
                        // next publication shares, whatever the gap.
                        state.pushed_at = None;
                    }
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                }
            }
        });
        service
    }

    /// Every account, this machine's sources first (local, then the
    /// profiles that serve a harness, then the ones that serve none), then
    /// other machines', each account listed once.
    ///
    /// A `refresh` also pushes the new report to subscribers and this
    /// machine's snapshot to connect.
    pub async fn report(self: &Arc<Self>, refresh: bool) -> AccountLimitsReport {
        let refresh_kind = if refresh { Refresh::All } else { Refresh::None };
        self.publish(refresh_kind, refresh).await.report
    }

    /// Reads this machine's sources, merges other machines' in and, when
    /// `share`, pushes this machine's snapshot and broadcasts the report.
    /// Answers the report and the keys of the sources that failed.
    ///
    /// Publication and configuration changes exclude each other: the report
    /// is checked, uploaded and broadcast while holding the proxy's profiles
    /// ([`ProxyService::hold_profiles`]), which every profile edit and
    /// routing toggle waits for. Under that hold the report is checked
    /// against the configuration as it is now: every proxy source's profile
    /// revision and the routing plan (which sources exist and which
    /// harnesses each covers). A report read under an older configuration is
    /// read again, outside the hold; after [`MAX_SUPERSEDED_READS`] tries
    /// the sources that are still out of date are left out. So nothing
    /// uploaded or broadcast was ever read under settings that had changed
    /// by then, and no correction is ever needed.
    async fn publish(self: &Arc<Self>, refresh: Refresh, share: bool) -> Published {
        let _turn = if share {
            Some(self.publishing.lock().await)
        } else {
            None
        };
        let mut attempt = 0;
        let mut attempted = HashSet::new();
        loop {
            attempt += 1;
            let mut local = self.local_report(refresh.clone()).await;
            attempted.extend(local.attempted.drain());
            let (this, snapshots, state) = self.remote_snapshots().await;
            // The critical section: no edit lands until the report is out.
            let _profiles = self.proxy.hold_profiles().await;
            let current = self.plans();
            let outdated = self.outdated(&local.reads, &current);
            if !outdated.is_empty() && attempt < MAX_SUPERSEDED_READS {
                continue;
            }
            if !outdated.is_empty() {
                local
                    .report
                    .sources
                    .retain(|source| !outdated.contains(&source.id));
            }
            // Which harnesses each profile serves is read from the plan as
            // it is now (a proxy's read does not depend on it).
            for source in &mut local.report.sources {
                if let Some(Plan::Proxy { harnesses, .. }) = current
                    .iter()
                    .find(|plan| matches!(plan, Plan::Proxy { id, .. } if id.as_str() == source.id))
                {
                    source.harnesses.clone_from(harnesses);
                }
            }
            if share {
                self.push(&local.report).await;
                if !outdated.is_empty() {
                    // Shared without the sources left out: the next
                    // publication shares the whole, whatever the gap.
                    self.lock().pushed_at = None;
                }
            }
            let mut merged = merge::merge(&local.report, &this, &snapshots, Some(state));
            merged.share_failed = state == AccountLimitsRemoteState::Ok && self.lock().share_failed;
            // Under the hold: the configuration this report was checked
            // against, so a client that saw a later edit can tell.
            merged.config_revision = self.proxy.config_revision();
            if share {
                let _ = self.changes.send(merged.clone());
            }
            return Published {
                report: merged,
                failed: local.failed,
                attempted,
            };
        }
    }

    /// The ids of the sources in `reads` that no longer match the
    /// configuration `current`: a proxy whose profile changed or went, a
    /// local source whose harnesses changed. A new source in `current`
    /// (an added profile, a harness routed back to its CLI) makes the whole
    /// read outdated: it is answered under the id `*`.
    fn outdated(&self, reads: &[(Plan, String, u64)], current: &[Plan]) -> HashSet<String> {
        let mut outdated: HashSet<String> = reads
            .iter()
            .filter(|(plan, _, generation)| {
                !current.iter().any(|now| now.key() == plan.key())
                    || self.generation(plan) != *generation
            })
            .map(|(_, id, _)| id.clone())
            .collect();
        if current
            .iter()
            .any(|plan| !reads.iter().any(|(read, _, _)| read.key() == plan.key()))
        {
            outdated.insert(NEW_SOURCE.to_owned());
        }
        outdated
    }

    /// Every merged report a background read or a refresh produced.
    pub fn subscribe(&self) -> broadcast::Receiver<AccountLimitsReport> {
        self.changes.subscribe()
    }

    /// This machine's settings.
    pub fn settings(&self) -> AccountLimitsSettings {
        self.settings.get()
    }

    /// Saves this machine's settings; a new interval re-plans the next
    /// background read.
    pub fn set_settings(
        &self,
        settings: AccountLimitsSettings,
    ) -> Result<AccountLimitsSettings, String> {
        // One save at a time, through the poller's notification: the last
        // interval written is the one the poller runs on.
        let _saving = self
            .saving
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let saved = self.settings.set(settings)?;
        self.interval.send_replace(saved.refresh_interval);
        Ok(saved)
    }

    /// Counts one connected client until the guard is dropped; background
    /// reads run only while one is connected (see [`poller::run`]).
    pub fn client_connected(&self) -> ClientGuard {
        self.clients.send_modify(|count| *count += 1);
        ClientGuard {
            clients: self.clients.clone(),
        }
    }

    /// Starts the background reads (see [`poller`]).
    pub fn start_polling(self: &Arc<Self>) -> JoinHandle<()> {
        let weak = Arc::downgrade(self);
        tokio::spawn(poller::run(
            self.interval.subscribe(),
            self.clients.subscribe(),
            poller::FIRST_POLL_DELAY,
            move |kind| {
                let weak = weak.clone();
                async move {
                    match weak.upgrade() {
                        Some(service) => service.poll(kind).await,
                        None => None,
                    }
                }
            },
        ))
    }

    /// One background read: every source, or only the failing ones that
    /// are due. Answers how long until the next failing source is due for a
    /// retry, or `None` when none is.
    ///
    /// Only a failure a retry may fix counts (see [`read_failed`]); each
    /// one in a row doubles that source's wait, from
    /// [`poller::RETRY_DELAY`] up to [`poller::MAX_RETRY_DELAY`], and a
    /// source that reads well again starts over. Only a source this poll
    /// actually read moves its count: one answered from the cache (another
    /// source's retry shows every source's last read) keeps its schedule.
    async fn poll(self: &Arc<Self>, kind: poller::Poll) -> Option<Duration> {
        let now = Instant::now();
        let due: HashSet<String> = self
            .lock()
            .failing
            .iter()
            .filter(|(_, (_, at))| *at <= now)
            .map(|(key, _)| key.clone())
            .collect();
        let refresh = match kind {
            poller::Poll::Full => Refresh::All,
            poller::Poll::RetryFailed if due.is_empty() => return self.next_retry(),
            poller::Poll::RetryFailed => Refresh::Keys(due.clone()),
        };
        let Published {
            failed, attempted, ..
        } = self.publish(refresh, true).await;
        {
            let now = Instant::now();
            let mut state = self.lock();
            // A source that reads well (now, or in the read the cache holds)
            // or is no longer configured starts over.
            state.failing.retain(|key, _| failed.contains(key));
            for key in failed {
                let fresh = attempted.contains(&key);
                let (count, at) = state.failing.entry(key).or_insert((0, now));
                // A failure answered from the cache was counted when it was
                // read; it only gets a schedule if it has none yet. One that
                // was due (its retry found a read still too young to redo,
                // made by a refresh since) waits its turn again from now,
                // so the loop never comes back for it at once.
                if !fresh && *count > 0 {
                    if *at <= now {
                        *at = now + retry_wait(*count);
                    }
                    continue;
                }
                *count += 1;
                *at = now + retry_wait(*count);
            }
        }
        self.next_retry()
    }

    /// How long until the next failing source is due for a retry.
    fn next_retry(&self) -> Option<Duration> {
        let now = Instant::now();
        self.lock()
            .failing
            .values()
            .map(|(_, at)| at.saturating_duration_since(now))
            .min()
    }

    /// This machine's own sources.
    async fn local_report(self: &Arc<Self>, refresh: Refresh) -> LocalRead {
        let plans = self.plans();
        let reads = futures::future::join_all(plans.iter().map(|plan| {
            let max_age = refresh.max_age(&plan.key());
            self.source(plan.clone(), max_age)
        }))
        .await;
        let attempted: HashSet<String> = plans
            .iter()
            .zip(&reads)
            .filter(|(_, read)| read.read_now)
            .map(|(plan, _)| plan.key())
            .collect();
        let failed: HashSet<String> = plans
            .iter()
            .zip(&reads)
            .filter(|(_, read)| read.read.as_ref().is_some_and(read_failed))
            .map(|(plan, _)| plan.key())
            .collect();
        let read_plans = plans
            .iter()
            .zip(&reads)
            .map(|(plan, read)| {
                let id = match plan {
                    Plan::Local(_) => LOCAL_ID.to_owned(),
                    Plan::Proxy { id, .. } => id.as_str().to_owned(),
                };
                (plan.clone(), id, read.generation)
            })
            .collect();
        let mut sources: Vec<AccountLimitSource> = plans
            .into_iter()
            .zip(reads)
            .filter_map(|(plan, read)| {
                let mut source = read.read?;
                if let Plan::Proxy { harnesses, .. } = plan {
                    source.harnesses = harnesses;
                }
                Some(source)
            })
            .collect();
        // Stable: profiles keep their own order within each group.
        sources.sort_by_key(|source| match source.kind {
            AccountLimitSourceKind::Local => 0,
            AccountLimitSourceKind::Proxy if !source.harnesses.is_empty() => 1,
            AccountLimitSourceKind::Proxy => 2,
        });
        let report = AccountLimitsReport {
            sources,
            checked_at: Utc::now(),
            remote_state: None,
            share_failed: false,
            // Set under the hold, when the report is published.
            config_revision: 0,
        };
        LocalRead {
            report,
            failed,
            attempted,
            reads: read_plans,
        }
    }

    /// Other machines' snapshots from connect, cached for [`REMOTE_TTL`]
    /// (an older connect for [`UNSUPPORTED_TTL`]).
    async fn remote_snapshots(
        &self,
    ) -> (
        merge::ThisMachine,
        Vec<AccountLimitsMachineSnapshot>,
        AccountLimitsRemoteState,
    ) {
        let signed_out = (
            merge::ThisMachine::default(),
            Vec::new(),
            AccountLimitsRemoteState::SignedOut,
        );
        let Some(remote) = &self.remote else {
            return signed_out;
        };
        let Some(machine_id) = remote.machine_id() else {
            return signed_out;
        };
        let mut cached = self.remote_read.lock().await;
        let fresh = cached.as_ref().is_some_and(|read| {
            let ttl = if read.state == AccountLimitsRemoteState::Unsupported {
                UNSUPPORTED_TTL
            } else {
                REMOTE_TTL
            };
            read.at.elapsed() < ttl
        });
        if !fresh {
            let fetched = tokio::time::timeout(REMOTE_TIMEOUT, remote.fetch())
                .await
                .unwrap_or_else(|_| Err(RemoteError::Failed("connect did not answer".into())));
            let read = match fetched {
                Ok(snapshots) => RemoteRead {
                    at: Instant::now(),
                    state: AccountLimitsRemoteState::Ok,
                    last_good: snapshots.clone(),
                    snapshots,
                },
                Err(RemoteError::SignedOut) => {
                    remote_read(AccountLimitsRemoteState::SignedOut, Vec::new())
                }
                Err(RemoteError::Unsupported) => {
                    tracing::debug!(
                        "connect has no account-limit routes; showing this machine only"
                    );
                    remote_read(AccountLimitsRemoteState::Unsupported, Vec::new())
                }
                Err(RemoteError::Failed(error)) => {
                    // A failed read answers from the last good one, however
                    // many reads have failed since, each machine marked stale.
                    tracing::debug!(%error, "could not read other machines' account limits");
                    let oldest = Utc::now() - LAST_GOOD_MAX_AGE;
                    let last_good: Vec<AccountLimitsMachineSnapshot> = cached
                        .take()
                        .map(|read| read.last_good)
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|snapshot| snapshot.received_at > oldest)
                        .collect();
                    remote_read(AccountLimitsRemoteState::Unreachable, last_good)
                }
            };
            *cached = Some(read);
        }
        let read = cached.as_ref().expect("just filled");
        let label = read
            .snapshots
            .iter()
            .find(|snapshot| snapshot.machine_id == machine_id)
            .map(|snapshot| snapshot.machine_name.clone())
            .unwrap_or_default();
        (
            merge::ThisMachine {
                id: machine_id,
                label,
            },
            read.snapshots.clone(),
            read.state,
        )
    }

    /// Stores this machine's own sources on connect: at most once per
    /// [`remote::PUSH_MIN_GAP`] (a profile edit lifts the gap for the next
    /// push), never to a connect without the routes, and never other
    /// machines' data. Called inside [`Self::publish`]'s critical section.
    async fn push(&self, local: &AccountLimitsReport) {
        let Some(remote) = &self.remote else {
            return;
        };
        if remote.machine_id().is_none() {
            return;
        }
        {
            let mut state = self.lock();
            if state
                .pushed_at
                .is_some_and(|at| at.elapsed() < remote::PUSH_MIN_GAP)
            {
                return;
            }
            state.pushed_at = Some(Instant::now());
        }
        if let Ok(cached) = self.remote_read.try_lock()
            && cached.as_ref().is_some_and(|read| {
                read.state == AccountLimitsRemoteState::Unsupported
                    && read.at.elapsed() < UNSUPPORTED_TTL
            })
        {
            return;
        }
        let mut snapshot = snapshot_of(local);
        let trimmed = trim_snapshot(&mut snapshot);
        if trimmed > 0 {
            let first = !std::mem::replace(&mut self.lock().trim_logged, true);
            if first {
                tracing::info!(
                    accounts_left_out = trimmed,
                    "this machine's account limits are past connect's size limits; sharing the \
                     first accounts only"
                );
            }
        }
        let failed = match tokio::time::timeout(REMOTE_TIMEOUT, remote.push(&snapshot)).await {
            Ok(Ok(()) | Err(RemoteError::SignedOut)) => false,
            Ok(Err(RemoteError::Unsupported)) => {
                tracing::debug!("connect has no account-limit routes; not sharing this machine's");
                *self.remote_read.lock().await = Some(remote_read(
                    AccountLimitsRemoteState::Unsupported,
                    Vec::new(),
                ));
                false
            }
            Ok(Err(error)) => {
                tracing::debug!(?error, "could not share this machine's account limits");
                true
            }
            Err(_) => {
                tracing::debug!("connect did not take this machine's account limits in time");
                true
            }
        };
        let mut state = self.lock();
        if failed && !state.share_failed {
            tracing::warn!(
                "connect did not store this machine's account limits; other machines may not \
                 list them until a later read is shared"
            );
        }
        state.share_failed = failed;
    }

    /// What each source covers right now.
    fn plans(&self) -> Vec<Plan> {
        let installed = self.hosts.installed_harnesses();
        let ordered: Vec<HarnessKind> = all_harness_kinds()
            .into_iter()
            .filter(|kind| installed.contains(kind))
            .collect();
        let routes: Vec<(HarnessKind, Option<ProxyProfileId>)> = ordered
            .iter()
            .map(|kind| (*kind, self.proxy.routed_profile(*kind)))
            .collect();
        let local: Vec<HarnessKind> = routes
            .iter()
            .filter(|(kind, route)| route.is_none() || reads_own_account_when_routed(*kind))
            .map(|(kind, _)| *kind)
            .collect();
        let mut plans = Vec::new();
        if !local.is_empty() {
            plans.push(Plan::Local(local));
        }
        for profile in self.proxy.profiles() {
            let harnesses = routes
                .iter()
                .filter(|(_, route)| route.as_ref() == Some(&profile.id))
                .map(|(kind, _)| *kind)
                .collect();
            plans.push(Plan::Proxy {
                id: profile.id,
                harnesses,
            });
        }
        plans
    }

    /// One source: from the cache when its read is under `max_age` old,
    /// else from the read in flight for it, else from a new read.
    ///
    /// A proxy read belongs to the profile revision it started under. An
    /// edit (a new URL, a removed management key) supersedes it: its answer
    /// is never cached, a new caller starts a read of its own, and a caller
    /// that was waiting on it reads again, so an old proxy's accounts are
    /// never shown or pushed under the edited profile.
    ///
    /// Whether the answer came from the cache or a read, it is checked
    /// against the profile's revision as it is after the answer was taken,
    /// and the caller checks it again when it publishes.
    async fn source(self: &Arc<Self>, plan: Plan, max_age: Duration) -> Versioned {
        let key = plan.key();
        let mut attempts = 0;
        loop {
            attempts += 1;
            let generation = self.generation(&plan);
            let cached_or_done = {
                let mut state = self.lock();
                match state.cache.get(&key) {
                    Some(cached)
                        if cached.generation == generation && cached.at.elapsed() < max_age =>
                    {
                        Ok(cached.read.clone())
                    }
                    _ => Err(match state.inflight.get(&key) {
                        Some(inflight) if inflight.generation == generation => {
                            inflight.done.clone()
                        }
                        _ => self.start_read(&mut state, &plan, &key, generation),
                    }),
                }
            };
            let read_now = cached_or_done.is_err();
            let read = match cached_or_done {
                Ok(read) => read,
                Err(mut done) => match done.wait_for(Option::is_some).await {
                    Ok(read) => read.clone().flatten(),
                    // The read's task ended without an answer (it panicked).
                    Err(_) => {
                        let mut state = self.lock();
                        if state
                            .inflight
                            .get(&key)
                            .is_some_and(|inflight| inflight.generation == generation)
                        {
                            state.inflight.remove(&key);
                        }
                        return Versioned {
                            read: None,
                            generation,
                            read_now,
                        };
                    }
                },
            };
            // An edit may have landed between reading the revision and
            // taking the answer (from the cache before the clearing task
            // ran, or from a read in flight).
            if self.generation(&plan) == generation {
                return Versioned {
                    read,
                    generation,
                    read_now,
                };
            }
            if attempts >= MAX_SUPERSEDED_READS {
                // Never an answer about superseded settings.
                return Versioned {
                    read: None,
                    generation: self.generation(&plan),
                    read_now,
                };
            }
        }
    }

    /// Starts reading `plan` on a task of its own, under `generation`.
    fn start_read(
        self: &Arc<Self>,
        state: &mut State,
        plan: &Plan,
        key: &str,
        generation: u64,
    ) -> watch::Receiver<Option<SourceRead>> {
        let (sender, receiver) = watch::channel(None);
        state.inflight.insert(
            key.to_owned(),
            Inflight {
                done: receiver.clone(),
                generation,
            },
        );
        let service = Arc::clone(self);
        let task_key = key.to_owned();
        let plan = plan.clone();
        tokio::spawn(async move {
            let read = service.read(&plan).await;
            {
                let current = service.generation(&plan);
                let mut state = service.lock();
                if current == generation {
                    state.cache.insert(
                        task_key.clone(),
                        Cached {
                            read: read.clone(),
                            at: Instant::now(),
                            generation,
                        },
                    );
                }
                if state
                    .inflight
                    .get(&task_key)
                    .is_some_and(|inflight| inflight.generation == generation)
                {
                    state.inflight.remove(&task_key);
                }
            }
            let _ = sender.send(Some(read));
        });
        receiver
    }

    /// The revision a plan's read depends on: the profile's for a proxy, 0
    /// for the local CLIs.
    fn generation(&self, plan: &Plan) -> u64 {
        match plan {
            Plan::Local(_) => 0,
            Plan::Proxy { id, .. } => self.proxy.profile_generation(id),
        }
    }

    async fn read(self: &Arc<Self>, plan: &Plan) -> SourceRead {
        match plan {
            Plan::Local(kinds) => self.read_local(kinds).await,
            Plan::Proxy { id, .. } => self.read_proxy(id).await,
        }
    }

    /// Reads every local harness that has a limit read, side by side.
    async fn read_local(self: &Arc<Self>, kinds: &[HarnessKind]) -> SourceRead {
        let reads = futures::future::join_all(kinds.iter().map(|kind| self.read_harness(*kind)));
        let accounts: Vec<AccountLimit> = reads.await.into_iter().flatten().collect();
        if accounts.is_empty() {
            return None;
        }
        Some(AccountLimitSource {
            id: LOCAL_ID.into(),
            kind: AccountLimitSourceKind::Local,
            label: String::new(),
            harnesses: accounts
                .iter()
                .filter_map(|account| account.harness)
                .collect(),
            state: AccountLimitSourceState::Ok,
            detail: None,
            accounts,
            checked_at: Utc::now(),
            ..AccountLimitSource::default()
        })
    }

    /// One harness's account, or `None` when its adapter has no limit read
    /// (or it is no longer installed).
    ///
    /// Detection answers within [`DETECT_BUDGET`] and the read within
    /// [`LOCAL_BACKSTOP`], so a CLI that hangs, even on `--version`, never
    /// holds up the report or
    /// the background reads.
    async fn read_harness(self: &Arc<Self>, kind: HarnessKind) -> Option<AccountLimit> {
        let adapter = self.catalog.get(kind)?;
        let late = || HarnessError::Transport {
            harness: kind,
            message: format!(
                "the CLI did not report its limits within {}s",
                LOCAL_BACKSTOP.as_secs()
            ),
        };
        let result = match self.detect(kind, &adapter).await {
            Ok(Some(install)) => {
                tokio::time::timeout(LOCAL_BACKSTOP, adapter.read_account_limits(&install))
                    .await
                    .unwrap_or_else(|_| Err(late()))
            }
            // Not installed (any more), or its detection panicked: its last
            // good read describes nothing on this machine now.
            Ok(None) => {
                self.lock().local_good.remove(&kind);
                return None;
            }
            Err(()) => Err(HarnessError::Spawn {
                harness: kind,
                message: "the CLI did not answer --version in time".into(),
            }),
        };
        match result {
            Ok(mut account) => {
                account.harness = Some(kind);
                // Codex and OpenCode Go answer a failed limits read with a
                // successful result carrying a retryable error row: that is
                // a failed read too, under the same rule as `read_failed`.
                if retryable_error(&account) {
                    let detail = account
                        .detail
                        .clone()
                        .unwrap_or_else(|| "the limits could not be read".to_owned());
                    if let Some(last_good) =
                        self.stand_in(kind, &detail, account.identity.as_deref(), Utc::now())
                    {
                        return Some(last_good);
                    }
                    return Some(account);
                }
                let mut state = self.lock();
                if account.state == AccountLimitState::Ok {
                    state.local_good.insert(kind, (account.clone(), 0));
                } else {
                    // Signed out, too old, no plan limits, a coded failure:
                    // that is the answer.
                    state.local_good.remove(&kind);
                }
                Some(account)
            }
            Err(HarnessError::Unsupported { .. } | HarnessError::NotDetected { .. }) => {
                self.lock().local_good.remove(&kind);
                None
            }
            Err(error) => {
                // Only fixed words leave this machine or reach the log: an
                // adapter's error can carry what its CLI or provider said.
                let detail = local_failure(&error);
                tracing::debug!(?kind, detail, "reading the local account limits failed");
                if let Some(last_good) = self.stand_in(kind, detail, None, Utc::now()) {
                    return Some(last_good);
                }
                Some(AccountLimit {
                    id: kind.slug().to_owned(),
                    provider: provider_for(kind).to_owned(),
                    harness: Some(kind),
                    state: AccountLimitState::Error,
                    detail: Some(detail.to_owned()),
                    checked_at: Utc::now(),
                    ..AccountLimit::default()
                })
            }
        }
    }

    /// What stands in for `kind`'s failed read: the last good read, marked
    /// stale and naming the failure, when the read before this one was good
    /// and none of its windows has reset since. A second failure in a row
    /// (or a window past its reset, whose numbers are no longer true) shows
    /// the error.
    ///
    /// One slow CLI start or a provider blip then keeps the account's bars,
    /// labelled stale, until the retry the failure schedules (the stand-in
    /// counts as failed, so it is retried) answers, instead of blanking them.
    ///
    /// `identity` is the account the failed read still named, when it named
    /// one: a failed read of another account (the CLI was signed in to
    /// another one) never shows the old account's bars, and the old read is
    /// dropped.
    fn stand_in(
        &self,
        kind: HarnessKind,
        detail: &str,
        identity: Option<&str>,
        now: chrono::DateTime<Utc>,
    ) -> Option<AccountLimit> {
        let mut state = self.lock();
        let other_account = state.local_good.get(&kind).is_some_and(|(good, _)| {
            identity.is_some_and(|identity| good.identity.as_deref() != Some(identity))
        });
        if other_account {
            state.local_good.remove(&kind);
            return None;
        }
        let (good, failures) = state.local_good.get_mut(&kind)?;
        *failures += 1;
        let reset = good
            .windows
            .iter()
            .any(|window| window.resets_at.is_some_and(|at| at <= now));
        if *failures > 1 || reset {
            return None;
        }
        let mut account = good.clone();
        account.stale = true;
        account.detail = Some(detail.to_owned());
        Some(account)
    }

    /// `kind`'s install: the last detection while it is under [`DETECT_TTL`]
    /// old, else the one running, else a new one. `Err` when no answer came
    /// within [`DETECT_BUDGET`].
    ///
    /// A CLI whose `--version` timed out is slow, not uninstalled: the last
    /// install found is kept (and reused for [`DETECT_TTL`]); with none
    /// known, the answer is `Err` (an error row, not a missing one) and
    /// nothing is cached, so the next read asks again.
    ///
    /// At most one detection runs per harness, so a CLI that hangs on
    /// `--version` costs one blocking thread however many reads ask; the
    /// adapters' `--version` is itself killed (with its process group) and
    /// reaped after [`rein_harness::versions::VERSION_TIMEOUT`].
    async fn detect(
        self: &Arc<Self>,
        kind: HarnessKind,
        adapter: &Arc<dyn rein_harness::Harness>,
    ) -> Result<Option<rein_harness::HarnessInstall>, ()> {
        let mut done = {
            let mut state = self.lock();
            let detection = state.detections.entry(kind).or_default();
            if let Some((at, install)) = &detection.done
                && at.elapsed() < DETECT_TTL
            {
                return Ok(install.clone());
            }
            match &detection.running {
                Some(running) => running.clone(),
                None => {
                    let (sender, receiver) = watch::channel(None);
                    detection.running = Some(receiver.clone());
                    let detector = Arc::clone(adapter);
                    let state = Arc::downgrade(self);
                    tokio::spawn(async move {
                        let found = tokio::task::spawn_blocking(move || detector.detect_install())
                            .await
                            .unwrap_or(rein_harness::Detection::Missing);
                        let mut answer: Detected = Err(());
                        if let Some(service) = state.upgrade() {
                            let mut state = service.lock();
                            let detection = state.detections.entry(kind).or_default();
                            let install = match found {
                                rein_harness::Detection::Installed(install) => Some(Some(install)),
                                rein_harness::Detection::Missing => Some(None),
                                // Slow, not gone: the last install found stands.
                                rein_harness::Detection::TimedOut => detection
                                    .done
                                    .as_ref()
                                    .and_then(|(_, install)| install.clone())
                                    .map(Some),
                            };
                            if let Some(install) = install {
                                detection.done = Some((Instant::now(), install.clone()));
                                answer = Ok(install);
                            }
                            detection.running = None;
                        }
                        let _ = sender.send(Some(answer));
                    });
                    receiver
                }
            }
        };
        match tokio::time::timeout(DETECT_BUDGET, done.wait_for(Option::is_some)).await {
            Ok(Ok(answer)) => answer.clone().unwrap_or(Ok(None)),
            // The detection's task ended without an answer.
            Ok(Err(_)) => Ok(None),
            Err(_) => Err(()),
        }
    }

    async fn read_proxy(&self, id: &ProxyProfileId) -> SourceRead {
        match tokio::time::timeout(PROXY_BACKSTOP, self.proxy.account_limits(id)).await {
            Ok(Ok(source)) => Some(source),
            // Removed while the report was being assembled.
            Ok(Err(_)) => None,
            Err(_) => {
                let label = self
                    .proxy
                    .profile(id)
                    .map(|profile| profile.name)
                    .unwrap_or_default();
                Some(AccountLimitSource {
                    id: id.as_str().to_owned(),
                    kind: AccountLimitSourceKind::Proxy,
                    label,
                    state: AccountLimitSourceState::Unreachable,
                    detail: Some(format!(
                        "the proxy did not answer within {}s",
                        PROXY_BACKSTOP.as_secs()
                    )),
                    checked_at: Utc::now(),
                    ..AccountLimitSource::default()
                })
            }
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// How full a limit window must be for its account to count as near its
/// limit. Suggested prompts stop there (ADR-143): each one is a request
/// against the same plan.
pub const NEAR_LIMIT_PERCENT: f64 = 90.0;

impl crate::threads::AccountLimitGauge for AccountLimitService {
    /// Answers from this machine's last reads only; it never starts one. A
    /// harness nothing has read yet is not near its limit.
    ///
    /// Only the sources the current routing sends `harness` through count,
    /// and only a read made under that source's current revision: an unused
    /// proxy's accounts, or a read from before a routing change, say nothing
    /// about the account this harness runs on now.
    fn near_limit(&self, harness: HarnessKind) -> bool {
        let sources: Vec<(String, u64)> = plans_routing(self.plans(), harness)
            .iter()
            .map(|plan| (plan.key(), self.generation(plan)))
            .collect();
        let state = self.lock();
        near_limit_in(
            sources
                .iter()
                .filter_map(|(key, generation)| {
                    state
                        .cache
                        .get(key)
                        .filter(|cached| cached.generation == *generation)
                })
                .filter_map(|cached| cached.read.as_ref()),
            harness,
            Utc::now(),
        )
    }
}

/// The plans of `plans` whose accounts `harness` runs on: the local plan
/// when it reads the harness's own account, and the proxy profile routing
/// it.
fn plans_routing(plans: Vec<Plan>, harness: HarnessKind) -> Vec<Plan> {
    plans
        .into_iter()
        .filter(|plan| match plan {
            Plan::Local(kinds) => kinds.contains(&harness),
            Plan::Proxy { harnesses, .. } => harnesses.contains(&harness),
        })
        .collect()
}

/// Whether every account `harness` can run on in `sources` is near or over a
/// limit: a window other than credits at [`NEAR_LIMIT_PERCENT`] or more that
/// has not reset yet, or a cooldown that has not ended. A harness with no
/// account read is not.
///
/// Every account, because a proxy rotates between the ones it holds: one
/// full account does not stop the harness.
fn near_limit_in<'a>(
    sources: impl Iterator<Item = &'a AccountLimitSource>,
    harness: HarnessKind,
    now: chrono::DateTime<Utc>,
) -> bool {
    let mut accounts = sources
        .flat_map(|source| source.accounts.iter())
        .filter(|account| {
            account.harness == Some(harness) && account.state == AccountLimitState::Ok
        })
        .peekable();
    if accounts.peek().is_none() {
        return false;
    }
    accounts.all(|account| {
        account.cooling_until.is_some_and(|until| until > now)
            || account.windows.iter().any(|window| {
                window.kind != rein_protocol::LimitWindowKind::Credits
                    // A window that reset since it was read is empty again.
                    && window.resets_at.is_none_or(|resets| resets > now)
                    && window
                        .used_percent
                        .is_some_and(|used| used >= NEAR_LIMIT_PERCENT)
            })
    })
}

/// The words shown for a local harness whose limit read failed, chosen by
/// the kind of failure alone.
fn local_failure(error: &HarnessError) -> &'static str {
    match error {
        HarnessError::Spawn { .. } => "the CLI could not be started",
        HarnessError::Transport { .. } | HarnessError::NotSent { .. } => {
            "the CLI did not report its limits"
        }
        HarnessError::Protocol { .. } => "the CLI's answer could not be read",
        _ => "the limits could not be read",
    }
}

/// A connect read in `state` that keeps `last_good`, merged in marked stale.
fn remote_read(
    state: AccountLimitsRemoteState,
    last_good: Vec<AccountLimitsMachineSnapshot>,
) -> RemoteRead {
    let snapshots = last_good
        .iter()
        .cloned()
        .map(|mut snapshot| {
            snapshot.stale = true;
            snapshot
        })
        .collect();
    RemoteRead {
        at: Instant::now(),
        state,
        snapshots,
        last_good,
    }
}

/// How long a source that failed `count` times in a row waits for its next
/// retry: [`poller::RETRY_DELAY`], doubling, up to
/// [`poller::MAX_RETRY_DELAY`].
fn retry_wait(count: u32) -> Duration {
    poller::RETRY_DELAY
        .saturating_mul(1 << count.saturating_sub(1).min(16))
        .min(poller::MAX_RETRY_DELAY)
}

/// Whether a source's read failed in a way a retry may fix: the source was
/// unreachable, or one of its accounts errored without a detail code. A
/// coded failure (an expired sign-in, a CLI too old, a rejected key, an
/// account past the proxy's read cap), a rejected management key or an
/// unsupported read needs the person, not a retry.
fn read_failed(source: &AccountLimitSource) -> bool {
    source.state == AccountLimitSourceState::Unreachable
        || source.accounts.iter().any(|account| {
            retryable_error(account)
                // A last good read standing in for a failed one.
                || account.stale
        })
}

/// Whether one account's reading is a failure a retry may fix: an error
/// without a detail code.
fn retryable_error(account: &AccountLimit) -> bool {
    account.state == AccountLimitState::Error && account.detail_code.is_none()
}

/// What this machine shares with connect: its own sources as read, without
/// any merge.
///
/// A last good read standing in for a failed one is shared as what it is:
/// an error row naming the failure, with its bars in `last_good_windows`
/// and `stale` set. A reader that knows the field shows those bars marked
/// stale; an older one shows the failure, never the old bars as fresh.
fn snapshot_of(local: &AccountLimitsReport) -> AccountLimitsReport {
    let mut snapshot = local.clone();
    snapshot.remote_state = None;
    for source in &mut snapshot.sources {
        source.machine = None;
        source.stale = false;
        for account in &mut source.accounts {
            account.machines.clear();
            account.also_in.clear();
            account.read_on = None;
            account.last_good_windows.clear();
            if account.stale && account.state == AccountLimitState::Ok {
                account.last_good_windows = std::mem::take(&mut account.windows);
                account.state = AccountLimitState::Error;
                account.detail_code = None;
            } else {
                account.stale = false;
            }
        }
    }
    snapshot
}

/// Cuts this machine's snapshot down to what connect stores (the caps in
/// `rein_protocol`), deterministically: the first sources, the first
/// accounts of each, the first windows and aliases of each, each text field
/// cut to its length limit; then, while the whole is still too large, the
/// last account of the source with the most accounts goes. A source that
/// loses accounts either way is marked `partial`. Answers how many accounts
/// were left out.
fn trim_snapshot(snapshot: &mut AccountLimitsReport) -> usize {
    use rein_protocol::{
        ACCOUNT_LIMITS_MAX_ACCOUNTS, ACCOUNT_LIMITS_MAX_ALIASES, ACCOUNT_LIMITS_MAX_SNAPSHOT_BYTES,
        ACCOUNT_LIMITS_MAX_SOURCES, ACCOUNT_LIMITS_MAX_TEXT, ACCOUNT_LIMITS_MAX_WINDOWS,
    };
    fn cut(text: &mut String) {
        if let Some((at, _)) = text.char_indices().nth(ACCOUNT_LIMITS_MAX_TEXT) {
            text.truncate(at);
        }
    }
    fn cut_optional(text: &mut Option<String>) {
        if let Some(text) = text {
            cut(text);
        }
    }
    let mut left_out: usize = snapshot
        .sources
        .iter()
        .skip(ACCOUNT_LIMITS_MAX_SOURCES)
        .map(|source| source.accounts.len())
        .sum();
    snapshot.sources.truncate(ACCOUNT_LIMITS_MAX_SOURCES);
    for source in &mut snapshot.sources {
        let over = source
            .accounts
            .len()
            .saturating_sub(ACCOUNT_LIMITS_MAX_ACCOUNTS);
        left_out += over;
        // A source that loses accounts says so: its listing is no longer
        // the whole hub's, and no reader may take an absence from it as a
        // removal.
        source.partial |= over > 0;
        source.accounts.truncate(ACCOUNT_LIMITS_MAX_ACCOUNTS);
        cut(&mut source.id);
        cut(&mut source.label);
        cut_optional(&mut source.detail);
        cut_optional(&mut source.hub);
        for account in &mut source.accounts {
            account.windows.truncate(ACCOUNT_LIMITS_MAX_WINDOWS);
            account
                .last_good_windows
                .truncate(ACCOUNT_LIMITS_MAX_WINDOWS);
            account.aliases.truncate(ACCOUNT_LIMITS_MAX_ALIASES);
            cut(&mut account.id);
            cut(&mut account.provider);
            cut_optional(&mut account.label);
            cut_optional(&mut account.plan);
            cut_optional(&mut account.detail);
            cut_optional(&mut account.identity);
            account.aliases.iter_mut().for_each(cut);
            for window in account
                .windows
                .iter_mut()
                .chain(account.last_good_windows.iter_mut())
            {
                cut(&mut window.id);
                cut_optional(&mut window.label);
                cut_optional(&mut window.unit);
            }
        }
    }
    let size = |snapshot: &AccountLimitsReport| serde_json::to_vec(snapshot).map_or(0, |b| b.len());
    let mut total = size(snapshot);
    while total > ACCOUNT_LIMITS_MAX_SNAPSHOT_BYTES {
        // Drop from the source with the most accounts (the last one of
        // equals) until the estimate fits, then measure again.
        let mut over = total - ACCOUNT_LIMITS_MAX_SNAPSHOT_BYTES;
        let mut dropped_any = false;
        while over > 0 {
            let Some(index) = snapshot
                .sources
                .iter()
                .enumerate()
                .filter(|(_, source)| !source.accounts.is_empty())
                .max_by_key(|(index, source)| (source.accounts.len(), *index))
                .map(|(index, _)| index)
            else {
                break;
            };
            let source = &mut snapshot.sources[index];
            let account = source.accounts.pop().expect("non-empty");
            source.partial = true;
            // Its JSON and the comma before it.
            over = over.saturating_sub(serde_json::to_vec(&account).map_or(1, |b| b.len() + 1));
            left_out += 1;
            dropped_any = true;
        }
        if !dropped_any {
            // Nothing left to drop: whatever remains goes as it is.
            break;
        }
        total = size(snapshot);
    }
    left_out
}

/// Whether `kind` keeps using its own signed-in account while a proxy
/// toggle routes it.
///
/// OpenCode does: routing adds the proxy as one more provider in the
/// generated `OPENCODE_CONFIG_CONTENT`, which OpenCode merges over the
/// user's own config, so the OpenCode Go subscription stays selectable (and
/// spendable) next to the proxy's models. Every other harness's routing
/// replaces its account for rein's sessions.
fn reads_own_account_when_routed(kind: HarnessKind) -> bool {
    kind == HarnessKind::Opencode
}

/// The provider a local harness's account belongs to.
fn provider_for(kind: HarnessKind) -> &'static str {
    match kind {
        HarnessKind::ClaudeCode => "claude",
        HarnessKind::Codex => "codex",
        HarnessKind::Opencode => "opencode-go",
        other => other.slug(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(
        harness: HarnessKind,
        kind: rein_protocol::LimitWindowKind,
        used: f64,
    ) -> AccountLimit {
        AccountLimit {
            harness: Some(harness),
            state: AccountLimitState::Ok,
            windows: vec![rein_protocol::LimitWindow {
                kind,
                used_percent: Some(used),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn source(accounts: Vec<AccountLimit>) -> AccountLimitSource {
        AccountLimitSource {
            accounts,
            ..Default::default()
        }
    }

    #[test]
    fn near_a_limit_is_every_account_of_the_harness_at_ninety_percent() {
        use rein_protocol::LimitWindowKind::{Credits, Session, Weekly};
        let now = Utc::now();
        let claude = HarnessKind::ClaudeCode;
        let near = |sources: &[AccountLimitSource]| near_limit_in(sources.iter(), claude, now);
        // Nothing read: not near.
        assert!(!near(&[]));
        assert!(!near(&[source(vec![account(claude, Session, 40.0)])]));
        assert!(near(&[source(vec![account(claude, Weekly, 90.0)])]));
        // Another harness's full account says nothing about this one.
        assert!(!near(&[source(vec![account(
            HarnessKind::Codex,
            Session,
            99.0
        )])]));
        // Credits running low are not a plan limit.
        assert!(!near(&[source(vec![account(claude, Credits, 99.0)])]));
        // One full account of two: the other still serves the harness.
        assert!(!near(&[source(vec![
            account(claude, Session, 95.0),
            account(claude, Session, 10.0),
        ])]));
        // A cooldown that has not ended counts as near.
        let mut cooling = account(claude, Session, 0.0);
        cooling.cooling_until = Some(now + chrono::Duration::minutes(5));
        assert!(near(&[source(vec![cooling])]));
        // A signed-out account is not one the harness runs on.
        let mut signed_out = account(claude, Session, 99.0);
        signed_out.state = AccountLimitState::SignedOut;
        assert!(!near(&[source(vec![signed_out])]));
        // A full window that has reset since the read is empty again; one
        // that resets later is still full.
        let mut reset = account(claude, Session, 99.0);
        reset.windows[0].resets_at = Some(now - chrono::Duration::minutes(1));
        assert!(!near(&[source(vec![reset.clone()])]));
        reset.windows[0].resets_at = Some(now + chrono::Duration::minutes(1));
        assert!(near(&[source(vec![reset])]));
    }

    #[test]
    fn the_gauge_reads_only_the_plans_routing_the_harness() {
        let codex = HarnessKind::Codex;
        let local = Plan::Local(vec![HarnessKind::ClaudeCode, codex]);
        let unused = Plan::Proxy {
            id: ProxyProfileId::new("proxy_unused"),
            harnesses: Vec::new(),
        };
        let routing = Plan::Proxy {
            id: ProxyProfileId::new("proxy_routing"),
            harnesses: vec![codex],
        };
        assert_eq!(
            plans_routing(vec![local.clone(), unused.clone()], codex),
            vec![local.clone()]
        );
        assert_eq!(
            plans_routing(
                vec![
                    Plan::Local(vec![HarnessKind::ClaudeCode]),
                    unused,
                    routing.clone()
                ],
                codex
            ),
            vec![routing]
        );
    }

    #[test]
    fn the_local_key_names_its_harnesses() {
        let both = Plan::Local(vec![HarnessKind::ClaudeCode, HarnessKind::Codex]);
        let one = Plan::Local(vec![HarnessKind::Codex]);
        assert_ne!(both.key(), one.key());
        let proxy = Plan::Proxy {
            id: ProxyProfileId::new("home"),
            harnesses: vec![HarnessKind::Codex],
        };
        let unrouted = Plan::Proxy {
            id: ProxyProfileId::new("home"),
            harnesses: Vec::new(),
        };
        // A profile's read does not depend on which harnesses it serves.
        assert_eq!(proxy.key(), unrouted.key());
    }

    use std::sync::atomic::{AtomicUsize, Ordering};

    use async_trait::async_trait;
    use rein_harness::FakeHarness;
    use rein_harness::account_limits::identity::codex_identity;
    use rein_protocol::AccountLimitsInterval;

    use crate::harnesses::StaticHarnessCatalog;

    /// Connect, as the service sees it.
    struct FakeRemote {
        machine_id: Option<String>,
        fetch: Mutex<Result<Vec<AccountLimitsMachineSnapshot>, RemoteError>>,
        fetches: AtomicUsize,
        pushes: Mutex<Vec<AccountLimitsReport>>,
        push_error: Mutex<Option<RemoteError>>,
        /// While set, a push records itself and then waits for the gate.
        push_gate: Mutex<Option<rein_harness::Gate>>,
    }

    impl FakeRemote {
        fn new(
            machine_id: Option<&str>,
            fetch: Result<Vec<AccountLimitsMachineSnapshot>, RemoteError>,
        ) -> Arc<Self> {
            Arc::new(Self {
                machine_id: machine_id.map(str::to_owned),
                fetch: Mutex::new(fetch),
                fetches: AtomicUsize::new(0),
                pushes: Mutex::new(Vec::new()),
                push_error: Mutex::new(None),
                push_gate: Mutex::new(None),
            })
        }

        fn answer(&self, fetch: Result<Vec<AccountLimitsMachineSnapshot>, RemoteError>) {
            *self.fetch.lock().expect("fetch") = fetch;
        }

        fn pushes(&self) -> Vec<AccountLimitsReport> {
            self.pushes.lock().expect("pushes").clone()
        }
    }

    #[async_trait]
    impl RemoteLimits for FakeRemote {
        fn machine_id(&self) -> Option<String> {
            self.machine_id.clone()
        }

        async fn push(&self, report: &AccountLimitsReport) -> Result<(), RemoteError> {
            self.pushes.lock().expect("pushes").push(report.clone());
            let gate = self.push_gate.lock().expect("gate").clone();
            if let Some(gate) = gate {
                gate.wait().await;
            }
            if let Some(error) = self.push_error.lock().expect("push").clone() {
                return Err(error);
            }
            match &*self.fetch.lock().expect("fetch") {
                Err(RemoteError::Unsupported) => Err(RemoteError::Unsupported),
                _ => Ok(()),
            }
        }

        async fn fetch(&self) -> Result<Vec<AccountLimitsMachineSnapshot>, RemoteError> {
            self.fetches.fetch_add(1, Ordering::SeqCst);
            self.fetch.lock().expect("fetch").clone()
        }
    }

    fn address() -> String {
        format!("{}@{}", "someone", "example.test")
    }

    /// A fake Codex CLI signed in to `address()`.
    fn codex_cli() -> FakeHarness {
        let harness = FakeHarness::new().with_kind(HarnessKind::Codex);
        harness.account_limits().set(AccountLimit {
            id: "codex".into(),
            provider: "codex".into(),
            label: Some(address()),
            identity: codex_identity(&address(), None),
            checked_at: Utc::now(),
            ..AccountLimit::default()
        });
        harness
    }

    /// A service over one fake Codex CLI signed in to `address()`.
    fn service(remote: Option<Arc<FakeRemote>>) -> (Arc<AccountLimitService>, tempfile::TempDir) {
        service_with(codex_cli(), remote)
    }

    /// A service over `harness` (installed), with no proxy profile yet.
    fn service_with(
        harness: FakeHarness,
        remote: Option<Arc<FakeRemote>>,
    ) -> (Arc<AccountLimitService>, tempfile::TempDir) {
        let kind = rein_harness::Harness::kind(&harness);
        let catalog: Arc<dyn HarnessCatalog> =
            Arc::new(StaticHarnessCatalog::with(Arc::new(harness)));
        let hosts = Arc::new(HostInventory::detect(Arc::clone(&catalog)));
        hosts.set_installed(vec![kind]);
        let dir = tempfile::tempdir().expect("dir");
        let proxy = Arc::new(
            ProxyService::open(
                dir.path(),
                Arc::new(rein_proxy::MemorySecretStore::new()),
                rein_proxy::DEFAULT_CAPABILITY_TTL,
            )
            .expect("proxy"),
        );
        let service = AccountLimitService::new(
            catalog,
            hosts,
            proxy,
            AccountLimitsSettingsStore::in_memory(),
            remote.map(|remote| remote as Arc<dyn RemoteLimits>),
        );
        (service, dir)
    }

    fn orion() -> AccountLimitsMachineSnapshot {
        AccountLimitsMachineSnapshot {
            machine_id: "m-orion".into(),
            machine_name: "orion".into(),
            received_at: Utc::now(),
            stale: false,
            report: AccountLimitsReport {
                sources: vec![AccountLimitSource {
                    id: LOCAL_ID.into(),
                    kind: AccountLimitSourceKind::Local,
                    accounts: vec![AccountLimit {
                        id: "codex".into(),
                        provider: "codex".into(),
                        identity: codex_identity(&address(), None),
                        checked_at: Utc::now(),
                        ..AccountLimit::default()
                    }],
                    checked_at: Utc::now(),
                    ..AccountLimitSource::default()
                }],
                ..AccountLimitsReport::default()
            },
        }
    }

    #[tokio::test]
    async fn without_connect_the_report_is_this_machine_only() {
        let (service, _dir) = service(None);
        let report = service.report(false).await;
        assert_eq!(
            report.remote_state,
            Some(AccountLimitsRemoteState::SignedOut)
        );
        assert_eq!(report.sources.len(), 1);
        let account = &report.sources[0].accounts[0];
        assert_eq!(account.machines.len(), 1);
        assert!(account.machines[0].local);

        // Signed out: connect is never asked.
        let remote = FakeRemote::new(None, Ok(vec![orion()]));
        let (service, _dir) = super::tests::service(Some(Arc::clone(&remote)));
        let report = service.report(true).await;
        assert_eq!(
            report.remote_state,
            Some(AccountLimitsRemoteState::SignedOut)
        );
        assert_eq!(remote.fetches.load(Ordering::SeqCst), 0);
        assert!(remote.pushes().is_empty());
    }

    #[tokio::test]
    async fn other_machines_are_merged_in_and_only_this_machine_is_pushed() {
        let mut own = orion();
        own.machine_id = "m-this".into();
        own.machine_name = "atlas".into();
        let remote = FakeRemote::new(Some("m-this"), Ok(vec![own, orion()]));
        let (service, _dir) = service(Some(Arc::clone(&remote)));
        let mut changes = service.subscribe();
        let report = service.report(true).await;
        assert_eq!(report.remote_state, Some(AccountLimitsRemoteState::Ok));
        // orion's only account is this machine's: its source is dropped.
        assert_eq!(report.sources.len(), 1, "{report:?}");
        let account = &report.sources[0].accounts[0];
        let machines: Vec<(&str, &str, bool)> = account
            .machines
            .iter()
            .map(|m| (m.id.as_str(), m.label.as_str(), m.local))
            .collect();
        assert_eq!(
            machines,
            [("m-this", "atlas", true), ("m-orion", "orion", false)]
        );
        assert_eq!(account.also_in.len(), 1);
        // The refresh went out to subscribers, merged.
        assert_eq!(changes.recv().await.expect("frame"), report);
        // What was pushed is this machine's own read, unmerged.
        let pushed = remote.pushes();
        assert_eq!(pushed.len(), 1);
        assert_eq!(pushed[0].remote_state, None);
        assert!(pushed[0].sources[0].accounts[0].machines.is_empty());
        assert!(pushed[0].sources[0].accounts[0].also_in.is_empty());
        // The connect read is cached; a second report does not ask again.
        service.report(false).await;
        assert_eq!(remote.fetches.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn an_older_connect_is_left_alone_and_an_unreachable_one_degrades() {
        let remote = FakeRemote::new(Some("m-this"), Err(RemoteError::Unsupported));
        let (service, _dir) = service(Some(Arc::clone(&remote)));
        let report = service.report(true).await;
        assert_eq!(
            report.remote_state,
            Some(AccountLimitsRemoteState::Unsupported)
        );
        assert_eq!(report.sources.len(), 1);
        // The read's 404 is remembered: nothing is pushed to it, and it is
        // not asked again.
        assert_eq!(remote.fetches.load(Ordering::SeqCst), 1);
        assert!(remote.pushes().is_empty());
        service.lock().pushed_at = None;
        service.poll(poller::Poll::Full).await;
        assert!(remote.pushes().is_empty());
        assert_eq!(remote.fetches.load(Ordering::SeqCst), 1);

        let remote = FakeRemote::new(
            Some("m-this"),
            Err(RemoteError::Failed("connection refused".into())),
        );
        let (service, _dir) = super::tests::service(Some(Arc::clone(&remote)));
        let report = service.report(false).await;
        assert_eq!(
            report.remote_state,
            Some(AccountLimitsRemoteState::Unreachable)
        );
        assert_eq!(report.sources.len(), 1, "this machine still answers");
    }

    /// Makes the cached connect read due again.
    async fn expire_remote(service: &AccountLimitService) {
        if let Some(read) = service.remote_read.lock().await.as_mut() {
            read.at = Instant::now().checked_sub(REMOTE_TTL * 2).expect("uptime");
        }
    }

    #[tokio::test]
    async fn an_unreachable_connect_keeps_showing_the_last_good_machines_marked_stale() {
        let mut other = orion();
        other.report.sources[0].accounts[0].identity = None;
        let remote = FakeRemote::new(Some("m-this"), Ok(vec![other]));
        let (service, _dir) = service(Some(Arc::clone(&remote)));
        let orion_source = |report: &AccountLimitsReport| {
            report
                .sources
                .iter()
                .find(|source| source.machine.as_ref().is_some_and(|m| m.id == "m-orion"))
                .map(|source| source.stale)
        };
        let report = service.report(false).await;
        assert_eq!(orion_source(&report), Some(false));

        // Connect goes away; the last good read stays, marked stale, through
        // every failed read after it.
        remote.answer(Err(RemoteError::Failed(
            "could not reach rein-connect".into(),
        )));
        for _ in 0..3 {
            expire_remote(&service).await;
            let report = service.report(false).await;
            assert_eq!(
                report.remote_state,
                Some(AccountLimitsRemoteState::Unreachable)
            );
            assert_eq!(orion_source(&report), Some(true), "{report:?}");
        }
        assert_eq!(remote.fetches.load(Ordering::SeqCst), 4);

        // Back: fresh again.
        remote.answer(Ok(vec![orion()]));
        expire_remote(&service).await;
        let report = service.report(false).await;
        assert_eq!(report.remote_state, Some(AccountLimitsRemoteState::Ok));
    }

    #[tokio::test]
    async fn a_background_read_is_broadcast_and_the_interval_is_saved() {
        let (service, _dir) = service(None);
        let mut changes = service.subscribe();
        assert_eq!(
            service.poll(poller::Poll::Full).await,
            None,
            "nothing failed"
        );
        let report = changes.recv().await.expect("frame");
        assert_eq!(report.sources[0].accounts[0].id, "codex");
        let mut interval = service.interval.subscribe();
        let saved = service
            .set_settings(AccountLimitsSettings {
                refresh_interval: AccountLimitsInterval::OneMinute,
            })
            .expect("save");
        assert_eq!(saved.refresh_interval, AccountLimitsInterval::OneMinute);
        assert_eq!(service.settings(), saved);
        assert!(interval.has_changed().expect("open"));
        assert_eq!(
            *interval.borrow_and_update(),
            AccountLimitsInterval::OneMinute
        );
    }

    #[tokio::test]
    async fn a_failed_local_read_keeps_the_clis_words_out_of_the_report_and_snapshot() {
        let secret = ["sk", "ant", "SENTINEL0123456789"].join("-");
        let harness = FakeHarness::new().with_kind(HarnessKind::Codex);
        harness
            .account_limits()
            .fail(format!("upstream https://upstream.example/?key={secret}"));
        let catalog: Arc<dyn HarnessCatalog> =
            Arc::new(StaticHarnessCatalog::with(Arc::new(harness)));
        let hosts = Arc::new(HostInventory::detect(Arc::clone(&catalog)));
        hosts.set_installed(vec![HarnessKind::Codex]);
        let dir = tempfile::tempdir().expect("dir");
        let proxy = Arc::new(
            ProxyService::open(
                dir.path(),
                Arc::new(rein_proxy::MemorySecretStore::new()),
                rein_proxy::DEFAULT_CAPABILITY_TTL,
            )
            .expect("proxy"),
        );
        let remote = FakeRemote::new(Some("m-this"), Ok(Vec::new()));
        let service = AccountLimitService::new(
            catalog,
            hosts,
            proxy,
            AccountLimitsSettingsStore::in_memory(),
            Some(Arc::clone(&remote) as Arc<dyn RemoteLimits>),
        );
        let report = service.report(true).await;
        let account = &report.sources[0].accounts[0];
        assert_eq!(account.state, AccountLimitState::Error);
        assert_eq!(
            account.detail.as_deref(),
            Some("the CLI did not report its limits")
        );
        let shown = serde_json::to_string(&report).expect("json");
        assert!(!shown.contains(&secret), "{shown}");
        assert!(!shown.contains("upstream.example"), "{shown}");
        let pushed = serde_json::to_string(&remote.pushes()).expect("json");
        assert!(!pushed.contains(&secret), "{pushed}");
        assert!(!pushed.contains("upstream.example"), "{pushed}");
    }

    /// A CLIProxyAPI management API listing one credential, `auth_index`,
    /// after `delay`.
    async fn hub(auth_index: &str, delay: Duration) -> wiremock::MockServer {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v0/management/auth-files"))
            .respond_with(ResponseTemplate::new(200).set_delay(delay).set_body_json(
                serde_json::json!({"files": [
                    {"auth_index": auth_index, "provider": "gemini", "label": auth_index}
                ]}),
            ))
            .mount(&server)
            .await;
        server
    }

    #[tokio::test]
    async fn a_proxy_read_superseded_by_a_profile_edit_is_never_shown_or_cached() {
        let old = hub("old-proxy", Duration::from_millis(800)).await;
        let new = hub("new-proxy", Duration::ZERO).await;
        let (service, _dir) = service(None);
        let profile = service
            .proxy
            .add_profile(rein_protocol::ProxyProfileDraft {
                name: "home".into(),
                base_url: format!("{}/v1", old.uri()),
                management_key: Some(["mgmt", "fixture"].join("-")),
                api_key: None,
                access_keys: Vec::new(),
                default: false,
            })
            .await
            .expect("profile");
        let pending = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.report(false).await }
        });
        while old.received_requests().await.unwrap_or_default().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // Edited while the old proxy is still answering.
        service
            .proxy
            .update_profile(
                &profile.id,
                rein_protocol::ProxyProfilePatch {
                    name: None,
                    base_url: Some(format!("{}/v1", new.uri())),
                    management_key: None,
                    clear_management_key: false,
                    api_key: None,
                    clear_api_key: false,
                    default: None,
                    add_access_keys: Vec::new(),
                    update_access_keys: Vec::new(),
                    remove_access_keys: Vec::new(),
                },
            )
            .await
            .expect("edit");
        let accounts = |report: &AccountLimitsReport| -> Vec<String> {
            report
                .sources
                .iter()
                .filter(|source| source.kind == AccountLimitSourceKind::Proxy)
                .flat_map(|source| source.accounts.iter().map(|a| a.id.clone()))
                .collect()
        };
        let report = pending.await.expect("report");
        assert_eq!(accounts(&report), ["new-proxy"], "{report:?}");
        // The old read's answer did not land in the cache either.
        let report = service.report(false).await;
        assert_eq!(accounts(&report), ["new-proxy"]);
        assert_eq!(
            old.received_requests().await.unwrap_or_default().len(),
            1,
            "the old proxy was read once"
        );
    }

    fn profile_draft(
        name: &str,
        server: &wiremock::MockServer,
    ) -> rein_protocol::ProxyProfileDraft {
        rein_protocol::ProxyProfileDraft {
            name: name.into(),
            base_url: format!("{}/v1", server.uri()),
            management_key: Some(["mgmt", "fixture"].join("-")),
            api_key: None,
            access_keys: Vec::new(),
            default: false,
        }
    }

    #[tokio::test]
    async fn an_edit_after_one_source_answered_and_before_the_report_goes_out_is_honoured() {
        // Profile A answers at once; B takes a while. A's management key is
        // removed after A answered and before B does: the report and the
        // pushed snapshot must not carry A's old accounts.
        let fast = hub("fast-proxy", Duration::ZERO).await;
        let slow = hub("slow-proxy", Duration::from_millis(800)).await;
        let remote = FakeRemote::new(Some("m-this"), Ok(Vec::new()));
        let (service, _dir) = service(Some(Arc::clone(&remote)));
        let a = service
            .proxy
            .add_profile(profile_draft("a", &fast))
            .await
            .expect("profile a");
        service
            .proxy
            .add_profile(profile_draft("b", &slow))
            .await
            .expect("profile b");
        let mut changes = service.subscribe();
        let pending = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.report(true).await }
        });
        while slow
            .received_requests()
            .await
            .unwrap_or_default()
            .is_empty()
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // A has answered (and is cached) by now; B is still on its way.
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            service
                .lock()
                .cache
                .contains_key(&format!("proxy:{}", a.id)),
            "A answered before the edit"
        );
        service
            .proxy
            .update_profile(
                &a.id,
                rein_protocol::ProxyProfilePatch {
                    name: None,
                    base_url: None,
                    management_key: None,
                    clear_management_key: true,
                    api_key: None,
                    clear_api_key: false,
                    default: None,
                    add_access_keys: Vec::new(),
                    update_access_keys: Vec::new(),
                    remove_access_keys: Vec::new(),
                },
            )
            .await
            .expect("edit");
        let report = pending.await.expect("report");
        let source =
            |report: &AccountLimitsReport, id: &str| -> (AccountLimitSourceState, Vec<String>) {
                let source = report
                    .sources
                    .iter()
                    .find(|source| source.id == id)
                    .unwrap_or_else(|| panic!("{id} in {report:?}"));
                (
                    source.state,
                    source.accounts.iter().map(|a| a.id.clone()).collect(),
                )
            };
        assert_eq!(
            source(&report, a.id.as_str()),
            (AccountLimitSourceState::ManagementKeyMissing, Vec::new()),
            "{report:?}"
        );
        let b = report
            .sources
            .iter()
            .find(|source| source.label == "b")
            .expect("b");
        assert_eq!(b.accounts[0].id, "slow-proxy");
        // The broadcast is the same report, and the one push that went out
        // carries no account of A's old proxy: nothing obsolete was ever
        // uploaded, so nothing needed correcting.
        assert_eq!(changes.recv().await.expect("frame"), report);
        let pushed = remote.pushes();
        assert_eq!(pushed.len(), 1, "{pushed:?}");
        for snapshot in &pushed {
            assert_eq!(
                source(snapshot, a.id.as_str()),
                (AccountLimitSourceState::ManagementKeyMissing, Vec::new())
            );
        }
        assert_eq!(
            fast.received_requests().await.unwrap_or_default().len(),
            1,
            "A was not read again: it has no key now"
        );
    }

    fn clear_management_key() -> rein_protocol::ProxyProfilePatch {
        rein_protocol::ProxyProfilePatch {
            name: None,
            base_url: None,
            management_key: None,
            clear_management_key: true,
            api_key: None,
            clear_api_key: false,
            default: None,
            add_access_keys: Vec::new(),
            update_access_keys: Vec::new(),
            remove_access_keys: Vec::new(),
        }
    }

    /// The account ids of the source `id` in `report`, if it is there.
    fn accounts_of(report: &AccountLimitsReport, id: &str) -> Option<Vec<String>> {
        report
            .sources
            .iter()
            .find(|source| source.id == id)
            .map(|source| source.accounts.iter().map(|a| a.id.clone()).collect())
    }

    #[tokio::test]
    async fn an_edit_waits_for_the_upload_in_progress_and_the_next_one_shares_it() {
        let hub_a = hub("a-proxy", Duration::ZERO).await;
        let remote = FakeRemote::new(Some("m-this"), Ok(Vec::new()));
        let gate = rein_harness::Gate::new();
        *remote.push_gate.lock().expect("gate") = Some(gate.clone());
        let (service, _dir) = service(Some(Arc::clone(&remote)));
        let a = service
            .proxy
            .add_profile(profile_draft("a", &hub_a))
            .await
            .expect("profile a");
        let publication = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.report(true).await }
        });
        while remote.pushes().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // The upload is under way: an edit now waits for it.
        let edit = tokio::spawn({
            let service = Arc::clone(&service);
            let id = a.id.clone();
            async move {
                service
                    .proxy
                    .update_profile(&id, clear_management_key())
                    .await
            }
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!edit.is_finished(), "the edit landed during the upload");
        // What is being uploaded was read under the settings still in place.
        assert_eq!(
            accounts_of(&remote.pushes()[0], a.id.as_str()),
            Some(vec!["a-proxy".to_owned()])
        );
        gate.release();
        let report = publication.await.expect("report");
        assert_eq!(
            accounts_of(&report, a.id.as_str()),
            Some(vec!["a-proxy".to_owned()])
        );
        edit.await.expect("edit").expect("edited");
        // The edit lifts the push gap: the very next publication shares the
        // edited profile, well inside the usual gap.
        *remote.push_gate.lock().expect("gate") = None;
        tokio::time::sleep(Duration::from_millis(100)).await;
        let report = service.report(true).await;
        assert_eq!(accounts_of(&report, a.id.as_str()), Some(Vec::new()));
        let pushed = remote.pushes();
        assert_eq!(pushed.len(), 2, "{pushed:?}");
        assert_eq!(accounts_of(&pushed[1], a.id.as_str()), Some(Vec::new()));
    }

    #[tokio::test]
    async fn a_routing_toggle_during_a_local_read_is_honoured_at_publication() {
        let hub_home = hub("home-proxy", Duration::ZERO).await;
        let harness = codex_cli();
        let limits = harness.account_limits();
        let remote = FakeRemote::new(Some("m-this"), Ok(Vec::new()));
        let (service, _dir) = service_with(harness, Some(Arc::clone(&remote)));
        let home = service
            .proxy
            .add_profile(profile_draft("home", &hub_home))
            .await
            .expect("profile");
        let mut changes = service.subscribe();
        // The local Codex read is held open while Codex is routed through
        // the profile.
        let gate = limits.hold();
        let publication = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.report(true).await }
        });
        while limits.reads() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        service
            .proxy
            .set_harness_override(&home.id, HarnessKind::Codex, true, None)
            .await
            .expect("route");
        gate.release();
        let report = publication.await.expect("report");
        let shape = |report: &AccountLimitsReport| -> Vec<(String, Vec<HarnessKind>)> {
            report
                .sources
                .iter()
                .map(|source| (source.id.clone(), source.harnesses.clone()))
                .collect()
        };
        let expected = vec![(home.id.as_str().to_owned(), vec![HarnessKind::Codex])];
        assert_eq!(shape(&report), expected, "{report:?}");
        assert_eq!(changes.recv().await.expect("frame"), report);
        let pushed = remote.pushes();
        assert!(!pushed.is_empty());
        for snapshot in &pushed {
            assert_eq!(shape(snapshot), expected, "{snapshot:?}");
        }
    }

    /// ADR-143: the gauge suggested prompts consult reads only the accounts
    /// the current routing sends the harness through.
    #[tokio::test]
    async fn the_gauge_follows_the_harness_routing() {
        use crate::threads::AccountLimitGauge;
        let codex = HarnessKind::Codex;
        let hub_spare = hub("spare-proxy", Duration::ZERO).await;
        let (service, _dir) = service_with(codex_cli(), None);
        let spare = service
            .proxy
            .add_profile(profile_draft("spare", &hub_spare))
            .await
            .expect("profile");
        let used = |percent: f64| AccountLimitSource {
            accounts: vec![account(
                codex,
                rein_protocol::LimitWindowKind::Session,
                percent,
            )],
            ..Default::default()
        };
        let cache = |service: &AccountLimitService, plan: Plan, percent: f64| {
            let generation = service.generation(&plan);
            service.lock().cache.insert(
                plan.key(),
                Cached {
                    read: Some(used(percent)),
                    at: Instant::now(),
                    generation,
                },
            );
        };
        // Local Codex is at 95%; a proxy profile that routes nothing holds a
        // Codex account at 10%.
        cache(&service, Plan::Local(vec![codex]), 95.0);
        cache(
            &service,
            Plan::Proxy {
                id: spare.id.clone(),
                harnesses: Vec::new(),
            },
            10.0,
        );
        assert!(
            service.near_limit(codex),
            "an unused proxy's account is not one local Codex runs on"
        );

        // Codex now runs through that profile: its 10% account is the one.
        service
            .proxy
            .set_harness_override(&spare.id, codex, true, None)
            .await
            .expect("route");
        assert!(!service.near_limit(codex));

        // A read from before the profile's last edit says nothing about it.
        cache(
            &service,
            Plan::Proxy {
                id: spare.id.clone(),
                harnesses: vec![codex],
            },
            95.0,
        );
        assert!(service.near_limit(codex));
        service
            .lock()
            .cache
            .get_mut(&format!("proxy:{}", spare.id))
            .expect("cached")
            .generation += 1;
        assert!(!service.near_limit(codex));
    }

    #[tokio::test]
    async fn a_cli_that_hangs_on_version_is_detected_once_however_many_reads_ask() {
        let harness = codex_cli();
        let limits = harness.account_limits();
        let (service, _dir) = service_with(harness, None);
        limits.hold_detect();
        for _ in 0..5 {
            service.lock().cache.clear();
            let report = service.report(false).await;
            let account = &report.sources[0].accounts[0];
            assert_eq!(account.state, AccountLimitState::Error);
        }
        assert_eq!(limits.detects(), 1, "one detection, however many reads");
        assert_eq!(limits.reads(), 0);
        limits.release_detect();
        while service
            .lock()
            .detections
            .get(&HarnessKind::Codex)
            .is_none_or(|detection| detection.done.is_none())
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // The finished detection is reused for the next read.
        service.lock().cache.clear();
        let report = service.report(false).await;
        assert_eq!(report.sources[0].accounts[0].state, AccountLimitState::Ok);
        assert_eq!(limits.detects(), 1);
        assert_eq!(limits.reads(), 1);
    }

    #[tokio::test]
    async fn a_cli_too_slow_to_report_its_version_keeps_its_row() {
        let harness = codex_cli();
        let limits = harness.account_limits();
        let (service, _dir) = service_with(harness, None);
        let expire = |service: &AccountLimitService| {
            let mut state = service.lock();
            state.cache.clear();
            let old = Instant::now().checked_sub(DETECT_TTL * 2).expect("uptime");
            for detection in state.detections.values_mut() {
                if let Some((at, _)) = detection.done.as_mut() {
                    *at = old;
                }
            }
        };
        // Never detected, and too slow: an error row, and nothing cached.
        limits.time_out_detect(true);
        let report = service.report(false).await;
        let account = &report.sources[0].accounts[0];
        assert_eq!(account.state, AccountLimitState::Error);
        assert_eq!(
            account.detail.as_deref(),
            Some("the CLI could not be started")
        );
        assert!(
            service.lock().detections[&HarnessKind::Codex]
                .done
                .is_none(),
            "the miss is not cached"
        );
        // Answers once: read as usual.
        limits.time_out_detect(false);
        service.lock().cache.clear();
        let report = service.report(false).await;
        assert_eq!(report.sources[0].accounts[0].state, AccountLimitState::Ok);
        assert_eq!(limits.reads(), 1);
        // Slow again after its detection expired: the install found stands.
        limits.time_out_detect(true);
        expire(&service);
        let report = service.report(false).await;
        assert_eq!(report.sources[0].accounts[0].state, AccountLimitState::Ok);
        assert_eq!(limits.reads(), 2);
        let detects = limits.detects();
        // And is reused like any detection.
        service.lock().cache.clear();
        service.report(false).await;
        assert_eq!(limits.detects(), detects);
    }

    /// A Codex read with one five-hour window resetting at `resets_at`.
    fn codex_with_window(resets_at: chrono::DateTime<Utc>) -> AccountLimit {
        AccountLimit {
            id: "codex".into(),
            provider: "codex".into(),
            label: Some(address()),
            identity: codex_identity(&address(), None),
            checked_at: Utc::now(),
            windows: vec![rein_protocol::LimitWindow {
                id: "five_hour".into(),
                kind: rein_protocol::LimitWindowKind::Session,
                used_percent: Some(40.0),
                resets_at: Some(resets_at),
                ..rein_protocol::LimitWindow::default()
            }],
            ..AccountLimit::default()
        }
    }

    /// One failed read after a good one keeps the account's bars, marked
    /// stale and retried; a second failure in a row shows the error, and a
    /// good read clears both. It used to blank the bars at the first failure.
    #[tokio::test]
    async fn one_failed_local_read_keeps_the_last_good_bars_marked_stale() {
        let harness = FakeHarness::new().with_kind(HarnessKind::Codex);
        let limits = harness.account_limits();
        let good = codex_with_window(Utc::now() + chrono::Duration::hours(1));
        limits.set(good.clone());
        let (service, _dir) = service_with(harness, None);
        let account = |report: &AccountLimitsReport| report.sources[0].accounts[0].clone();

        let first = account(&service.report(true).await);
        assert_eq!(first.state, AccountLimitState::Ok);
        assert!(!first.stale);

        limits.fail("the CLI stopped answering");
        service.lock().cache.clear();
        assert!(
            service.poll(poller::Poll::Full).await.is_some(),
            "the stand-in is retried"
        );
        let held = account(&service.report(false).await);
        assert_eq!(held.state, AccountLimitState::Ok);
        assert!(held.stale, "labelled stale");
        assert_eq!(held.windows.len(), 1, "the bars stay");
        assert_eq!(held.windows[0].used_percent, Some(40.0));
        assert_eq!(
            held.read_on.map(|on| on.observed_at),
            Some(first.checked_at)
        );
        assert_eq!(
            held.detail.as_deref(),
            Some("the CLI did not report its limits")
        );

        service.lock().cache.clear();
        let failed = account(&service.report(true).await);
        assert_eq!(
            failed.state,
            AccountLimitState::Error,
            "a second failure shows"
        );
        assert!(failed.windows.is_empty());
        assert!(!failed.stale);

        limits.set(good);
        service.lock().cache.clear();
        let back = account(&service.report(true).await);
        assert_eq!(back.state, AccountLimitState::Ok);
        assert!(!back.stale);
        assert_eq!(back.windows.len(), 1);
    }

    /// Codex answers a failed limits read with a successful result carrying
    /// a retryable error row (`codex_exchange`), OpenCode Go with one naming
    /// the connection failure: both keep the last good bars, marked stale,
    /// and name the failure. A coded failure (a rejected key) shows at once.
    #[tokio::test]
    async fn a_retryable_error_row_keeps_the_last_good_bars() {
        let go_identity = rein_harness::account_limits::identity::opencode_go_identity("go-key");
        for (kind, identity, detail) in [
            (
                HarnessKind::Codex,
                codex_identity(&address(), None),
                "Codex could not read the plan's limits",
            ),
            (
                HarnessKind::Opencode,
                Some(go_identity.clone()),
                "could not reach OpenCode Go",
            ),
        ] {
            let harness = FakeHarness::new().with_kind(kind);
            let limits = harness.account_limits();
            let mut good = codex_with_window(Utc::now() + chrono::Duration::hours(1));
            good.id = kind.slug().into();
            good.identity.clone_from(&identity);
            limits.set(good.clone());
            let (service, _dir) = service_with(harness, None);
            let account = |report: &AccountLimitsReport| report.sources[0].accounts[0].clone();
            assert!(!account(&service.report(true).await).stale);

            // The real shape: `Ok` with an error row of the same account.
            limits.set(AccountLimit {
                state: AccountLimitState::Error,
                detail: Some(detail.into()),
                windows: Vec::new(),
                checked_at: Utc::now(),
                ..good.clone()
            });
            service.lock().cache.clear();
            let held = account(&service.report(true).await);
            assert_eq!(held.state, AccountLimitState::Ok, "{kind:?}");
            assert!(held.stale, "{kind:?}");
            assert_eq!(held.windows.len(), 1, "{kind:?}: the bars stay");
            assert_eq!(held.detail.as_deref(), Some(detail));

            // A coded failure needs the person: it shows, and nothing stands in.
            limits.set(AccountLimit {
                state: AccountLimitState::Error,
                detail: Some("OpenCode Go answered HTTP 401".into()),
                detail_code: Some(rein_protocol::AccountLimitDetailCode::KeyRejected),
                windows: Vec::new(),
                ..good.clone()
            });
            service.lock().cache.clear();
            let coded = account(&service.report(true).await);
            assert_eq!(coded.state, AccountLimitState::Error, "{kind:?}");
            assert!(!coded.stale);
            assert!(!service.lock().local_good.contains_key(&kind));
        }
    }

    /// A failed read that names another account (the CLI was signed in to
    /// another one) never shows the old account's bars.
    #[tokio::test]
    async fn a_failed_read_of_another_account_does_not_stand_in() {
        let harness = FakeHarness::new().with_kind(HarnessKind::Codex);
        let limits = harness.account_limits();
        let good = codex_with_window(Utc::now() + chrono::Duration::hours(1));
        limits.set(good.clone());
        let (service, _dir) = service_with(harness, None);
        service.report(true).await;
        limits.set(AccountLimit {
            state: AccountLimitState::Error,
            detail: Some("Codex could not read the plan's limits".into()),
            identity: codex_identity("someone-else@example.test", None),
            label: Some("someone-else@example.test".into()),
            windows: Vec::new(),
            ..good
        });
        service.lock().cache.clear();
        let shown = service.report(true).await.sources[0].accounts[0].clone();
        assert_eq!(shown.state, AccountLimitState::Error);
        assert!(shown.windows.is_empty() && !shown.stale);
        assert!(!service.lock().local_good.contains_key(&HarnessKind::Codex));
    }

    /// A CLI that is no longer installed forgets its last good read: a
    /// failure after it is installed again shows, with no old bars.
    #[tokio::test]
    async fn an_uninstalled_cli_forgets_its_last_good_read() {
        let harness = FakeHarness::new().with_kind(HarnessKind::Codex);
        let limits = harness.account_limits();
        limits.set(codex_with_window(Utc::now() + chrono::Duration::hours(1)));
        let (service, _dir) = service_with(harness, None);
        let expire = |service: &AccountLimitService| {
            let mut state = service.lock();
            state.cache.clear();
            let old = Instant::now().checked_sub(DETECT_TTL * 2).expect("uptime");
            for detection in state.detections.values_mut() {
                if let Some((at, _)) = detection.done.as_mut() {
                    *at = old;
                }
            }
        };
        service.report(true).await;
        assert!(service.lock().local_good.contains_key(&HarnessKind::Codex));

        limits.uninstall(true);
        expire(&service);
        let report = service.report(true).await;
        assert!(
            report
                .sources
                .iter()
                .all(|source| source.accounts.is_empty()),
            "nothing is listed for an uninstalled CLI"
        );
        assert!(!service.lock().local_good.contains_key(&HarnessKind::Codex));

        limits.uninstall(false);
        limits.fail("the CLI stopped answering");
        expire(&service);
        let shown = service.report(true).await.sources[0].accounts[0].clone();
        assert_eq!(shown.state, AccountLimitState::Error);
        assert!(!shown.stale);
    }

    /// A stand-in travels to other computers as an error row with its bars
    /// in `last_good_windows`, through the JSON connect stores: a reader that
    /// knows the field shows the bars marked stale, an older one (or an older
    /// connect that dropped the field) shows the failure, never fresh bars.
    #[test]
    fn a_stand_in_is_shared_stale_and_an_older_reader_sees_the_failure() {
        let mut stand_in = codex_with_window(Utc::now() + chrono::Duration::hours(1));
        stand_in.stale = true;
        stand_in.detail = Some("the CLI did not report its limits".into());
        let fresh = AccountLimit {
            id: "claude_code".into(),
            ..codex_with_window(Utc::now() + chrono::Duration::hours(1))
        };
        let local = AccountLimitsReport {
            sources: vec![AccountLimitSource {
                id: LOCAL_ID.into(),
                accounts: vec![stand_in, fresh],
                checked_at: Utc::now(),
                ..AccountLimitSource::default()
            }],
            ..AccountLimitsReport::default()
        };
        let snapshot = snapshot_of(&local);
        let shared = &snapshot.sources[0].accounts[0];
        assert_eq!(shared.state, AccountLimitState::Error);
        assert!(shared.windows.is_empty());
        assert_eq!(shared.last_good_windows.len(), 1);
        assert!(shared.stale);
        let plain = &snapshot.sources[0].accounts[1];
        assert_eq!(plain.state, AccountLimitState::Ok);
        assert!(!plain.stale && plain.last_good_windows.is_empty());

        let wire = serde_json::to_value(&snapshot).expect("encode");
        let read = |value: serde_json::Value| {
            let report = AccountLimitsReport::from_value_lenient(value)
                .expect("readable")
                .0;
            let remote = AccountLimitsMachineSnapshot {
                machine_id: "m-2".into(),
                machine_name: "orion".into(),
                received_at: Utc::now(),
                stale: false,
                report,
            };
            merge::merge(
                &AccountLimitsReport::default(),
                &merge::ThisMachine::default(),
                &[remote],
                None,
            )
            .sources[0]
                .accounts[0]
                .clone()
        };
        let newer = read(wire.clone());
        assert_eq!(newer.state, AccountLimitState::Ok);
        assert!(newer.stale, "the round trip keeps it stale");
        assert_eq!(newer.windows[0].used_percent, Some(40.0));

        // An older reader has no `last_good_windows`.
        let mut older = wire;
        older["sources"][0]["accounts"][0]
            .as_object_mut()
            .expect("account")
            .remove("last_good_windows");
        let older = read(older);
        assert_eq!(older.state, AccountLimitState::Error);
        assert!(older.windows.is_empty(), "no old bars shown as fresh");
    }

    /// A last good read whose window has reset since no longer describes
    /// the account: the failure shows at once.
    #[tokio::test]
    async fn a_last_good_read_past_its_reset_does_not_stand_in() {
        let harness = FakeHarness::new().with_kind(HarnessKind::Codex);
        let limits = harness.account_limits();
        limits.set(codex_with_window(Utc::now() - chrono::Duration::minutes(1)));
        let (service, _dir) = service_with(harness, None);
        service.report(true).await;
        limits.fail("the CLI stopped answering");
        service.lock().cache.clear();
        let report = service.report(true).await;
        assert_eq!(
            report.sources[0].accounts[0].state,
            AccountLimitState::Error
        );
    }

    #[tokio::test]
    async fn a_failure_only_the_person_can_fix_is_never_retried() {
        let harness = FakeHarness::new().with_kind(HarnessKind::Codex);
        let limits = harness.account_limits();
        limits.set(AccountLimit {
            id: "claude_code".into(),
            provider: "claude".into(),
            state: AccountLimitState::Error,
            detail_code: Some(rein_protocol::AccountLimitDetailCode::CliTooOld),
            ..AccountLimit::default()
        });
        let (service, _dir) = service_with(harness, None);
        assert_eq!(service.poll(poller::Poll::Full).await, None);
        assert!(service.lock().failing.is_empty());
        // Nothing is due, so a retry poll reads nothing.
        assert_eq!(service.poll(poller::Poll::RetryFailed).await, None);
        assert_eq!(limits.reads(), 1, "no second read");
    }

    #[tokio::test]
    async fn a_source_that_keeps_failing_is_retried_less_and_less_often() {
        let harness = FakeHarness::new().with_kind(HarnessKind::Codex);
        let limits = harness.account_limits();
        limits.fail("the CLI stopped answering");
        let (service, _dir) = service_with(harness, None);
        let make_due = |service: &AccountLimitService| {
            let mut state = service.lock();
            state.cache.clear();
            for (_, at) in state.failing.values_mut() {
                *at = Instant::now();
            }
        };
        let first = service.poll(poller::Poll::Full).await.expect("retry");
        assert!(
            first <= poller::RETRY_DELAY && first > poller::RETRY_DELAY - Duration::from_secs(1)
        );
        // Not due yet: a retry poll reads nothing and says how long is left.
        let left = service
            .poll(poller::Poll::RetryFailed)
            .await
            .expect("due later");
        assert!(left > poller::RETRY_DELAY - Duration::from_secs(1));
        assert_eq!(limits.reads(), 1);
        make_due(&service);
        let next = service
            .poll(poller::Poll::RetryFailed)
            .await
            .expect("again");
        assert_eq!(limits.reads(), 2);
        assert!(next > poller::RETRY_DELAY, "backed off: {next:?}");
        make_due(&service);
        let next = service
            .poll(poller::Poll::RetryFailed)
            .await
            .expect("again");
        assert!(next > poller::RETRY_DELAY * 3, "backed off: {next:?}");
        // Reads well again: the source starts over and nothing is retried.
        limits.set(AccountLimit {
            id: "codex".into(),
            provider: "codex".into(),
            ..AccountLimit::default()
        });
        make_due(&service);
        assert_eq!(service.poll(poller::Poll::RetryFailed).await, None);
        assert!(service.lock().failing.is_empty());
    }

    #[tokio::test]
    async fn retrying_one_source_leaves_another_failing_sources_schedule_alone() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let harness = FakeHarness::new().with_kind(HarnessKind::Codex);
        let limits = harness.account_limits();
        limits.fail("the CLI stopped answering");
        let down = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v0/management/auth-files"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&down)
            .await;
        let (service, _dir) = service_with(harness, None);
        let profile = service
            .proxy
            .add_profile(profile_draft("b", &down))
            .await
            .expect("profile");
        let local = Plan::Local(vec![HarnessKind::Codex]).key();
        let hub = format!("proxy:{}", profile.id);
        service.poll(poller::Poll::Full).await.expect("retry");
        let hub_reads = down.received_requests().await.unwrap_or_default().len();
        assert_eq!(limits.reads(), 1);
        // Local is due now; the hub has failed twice and is due in a minute,
        // and its last read is past the cache's age.
        let hub_due = Instant::now() + poller::RETRY_DELAY * 2;
        {
            let mut state = service.lock();
            state.failing.insert(local.clone(), (1, Instant::now()));
            state.failing.insert(hub.clone(), (2, hub_due));
            let old = Instant::now().checked_sub(CACHE_TTL * 2).expect("uptime");
            for cached in state.cache.values_mut() {
                cached.at = old;
            }
        }
        // Local's retry succeeds: the hub's cached error is not a new
        // failure, and the hub is not read before it is due.
        limits.set(AccountLimit {
            id: "codex".into(),
            provider: "codex".into(),
            ..AccountLimit::default()
        });
        let next = service
            .poll(poller::Poll::RetryFailed)
            .await
            .expect("the hub is still failing");
        assert_eq!(limits.reads(), 2, "local was retried");
        assert_eq!(
            down.received_requests().await.unwrap_or_default().len(),
            hub_reads,
            "the hub was not read before it was due"
        );
        {
            let state = service.lock();
            assert!(!state.failing.contains_key(&local), "local starts over");
            assert_eq!(state.failing.get(&hub), Some(&(2, hub_due)));
        }
        assert!(next <= poller::RETRY_DELAY * 2, "{next:?}");
        // When the hub is due, its retry counts as its third failure.
        service
            .lock()
            .failing
            .insert(hub.clone(), (2, Instant::now()));
        service
            .poll(poller::Poll::RetryFailed)
            .await
            .expect("again");
        assert!(down.received_requests().await.unwrap_or_default().len() > hub_reads);
        assert_eq!(
            service.lock().failing.get(&hub).map(|(count, _)| *count),
            Some(3)
        );
        assert_eq!(limits.reads(), 2, "local was not read for the hub's retry");
    }

    #[tokio::test(start_paused = true)]
    async fn a_due_retry_answered_from_a_fresh_read_waits_instead_of_spinning() {
        let harness = FakeHarness::new().with_kind(HarnessKind::Codex);
        let limits = harness.account_limits();
        limits.fail("the CLI stopped answering");
        let (service, _dir) = service_with(harness, None);
        let polls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&polls);
        let weak = Arc::downgrade(&service);
        // The real loop over the real service; a spin is cut short after 50
        // polls so the test ends either way.
        let _client = service.client_connected();
        let _poller = tokio::spawn(poller::run(
            service.interval.subscribe(),
            service.clients.subscribe(),
            Duration::ZERO,
            move |kind| {
                let weak = weak.clone();
                let polls = counted.fetch_add(1, Ordering::SeqCst) + 1;
                async move {
                    match weak.upgrade() {
                        Some(service) if polls <= 50 => service.poll(kind).await,
                        _ => None,
                    }
                }
            },
        ));
        // 0 s: the full read fails; its retry is due at 30 s.
        tokio::time::sleep(Duration::from_secs(25)).await;
        assert_eq!((polls.load(Ordering::SeqCst), limits.reads()), (1, 1));
        // 25 s: a refresh reads the source again and caches the failure;
        // the retry at 30 s finds that read only 5 s old.
        service.report(true).await;
        assert_eq!(limits.reads(), 2);
        tokio::time::sleep(Duration::from_secs(20)).await;
        assert_eq!(
            polls.load(Ordering::SeqCst),
            2,
            "one retry at 30 s, then a wait, not a loop"
        );
        assert_eq!(limits.reads(), 2, "the young read answered it");
        // It comes back a retry delay later and reads.
        tokio::time::sleep(Duration::from_secs(20)).await;
        assert_eq!(polls.load(Ordering::SeqCst), 3);
        assert_eq!(limits.reads(), 3);
    }

    #[tokio::test]
    async fn a_report_names_the_configuration_revision_the_last_edit_announced() {
        let hub_a = hub("a-proxy", Duration::ZERO).await;
        let remote = FakeRemote::new(Some("m-this"), Ok(Vec::new()));
        let (service, _dir) = service(Some(Arc::clone(&remote)));
        let mut events = service.proxy.subscribe();
        let before = service.report(false).await.config_revision;
        assert!(before > 0);
        service
            .proxy
            .add_profile(profile_draft("a", &hub_a))
            .await
            .expect("profile");
        let announced = match events.recv().await.expect("event") {
            ProxyEvent::ProfilesChanged {
                config_revision, ..
            } => config_revision,
            other => panic!("{other:?}"),
        };
        assert!(announced > before, "the revision only grows");
        let report = service.report(true).await;
        assert_eq!(report.config_revision, announced);
        // What connect stores is this machine's sources, without it.
        let pushed = serde_json::to_value(&remote.pushes()[0]).expect("json");
        assert!(pushed.get("config_revision").is_none(), "{pushed}");
    }

    #[test]
    fn concurrent_interval_saves_leave_the_poller_on_the_saved_interval() {
        let dir = tempfile::tempdir().expect("dir");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _entered = runtime.enter();
        let (service, _proxy_dir) = runtime.block_on(async { service(None) });
        // The service under test, with a store on disk.
        let service = Arc::new(AccountLimitService {
            catalog: Arc::clone(&service.catalog),
            hosts: Arc::clone(&service.hosts),
            proxy: Arc::clone(&service.proxy),
            state: Mutex::new(State::default()),
            settings: AccountLimitsSettingsStore::open(dir.path()),
            interval: watch::channel(AccountLimitsInterval::FiveMinutes).0,
            clients: watch::channel(0).0,
            changes: broadcast::channel(CHANGES_CAPACITY).0,
            remote: None,
            remote_read: tokio::sync::Mutex::new(None),
            publishing: tokio::sync::Mutex::new(()),
            saving: Mutex::new(()),
        });
        let choices = [
            AccountLimitsInterval::Off,
            AccountLimitsInterval::OneMinute,
            AccountLimitsInterval::FiveMinutes,
            AccountLimitsInterval::FifteenMinutes,
        ];
        for _ in 0..20 {
            std::thread::scope(|scope| {
                for choice in choices {
                    let service = Arc::clone(&service);
                    scope.spawn(move || {
                        service
                            .set_settings(AccountLimitsSettings {
                                refresh_interval: choice,
                            })
                            .expect("save");
                    });
                }
            });
            let on_disk = AccountLimitsSettingsStore::open(dir.path()).get();
            assert_eq!(service.settings(), on_disk);
            assert_eq!(*service.interval.borrow(), on_disk.refresh_interval);
        }
    }

    #[tokio::test]
    async fn a_cli_that_hangs_on_version_does_not_hold_up_the_report() {
        let harness = FakeHarness::new().with_kind(HarnessKind::Codex);
        let limits = harness.account_limits();
        limits.set(AccountLimit {
            id: "codex".into(),
            provider: "codex".into(),
            ..AccountLimit::default()
        });
        let catalog: Arc<dyn HarnessCatalog> =
            Arc::new(StaticHarnessCatalog::with(Arc::new(harness)));
        let hosts = Arc::new(HostInventory::detect(Arc::clone(&catalog)));
        hosts.set_installed(vec![HarnessKind::Codex]);
        let dir = tempfile::tempdir().expect("dir");
        let proxy = Arc::new(
            ProxyService::open(
                dir.path(),
                Arc::new(rein_proxy::MemorySecretStore::new()),
                rein_proxy::DEFAULT_CAPABILITY_TTL,
            )
            .expect("proxy"),
        );
        let service = AccountLimitService::new(
            catalog,
            hosts,
            proxy,
            AccountLimitsSettingsStore::in_memory(),
            None,
        );
        limits.hold_detect();
        let started = Instant::now();
        let report = service.report(false).await;
        limits.release_detect();
        assert!(started.elapsed() <= DETECT_BUDGET + Duration::from_secs(1));
        let account = &report.sources[0].accounts[0];
        assert_eq!(account.state, AccountLimitState::Error);
        assert_eq!(
            account.detail.as_deref(),
            Some("the CLI could not be started")
        );
        assert_eq!(limits.reads(), 0, "the read never started");
    }

    fn many_accounts(count: usize, detail: usize) -> AccountLimitSource {
        AccountLimitSource {
            id: "home".into(),
            kind: AccountLimitSourceKind::Proxy,
            accounts: (0..count)
                .map(|index| AccountLimit {
                    id: index.to_string(),
                    provider: "codex".into(),
                    detail: Some("x".repeat(detail)),
                    ..AccountLimit::default()
                })
                .collect(),
            ..AccountLimitSource::default()
        }
    }

    #[test]
    fn a_snapshot_is_trimmed_to_connects_caps_and_one_at_them_is_left_alone() {
        use rein_protocol::{ACCOUNT_LIMITS_MAX_ACCOUNTS, ACCOUNT_LIMITS_MAX_SNAPSHOT_BYTES};
        let bytes = |report: &AccountLimitsReport| serde_json::to_vec(report).expect("json").len();

        // Exactly at the account cap: nothing goes.
        let mut at_cap = AccountLimitsReport {
            sources: vec![many_accounts(ACCOUNT_LIMITS_MAX_ACCOUNTS, 0)],
            ..AccountLimitsReport::default()
        };
        assert!(bytes(&at_cap) <= ACCOUNT_LIMITS_MAX_SNAPSHOT_BYTES);
        let before = at_cap.clone();
        assert_eq!(trim_snapshot(&mut at_cap), 0);
        assert_eq!(at_cap, before);

        // One shared hub with 300 credentials: the first 256 are shared.
        let mut hub = AccountLimitsReport {
            sources: vec![many_accounts(300, 0)],
            ..AccountLimitsReport::default()
        };
        assert_eq!(trim_snapshot(&mut hub), 300 - ACCOUNT_LIMITS_MAX_ACCOUNTS);
        let ids: Vec<&str> = hub.sources[0]
            .accounts
            .iter()
            .map(|a| a.id.as_str())
            .collect();
        assert_eq!(ids.len(), ACCOUNT_LIMITS_MAX_ACCOUNTS);
        assert_eq!((ids[0], ids[ids.len() - 1]), ("0", "255"));
        assert!(hub.sources[0].partial, "a cut source says so");

        // Over the byte cap: the largest source loses its last accounts until
        // the whole fits, the same way every time.
        let mut large = AccountLimitsReport {
            sources: vec![many_accounts(200, 500), many_accounts(300, 500)],
            ..AccountLimitsReport::default()
        };
        assert!(bytes(&large) > ACCOUNT_LIMITS_MAX_SNAPSHOT_BYTES);
        let mut again = large.clone();
        let dropped = trim_snapshot(&mut large);
        assert!(dropped > 0);
        assert!(
            bytes(&large) <= ACCOUNT_LIMITS_MAX_SNAPSHOT_BYTES,
            "{}",
            bytes(&large)
        );
        assert_eq!(trim_snapshot(&mut again), dropped);
        assert_eq!(again, large);
        assert_eq!(large.sources[0].accounts[0].id, "0");
        for (source, had) in large.sources.iter().zip([200, 300]) {
            assert_eq!(source.partial, source.accounts.len() < had);
        }
        assert!(large.sources[1].partial, "the largest source lost accounts");
        // Long text is cut to the field limit; no account goes.
        let mut long = AccountLimitsReport {
            sources: vec![many_accounts(1, 2_000)],
            ..AccountLimitsReport::default()
        };
        trim_snapshot(&mut long);
        assert_eq!(
            long.sources[0].accounts[0].detail.as_deref().map(str::len),
            Some(rein_protocol::ACCOUNT_LIMITS_MAX_TEXT)
        );
        assert!(!long.sources[0].partial);
    }

    #[test]
    fn a_newer_snapshot_cut_for_size_never_hides_accounts_a_full_read_listed() {
        use rein_protocol::{ACCOUNT_LIMITS_MAX_ACCOUNTS, AccountLimitsMachineSnapshot};
        const _: () = assert!(200 < ACCOUNT_LIMITS_MAX_ACCOUNTS);
        // One hub of 200 credentials, under the account cap but, with five
        // windows each, over the byte cap.
        let hub_read = |minutes: i64| {
            let at = Utc::now() - chrono::Duration::minutes(minutes);
            let mut source = many_accounts(200, 100);
            source.hub = Some("hub-1".into());
            source.checked_at = at;
            for account in &mut source.accounts {
                account.checked_at = at;
                account.windows = (0..5)
                    .map(|index| rein_protocol::LimitWindow {
                        id: format!("window-{index}"),
                        label: Some("w".repeat(300)),
                        used_percent: Some(10.0),
                        ..rein_protocol::LimitWindow::default()
                    })
                    .collect();
            }
            source
        };
        let local = AccountLimitsReport {
            sources: vec![hub_read(2)],
            ..AccountLimitsReport::default()
        };
        // Orion read the same hub a minute later and shared a cut snapshot.
        let mut theirs = AccountLimitsReport {
            sources: vec![hub_read(1)],
            ..AccountLimitsReport::default()
        };
        assert!(trim_snapshot(&mut theirs) > 0);
        let kept = theirs.sources[0].accounts.len();
        // Cut for size, not at the account cap (200 is under it).
        assert!(kept < 200);
        assert!(theirs.sources[0].partial);
        // Through connect's storage and back.
        let stored = serde_json::to_string(&theirs).expect("json");
        let theirs: AccountLimitsReport = serde_json::from_str(&stored).expect("json");
        let orion = AccountLimitsMachineSnapshot {
            machine_id: "m-orion".into(),
            machine_name: "orion".into(),
            received_at: Utc::now(),
            stale: false,
            report: theirs,
        };
        let this = merge::ThisMachine {
            id: "m-this".into(),
            label: "this".into(),
        };
        let merged = merge::merge(&local, &this, std::slice::from_ref(&orion), None);
        assert_eq!(merged.sources.len(), 1);
        assert_eq!(
            merged.sources[0].accounts.len(),
            200,
            "every credential this machine read is still listed"
        );
        // Without the mark, the cut listing would have read as removals.
        let mut unmarked = orion;
        unmarked.report.sources[0].partial = false;
        let merged = merge::merge(&local, &this, &[unmarked], None);
        assert_eq!(merged.sources[0].accounts.len(), kept);
    }

    #[tokio::test]
    async fn a_refused_push_is_reported_once_connect_can_be_read() {
        let remote = FakeRemote::new(Some("m-this"), Ok(Vec::new()));
        *remote.push_error.lock().expect("push") = Some(RemoteError::Failed("HTTP 413".into()));
        let (service, _dir) = service(Some(Arc::clone(&remote)));
        let report = service.report(true).await;
        assert_eq!(report.remote_state, Some(AccountLimitsRemoteState::Ok));
        assert!(report.share_failed);
        *remote.push_error.lock().expect("push") = None;
        service.lock().pushed_at = None;
        assert!(!service.report(true).await.share_failed);
    }

    #[test]
    fn only_a_retryable_failure_is_retried() {
        let mut source = AccountLimitSource {
            accounts: vec![AccountLimit {
                state: AccountLimitState::Error,
                ..AccountLimit::default()
            }],
            ..AccountLimitSource::default()
        };
        assert!(read_failed(&source));
        source.accounts[0].detail_code = Some(rein_protocol::AccountLimitDetailCode::SignInExpired);
        assert!(!read_failed(&source), "an expired sign-in needs the person");
        for code in [
            rein_protocol::AccountLimitDetailCode::CliTooOld,
            rein_protocol::AccountLimitDetailCode::KeyRejected,
            rein_protocol::AccountLimitDetailCode::TooManyAccounts,
        ] {
            source.accounts[0].detail_code = Some(code);
            assert!(!read_failed(&source), "{code:?} needs the person");
        }
        source.accounts.clear();
        source.state = AccountLimitSourceState::Unreachable;
        assert!(read_failed(&source));
        source.state = AccountLimitSourceState::ManagementKeyRejected;
        assert!(!read_failed(&source));
    }
}
