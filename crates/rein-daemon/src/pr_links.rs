//! Thread ↔ pull request links and the PR watch.
//!
//! A link is durable metadata owned by the thread journal: the forge account,
//! repository and PR number. The state shown beside a link always comes from a
//! fresh forge read; a failed read is reported as such, never cached as if it
//! were true. The one thing kept is how a PR ended (merged or closed), which
//! the auto-settle sweep reads instead of the forge ([`PrLinkOutcome`],
//! ADR-056); an open PR is never cached.
//!
//! A watch is daemon memory. While the thread is active, the daemon polls the
//! PR every two minutes — one poll shared by every thread watching the same
//! PR — and appends a plain-language message that starts a turn when
//! something the reviewer would care about changed.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use rein_forge::{ForgeError, PrWatchSignals};
use rein_protocol::{
    ForgeAccount, ForgeCheck, ForgeChecks, ForgeChecksState, ForgeCommentPage, ForgeMergeable,
    ForgePrState, ForgePrSummary, ForgePullRequest, ForgeRepoRef, ForgeReviewState, PrLinkedThread,
    ProtoError, ProtoErrorCode, RuntimeMode, SettledOverride, ThreadId, ThreadPullRequest,
    ThreadPullRequestBrief,
};
use serde::{Deserialize, Serialize};
use tokio::task::JoinHandle;

use crate::forge::ForgeServiceError;
use crate::journal::{Journal, JournalError};
use crate::mcp_server::OAuthStore;
use crate::threads::ThreadManager;

mod remarks;
mod watch_memory;

use watch_memory::WatchMemory;

/// A row's view of one link (ADR-112): its number and repository, and the
/// state `read` gave when there is one.
fn pull_request_brief(
    record: &PrLinkRecord,
    read: Option<&ForgePrSummary>,
    checks: Option<ForgeChecksState>,
) -> ThreadPullRequestBrief {
    ThreadPullRequestBrief {
        number: record.number,
        repo: record.repo.full_name(),
        state: read.map(|summary| summary.state),
        checks: read.map(|summary| checks.unwrap_or(summary.checks)),
        web_url: read.map(|summary| summary.web_url.clone()),
    }
}

/// How often a watched PR is polled.
pub const WATCH_POLL_SECS: u64 = 120;
/// Consecutive wakes that brought only comments before a watch ends.
const MAX_COMMENT_ONLY_WAKES: u32 = 10;
/// Consecutive failed reads before a watch ends.
const MAX_FAILED_READS: u32 = 8;
/// How often one watch read starts over because a push landed inside it.
const MAX_HEAD_READS: u32 = 3;
/// Consecutive wakes the daemon could not deliver before a watch ends.
const MAX_FAILED_WAKES: u32 = 8;
/// Shortest pause applied when a forge reports a rate limit without a reset.
const DEFAULT_RATE_LIMIT_PAUSE_SECS: u64 = 120;
/// How often the auto-settle sweep reads a linked PR that has not ended.
///
/// Shared by every thread that links the PR, and only for threads that are
/// otherwise ready to settle, so a quiet sidebar costs a handful of reads an
/// hour at most.
pub const PR_STATE_CHECK_INTERVAL: chrono::TimeDelta = chrono::TimeDelta::minutes(10);
/// The longest the sweep waits after repeated failed reads of one PR.
const PR_STATE_MAX_BACKOFF: chrono::TimeDelta = chrono::TimeDelta::hours(6);

/// One durable thread → pull request link.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrLinkRecord {
    /// Thread that holds the link.
    pub thread_id: ThreadId,
    /// Account the daemon reads the PR with.
    pub account_id: String,
    /// Repository.
    pub repo: ForgeRepoRef,
    /// PR/MR number.
    pub number: u32,
    /// When the link was created.
    pub linked_at: DateTime<Utc>,
    /// How the PR ended, once a read found it merged or closed.
    ///
    /// The one exception to "a PR's state is never cached" (ADR-056): the
    /// auto-settle sweep needs the outcome and its time without reading every
    /// linked PR each minute. An open PR is never cached as open, and a
    /// closed one is read again before it settles anything, so a reopen is
    /// noticed.
    #[serde(default)]
    pub outcome: Option<PrLinkOutcome>,
}

/// How a linked PR ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrLinkEnd {
    /// The PR merged. Final: a merged PR never reopens.
    Merged,
    /// The PR was closed without merging (declined, abandoned). It can be
    /// reopened.
    Closed,
}

/// The cached outcome of a linked PR (the `state`, `merged_at`, `closed_at`
/// and `checked_at` columns of `daemon_pr_links`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrLinkOutcome {
    /// Merged or closed.
    pub state: PrLinkEnd,
    /// When it merged, as the forge reported it.
    pub merged_at: Option<DateTime<Utc>>,
    /// When it closed, as the forge reported it.
    pub closed_at: Option<DateTime<Utc>>,
    /// When the daemon read this outcome.
    pub checked_at: DateTime<Utc>,
}

impl PrLinkOutcome {
    /// The outcome a fresh read shows, or `None` while the PR is open or a
    /// draft.
    ///
    /// An end time is never later than the read that saw it: a forge with no
    /// merge or close time reports its last update instead, and that moves
    /// with every later comment or branch deletion (docs/forges.md).
    pub fn from_summary(summary: &ForgePrSummary, checked_at: DateTime<Utc>) -> Option<Self> {
        let state = match summary.state {
            ForgePrState::Merged => PrLinkEnd::Merged,
            ForgePrState::Closed => PrLinkEnd::Closed,
            ForgePrState::Open | ForgePrState::Draft => return None,
        };
        Some(Self {
            state,
            merged_at: summary.merged_at.map(|at| at.min(checked_at)),
            closed_at: summary.closed_at.map(|at| at.min(checked_at)),
            checked_at,
        })
    }

    /// This fresh read, keeping the earlier end times of a cached outcome
    /// with the same state.
    ///
    /// The end time of a PR that stayed merged or closed never moves later,
    /// so a fallback time that a comment after the merge pushed past the
    /// person's last message cannot settle their thread. A reopen in between
    /// cleared the cache, so a second close gets its own time.
    pub fn keeping_earlier_end(self, cached: Option<&Self>) -> Self {
        let Some(cached) = cached.filter(|cached| cached.state == self.state) else {
            return self;
        };
        let earlier =
            |cached: Option<DateTime<Utc>>, fresh: Option<DateTime<Utc>>| match (cached, fresh) {
                (Some(cached), Some(fresh)) => Some(cached.min(fresh)),
                (cached, fresh) => cached.or(fresh),
            };
        Self {
            merged_at: earlier(cached.merged_at, self.merged_at),
            closed_at: earlier(cached.closed_at, self.closed_at),
            ..self
        }
    }

    /// When the PR ended: the merge time for a merged PR, the close time for
    /// a closed one (T3 Code's `linkTerminalAtMs`).
    pub fn ended_at(&self) -> Option<DateTime<Utc>> {
        match self.state {
            PrLinkEnd::Merged => self.merged_at,
            PrLinkEnd::Closed => self.closed_at,
        }
    }
}

/// A failure while linking or reading a linked PR.
#[derive(Debug, thiserror::Error)]
pub enum PrLinkError {
    /// The thread does not exist on this daemon.
    #[error("thread {0} was not found")]
    ThreadNotFound(String),
    /// No link matches the request.
    #[error("{0}")]
    NotLinked(String),
    /// The forge failed.
    #[error("{0}")]
    Forge(String),
    /// The journal failed.
    #[error("{0}")]
    Journal(String),
    /// The thread is Settled, and a settled thread watches nothing.
    #[error("{0}")]
    Settled(String),
}

impl PrLinkError {
    /// Maps the failure onto the protocol error class and a user hint.
    pub fn into_proto(self) -> ProtoError {
        match self {
            Self::ThreadNotFound(message) => ProtoError::new(
                ProtoErrorCode::NotFound,
                message,
                "Refresh the thread list and try again",
            ),
            Self::NotLinked(message) => ProtoError::new(
                ProtoErrorCode::InvalidRequest,
                message,
                "Link the pull request before watching it",
            ),
            Self::Forge(message) => ProtoError::new(
                ProtoErrorCode::Internal,
                message,
                "Check the forge account and try again",
            ),
            Self::Journal(message) => ProtoError::new(
                ProtoErrorCode::Internal,
                message,
                "Check the daemon log for journal details",
            ),
            Self::Settled(message) => ProtoError::new(
                ProtoErrorCode::Conflict,
                message,
                "Bring the thread back to Active, then watch the pull request",
            ),
        }
    }
}

impl From<JournalError> for PrLinkError {
    fn from(error: JournalError) -> Self {
        Self::Journal(error.to_string())
    }
}

/// A forge read the watch needs.
#[derive(Debug, Clone)]
pub enum PrSourceError {
    /// The account's quota is exhausted; the watch pauses and resumes later.
    RateLimited {
        /// Seconds the forge asked the caller to wait, when it said.
        retry_after: Option<u64>,
    },
    /// Any other read failure.
    Other(String),
}

impl PrSourceError {
    fn message(&self) -> String {
        match self {
            Self::RateLimited { .. } => "the forge rate limit paused the watch".into(),
            Self::Other(message) => message.clone(),
        }
    }
}

impl From<ForgeServiceError> for PrSourceError {
    fn from(error: ForgeServiceError) -> Self {
        match error {
            ForgeServiceError::Forge(ForgeError::RateLimited {
                retry_after_secs,
                retry_at,
                ..
            }) => Self::RateLimited {
                // A primary limit names its reset as a time, not a wait.
                retry_after: retry_after_secs.or_else(|| {
                    retry_at.map(|at| {
                        u64::try_from((at - chrono::Utc::now()).num_seconds().max(1)).unwrap_or(1)
                    })
                }),
            },
            other => Self::Other(other.to_string()),
        }
    }
}

/// The forge reads the service performs.
///
/// A trait rather than a concrete [`crate::forge::ForgeService`] so the watch
/// state machine is tested against a scripted forge without a socket.
#[async_trait]
pub trait PrSource: Send + Sync {
    /// Picks the account for a repository and returns its id.
    async fn resolve_account(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
    ) -> Result<String, PrSourceError>;

    /// The authenticated login for an account, used to ignore the person's own
    /// comments and reviews.
    fn account_login(&self, account_id: &str) -> Option<String>;

    /// Reads one PR's detail.
    ///
    /// This is the watch's only change probe: on a forge whose HTTP client
    /// revalidates with `If-None-Match`, an unchanged PR comes back as a `304`
    /// served from the account client's cache without spending a second
    /// request. The snapshot is built from the body that came back — never
    /// from this watch's previous snapshot — so another reader refreshing the
    /// shared cache cannot hide a merge or a close from the watch.
    async fn get_pr(
        &self,
        account_id: &str,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<ForgePullRequest, PrSourceError>;

    /// Reads comments, review threads and reviews.
    async fn list_comments(
        &self,
        account_id: &str,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<ForgeCommentPage, PrSourceError>;

    /// Reads the head commit's checks.
    async fn list_checks(
        &self,
        account_id: &str,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<ForgeChecks, PrSourceError>;

    /// Reads held approvals, whether the branch is behind, and removal from a
    /// merge queue. A source that cannot tell keeps the default, which knows
    /// nothing.
    async fn watch_signals(
        &self,
        _account_id: &str,
        _repo: &ForgeRepoRef,
        _number: u32,
    ) -> Result<PrWatchSignals, PrSourceError> {
        Ok(PrWatchSignals::default())
    }
}

/// One watcher as the journal keeps it across restarts.
///
/// The watch outlives both the turn and the daemon, so its exact grant travels
/// with it. A restart restores the watcher from this row instead of dropping it
/// or recreating it without the grant (which would widen it to the thread's
/// mode).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredPrWatch {
    /// Thread the wake runs in.
    pub thread_id: ThreadId,
    /// Forge account the read uses.
    pub account_id: String,
    /// Repository the PR belongs to.
    pub repo: ForgeRepoRef,
    /// Pull request number.
    pub number: u32,
    /// The outside grant the watch was created under, when one was.
    pub grant: Option<WatchGrant>,
    /// When the watch started (or last restarted).
    pub watched_at: chrono::DateTime<chrono::Utc>,
}

/// The outside grant that asked for a watched PR's turn.
///
/// A watch outlives the turn that created it, so it keeps both halves of the
/// grant's authority: which grant it is (checked again at wake time) and the
/// most autonomy that turn was allowed. Nothing secret is stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchGrant {
    /// The grant's client id.
    pub client_id: String,
    /// The exact token family the watch was created under.
    ///
    /// Revoking this family stops the watch even when the same client has
    /// another live sign-in: the work was asked for by this family, not by the
    /// client's newest one.
    pub family: String,
    /// The ceiling the creating turn ran under, when it had one.
    pub ceiling: Option<RuntimeMode>,
}

impl WatchGrant {
    /// The thread manager's form of the same grant.
    fn work_grant(&self) -> rein_protocol::WorkGrant {
        rein_protocol::WorkGrant {
            client_id: self.client_id.clone(),
            family: self.family.clone(),
            ceiling: self.ceiling,
        }
    }
}

/// Why a wake did not start a turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WakeError {
    /// The grant that asked for the watch is gone. The watch can never deliver
    /// anything, so it is dropped instead of retried.
    Revoked(String),
    /// A transient failure; the next poll retries this wake.
    Retry(String),
}

/// What the watch needs from the thread manager.
#[async_trait]
pub trait PrWakeSink: Send + Sync {
    /// The thread's title, or `None` when it does not exist.
    async fn thread_title(&self, thread_id: &ThreadId) -> Option<String>;

    /// Whether the thread is still active: present and not settled (archived).
    async fn is_active(&self, thread_id: &ThreadId) -> bool;

    /// Holds the thread so a watch change is ordered with settling.
    ///
    /// The thread manager's sink holds the thread's record lock: settling
    /// stores `settled` and ends the thread's watches under that same lock,
    /// so a watch registered while the hold says "not settled" survives every
    /// settle already under way. A sink with no settlement (a test double)
    /// keeps the default, [`ThreadHold::Unordered`].
    async fn hold_thread(&self, _thread_id: &ThreadId) -> ThreadHold {
        ThreadHold::Unordered
    }

    /// Starts a turn in the thread like a queued prompt.
    ///
    /// `grant` is the outside grant the watch was created under. The sink
    /// re-checks it at wake time and starts the turn at no more than its
    /// ceiling.
    async fn wake(
        &self,
        thread_id: &ThreadId,
        message: String,
        grant: Option<WatchGrant>,
    ) -> Result<(), WakeError>;

    /// The thread's newest linked PR and what the latest read said about it,
    /// or `None` when it links none (ADR-112). A brief without a state keeps
    /// the state an earlier read of the same PR gave. A sink without rows (a
    /// test double) ignores it.
    async fn pull_request_state(
        &self,
        _thread_id: &ThreadId,
        _brief: Option<ThreadPullRequestBrief>,
    ) {
    }
}

/// A thread held by [`PrWakeSink::hold_thread`] while its watches change.
pub enum ThreadHold {
    /// The sink does not order watches with settling.
    Unordered,
    /// The thread does not exist.
    Missing,
    /// The thread's record lock, held until this drops.
    Held(crate::threads::ThreadRecordHold),
}

impl ThreadHold {
    /// Whether the held thread is Settled.
    fn is_settled(&self) -> bool {
        matches!(self, Self::Held(hold) if hold.is_settled())
    }
}

/// The daemon's thread manager as a wake sink.
pub struct ThreadWakeSink {
    manager: Arc<ThreadManager>,
    grants: Arc<OAuthStore>,
}

impl ThreadWakeSink {
    /// Builds the sink for one manager and the grant store it checks.
    pub fn new(manager: Arc<ThreadManager>, grants: Arc<OAuthStore>) -> Self {
        Self { manager, grants }
    }
}

#[async_trait]
impl PrWakeSink for ThreadWakeSink {
    async fn thread_title(&self, thread_id: &ThreadId) -> Option<String> {
        self.manager
            .thread_summary(thread_id)
            .await
            .map(|summary| summary.title)
    }

    async fn is_active(&self, thread_id: &ThreadId) -> bool {
        self.manager
            .thread_summary(thread_id)
            .await
            .is_some_and(|summary| {
                summary.lifecycle.settled_override != Some(SettledOverride::Settled)
            })
    }

    async fn pull_request_state(
        &self,
        thread_id: &ThreadId,
        brief: Option<ThreadPullRequestBrief>,
    ) {
        self.manager.set_thread_pull_request(thread_id, brief).await;
    }

    async fn hold_thread(&self, thread_id: &ThreadId) -> ThreadHold {
        match self.manager.hold_thread_record(thread_id).await {
            Some(hold) => ThreadHold::Held(hold),
            None => ThreadHold::Missing,
        }
    }

    async fn wake(
        &self,
        thread_id: &ThreadId,
        message: String,
        grant: Option<WatchGrant>,
    ) -> Result<(), WakeError> {
        let mut grant_for_turn = None;
        if let Some(grant) = grant {
            // Checked at the moment the work would start: a grant revoked after
            // the watch was made must not start a turn. Any live token in the
            // exact family keeps it alive, so an access token's hour running out
            // does not end a watch the refresh token can still renew.
            if !self.grants.grant_is_live(&grant.family) {
                return Err(WakeError::Revoked(
                    "the grant that started watching this pull request was revoked".into(),
                ));
            }
            // The wake turn carries the same triple, so a watch it creates or
            // a message it sends inherits the grant instead of dropping it.
            grant_for_turn = Some(grant.work_grant());
        }
        self.manager
            .send_wake(
                thread_id,
                crate::threads::workflow_turns::WakeKind::PullRequest,
                message,
                grant_for_turn.as_ref().and_then(|grant| grant.ceiling),
                grant_for_turn,
            )
            .await
            .map(|_| ())
            .map_err(|error| WakeError::Retry(error.to_string()))
    }
}

/// A test-only stop between a watch snapshot and its journal write.
#[cfg(test)]
pub(crate) struct PersistPause {
    used: std::sync::atomic::AtomicBool,
    arrived: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

#[cfg(test)]
impl PersistPause {
    /// Waits until a persist has snapshotted and reached the pause.
    pub(crate) async fn arrived(&self) {
        self.arrived.notified().await;
    }

    /// Lets the paused persist write its snapshot.
    pub(crate) fn release(&self) {
        self.release.notify_one();
    }

    async fn hold(&self) {
        if self.used.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        self.arrived.notify_waiters();
        self.release.notified().await;
    }
}

/// The service behind the link and watch requests.
pub struct PrLinkService {
    journal: Arc<dyn Journal>,
    source: Arc<dyn PrSource>,
    sink: Arc<dyn PrWakeSink>,
    watches: Mutex<WatchRegistry>,
    poller: Mutex<Option<JoinHandle<()>>>,
    /// Orders watch snapshots' journal writes.
    ///
    /// Two persists that both snapshot under the `watches` lock would
    /// otherwise race their writes, and the older snapshot could win: a
    /// restart would then bring back a watch that had already been removed.
    /// Holding this across the snapshot and its write makes the file follow the
    /// order in which the state was read.
    persist: tokio::sync::Mutex<()>,
    /// A settle ended watches in memory that are not saved yet; the settle
    /// hook that follows saves them.
    settle_unsaved: std::sync::atomic::AtomicBool,
    /// When the auto-settle sweep may next read each linked PR, and what the
    /// last read found. Daemon memory: a restart reads again.
    state_checks: Mutex<HashMap<PrKey, PrStateCheck>>,
    /// Forge accounts whose rate limit the auto-settle sweep hit, and when
    /// it may read with them again. Daemon memory, like `state_checks`.
    rate_limited_accounts: Mutex<HashMap<String, DateTime<Utc>>>,
    /// An interleaving point between a snapshot and its journal write.
    ///
    /// Test-only: production never installs one, so this costs one option
    /// check per persist.
    #[cfg(test)]
    persist_pause: Mutex<Option<Arc<PersistPause>>>,
}

impl PrLinkService {
    /// Builds the service. Call [`Self::start`] to begin polling.
    pub fn new(
        journal: Arc<dyn Journal>,
        source: Arc<dyn PrSource>,
        sink: Arc<dyn PrWakeSink>,
    ) -> Arc<Self> {
        Arc::new(Self {
            journal,
            source,
            sink,
            watches: Mutex::new(WatchRegistry::default()),
            poller: Mutex::new(None),
            persist: tokio::sync::Mutex::new(()),
            settle_unsaved: std::sync::atomic::AtomicBool::new(false),
            state_checks: Mutex::new(HashMap::new()),
            rate_limited_accounts: Mutex::new(HashMap::new()),
            #[cfg(test)]
            persist_pause: Mutex::new(None),
        })
    }

    /// Starts the two-minute poll loop.
    pub fn start(self: &Arc<Self>) {
        let service = Arc::clone(self);
        let handle = tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(WATCH_POLL_SECS));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            // The first tick fires immediately; poll right away so a watch
            // registered just before startup is not idle for two minutes.
            loop {
                interval.tick().await;
                service.poll_once().await;
            }
        });
        if let Ok(mut poller) = self.poller.lock() {
            *poller = Some(handle);
        }
    }

    /// Stops the poll loop. Watches in memory go with it.
    pub fn shutdown(&self) {
        if let Ok(mut poller) = self.poller.lock()
            && let Some(handle) = poller.take()
        {
            handle.abort();
        }
    }

    fn lock_watches(&self) -> std::sync::MutexGuard<'_, WatchRegistry> {
        self.watches
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Arms a stop on the next watch snapshot, before its journal write.
    ///
    /// Used only by the test that proves an older snapshot cannot overtake a
    /// newer one.
    #[cfg(test)]
    pub(crate) fn pause_next_persist(&self) -> Arc<PersistPause> {
        let pause = Arc::new(PersistPause {
            used: std::sync::atomic::AtomicBool::new(false),
            arrived: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        });
        *self
            .persist_pause
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::clone(&pause));
        pause
    }

    /// Reloads every watch the journal holds.
    ///
    /// A watch outlives the daemon, and so does its grant: a restart neither
    /// drops the watch nor restores it with a wider ceiling. Baselines are not
    /// stored, so the first read after a restart becomes the new baseline
    /// instead of replaying changes that happened while rein was closed.
    pub async fn restore_watches(&self) {
        let rows = match self.journal.pr_watches().await {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(%error, "could not read persisted PR watches");
                return;
            }
        };
        let mut active = Vec::new();
        for row in rows {
            if self.sink.is_active(&row.thread_id).await {
                active.push(row);
            }
        }
        {
            let mut watches = self.lock_watches();
            for row in active {
                let key = PrKey {
                    account_id: row.account_id,
                    repo: row.repo,
                    number: row.number,
                };
                let generation = watches.allocate_generation();
                watches.prs.entry(key).or_default().watchers.insert(
                    row.thread_id.as_str().to_owned(),
                    ThreadWatch {
                        generation,
                        grant: row.grant,
                        ..ThreadWatch::default()
                    },
                );
            }
        }
        // Keep the file in step with what was actually restored (an inactive
        // thread's row is dropped here rather than polled forever).
        self.persist_watches().await;
    }

    /// Writes the current watches, with their grants, to the journal.
    ///
    /// One snapshot replaces the previous one, so a watch that ended by any
    /// path (unwatch, terminal PR, revoked grant, repeated failures) cannot be
    /// left behind for a restart to resurrect.
    async fn persist_watches(&self) {
        // The whole snapshot-and-write is one ordered step. Without this, a
        // persist that snapshotted before an unwatch could write after the
        // unwatch's own persist and bring the removed watch back on restart.
        let _order = self.persist.lock().await;
        let now = Utc::now();
        let rows: Vec<StoredPrWatch> = {
            let watches = self.lock_watches();
            watches
                .prs
                .iter()
                .flat_map(|(key, watched)| {
                    watched
                        .watchers
                        .iter()
                        .map(move |(thread, watch)| StoredPrWatch {
                            thread_id: ThreadId::new(thread.clone()),
                            account_id: key.account_id.clone(),
                            repo: key.repo.clone(),
                            number: key.number,
                            grant: watch.grant.clone(),
                            watched_at: now,
                        })
                })
                .collect()
        };
        #[cfg(test)]
        {
            let pause = self
                .persist_pause
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            if let Some(pause) = pause {
                pause.hold().await;
            }
        }
        if let Err(error) = self.journal.replace_pr_watches(&rows).await {
            tracing::warn!(%error, "could not save the PR watches");
        }
    }

    /// Links a PR after reading it once, so the caller gets its current state.
    pub async fn link(
        &self,
        thread_id: &ThreadId,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<ThreadPullRequest, PrLinkError> {
        if self.sink.thread_title(thread_id).await.is_none() {
            return Err(PrLinkError::ThreadNotFound(thread_id.as_str().to_owned()));
        }
        let account_id = self
            .source
            .resolve_account(account_id, repo)
            .await
            .map_err(source_error)?;
        let pr = self
            .source
            .get_pr(&account_id, repo, number)
            .await
            .map_err(source_error)?;
        let now = Utc::now();
        let mut record = PrLinkRecord {
            thread_id: thread_id.clone(),
            account_id,
            repo: repo.clone(),
            number,
            linked_at: now,
            outcome: None,
        };
        let cached = self
            .journal
            .pr_links_for_thread(thread_id)
            .await?
            .into_iter()
            .find(|row| row.repo == *repo && row.number == number)
            .and_then(|row| row.outcome);
        self.journal.upsert_pr_link(&record).await?;
        // The read just made is the truth about how the PR ended: a PR linked
        // after it merged is recorded as such (and so never settles the
        // thread), and a re-link of a reopened PR clears an old close.
        record.outcome = PrLinkOutcome::from_summary(&pr.summary, now)
            .map(|fresh| fresh.keeping_earlier_end(cached.as_ref()));
        self.journal
            .set_pr_link_outcome(thread_id, repo, number, record.outcome.as_ref())
            .await?;
        self.publish_thread(thread_id, Some(&pr.summary), None)
            .await;
        Ok(self.thread_pull(record, Some(pr.summary), None))
    }

    /// Records a link the caller already read (the PR it just opened).
    pub async fn link_known(
        &self,
        thread_id: &ThreadId,
        account_id: &str,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<(), PrLinkError> {
        let record = PrLinkRecord {
            thread_id: thread_id.clone(),
            account_id: account_id.to_owned(),
            repo: repo.clone(),
            number,
            linked_at: Utc::now(),
            outcome: None,
        };
        self.journal.upsert_pr_link(&record).await?;
        self.publish_thread(thread_id, None, None).await;
        Ok(())
    }

    /// Links the PR a thread just opened with the account that opened it.
    ///
    /// The create path already has the PR from the forge, so this costs no
    /// read; it is one call so the handler cannot forget the link.
    pub async fn link_opened(
        &self,
        thread_id: &ThreadId,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<(), PrLinkError> {
        let account_id = self
            .source
            .resolve_account(None, repo)
            .await
            .map_err(source_error)?;
        self.link_known(thread_id, &account_id, repo, number).await
    }

    /// Removes one link and ends any watch on it.
    pub async fn unlink(
        &self,
        thread_id: &ThreadId,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<(), PrLinkError> {
        self.journal.remove_pr_link(thread_id, repo, number).await?;
        self.unwatch_unpersisted(thread_id, repo, number);
        self.persist_watches().await;
        self.forget_state_checks(repo, number).await;
        self.publish_thread(thread_id, None, None).await;
        Ok(())
    }

    /// Publishes a thread's newest link to its row (ADR-112), with `read`'s
    /// state when that read is of the newest link. `checks` overrides the
    /// list endpoint's aggregate when a full checks read was made.
    async fn publish_thread(
        &self,
        thread_id: &ThreadId,
        read: Option<&ForgePrSummary>,
        checks: Option<ForgeChecksState>,
    ) {
        let Ok(records) = self.journal.pr_links_for_thread(thread_id).await else {
            return;
        };
        let brief = records
            .iter()
            .max_by_key(|record| record.linked_at)
            .map(|record| {
                let read = read.filter(|summary| {
                    summary.repo == record.repo && summary.number == record.number
                });
                pull_request_brief(record, read, checks)
            });
        self.sink.pull_request_state(thread_id, brief).await;
    }

    /// Publishes one read of a PR to every thread that links it.
    async fn publish_read(&self, summary: &ForgePrSummary, checks: Option<ForgeChecksState>) {
        let Ok(rows) = self
            .journal
            .pr_links_for_pr(&summary.repo, summary.number)
            .await
        else {
            return;
        };
        let threads: HashSet<ThreadId> = rows.into_iter().map(|row| row.thread_id).collect();
        for thread_id in threads {
            self.publish_thread(&thread_id, Some(summary), checks).await;
        }
    }

    /// Drops the auto-settle read schedule of a PR no stored link uses any
    /// more (under any account), so the schedule never outgrows the links.
    async fn forget_state_checks(&self, repo: &ForgeRepoRef, number: u32) {
        let accounts: HashSet<String> = match self.journal.pr_links_for_pr(repo, number).await {
            Ok(rows) => rows.into_iter().map(|row| row.account_id).collect(),
            // Kept for now; the age limit in `refresh_pull_requests` drops it.
            Err(_) => return,
        };
        self.state_checks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|key, _| {
                key.repo != *repo || key.number != number || accounts.contains(&key.account_id)
            });
    }

    /// The links a thread holds, without reading the forge.
    ///
    /// The agent tools use this to resolve a repository for unlink/unwatch and
    /// to answer "what is linked" without a forge round trip per link.
    pub async fn records(&self, thread_id: &ThreadId) -> Result<Vec<PrLinkRecord>, PrLinkError> {
        self.journal
            .pr_links_for_thread(thread_id)
            .await
            .map_err(PrLinkError::from)
    }

    /// Lists a thread's links with the latest state from the forge.
    pub async fn list(&self, thread_id: &ThreadId) -> Result<Vec<ThreadPullRequest>, PrLinkError> {
        if self.sink.thread_title(thread_id).await.is_none() {
            return Err(PrLinkError::ThreadNotFound(thread_id.as_str().to_owned()));
        }
        let records = self.journal.pr_links_for_thread(thread_id).await?;
        let mut pulls = Vec::with_capacity(records.len());
        for record in records {
            let (summary, error) = match self
                .source
                .get_pr(&record.account_id, &record.repo, record.number)
                .await
            {
                Ok(pr) => {
                    // A fresh read is the truth: keep the cached outcome in
                    // step when it changed (a merge, a close, a reopen), and
                    // when it confirms a cached close, so the sweep does not
                    // spend another read confirming it. The close time stays
                    // the earlier one ([`PrLinkOutcome::keeping_earlier_end`]).
                    let outcome = PrLinkOutcome::from_summary(&pr.summary, Utc::now());
                    let changed = outcome.map(|outcome| outcome.state)
                        != record.outcome.map(|outcome| outcome.state);
                    let reconfirmed_close = matches!(
                        (outcome, record.outcome),
                        (Some(fresh), Some(cached))
                            if fresh.state == PrLinkEnd::Closed
                                && cached.state == PrLinkEnd::Closed
                                && fresh.checked_at > cached.checked_at
                    );
                    if changed || reconfirmed_close {
                        self.store_outcome(&record.repo, record.number, outcome.as_ref())
                            .await;
                    }
                    (Some(pr.summary), None)
                }
                Err(error) => (None, Some(error.message())),
            };
            pulls.push(self.thread_pull(record, summary, error));
        }
        for pull in &pulls {
            if let Some(summary) = &pull.summary {
                self.publish_read(summary, None).await;
            }
        }
        Ok(pulls)
    }

    /// Records how a PR ended (or that it is open again) on every thread
    /// that links it, so one read serves them all. A row that already had
    /// the same end keeps its earlier end time
    /// ([`PrLinkOutcome::keeping_earlier_end`]).
    async fn store_outcome(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
        outcome: Option<&PrLinkOutcome>,
    ) {
        let rows = match self.journal.pr_links_for_pr(repo, number).await {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(%error, number, "could not read the links to cache a pull request's outcome");
                return;
            }
        };
        for row in rows {
            let outcome = outcome.map(|fresh| fresh.keeping_earlier_end(row.outcome.as_ref()));
            if let Err(error) = self
                .journal
                .set_pr_link_outcome(&row.thread_id, repo, number, outcome.as_ref())
                .await
            {
                tracing::warn!(%error, number, "could not cache a pull request's outcome");
            }
        }
    }

    /// The auto-settle facts for a thread's links, from the journal and this
    /// daemon's last reads only; never from the forge.
    async fn settle_link_facts(&self, thread_id: &ThreadId) -> rein_core::LinkFacts {
        let watched = PrLinkService::is_watched(self, thread_id);
        let records = match self.records(thread_id).await {
            Ok(records) => records,
            Err(error) => {
                tracing::warn!(%error, thread = %thread_id, "could not read pull-request links for auto-settle");
                // An unreadable list counts as a link whose state is unknown:
                // "keep threads with a pull request" keeps the thread, and no
                // pull request settles it.
                return rein_core::LinkFacts {
                    has_link: true,
                    watched,
                    pull_request: rein_core::PullRequestOutcome::NotEnded,
                };
            }
        };
        let facts: Vec<rein_core::PullRequestLinkFact> = {
            let checks = self
                .state_checks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            records
                .iter()
                .map(|record| rein_core::PullRequestLinkFact {
                    linked_at: record.linked_at,
                    state: match record.outcome {
                        Some(PrLinkOutcome {
                            state: PrLinkEnd::Merged,
                            merged_at,
                            ..
                        }) => rein_core::PullRequestLinkState::Merged { at: merged_at },
                        Some(PrLinkOutcome {
                            state: PrLinkEnd::Closed,
                            closed_at,
                            checked_at,
                            ..
                        }) => rein_core::PullRequestLinkState::Closed {
                            at: closed_at,
                            checked_at,
                        },
                        None => match checks.get(&PrKey::from_record(record)) {
                            Some(check) if check.open => rein_core::PullRequestLinkState::Open,
                            _ => rein_core::PullRequestLinkState::Unknown,
                        },
                    },
                })
                .collect()
        };
        rein_core::LinkFacts {
            has_link: !records.is_empty(),
            watched,
            pull_request: rein_core::pull_request_outcome(&facts),
        }
    }

    /// Reads the thread's linked PRs the auto-settle rules still need.
    ///
    /// A merged PR is never read again. Any other PR, a cached close
    /// included, is read at most once per [`PR_STATE_CHECK_INTERVAL`],
    /// shared by every thread linking it, and a failed or rate-limited read
    /// waits longer each time. A close the rules ignore today (it ended
    /// before the link or before the person's last message) can still be
    /// reopened and merged, so it is read at that cadence too. With
    /// `confirm_closed`, a cached close older than
    /// [`rein_core::CLOSED_PULL_REQUEST_CONFIRM_WINDOW`] is read again so a
    /// reopen is noticed before the close settles anything; that read skips
    /// the interval but not a backoff. A rate limit pauses every read with
    /// that account, for the wait the forge asked for or
    /// [`DEFAULT_RATE_LIMIT_PAUSE_SECS`].
    ///
    /// Returns whether a read changed what the rules see (an outcome found,
    /// cleared or confirmed), so the caller can sweep again at once.
    pub async fn refresh_pull_requests(
        &self,
        thread_id: &ThreadId,
        now: DateTime<Utc>,
        confirm_closed: bool,
    ) -> bool {
        // A schedule whose wait ran out long ago says nothing a fresh read
        // would not: drop it, so PRs no candidate reads any more (a thread
        // that settled or was deleted, a link re-made under another account)
        // do not pile up in memory.
        self.state_checks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|_, check| now - check.next_at <= PR_STATE_MAX_BACKOFF);
        // A pause that ended, or one a clock jump left absurdly far ahead.
        self.rate_limited_accounts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|_, until| now < *until && *until - now <= PR_STATE_MAX_BACKOFF);
        let Ok(records) = self.records(thread_id).await else {
            return false;
        };
        let mut learned = false;
        for record in records {
            let confirming = match record.outcome {
                Some(PrLinkOutcome {
                    state: PrLinkEnd::Merged,
                    ..
                }) => continue,
                Some(PrLinkOutcome {
                    state: PrLinkEnd::Closed,
                    checked_at,
                    ..
                }) => {
                    if confirm_closed
                        && now - checked_at > rein_core::CLOSED_PULL_REQUEST_CONFIRM_WINDOW
                    {
                        true
                    } else {
                        // A plain read at the interval: another read (the
                        // linked-items panel's) may already have checked it.
                        if checked_at <= now && now - checked_at < PR_STATE_CHECK_INTERVAL {
                            continue;
                        }
                        false
                    }
                }
                None => false,
            };
            if self
                .rate_limited_accounts
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .contains_key(&record.account_id)
            {
                continue;
            }
            let key = PrKey::from_record(&record);
            let due = {
                let checks = self
                    .state_checks
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                checks.get(&key).is_none_or(|check| {
                    // A clock that went backwards must not stall reads.
                    let waiting =
                        now < check.next_at && check.next_at - now <= PR_STATE_MAX_BACKOFF;
                    !waiting || (confirming && check.failures == 0)
                })
            };
            if !due {
                continue;
            }
            // A scheduled sweep: nobody is waiting on it, so it leaves the
            // rate-limit reserve to the person's own requests.
            match rein_forge::background(self.source.get_pr(
                &record.account_id,
                &record.repo,
                record.number,
            ))
            .await
            {
                Ok(pr) => {
                    let outcome = PrLinkOutcome::from_summary(&pr.summary, now);
                    self.store_outcome(&record.repo, record.number, outcome.as_ref())
                        .await;
                    self.publish_read(&pr.summary, None).await;
                    let mut checks = self
                        .state_checks
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    checks.insert(
                        key,
                        PrStateCheck {
                            next_at: now + PR_STATE_CHECK_INTERVAL,
                            failures: 0,
                            open: outcome.is_none(),
                        },
                    );
                    // An end found or confirmed, or a cached end cleared or
                    // changed by a reopen. Open after unknown, or a plain
                    // read that found the same close, changes no decision.
                    learned |= confirming
                        || outcome.map(|outcome| outcome.state)
                            != record.outcome.map(|outcome| outcome.state);
                }
                Err(error) => {
                    let mut checks = self
                        .state_checks
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let check = checks.entry(key).or_insert(PrStateCheck {
                        next_at: now,
                        failures: 0,
                        open: false,
                    });
                    check.failures = check.failures.saturating_add(1);
                    let exponent = check.failures.saturating_sub(1).min(16);
                    let mut wait = PR_STATE_CHECK_INTERVAL
                        .checked_mul(1 << exponent)
                        .unwrap_or(PR_STATE_MAX_BACKOFF)
                        .min(PR_STATE_MAX_BACKOFF);
                    if let PrSourceError::RateLimited { retry_after } = &error {
                        let asked = chrono::TimeDelta::seconds(
                            i64::try_from(
                                retry_after
                                    .filter(|seconds| *seconds > 0)
                                    .unwrap_or(DEFAULT_RATE_LIMIT_PAUSE_SECS),
                            )
                            .unwrap_or(i64::MAX / 1000),
                        )
                        .min(PR_STATE_MAX_BACKOFF);
                        wait = wait.max(asked);
                        // The quota is the account's, not this PR's: its
                        // other PRs wait too, in this pass and after it.
                        self.rate_limited_accounts
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .insert(record.account_id.clone(), now + asked);
                    }
                    check.next_at = now + wait;
                    // A failed read says nothing about the PR: what the rules
                    // see falls back to unknown until a read succeeds.
                    check.open = false;
                    tracing::debug!(
                        number = record.number,
                        error = %error.message(),
                        "could not read a linked pull request for auto-settle"
                    );
                }
            }
        }
        learned
    }

    /// Threads that link to one PR, for the PR page.
    pub async fn list_for_pr(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<Vec<PrLinkedThread>, PrLinkError> {
        let records = self.journal.pr_links_for_pr(repo, number).await?;
        let watching = self.watching_threads(repo, number);
        let mut threads = Vec::with_capacity(records.len());
        for record in records {
            let Some(title) = self.sink.thread_title(&record.thread_id).await else {
                continue;
            };
            threads.push(PrLinkedThread {
                thread_id: record.thread_id.clone(),
                title,
                watching: watching.contains(record.thread_id.as_str()),
            });
        }
        Ok(threads)
    }

    /// Starts watching a linked PR and takes the baseline snapshot now.
    pub async fn watch(
        &self,
        thread_id: &ThreadId,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<(), PrLinkError> {
        self.watch_with_grant(thread_id, repo, number, None).await
    }

    /// Starts watching a linked PR for work an outside grant asked for.
    ///
    /// The grant and its ceiling are kept on the watcher: every wake it causes
    /// re-checks the grant and starts its turn at no more than this ceiling.
    pub async fn watch_with_grant(
        &self,
        thread_id: &ThreadId,
        repo: &ForgeRepoRef,
        number: u32,
        grant: Option<WatchGrant>,
    ) -> Result<(), PrLinkError> {
        let outcome = self
            .watch_with_grant_unpersisted(thread_id, repo, number, grant)
            .await;
        self.persist_watches().await;
        outcome
    }

    async fn watch_with_grant_unpersisted(
        &self,
        thread_id: &ThreadId,
        repo: &ForgeRepoRef,
        number: u32,
        grant: Option<WatchGrant>,
    ) -> Result<(), PrLinkError> {
        let record = self
            .journal
            .pr_links_for_thread(thread_id)
            .await?
            .into_iter()
            .find(|record| record.repo == *repo && record.number == number)
            .ok_or_else(|| {
                PrLinkError::NotLinked(format!(
                    "{}#{number} is not linked to this thread",
                    repo.full_name()
                ))
            })?;
        let key = PrKey::from_record(&record);
        // Registered under the thread's record lock, after checking its
        // stored settlement there (ADR-056): a settled thread watches nothing,
        // and a settle cannot land between this check and the registration,
        // so no settle hook ever ends a watch that started after it.
        let hold = self.sink.hold_thread(thread_id).await;
        match &hold {
            ThreadHold::Missing => {
                return Err(PrLinkError::ThreadNotFound(thread_id.as_str().to_owned()));
            }
            hold if hold.is_settled() => {
                return Err(PrLinkError::Settled(format!(
                    "thread {thread_id} is settled, so it cannot watch {}#{number}",
                    repo.full_name()
                )));
            }
            _ => {}
        }
        let generation = {
            let mut watches = self.lock_watches();
            let fresh = watches.allocate_generation();
            let watched = watches.prs.entry(key.clone()).or_default();
            let watch = watched
                .watchers
                .entry(thread_id.as_str().to_owned())
                .or_insert_with(|| ThreadWatch {
                    generation: fresh,
                    ..ThreadWatch::default()
                });
            watch.generation = fresh;
            // A re-watch never widens a watch. The caller's turn names its own
            // grant when it has one (a wake carries the watch's grant forward);
            // a caller with none (the person) leaves the existing grant in
            // place, so a wake turn that lost the triple cannot clear it.
            watch.grant = grant.clone().or_else(|| watch.grant.clone());
            watch.generation
        };
        drop(hold);

        // A rate limit belongs to the account and the PR, so the watch must
        // not spend three requests while the poller is waiting out the pause.
        // The first poll after the pause takes the baseline instead.
        if self.paused(&key) {
            let mut watches = self.lock_watches();
            let fresh = watches.allocate_generation();
            if let Some(watch) = watches
                .prs
                .get_mut(&key)
                .and_then(|watched| watched.watchers.get_mut(thread_id.as_str()))
            {
                watch.baseline = None;
                watch.failure_seen = false;
                watch.comment_only_wakes = 0;
                watch.failed_reads = 0;
                watch.generation = fresh;
                watch.grant = grant.clone().or_else(|| watch.grant.clone());
            }
            tracing::debug!(
                repo = %repo.full_name(),
                pr = number,
                "PR watch waits out a rate-limit pause before its first read"
            );
            return Ok(());
        }

        // The first read is this watcher's baseline: events that happened
        // before it started watching are not news. Other watchers keep their
        // own baseline, and a pause the poller recorded survives this
        // watcher's arrival. A transient failure leaves the watch running;
        // its first successful read becomes the baseline.
        match self.read_full(&record.account_id, repo, number).await {
            Ok(snapshot)
                if matches!(
                    snapshot.summary.state,
                    ForgePrState::Merged | ForgePrState::Closed
                ) =>
            {
                // A merged or closed PR will never change in a way the watch
                // reports, so there is nothing to watch: end it now rather
                // than polling it forever. Unless a poll applied a newer
                // state while this read was in flight — an undelivered merge
                // wake may be waiting to retry, and this read must not delete
                // the watcher that will deliver it.
                let current = {
                    let watches = self.lock_watches();
                    watches
                        .prs
                        .get(&key)
                        .and_then(|watched| watched.watchers.get(thread_id.as_str()))
                        .map(|watch| watch.generation)
                };
                match current {
                    Some(current) if current == generation => {
                        self.remove_watch(&key, thread_id);
                    }
                    Some(_) => {
                        tracing::debug!(
                            repo = %repo.full_name(),
                            pr = number,
                            "discarding a terminal PR watch read a poll overtook"
                        );
                    }
                    None => {}
                }
            }
            Ok(mut snapshot) => {
                snapshot.memory = WatchMemory::start(&snapshot, Utc::now());
                let mut watches = self.lock_watches();
                let WatchRegistry {
                    prs,
                    next_generation,
                } = &mut *watches;
                if let Some(watch) = prs
                    .get_mut(&key)
                    .and_then(|watched| watched.watchers.get_mut(thread_id.as_str()))
                {
                    if watch.generation != generation {
                        // A poll applied a fresher snapshot while this read
                        // was in flight. Writing this one would move the
                        // baseline backwards and make the next poll report
                        // the same change again.
                        tracing::debug!(
                            repo = %repo.full_name(),
                            pr = number,
                            "discarding a PR watch read a poll overtook"
                        );
                        return Ok(());
                    }
                    watch.failure_seen = snapshot.checks.pending > 0 && snapshot.checks.failed > 0;
                    watch.comment_only_wakes = 0;
                    watch.failed_reads = 0;
                    if let Some(earlier) = &watch.baseline
                        && earlier.summary.head_sha == snapshot.summary.head_sha
                    {
                        snapshot.memory.resume(&earlier.memory);
                    }
                    watch.baseline = Some(snapshot);
                    watch.generation = next_generation.fetch_add(1, Ordering::Relaxed);
                }
            }
            Err(error) => {
                tracing::debug!(
                    repo = %repo.full_name(),
                    pr = number,
                    error = %error.message(),
                    "initial PR watch read failed"
                );
            }
        }
        Ok(())
    }

    /// Stops every watch one thread holds (settling ends them, ADR-056).
    pub async fn unwatch_thread(&self, thread_id: &ThreadId) {
        if self.drop_thread_watches(thread_id) {
            self.persist_watches().await;
        }
    }

    /// Removes the thread's watches from the registry; returns whether any
    /// was there. The caller persists.
    fn drop_thread_watches(&self, thread_id: &ThreadId) -> bool {
        let mut watches = self.lock_watches();
        let mut removed = false;
        watches.prs.retain(|_, watched| {
            removed |= watched.watchers.remove(thread_id.as_str()).is_some();
            !watched.watchers.is_empty()
        });
        removed
    }

    /// Whether any pull request is watched for `thread_id`.
    pub fn is_watched(&self, thread_id: &ThreadId) -> bool {
        self.lock_watches()
            .prs
            .values()
            .any(|watched| watched.watchers.contains_key(thread_id.as_str()))
    }

    /// The pull requests watched for `thread_id`, as `owner/name` and number,
    /// in a stable order (ADR-078).
    pub fn watched_pull_requests(&self, thread_id: &ThreadId) -> Vec<(String, u32)> {
        let mut watched: Vec<(String, u32)> = self
            .lock_watches()
            .prs
            .iter()
            .filter(|(_, watched)| watched.watchers.contains_key(thread_id.as_str()))
            .map(|(key, _)| (key.repo.full_name(), key.number))
            .collect();
        watched.sort();
        watched.dedup();
        watched
    }

    /// Stops watching one PR.
    pub async fn unwatch(&self, thread_id: &ThreadId, repo: &ForgeRepoRef, number: u32) {
        self.unwatch_unpersisted(thread_id, repo, number);
        self.persist_watches().await;
    }

    fn unwatch_unpersisted(&self, thread_id: &ThreadId, repo: &ForgeRepoRef, number: u32) {
        let mut watches = self.lock_watches();
        for key in matching_keys(&watches, repo, number) {
            if let Some(watched) = watches.prs.get_mut(&key) {
                watched.watchers.remove(thread_id.as_str());
                if watched.watchers.is_empty() {
                    watches.prs.remove(&key);
                }
            }
        }
    }

    /// The grant a watch currently holds, for tests and diagnostics.
    #[doc(hidden)]
    pub fn watch_grant(
        &self,
        thread_id: &ThreadId,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Option<WatchGrant> {
        let watches = self.lock_watches();
        watches
            .prs
            .iter()
            .find(|(key, _)| key.repo == *repo && key.number == number)
            .and_then(|(_, watched)| watched.watchers.get(thread_id.as_str()))
            .and_then(|watch| watch.grant.clone())
    }

    fn watching_threads(&self, repo: &ForgeRepoRef, number: u32) -> HashSet<String> {
        let watches = self.lock_watches();
        watches
            .prs
            .iter()
            .filter(|(key, _)| key.repo == *repo && key.number == number)
            .flat_map(|(_, watched)| watched.watchers.keys().cloned())
            .collect()
    }

    fn thread_pull(
        &self,
        record: PrLinkRecord,
        summary: Option<ForgePrSummary>,
        error: Option<String>,
    ) -> ThreadPullRequest {
        let watching = self.watching_threads(&record.repo, record.number);
        let is_watching = watching.contains(record.thread_id.as_str());
        let watch_notice = is_watching
            .then(|| self.missing_login_notice(&record.account_id))
            .flatten();
        ThreadPullRequest {
            watching: is_watching,
            repo: record.repo,
            number: record.number,
            account_id: record.account_id,
            summary,
            error,
            watch_notice,
            linked_at: record.linked_at,
        }
    }

    /// What the watch cannot cover, when the account has no known login.
    fn missing_login_notice(&self, account_id: &str) -> Option<String> {
        self.source.account_login(account_id).is_none().then(|| {
            "Comments and reviews are not watched: this account has no login on the forge, so \
             the daemon cannot tell your own words from someone else's."
                .to_owned()
        })
    }

    /// Reads a fresh snapshot for every poll.
    ///
    /// The PR detail is always requested, not probed separately: `get_pr`
    /// already revalidates with the account client's shared `ETag` cache, so
    /// an unchanged PR costs no full read, while a `304` is built from the
    /// body the cache returns. A separate "did it change?" probe would answer
    /// for whoever last read the PR, not for this watch's snapshot, and could
    /// report a merge or close late or not at all.
    ///
    /// Every part names the head commit it was read for. A push between two
    /// of them would put one commit's checks or approvals next to another's
    /// head, so the read starts over, and fails when the head keeps moving.
    async fn read_full(
        &self,
        account_id: &str,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<PrSnapshot, PrSourceError> {
        for _ in 0..MAX_HEAD_READS {
            if let Some(snapshot) = self.read_one_head(account_id, repo, number).await? {
                return Ok(snapshot);
            }
            tracing::debug!(
                repo = %repo.full_name(),
                pr = number,
                "the head commit moved during a PR watch read"
            );
        }
        Err(PrSourceError::Other(
            "the pull request's head commit kept changing while it was read".into(),
        ))
    }

    /// One pass of [`Self::read_full`], or `None` when its parts are about
    /// different head commits.
    async fn read_one_head(
        &self,
        account_id: &str,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<Option<PrSnapshot>, PrSourceError> {
        let pr = self.source.get_pr(account_id, repo, number).await?;
        let head = pr.summary.head_sha.as_deref();
        let comments = self.source.list_comments(account_id, repo, number).await?;
        let checks = self.source.list_checks(account_id, repo, number).await?;
        if !same_head(head, Some(&checks.head_sha)) {
            return Ok(None);
        }
        // These only add to the snapshot. Losing them must not cost the watch
        // the read it has, so only a rate limit (which pauses it) is an error.
        let signals = match self.source.watch_signals(account_id, repo, number).await {
            Ok(signals) => signals,
            Err(error @ PrSourceError::RateLimited { .. }) => return Err(error),
            Err(error) => {
                tracing::debug!(
                    repo = %repo.full_name(),
                    pr = number,
                    error = %error.message(),
                    "PR watch signals could not be read"
                );
                PrWatchSignals::default()
            }
        };
        if !same_head(head, signals.head_sha.as_deref()) {
            return Ok(None);
        }
        Ok(Some(PrSnapshot {
            summary: pr.summary,
            mergeable: pr.mergeable,
            checks,
            comments,
            signals,
            memory: WatchMemory::default(),
        }))
    }

    /// One poll of every watched PR, shared by all its threads.
    pub async fn poll_once(&self) {
        self.poll_at(Utc::now()).await;
    }

    /// [`Self::poll_once`] at a given time, so a test need not wait for the
    /// events that depend on the clock.
    async fn poll_at(&self, now: DateTime<Utc>) {
        let keys: Vec<PrKey> = {
            let watches = self.lock_watches();
            watches
                .prs
                .iter()
                .filter(|(_, watched)| !watched.watchers.is_empty())
                .filter(|(_, watched)| {
                    watched
                        .paused_until
                        .is_none_or(|until| until <= Instant::now())
                })
                .map(|(key, _)| key.clone())
                .collect()
        };

        for key in keys {
            let viewer = self.source.account_login(&key.account_id);

            // Each watcher's generation at the moment this read starts. A
            // re-watch or a failed-wake retry that completes while the read
            // is in flight bumps it, and this snapshot must not be applied
            // over that newer state in either direction.
            let generations: HashMap<String, u64> = {
                let watches = self.lock_watches();
                watches
                    .prs
                    .get(&key)
                    .map(|watched| {
                        watched
                            .watchers
                            .iter()
                            .map(|(thread, watch)| (thread.clone(), watch.generation))
                            .collect()
                    })
                    .unwrap_or_default()
            };

            // The scheduled poll is a background read; a link, a list and a
            // watch's first read are not, and stay interactive.
            let snapshot = match rein_forge::background(self.read_full(
                &key.account_id,
                &key.repo,
                key.number,
            ))
            .await
            {
                Ok(snapshot) => snapshot,
                Err(PrSourceError::RateLimited { retry_after }) => {
                    let pause = retry_after
                        .filter(|seconds| *seconds > 0)
                        .unwrap_or(DEFAULT_RATE_LIMIT_PAUSE_SECS)
                        .max(5);
                    if let Some(watched) = self.lock_watches().prs.get_mut(&key) {
                        watched.paused_until = Some(Instant::now() + Duration::from_secs(pause));
                    }
                    continue;
                }
                Err(error) => {
                    self.record_failed_read(&key, &error.message());
                    continue;
                }
            };
            self.publish_read(&snapshot.summary, Some(snapshot.checks.state))
                .await;

            let threads: Vec<ThreadId> = {
                let watches = self.lock_watches();
                watches
                    .prs
                    .get(&key)
                    .map(|watched| {
                        watched
                            .watchers
                            .keys()
                            .map(|thread| ThreadId::new(thread.clone()))
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let mut inactive = HashSet::new();
            for thread_id in &threads {
                if !self.sink.is_active(thread_id).await {
                    inactive.insert(thread_id.as_str().to_owned());
                }
            }

            let wakes = {
                let mut watches = self.lock_watches();
                let WatchRegistry {
                    prs,
                    next_generation,
                } = &mut *watches;
                let Some(watched) = prs.get_mut(&key) else {
                    continue;
                };
                for thread in &inactive {
                    watched.watchers.remove(thread);
                }
                if watched.watchers.is_empty() {
                    continue;
                }
                watched.observe(
                    snapshot,
                    viewer.as_deref(),
                    &generations,
                    next_generation,
                    now,
                )
            };

            for wake in wakes {
                let Wake {
                    thread_id,
                    message,
                    ends_watch,
                    generation,
                    previous,
                    previous_failure_seen,
                    previous_comment_only_wakes,
                    grant,
                } = wake;
                match self.sink.wake(&thread_id, message, grant).await {
                    Ok(()) => {
                        self.note_wake_delivered(&key, &thread_id, generation);
                        if ends_watch {
                            // Remove only the watcher this wake was computed
                            // for. A re-watch can complete while delivery is
                            // in flight; that newer watcher was not part of
                            // this event and must not be deleted.
                            self.remove_watch_if(&key, &thread_id, generation);
                        }
                    }
                    Err(WakeError::Revoked(reason)) => {
                        // The grant is gone, so this watch can never deliver.
                        // Retrying would keep polling a PR for an agent the
                        // person already disconnected.
                        tracing::info!(
                            thread = %thread_id,
                            %reason,
                            "ending a PR watch whose grant was revoked"
                        );
                        self.remove_watch_if(&key, &thread_id, generation);
                    }
                    Err(WakeError::Retry(error)) => {
                        // The agent never saw these events. Keep the previous
                        // baseline so the next poll recomputes and retries
                        // them; a terminal watch stays alive for that retry.
                        tracing::warn!(
                            thread = %thread_id,
                            %error,
                            "PR watch wake failed; retrying on the next poll"
                        );
                        self.restore_failed_wake(
                            &key,
                            &thread_id,
                            generation,
                            previous,
                            previous_failure_seen,
                            previous_comment_only_wakes,
                        );
                    }
                }
            }
        }

        // Forget PRs whose last watcher went away.
        {
            let mut watches = self.lock_watches();
            watches
                .prs
                .retain(|_, watched| !watched.watchers.is_empty());
        }
        // Watchers ended by this poll (terminal, revoked, inactive, repeated
        // failures) must not come back on a restart.
        self.persist_watches().await;
    }

    fn remove_watch(&self, key: &PrKey, thread_id: &ThreadId) {
        let mut watches = self.lock_watches();
        let Some(watched) = watches.prs.get_mut(key) else {
            return;
        };
        watched.watchers.remove(thread_id.as_str());
        if watched.watchers.is_empty() {
            watches.prs.remove(key);
        }
    }

    /// Removes a watcher only while it is still the one the caller saw.
    ///
    /// A wake spans the whole `send_message`, which can take a while. The
    /// thread may unwatch and watch again in that window, and the new watcher
    /// did not see this wake's events; it must survive the delivery.
    fn remove_watch_if(&self, key: &PrKey, thread_id: &ThreadId, generation: u64) {
        let mut watches = self.lock_watches();
        let Some(watched) = watches.prs.get_mut(key) else {
            return;
        };
        let same = watched
            .watchers
            .get(thread_id.as_str())
            .is_some_and(|watch| watch.generation == generation);
        if !same {
            tracing::debug!(
                thread = %thread_id,
                pr = key.number,
                "keeping a re-watched PR watch that a delivered wake did not belong to"
            );
            return;
        }
        watched.watchers.remove(thread_id.as_str());
        if watched.watchers.is_empty() {
            watches.prs.remove(key);
        }
    }

    /// Whether the poller is waiting out a rate limit for this PR.
    fn paused(&self, key: &PrKey) -> bool {
        self.lock_watches()
            .prs
            .get(key)
            .and_then(|watched| watched.paused_until)
            .is_some_and(|until| until > Instant::now())
    }

    /// Ends a rate-limit pause early, for tests that cannot wait it out.
    #[cfg(test)]
    fn clear_pause(&self, repo: &ForgeRepoRef, number: u32) {
        let mut watches = self.lock_watches();
        for key in matching_keys(&watches, repo, number) {
            if let Some(watched) = watches.prs.get_mut(&key) {
                watched.paused_until = None;
            }
        }
    }

    fn note_wake_delivered(&self, key: &PrKey, thread_id: &ThreadId, generation: u64) {
        let mut watches = self.lock_watches();
        let Some(watch) = watches
            .prs
            .get_mut(key)
            .and_then(|watched| watched.watchers.get_mut(thread_id.as_str()))
        else {
            return;
        };
        if watch.generation == generation {
            watch.failed_wakes = 0;
        }
    }

    /// Puts a watcher back where it was so an undelivered wake is retried.
    ///
    /// The baseline moves only when the daemon knows the agent heard the
    /// events. A wake that never reached the thread leaves the previous
    /// snapshot in place, so the next poll sees the same change and tries
    /// again. Retries are bounded like failed reads.
    fn restore_failed_wake(
        &self,
        key: &PrKey,
        thread_id: &ThreadId,
        generation: u64,
        previous: PrSnapshot,
        previous_failure_seen: bool,
        previous_comment_only_wakes: u32,
    ) {
        let mut watches = self.lock_watches();
        let WatchRegistry {
            prs,
            next_generation,
        } = &mut *watches;
        let Some(watched) = prs.get_mut(key) else {
            return;
        };
        let Some(watch) = watched.watchers.get_mut(thread_id.as_str()) else {
            return;
        };
        if watch.generation != generation {
            // The thread re-watched while this wake was being delivered. Its
            // new baseline is fresher than the snapshot this poll was about,
            // so there is nothing to restore or retry for that watcher.
            tracing::debug!(
                thread = %thread_id,
                pr = key.number,
                "discarding a failed PR wake a re-watch overtook"
            );
            return;
        }
        watch.baseline = Some(previous);
        watch.failure_seen = previous_failure_seen;
        watch.comment_only_wakes = previous_comment_only_wakes;
        watch.generation = next_generation.fetch_add(1, Ordering::Relaxed);
        watch.failed_wakes += 1;
        if watch.failed_wakes >= MAX_FAILED_WAKES {
            tracing::debug!(
                thread = %thread_id,
                pr = key.number,
                "PR watch ended after repeated failed wakes"
            );
            watched.watchers.remove(thread_id.as_str());
        }
    }

    fn record_failed_read(&self, key: &PrKey, message: &str) {
        let mut watches = self.lock_watches();
        let Some(watched) = watches.prs.get_mut(key) else {
            return;
        };
        let mut ended = Vec::new();
        for (thread, watch) in &mut watched.watchers {
            watch.failed_reads += 1;
            if watch.failed_reads >= MAX_FAILED_READS {
                ended.push(thread.clone());
            }
        }
        if !ended.is_empty() {
            tracing::debug!(
                pr = key.number,
                %message,
                threads = ?ended,
                "PR watch ended after repeated failed reads"
            );
            for thread in ended {
                watched.watchers.remove(&thread);
            }
        }
    }
}

/// Whether two reads are about one head commit. A read that names none (the
/// forge has no such field, or the part could not be read) contradicts
/// nothing.
fn same_head(pr: Option<&str>, part: Option<&str>) -> bool {
    match (pr, part) {
        (Some(pr), Some(part)) if !pr.is_empty() && !part.is_empty() => {
            pr.eq_ignore_ascii_case(part)
        }
        _ => true,
    }
}

fn source_error(error: PrSourceError) -> PrLinkError {
    PrLinkError::Forge(error.message())
}

fn matching_keys(watches: &WatchRegistry, repo: &ForgeRepoRef, number: u32) -> Vec<PrKey> {
    watches
        .prs
        .keys()
        .filter(|key| key.repo == *repo && key.number == number)
        .cloned()
        .collect()
}

/// When the auto-settle sweep may read one PR again, and what it found.
#[derive(Clone, Copy, Debug)]
struct PrStateCheck {
    /// The next read waits until then (the interval, or a backoff).
    next_at: DateTime<Utc>,
    /// Failed or rate-limited reads in a row.
    failures: u32,
    /// The last read found the PR open (not cached across restarts).
    open: bool,
}

/// Identity of one watched PR.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct PrKey {
    account_id: String,
    repo: ForgeRepoRef,
    number: u32,
}

impl PrKey {
    fn from_record(record: &PrLinkRecord) -> Self {
        Self {
            account_id: record.account_id.clone(),
            repo: record.repo.clone(),
            number: record.number,
        }
    }
}

#[derive(Default)]
struct WatchRegistry {
    prs: HashMap<PrKey, WatchedPr>,
    /// Every watcher generation, and every bump to one, is drawn from this one
    /// service-wide counter. A generation therefore identifies one watcher's
    /// state at one moment and is never handed to another watcher: an
    /// in-flight poll or re-watch that captured an older generation can never
    /// match the watcher that replaced the one it was reading for.
    next_generation: AtomicU64,
}

impl WatchRegistry {
    fn allocate_generation(&self) -> u64 {
        self.next_generation.fetch_add(1, Ordering::Relaxed)
    }
}

#[derive(Default)]
struct WatchedPr {
    /// Shared by every watcher: a rate limit applies to the account, not to
    /// one thread, so a new watch never clears it.
    paused_until: Option<Instant>,
    watchers: BTreeMap<String, ThreadWatch>,
}

#[derive(Default)]
struct ThreadWatch {
    /// This watcher's last successful read. `None` until its first read
    /// succeeds, so a watcher added while the poll is in flight starts from
    /// the current snapshot rather than replaying older news.
    baseline: Option<PrSnapshot>,
    /// This watcher was already told about the current head commit's failure.
    failure_seen: bool,
    comment_only_wakes: u32,
    failed_reads: u32,
    /// Consecutive wakes that never reached the thread.
    failed_wakes: u32,
    /// Bumped whenever the daemon applies or resets this watcher's snapshot.
    /// A `watch()` read that started before the bump must not write its older
    /// snapshot over the fresher one.
    generation: u64,
    /// The outside grant the watch was created under, when one was.
    grant: Option<WatchGrant>,
}

struct Wake {
    thread_id: ThreadId,
    message: String,
    ends_watch: bool,
    /// The watcher's generation when this wake was computed. Delivery spans a
    /// whole `send_message`, and a re-watch in that window creates a watcher
    /// this wake must not end or touch.
    generation: u64,
    /// The watcher's snapshot before this poll, kept so a failed wake can be
    /// retried by the next poll.
    previous: PrSnapshot,
    previous_failure_seen: bool,
    previous_comment_only_wakes: u32,
    /// The grant the watching thread holds for this work.
    grant: Option<WatchGrant>,
}

impl WatchedPr {
    /// Applies one successful snapshot and returns the wakes for every watcher.
    ///
    /// Each watcher compares the snapshot with its own baseline, so a watcher
    /// hears every change since it started watching exactly once, whatever
    /// other threads (or a re-watch) did to theirs.
    fn observe(
        &mut self,
        snapshot: PrSnapshot,
        viewer: Option<&str>,
        generations: &HashMap<String, u64>,
        next_generation: &AtomicU64,
        now: DateTime<Utc>,
    ) -> Vec<Wake> {
        let terminal = matches!(
            snapshot.summary.state,
            ForgePrState::Merged | ForgePrState::Closed
        );

        let mut wakes = Vec::new();
        let mut ended = Vec::new();
        for (thread, watch) in &mut self.watchers {
            // Only a watcher whose state is exactly what this read started
            // with may take its snapshot. A re-watch, a poll, or a failed-wake
            // retry that bumped the generation meanwhile has a newer state,
            // and applying this older body would move the baseline backwards.
            // A watcher added after the read started has no entry here: it
            // takes its own baseline from its own read.
            if generations.get(thread) != Some(&watch.generation) {
                tracing::debug!(
                    thread,
                    "discarding a PR poll snapshot a newer watch read overtook"
                );
                continue;
            }
            watch.generation = next_generation.fetch_add(1, Ordering::Relaxed);
            watch.failed_reads = 0;
            let failure_now = snapshot.checks.pending > 0 && snapshot.checks.failed > 0;
            let Some(previous) = watch.baseline.take() else {
                // This watcher started while the read was in flight. It
                // begins here: nothing before this moment is its news.
                watch.failure_seen = failure_now;
                let mut baseline = snapshot.clone();
                baseline.memory = WatchMemory::start(&baseline, now);
                watch.baseline = Some(baseline);
                if terminal {
                    ended.push(thread.clone());
                }
                continue;
            };
            let previous_failure_seen = watch.failure_seen;
            let previous_comment_only_wakes = watch.comment_only_wakes;
            let new_head = previous.summary.head_sha != snapshot.summary.head_sha;
            let prior_failure = if new_head {
                false
            } else {
                previous_failure_seen
            };
            // A read that lists no checks for a commit that had some is not
            // news: checks do not vanish from a commit. Taking it as the new
            // baseline would wake "checks finished" now and replay every
            // failure as new on the next full read, so the checks this
            // watcher already knows stay its baseline.
            let mut seen = snapshot.clone();
            let mut failure_now = failure_now;
            if !new_head
                && !has_reported_checks(&seen.checks)
                && has_reported_checks(&previous.checks)
            {
                seen.checks = previous.checks.clone();
                failure_now = previous_failure_seen;
            }
            let mut events = events_between(&previous, &seen, prior_failure);
            let mut memory = previous.memory.clone();
            let url = pr_url(&seen);
            let more = memory.advance(&seen, &url, new_head, viewer, now);
            seen.memory = memory;
            if more
                .iter()
                .any(|event| matches!(event, WatchEvent::ObservedChecksPassed { .. }))
            {
                // "3 passed, 0 failed" would only say the same again.
                events.retain(|event| {
                    !matches!(event, WatchEvent::ChecksFinishedAfterFailure { .. })
                });
            }
            events.extend(more);
            let message = (!events.is_empty()).then(|| wake_message(&events, &seen));
            watch.failure_seen = failure_now;
            watch.baseline = Some(seen);
            if events.is_empty() {
                if terminal {
                    // Already merged or closed when this watcher last looked:
                    // nothing more can happen, so the watch ends quietly.
                    ended.push(thread.clone());
                }
                continue;
            }
            let comment_only = events.iter().all(WatchEvent::is_comment_only);
            if comment_only {
                watch.comment_only_wakes += 1;
            } else {
                watch.comment_only_wakes = 0;
            }
            let last_comment =
                comment_only && watch.comment_only_wakes >= MAX_COMMENT_ONLY_WAKES && !terminal;
            // A comment-only cap is not applied here: the watcher stays until
            // the wake is delivered, so a failed final wake is retried like a
            // terminal one. `poll_once` removes it after a delivered wake.
            wakes.push(Wake {
                thread_id: ThreadId::new(thread.clone()),
                message: message.unwrap_or_default(),
                ends_watch: terminal || last_comment,
                generation: watch.generation,
                previous,
                previous_failure_seen,
                previous_comment_only_wakes,
                grant: watch.grant.clone(),
            });
        }
        for thread in ended {
            tracing::debug!(
                thread,
                "PR watch ended (PR finished or repeated comment-only wakes)"
            );
            self.watchers.remove(&thread);
        }

        wakes
    }
}

/// The state a watch compares against.
#[derive(Clone, Debug)]
struct PrSnapshot {
    summary: ForgePrSummary,
    mergeable: ForgeMergeable,
    checks: ForgeChecks,
    comments: ForgeCommentPage,
    signals: PrWatchSignals,
    /// What the watcher holding this snapshot knows besides it. Empty in a
    /// snapshot that was just read.
    memory: WatchMemory,
}

/// What changed between two snapshots that is worth waking the agent for.
#[derive(Clone, Debug, PartialEq)]
enum WatchEvent {
    CheckFailed {
        names: Vec<String>,
        url: String,
    },
    RequiredChecksPassed {
        url: String,
    },
    /// Everything that reported passed, and nothing is marked required.
    ObservedChecksPassed {
        count: usize,
        /// The forge says that none of them is required. Otherwise it cannot
        /// say whether one is.
        none_required: bool,
        url: String,
    },
    AwaitingApproval {
        names: Vec<String>,
        url: String,
    },
    NoChecks {
        minutes: i64,
        /// Required checks the branch rules name.
        expected: Vec<String>,
        url: String,
    },
    ChecksFinishedAfterFailure {
        passed: u32,
        failed: u32,
        url: String,
    },
    Comment {
        author: String,
        excerpt: String,
        url: String,
    },
    Review {
        author: String,
        state: ForgeReviewState,
        url: String,
    },
    CommentEdited {
        author: String,
        excerpt: String,
        url: String,
    },
    ReviewEdited {
        author: String,
        excerpt: String,
        url: String,
    },
    Conflict {
        url: String,
    },
    NeedsRebase {
        base: String,
        url: String,
    },
    LeftMergeQueue {
        reason: Option<String>,
        url: String,
    },
    Merged {
        url: String,
    },
    Closed {
        url: String,
    },
}

impl WatchEvent {
    fn is_comment_only(&self) -> bool {
        matches!(
            self,
            Self::Comment { .. }
                | Self::Review { .. }
                | Self::CommentEdited { .. }
                | Self::ReviewEdited { .. }
        )
    }
}

/// Expected rows belong in the UI count but are not reports from CI.
fn has_reported_checks(checks: &ForgeChecks) -> bool {
    checks
        .checks
        .iter()
        .any(|check| check.expected != Some(true))
}

fn pr_url(snapshot: &PrSnapshot) -> String {
    if snapshot.summary.web_url.is_empty() {
        snapshot.summary.repo.pr_web_url(snapshot.summary.number)
    } else {
        snapshot.summary.web_url.clone()
    }
}

/// What the difference between two reads shows on its own. The rest needs
/// [`WatchMemory`].
fn events_between(
    previous: &PrSnapshot,
    next: &PrSnapshot,
    prior_failure: bool,
) -> Vec<WatchEvent> {
    let mut events = Vec::new();
    let url = pr_url(next);

    match (previous.summary.state, next.summary.state) {
        (ForgePrState::Merged | ForgePrState::Closed, _) => {}
        (_, ForgePrState::Merged) => events.push(WatchEvent::Merged { url: url.clone() }),
        (_, ForgePrState::Closed) => events.push(WatchEvent::Closed { url: url.clone() }),
        _ => {}
    }

    if previous.mergeable != ForgeMergeable::Conflicting
        && next.mergeable == ForgeMergeable::Conflicting
        && !matches!(
            next.summary.state,
            ForgePrState::Merged | ForgePrState::Closed
        )
    {
        events.push(WatchEvent::Conflict { url: url.clone() });
    }

    let previous_failures = failure_keys(&previous.checks);
    // Only a failure this watcher has not seen is news. A shrinking set (a
    // re-run passed) is not a new failure, and a re-run that fails again
    // carries a new completion time, so it is.
    let new_failures: Vec<String> = failure_keys(&next.checks)
        .into_iter()
        .filter(|key| !previous_failures.contains(key))
        .collect();
    if !new_failures.is_empty() {
        let names = next
            .checks
            .checks
            .iter()
            .filter(|check| check.status.is_failure() && new_failures.contains(&failure_key(check)))
            .map(|check| check.name.clone())
            .collect();
        events.push(WatchEvent::CheckFailed {
            names,
            url: url.clone(),
        });
    }

    let previous_required = required_all_pass(&previous.checks);
    let next_required = required_all_pass(&next.checks);
    if previous_required == Some(false) && next_required == Some(true) {
        events.push(WatchEvent::RequiredChecksPassed { url: url.clone() });
    }

    if prior_failure
        && previous.checks.pending > 0
        && next.checks.pending == 0
        && has_reported_checks(&next.checks)
    {
        events.push(WatchEvent::ChecksFinishedAfterFailure {
            passed: next.checks.passed,
            failed: next.checks.failed,
            url: url.clone(),
        });
    }

    events
}

fn review_key(review: &rein_protocol::ForgeReview) -> String {
    format!(
        "{}:{:?}:{}",
        review.author,
        review.state,
        review
            .submitted_at
            .map(|at| at.to_rfc3339())
            .unwrap_or_default()
    )
}

/// A stable fingerprint of one failing check, including completion time so a
/// re-run that fails again is new news.
fn failure_key(check: &ForgeCheck) -> String {
    format!(
        "{}:{:?}:{}",
        check.name,
        check.status,
        check
            .completed_at
            .map(|at| at.to_rfc3339())
            .unwrap_or_default()
    )
}

/// The fingerprint of every failing check, sorted.
fn failure_keys(checks: &ForgeChecks) -> Vec<String> {
    let mut keys: Vec<String> = checks
        .checks
        .iter()
        .filter(|check| check.status.is_failure())
        .map(failure_key)
        .collect();
    keys.sort();
    keys
}

/// `Some(true)` when every required check passed, `Some(false)` when a
/// required check is not passing, `None` when the forge cannot say which
/// checks are required (or names none).
fn required_all_pass(checks: &ForgeChecks) -> Option<bool> {
    let required: Vec<_> = checks
        .checks
        .iter()
        .filter(|check| check.required == Some(true))
        .collect();
    if required.is_empty() {
        return None;
    }
    Some(
        checks.state != ForgeChecksState::Unknown
            && required.iter().all(|check| check.status.is_success()),
    )
}

fn same_login(author: &str, viewer: &str) -> bool {
    !viewer.is_empty() && author.eq_ignore_ascii_case(viewer)
}

/// The most names one line of a wake message lists.
const LISTED_NAMES: usize = 10;

fn name_list(names: &[String]) -> String {
    let mut list = names
        .iter()
        .take(LISTED_NAMES)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if names.len() > LISTED_NAMES {
        list.push_str(&format!(" and {} more", names.len() - LISTED_NAMES));
    }
    list
}

/// A plain-language message that names what changed, with links.
fn wake_message(events: &[WatchEvent], snapshot: &PrSnapshot) -> String {
    let number = snapshot.summary.number;
    let title = &snapshot.summary.title;
    let mut lines = Vec::new();
    for event in events {
        lines.push(match event {
            WatchEvent::CheckFailed { names, url } => format!(
                "Checks failed on PR #{number} “{title}”: {}. {url}",
                names.join(", ")
            ),
            WatchEvent::RequiredChecksPassed { url } => format!(
                "The required checks passed on PR #{number} “{title}”. {url}"
            ),
            WatchEvent::ObservedChecksPassed {
                count,
                none_required,
                url,
            } => {
                let passed = match count {
                    1 => "The only check reported so far passed".to_owned(),
                    count => format!("All {count} checks reported so far passed"),
                };
                let required = if *none_required {
                    "The forge marks none of them as required."
                } else {
                    "The forge does not say which checks are required, so whether the \
                     requirements to merge are met is unknown."
                };
                format!("{passed} on PR #{number} “{title}”. {required} {url}")
            }
            WatchEvent::AwaitingApproval { names, url } => format!(
                "Checks on PR #{number} “{title}” are waiting for someone to approve or start \
                 them: {}. They do not continue on their own. {url}",
                name_list(names)
            ),
            WatchEvent::NoChecks {
                minutes,
                expected,
                url,
            } => {
                let hint = if expected.is_empty() {
                    "None may be set up to run for this change.".to_owned()
                } else {
                    format!("The branch rules require: {}.", name_list(expected))
                };
                format!(
                    "No checks have reported on the newest commit of PR #{number} “{title}” \
                     after {minutes} minutes. {hint} {url}"
                )
            }
            WatchEvent::ChecksFinishedAfterFailure {
                passed,
                failed,
                url,
            } => format!(
                "The other checks on PR #{number} “{title}” finished: {passed} passed, {failed} failed. {url}"
            ),
            WatchEvent::Comment {
                author,
                excerpt,
                url,
            } => format!("{author} commented on PR #{number} “{title}”: “{excerpt}”. {url}"),
            WatchEvent::Review {
                author,
                state,
                url,
            } => format!(
                "{author} left a review on PR #{number} “{title}” ({}). {url}",
                review_label(*state)
            ),
            WatchEvent::CommentEdited {
                author,
                excerpt,
                url,
            } => format!(
                "{author} edited their comment on PR #{number} “{title}”: “{excerpt}”. {url}"
            ),
            WatchEvent::ReviewEdited {
                author,
                excerpt,
                url,
            } => format!(
                "{author} edited their review on PR #{number} “{title}”: “{excerpt}”. {url}"
            ),
            WatchEvent::NeedsRebase { base, url } => format!(
                "The branch of PR #{number} “{title}” is behind {base} and must be rebased or \
                 updated before it can merge. This is not a merge conflict. {url}"
            ),
            WatchEvent::LeftMergeQueue { reason, url } => format!(
                "PR #{number} “{title}” was removed from the merge queue without merging. {} {url}",
                match reason {
                    Some(reason) => format!("Reason: {reason}."),
                    None => "The forge gave no reason.".to_owned(),
                }
            ),
            WatchEvent::Conflict { url } => {
                format!("PR #{number} “{title}” now has merge conflicts. {url}")
            }
            WatchEvent::Merged { url } => {
                format!("PR #{number} “{title}” was merged. {url} The watch has ended.")
            }
            WatchEvent::Closed { url } => {
                format!(
                    "PR #{number} “{title}” was closed without merging. {url} The watch has ended."
                )
            }
        });
    }
    lines.join("\n")
}

fn review_label(state: ForgeReviewState) -> &'static str {
    match state {
        ForgeReviewState::Approved => "approved",
        ForgeReviewState::ChangesRequested => "changes requested",
        ForgeReviewState::Commented => "commented",
        ForgeReviewState::Pending => "review pending",
        ForgeReviewState::Dismissed => "review dismissed",
    }
}

/// Maps the daemon's forge service onto the watch's source shape.
pub struct ForgePrSource {
    forge: Arc<crate::forge::ForgeService>,
}

impl ForgePrSource {
    /// Wraps the daemon's forge service.
    pub fn new(forge: Arc<crate::forge::ForgeService>) -> Self {
        Self { forge }
    }
}

#[async_trait]
impl PrSource for ForgePrSource {
    async fn resolve_account(
        &self,
        account_id: Option<&str>,
        repo: &ForgeRepoRef,
    ) -> Result<String, PrSourceError> {
        self.forge
            .resolve_account_id(account_id, repo)
            .map_err(PrSourceError::from)
    }

    fn account_login(&self, account_id: &str) -> Option<String> {
        self.forge
            .list_accounts()
            .0
            .into_iter()
            .find(|account: &ForgeAccount| account.account_id == account_id)
            .and_then(|account| account.username)
    }

    async fn get_pr(
        &self,
        account_id: &str,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<ForgePullRequest, PrSourceError> {
        self.forge
            .get_pr_quiet(Some(account_id), repo, number)
            .await
            .map_err(PrSourceError::from)
    }

    async fn list_comments(
        &self,
        account_id: &str,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<ForgeCommentPage, PrSourceError> {
        self.forge
            .list_comments_quiet(Some(account_id), repo, number)
            .await
            .map_err(PrSourceError::from)
    }

    async fn list_checks(
        &self,
        account_id: &str,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<ForgeChecks, PrSourceError> {
        self.forge
            .list_checks_quiet(Some(account_id), repo, number)
            .await
            .map_err(PrSourceError::from)
    }

    async fn watch_signals(
        &self,
        account_id: &str,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<PrWatchSignals, PrSourceError> {
        self.forge
            .watch_signals_quiet(Some(account_id), repo, number)
            .await
            .map_err(PrSourceError::from)
    }
}

/// Settling a thread stops its pull-request watches (ADR-056): a settled
/// thread is put away, and a wake would only bring it back.
///
/// The settle itself already ended the watches in memory, under the thread's
/// record lock ([`crate::threads::LinkFactsSource::end_watches`]); the hook
/// saves that. It removes watches itself only while the thread is still
/// settled, checked under the same lock: that covers the watches a restart
/// restored for a thread that was already settled, and leaves alone a watch
/// started after the thread came back to Active in between.
#[async_trait]
impl crate::threads::SettleHook for PrLinkService {
    async fn settled(&self, thread_id: &ThreadId) {
        let hold = self.sink.hold_thread(thread_id).await;
        let removed = match &hold {
            ThreadHold::Held(held) if !held.is_settled() => false,
            _ => self.drop_thread_watches(thread_id),
        };
        drop(hold);
        let unsaved = self
            .settle_unsaved
            .swap(false, std::sync::atomic::Ordering::SeqCst);
        if removed || unsaved {
            self.persist_watches().await;
        }
    }
}

/// The auto-settle sweep asks whether a thread has a stored link (for "keep
/// threads with a pull request"), whether it is watched (a watch holds
/// settlement), and how its linked PRs ended (a merge or a close settles it).
#[async_trait]
impl crate::threads::LinkFactsSource for PrLinkService {
    async fn link_facts(&self, thread_id: &ThreadId) -> rein_core::LinkFacts {
        self.settle_link_facts(thread_id).await
    }

    async fn refresh_pull_requests(
        &self,
        thread_id: &ThreadId,
        now: DateTime<Utc>,
        confirm_closed: bool,
    ) -> bool {
        PrLinkService::refresh_pull_requests(self, thread_id, now, confirm_closed).await
    }

    fn is_watched(&self, thread_id: &ThreadId) -> bool {
        PrLinkService::is_watched(self, thread_id)
    }

    fn watched_pull_requests(&self, thread_id: &ThreadId) -> Vec<(String, u32)> {
        PrLinkService::watched_pull_requests(self, thread_id)
    }

    async fn stop_watching(&self, thread_id: &ThreadId) {
        self.unwatch_thread(thread_id).await;
    }

    fn end_watches(&self, thread_id: &ThreadId) {
        if self.drop_thread_watches(thread_id) {
            self.settle_unsaved
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

#[cfg(test)]
mod tests {
    mod signals;

    use std::collections::{HashMap, HashSet, VecDeque};

    use chrono::TimeZone;
    use rein_protocol::{
        ForgeCheck, ForgeCheckStatus, ForgeComment, ForgeRerunSupport, ForgeReview,
    };

    use super::*;
    use crate::journal::SqliteJournal;

    fn at(seconds: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, seconds)
            .single()
            .expect("valid time")
    }

    fn repo() -> ForgeRepoRef {
        ForgeRepoRef {
            forge: rein_protocol::ForgeKind::GitHub,
            base_url: "https://github.com".into(),
            owner: "rein".into(),
            repo: "api".into(),
        }
    }

    fn thread(name: &str) -> ThreadId {
        ThreadId::new(name)
    }

    fn summary(state: ForgePrState, head: &str) -> ForgePrSummary {
        ForgePrSummary {
            repo: repo(),
            number: 7,
            title: "Add PR watch".into(),
            state,
            author: "alice".into(),
            head_branch: "rein/pr-watch".into(),
            base_branch: "main".into(),
            head_sha: Some(head.into()),
            updated_at: at(1),
            merged_at: None,
            closed_at: None,
            web_url: "https://github.com/rein/api/pull/7".into(),
            checks: ForgeChecksState::Unknown,
            review: ForgeReviewState::Commented,
            draft: false,
        }
    }

    fn detail(state: ForgePrState, head: &str, mergeable: ForgeMergeable) -> ForgePullRequest {
        ForgePullRequest {
            summary: summary(state, head),
            body: String::new(),
            labels: Vec::new(),
            mergeable,
            base_sha: Some("base".into()),
            additions: 1,
            deletions: 0,
            changed_files: 1,
            changed_files_known: true,
            line_counts_known: true,
            commits: 1,
            created_at: at(0),
            reviewers: Vec::new(),
            merge_commit_sha: None,
        }
    }

    fn check(
        name: &str,
        status: ForgeCheckStatus,
        required: Option<bool>,
        completed: Option<u32>,
    ) -> ForgeCheck {
        ForgeCheck {
            name: name.into(),
            status,
            details_url: None,
            description: None,
            started_at: Some(at(0)),
            completed_at: completed.map(at),
            duration_ms: None,
            required,
            expected: None,
        }
    }

    fn checks(head: &str, checks: Vec<ForgeCheck>) -> ForgeChecks {
        let total = checks.len() as u32;
        let passed = checks
            .iter()
            .filter(|check| check.status.is_success())
            .count() as u32;
        let failed = checks
            .iter()
            .filter(|check| check.status.is_failure())
            .count() as u32;
        let pending = checks
            .iter()
            .filter(|check| check.status.is_pending())
            .count() as u32;
        let state = if failed > 0 {
            ForgeChecksState::Failing
        } else if pending > 0 {
            ForgeChecksState::Pending
        } else if total > 0 {
            ForgeChecksState::Passing
        } else {
            ForgeChecksState::Unknown
        };
        ForgeChecks {
            repo: repo(),
            number: 7,
            head_sha: head.into(),
            state,
            total,
            passed,
            failed,
            pending,
            checks,
            rerun: ForgeRerunSupport {
                supported: true,
                reason: None,
            },
            updated_at: at(1),
        }
    }

    fn comments(comments: Vec<ForgeComment>, reviews: Vec<ForgeReview>) -> ForgeCommentPage {
        ForgeCommentPage {
            repo: repo(),
            number: 7,
            comments,
            threads: Vec::new(),
            reviews,
            has_more: false,
        }
    }

    fn comment(id: &str, author: &str, body: &str) -> ForgeComment {
        ForgeComment {
            comment_id: id.into(),
            author: author.into(),
            body: body.into(),
            created_at: at(2),
            updated_at: None,
            web_url: Some(format!(
                "https://github.com/rein/api/pull/7#issuecomment-{id}"
            )),
        }
    }

    struct MockState {
        pr: ForgePullRequest,
        checks: ForgeChecks,
        comments: ForgeCommentPage,
        error: Option<PrSourceError>,
        checks_error: Option<PrSourceError>,
        signals: PrWatchSignals,
        signals_error: Option<PrSourceError>,
        get_pr_calls: usize,
        /// The account and number of every `get_pr` call, in order.
        get_pr_reads: Vec<(String, u32)>,
        check_calls: usize,
        /// The request priority each read ran at, in order.
        priorities: Vec<rein_forge::Priority>,
    }

    struct MockSource {
        state: Mutex<MockState>,
        logins: Mutex<HashMap<String, String>>,
        /// Checks reads held between a watch's or poll's start and this test's
        /// release, so another read can overtake them. Served in call order.
        gated_checks: Mutex<VecDeque<GatedChecks>>,
    }

    struct GatedChecks {
        value: ForgeChecks,
        started: tokio::sync::oneshot::Sender<()>,
        release: tokio::sync::oneshot::Receiver<()>,
    }

    impl MockSource {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                state: Mutex::new(MockState {
                    pr: detail(ForgePrState::Open, "sha-1", ForgeMergeable::Mergeable),
                    checks: checks(
                        "sha-1",
                        vec![check(
                            "build",
                            ForgeCheckStatus::InProgress,
                            Some(true),
                            None,
                        )],
                    ),
                    comments: comments(Vec::new(), Vec::new()),
                    error: None,
                    checks_error: None,
                    signals: PrWatchSignals::default(),
                    signals_error: None,
                    get_pr_calls: 0,
                    get_pr_reads: Vec::new(),
                    check_calls: 0,
                    priorities: Vec::new(),
                }),
                logins: Mutex::new(HashMap::from([("acct_1".into(), "me".into())])),
                gated_checks: Mutex::new(VecDeque::new()),
            })
        }

        /// Holds the next checks read with the current body until released.
        ///
        /// Each call queues one read; reads take their gates in call order.
        /// The caller gets a signal when that read is waiting and a sender
        /// that lets it finish, so another read can be run in between.
        fn gate_next_checks(
            &self,
        ) -> (
            tokio::sync::oneshot::Receiver<()>,
            tokio::sync::oneshot::Sender<()>,
        ) {
            let (started, started_rx) = tokio::sync::oneshot::channel();
            let (release, release_rx) = tokio::sync::oneshot::channel();
            let value = self.state().checks.clone();
            self.gated_checks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push_back(GatedChecks {
                    value,
                    started,
                    release: release_rx,
                });
            (started_rx, release)
        }

        fn state(&self) -> std::sync::MutexGuard<'_, MockState> {
            self.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        }

        fn set(&self, update: impl FnOnce(&mut MockState)) {
            update(&mut self.state());
        }

        fn get_pr_calls(&self) -> usize {
            self.state().get_pr_calls
        }

        fn check_calls(&self) -> usize {
            self.state().check_calls
        }

        fn reset_calls(&self) {
            let mut state = self.state();
            state.get_pr_calls = 0;
            state.check_calls = 0;
        }

        /// Models an account whose forge never reported a login.
        fn forget_logins(&self) {
            self.logins
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clear();
        }
    }

    #[async_trait]
    impl PrSource for MockSource {
        async fn resolve_account(
            &self,
            _account_id: Option<&str>,
            _repo: &ForgeRepoRef,
        ) -> Result<String, PrSourceError> {
            Ok("acct_1".into())
        }

        fn account_login(&self, account_id: &str) -> Option<String> {
            self.logins
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(account_id)
                .cloned()
        }

        async fn get_pr(
            &self,
            account_id: &str,
            _repo: &ForgeRepoRef,
            number: u32,
        ) -> Result<ForgePullRequest, PrSourceError> {
            let mut state = self.state();
            state.get_pr_calls += 1;
            state.get_pr_reads.push((account_id.to_owned(), number));
            state.priorities.push(rein_forge::current_priority());
            if let Some(error) = &state.error {
                return Err(error.clone());
            }
            Ok(state.pr.clone())
        }

        async fn list_comments(
            &self,
            _account_id: &str,
            _repo: &ForgeRepoRef,
            _number: u32,
        ) -> Result<ForgeCommentPage, PrSourceError> {
            let mut state = self.state();
            state.priorities.push(rein_forge::current_priority());
            if let Some(error) = &state.error {
                return Err(error.clone());
            }
            Ok(state.comments.clone())
        }

        async fn list_checks(
            &self,
            _account_id: &str,
            _repo: &ForgeRepoRef,
            _number: u32,
        ) -> Result<ForgeChecks, PrSourceError> {
            let gate = self
                .gated_checks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .pop_front();
            if let Some(GatedChecks {
                value,
                started,
                release,
            }) = gate
            {
                let _ = started.send(());
                let _ = release.await;
                return Ok(value);
            }
            let mut state = self.state();
            state.check_calls += 1;
            state.priorities.push(rein_forge::current_priority());
            if let Some(error) = state.checks_error.as_ref().or(state.error.as_ref()) {
                return Err(error.clone());
            }
            Ok(state.checks.clone())
        }

        async fn watch_signals(
            &self,
            _account_id: &str,
            _repo: &ForgeRepoRef,
            _number: u32,
        ) -> Result<PrWatchSignals, PrSourceError> {
            let state = self.state();
            match &state.signals_error {
                Some(error) => Err(error.clone()),
                None => Ok(state.signals.clone()),
            }
        }
    }

    #[derive(Default)]
    struct MockSink {
        active: Mutex<HashSet<String>>,
        titles: Mutex<HashMap<String, String>>,
        wakes: Mutex<Vec<(String, String)>>,
        /// The grant each delivered wake carried.
        wake_grants: Mutex<Vec<Option<WatchGrant>>>,
        fail_wakes: Mutex<usize>,
        /// One specific wake attempt (1-based) that fails.
        fail_wake_at: Mutex<Option<usize>>,
        wake_attempts: Mutex<usize>,
        /// The next wake held between its start and this test's release, so a
        /// re-watch can complete while delivery is in flight.
        gated_wake: Mutex<Option<GatedWake>>,
        /// Every row brief published, in order (ADR-112).
        briefs: Mutex<Vec<(String, Option<ThreadPullRequestBrief>)>>,
    }

    struct GatedWake {
        started: tokio::sync::oneshot::Sender<()>,
        release: tokio::sync::oneshot::Receiver<()>,
    }

    impl MockSink {
        fn add(&self, thread_id: &ThreadId) {
            self.active
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(thread_id.as_str().to_owned());
            self.titles
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(thread_id.as_str().to_owned(), "Watch the PR".into());
        }

        fn deactivate(&self, thread_id: &ThreadId) {
            self.active
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(thread_id.as_str());
        }

        fn last_brief(&self, thread_id: &ThreadId) -> Option<Option<ThreadPullRequestBrief>> {
            self.briefs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .iter()
                .rev()
                .find(|(id, _)| id == thread_id.as_str())
                .map(|(_, brief)| brief.clone())
        }

        fn wakes(&self) -> Vec<(String, String)> {
            self.wakes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        }

        fn wake_grants(&self) -> Vec<Option<WatchGrant>> {
            self.wake_grants
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        }

        fn fail_next_wakes(&self, count: usize) {
            *self
                .fail_wakes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = count;
        }

        /// Fails exactly the given wake attempt (1-based).
        fn fail_wake_at(&self, attempt: usize) {
            *self
                .fail_wake_at
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(attempt);
        }

        /// Holds the next wake until the returned sender releases it, and
        /// signals the returned receiver when the delivery is waiting.
        fn gate_next_wake(
            &self,
        ) -> (
            tokio::sync::oneshot::Receiver<()>,
            tokio::sync::oneshot::Sender<()>,
        ) {
            let (started, started_rx) = tokio::sync::oneshot::channel();
            let (release, release_rx) = tokio::sync::oneshot::channel();
            *self
                .gated_wake
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(GatedWake {
                started,
                release: release_rx,
            });
            (started_rx, release)
        }
    }

    #[async_trait]
    impl PrWakeSink for MockSink {
        async fn pull_request_state(
            &self,
            thread_id: &ThreadId,
            brief: Option<ThreadPullRequestBrief>,
        ) {
            self.briefs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push((thread_id.as_str().to_owned(), brief));
        }

        async fn thread_title(&self, thread_id: &ThreadId) -> Option<String> {
            self.titles
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(thread_id.as_str())
                .cloned()
        }

        async fn is_active(&self, thread_id: &ThreadId) -> bool {
            self.active
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .contains(thread_id.as_str())
        }

        async fn wake(
            &self,
            thread_id: &ThreadId,
            message: String,
            grant: Option<WatchGrant>,
        ) -> Result<(), WakeError> {
            let gate = self
                .gated_wake
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
            if let Some(GatedWake { started, release }) = gate {
                let _ = started.send(());
                let _ = release.await;
            }
            let attempt = {
                let mut attempts = self
                    .wake_attempts
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                *attempts += 1;
                *attempts
            };
            let fail_here = *self
                .fail_wake_at
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                == Some(attempt);
            let mut remaining = self
                .fail_wakes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if *remaining > 0 {
                *remaining -= 1;
                return Err(WakeError::Retry("the thread could not be woken".into()));
            }
            if fail_here {
                return Err(WakeError::Retry("the thread could not be woken".into()));
            }
            self.wakes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push((thread_id.as_str().to_owned(), message));
            self.wake_grants
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(grant);
            Ok(())
        }
    }

    async fn service() -> (Arc<PrLinkService>, Arc<MockSource>, Arc<MockSink>) {
        let journal: Arc<dyn Journal> =
            Arc::new(SqliteJournal::in_memory().await.expect("in-memory journal"));
        service_with_journal(journal)
    }

    fn service_with_journal(
        journal: Arc<dyn Journal>,
    ) -> (Arc<PrLinkService>, Arc<MockSource>, Arc<MockSink>) {
        let source = MockSource::new();
        let sink = Arc::new(MockSink::default());
        let service = PrLinkService::new(journal, source.clone(), sink.clone());
        (service, source, sink)
    }

    #[tokio::test]
    async fn a_link_publishes_the_newest_pr_with_the_reads_state() {
        let (service, _source, sink) = service().await;
        let thread_id = thread("thr_row");
        sink.add(&thread_id);

        service
            .link_known(&thread_id, "acct_1", &repo(), 7)
            .await
            .expect("link known");
        let unread = sink
            .last_brief(&thread_id)
            .flatten()
            .expect("the row shows the link");
        assert_eq!(unread.number, 7);
        assert_eq!(unread.repo, "rein/api");
        assert_eq!(unread.state, None, "no read was made, so no state is shown");

        service
            .link(&thread_id, Some("acct_1"), &repo(), 7)
            .await
            .expect("link");
        let read = sink.last_brief(&thread_id).flatten().expect("brief");
        assert_eq!(read.state, Some(ForgePrState::Open), "the read's state");
        assert_eq!(read.checks, Some(ForgeChecksState::Unknown));
        assert_eq!(
            read.web_url.as_deref(),
            Some("https://github.com/rein/api/pull/7")
        );

        // A newer link is the one the row shows; the read of #7 says nothing
        // about it.
        service
            .link_known(&thread_id, "acct_1", &repo(), 8)
            .await
            .expect("link newer");
        let newest = sink.last_brief(&thread_id).flatten().expect("brief");
        assert_eq!(newest.number, 8);
        assert_eq!(newest.state, None);

        service
            .unlink(&thread_id, &repo(), 8)
            .await
            .expect("unlink newer");
        let back = sink.last_brief(&thread_id).flatten().expect("brief");
        assert_eq!(back.number, 7, "the remaining link shows again");
        service
            .unlink(&thread_id, &repo(), 7)
            .await
            .expect("unlink");
        assert_eq!(sink.last_brief(&thread_id), Some(None), "no link, no chip");
    }

    async fn watched(service: &Arc<PrLinkService>, sink: &Arc<MockSink>, thread_id: &ThreadId) {
        sink.add(thread_id);
        service
            .link_known(thread_id, "acct_1", &repo(), 7)
            .await
            .expect("link");
        service.watch(thread_id, &repo(), 7).await.expect("watch");
    }

    /// Settling one thread ends only its own watch, and the auto-settle facts
    /// follow: the settled thread stops reading as watched (but keeps its
    /// link), while another thread watching the same PR keeps its watch.
    #[tokio::test]
    async fn settling_one_thread_ends_only_its_watch_and_its_link_facts_follow() {
        use crate::threads::{LinkFactsSource, SettleHook};

        let (service, _source, sink) = service().await;
        let settled = thread("th_settled");
        let other = thread("th_other");
        let unlinked = thread("th_unlinked");
        watched(&service, &sink, &settled).await;
        watched(&service, &sink, &other).await;
        sink.add(&unlinked);

        let facts = LinkFactsSource::link_facts(&*service, &settled).await;
        assert!(facts.has_link && facts.watched);
        assert!(LinkFactsSource::is_watched(&*service, &settled));
        assert_eq!(
            LinkFactsSource::link_facts(&*service, &unlinked).await,
            rein_core::LinkFacts::default()
        );

        SettleHook::settled(&*service, &settled).await;

        let facts = LinkFactsSource::link_facts(&*service, &settled).await;
        assert!(facts.has_link, "settling keeps the link");
        assert!(!facts.watched, "settling ends the settled thread's watch");
        assert!(!LinkFactsSource::is_watched(&*service, &settled));
        let facts = LinkFactsSource::link_facts(&*service, &other).await;
        assert!(
            facts.watched,
            "the other thread on the same PR keeps watching"
        );
        assert!(service.is_watched(&other));
        // Idempotent, as every settle hook must be.
        SettleHook::settled(&*service, &settled).await;
        assert!(service.is_watched(&other));
    }

    /// Only the scheduled reads (the watch poll and the settle sweep) are
    /// background reads that step aside for the rate-limit reserve; a link,
    /// a list and a watch's first read are someone's own request.
    #[tokio::test]
    async fn only_scheduled_reads_run_in_the_background() {
        use rein_forge::Priority::{Background, Interactive};
        let (service, source, sink) = service().await;
        let thread_id = thread("th_priority");
        sink.add(&thread_id);
        let take = |source: &MockSource| std::mem::take(&mut source.state().priorities);

        service
            .link(&thread_id, None, &repo(), 7)
            .await
            .expect("link");
        assert_eq!(take(&source), [Interactive], "a manual link");
        service.list(&thread_id).await.expect("list");
        assert!(take(&source).iter().all(|p| *p == Interactive), "a list");
        service.watch(&thread_id, &repo(), 7).await.expect("watch");
        let baseline = take(&source);
        assert!(!baseline.is_empty());
        assert!(
            baseline.iter().all(|p| *p == Interactive),
            "the watch's first read: {baseline:?}"
        );

        service.poll_once().await;
        let polled = take(&source);
        assert!(!polled.is_empty());
        assert!(
            polled.iter().all(|p| *p == Background),
            "the scheduled poll: {polled:?}"
        );

        service
            .refresh_pull_requests(&thread_id, Utc::now(), false)
            .await;
        assert_eq!(take(&source), [Background], "the settle sweep");
    }

    #[tokio::test]
    async fn links_survive_a_restart() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("journal.db");
        let thread_id = thread("th_link");
        {
            let journal: Arc<dyn Journal> =
                Arc::new(SqliteJournal::connect(&path).await.expect("journal"));
            let (service, _source, sink) = service_with_journal(journal);
            sink.add(&thread_id);
            let pull = service
                .link(&thread_id, None, &repo(), 7)
                .await
                .expect("link");
            assert_eq!(pull.number, 7);
            assert_eq!(pull.summary.expect("summary").title, "Add PR watch");
        }

        let journal: Arc<dyn Journal> =
            Arc::new(SqliteJournal::connect(&path).await.expect("reopen journal"));
        let (service, _source, sink) = service_with_journal(journal);
        sink.add(&thread_id);
        let pulls = service.list(&thread_id).await.expect("list after restart");
        assert_eq!(pulls.len(), 1);
        assert_eq!(pulls[0].repo, repo());
        assert_eq!(pulls[0].number, 7);
        assert!(pulls[0].summary.is_some());
        assert!(!pulls[0].watching);
    }

    /// A watch and its grant survive a restart.
    ///
    /// The watch is work that outlives the daemon: dropping it would stop the
    /// PR notifications, and restoring it without the triple would let its next
    /// wake run at the thread's mode instead of the ceiling it was created
    /// under.
    #[tokio::test]
    async fn a_watch_and_its_grant_survive_a_restart() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("journal.db");
        let thread_id = thread("th_watch_restart");
        let grant = WatchGrant {
            client_id: "client-1".into(),
            family: "family-1".into(),
            ceiling: Some(RuntimeMode::ApprovalRequired),
        };
        {
            let journal: Arc<dyn Journal> =
                Arc::new(SqliteJournal::connect(&path).await.expect("journal"));
            let (service, _source, sink) = service_with_journal(journal);
            sink.add(&thread_id);
            service
                .link_known(&thread_id, "acct_1", &repo(), 7)
                .await
                .expect("link");
            service
                .watch_with_grant(&thread_id, &repo(), 7, Some(grant.clone()))
                .await
                .expect("watch");
        }

        let journal: Arc<dyn Journal> =
            Arc::new(SqliteJournal::connect(&path).await.expect("reopen journal"));
        let (service, source, sink) = service_with_journal(journal);
        sink.add(&thread_id);
        service.restore_watches().await;
        assert_eq!(
            service.watch_grant(&thread_id, &repo(), 7),
            Some(grant.clone()),
            "the restart lost the watch or its grant"
        );

        // The first read after a restart is the restored watcher's baseline.
        service.poll_once().await;
        // The restored watcher still polls, and its wake carries the grant.
        source.set(|state| {
            state.checks = checks(
                "sha-1",
                vec![check(
                    "build",
                    ForgeCheckStatus::Failure,
                    Some(true),
                    Some(3),
                )],
            );
        });
        service.poll_once().await;
        assert_eq!(
            sink.wake_grants(),
            vec![Some(grant)],
            "the restored watch woke without its grant"
        );
    }

    /// A snapshot taken before a watch ended cannot overwrite the newer one.
    ///
    /// Without ordering, the older persist could finish after the unwatch's,
    /// leaving a watch in the journal that a restart would bring back.
    #[tokio::test]
    async fn a_stale_watch_snapshot_cannot_resurrect_a_removed_watch() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("journal.db");
        let journal: Arc<dyn Journal> =
            Arc::new(SqliteJournal::connect(&path).await.expect("journal"));
        let (service, _source, sink) = service_with_journal(Arc::clone(&journal));
        let thread_id = thread("th_watch_order");
        watched(&service, &sink, &thread_id).await;

        // The older persist has snapshotted the watch and is held before its
        // write.
        let pause = service.pause_next_persist();
        let older = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.persist_watches().await }
        });
        pause.arrived().await;
        // The watch ends in memory while that snapshot waits.
        service.lock_watches().prs.clear();
        let newer = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.persist_watches().await }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        pause.release();
        older.await.expect("join the older persist");
        newer.await.expect("join the newer persist");

        let rows = journal.pr_watches().await.expect("read the saved watches");
        assert!(
            rows.is_empty(),
            "the older snapshot overwrote the removed watch: {rows:?}"
        );
    }

    #[tokio::test]
    async fn a_link_can_be_removed_and_is_reverse_listed() {
        let (service, _source, sink) = service().await;
        let thread_id = thread("th_link");
        sink.add(&thread_id);
        service
            .link(&thread_id, None, &repo(), 7)
            .await
            .expect("link");
        let threads = service.list_for_pr(&repo(), 7).await.expect("reverse");
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].thread_id, thread_id);
        assert_eq!(threads[0].title, "Watch the PR");

        service
            .unlink(&thread_id, &repo(), 7)
            .await
            .expect("unlink");
        assert!(service.list(&thread_id).await.expect("list").is_empty());
        assert!(
            service
                .list_for_pr(&repo(), 7)
                .await
                .expect("reverse")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn failed_checks_wake_once_with_a_link() {
        let (service, source, sink) = service().await;
        let thread_id = thread("th_checks");
        watched(&service, &sink, &thread_id).await;

        source.set(|state| {
            state.checks = checks(
                "sha-1",
                vec![check(
                    "build",
                    ForgeCheckStatus::Failure,
                    Some(true),
                    Some(3),
                )],
            );
        });
        service.poll_once().await;
        let wakes = sink.wakes();
        assert_eq!(wakes.len(), 1, "{wakes:?}");
        assert!(wakes[0].1.contains("Checks failed"));
        assert!(wakes[0].1.contains("build"));
        assert!(wakes[0].1.contains("https://github.com/rein/api/pull/7"));

        // The same state is not news twice.
        service.poll_once().await;
        assert_eq!(sink.wakes().len(), 1);
    }

    #[tokio::test]
    async fn a_gitlab_cancellation_wakes_once_after_cleanup_finishes() {
        use rein_forge::{Forge, GitLabClient};
        use serde_json::json;
        use wiremock::matchers::path_regex;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let client = GitLabClient::new(&server.uri(), "", 120).unwrap();
        let gitlab = ForgeRepoRef {
            forge: rein_protocol::ForgeKind::GitLab,
            base_url: server.uri(),
            ..repo()
        };
        Mock::given(path_regex(r"/merge_requests/7$"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "sha": "sha-1", "head_pipeline": {"id": 77}
            })))
            .mount(&server)
            .await;
        let (service, source, sink) = service().await;
        watched(&service, &sink, &thread("th_cancel")).await;
        for (status, finished, wakes) in [
            ("canceling", None, 0),
            ("canceled", Some("2026-01-01T00:00:03Z"), 1),
            ("canceled", Some("2026-01-01T00:00:03Z"), 1),
        ] {
            let _jobs = Mock::given(path_regex(r"/pipelines/77/jobs$"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
                    "name": "build", "status": status, "allow_failure": false,
                    "finished_at": finished
                }])))
                .mount_as_scoped(&server)
                .await;
            let checks = client.list_checks(&gitlab, 7).await.unwrap();
            source.set(|state| state.checks = checks);
            service.poll_once().await;
            assert_eq!(sink.wakes().len(), wakes);
        }
        assert!(sink.wakes()[0].1.contains("Checks failed"));
    }

    #[tokio::test]
    async fn passing_required_checks_wake_once() {
        let (service, source, sink) = service().await;
        let thread_id = thread("th_required");
        watched(&service, &sink, &thread_id).await;

        source.set(|state| {
            state.checks = checks(
                "sha-1",
                vec![check(
                    "build",
                    ForgeCheckStatus::Success,
                    Some(true),
                    Some(3),
                )],
            );
        });
        service.poll_once().await;
        let wakes = sink.wakes();
        assert_eq!(wakes.len(), 1, "{wakes:?}");
        assert!(wakes[0].1.contains("required checks passed"));

        service.poll_once().await;
        assert_eq!(sink.wakes().len(), 1);
    }

    #[tokio::test]
    async fn passing_checks_leave_required_unknown_when_the_forge_cannot_say() {
        let (service, source, sink) = service().await;
        let thread_id = thread("th_required_unknown");
        watched(&service, &sink, &thread_id).await;

        source.set(|state| {
            state.checks = checks(
                "sha-1",
                vec![check("build", ForgeCheckStatus::Success, None, Some(3))],
            );
        });
        service.poll_once().await;
        let wakes = sink.wakes();
        assert_eq!(wakes.len(), 1, "{wakes:?}");
        assert!(wakes[0].1.contains("The only check reported so far passed"));
        assert!(wakes[0].1.contains("is unknown"), "{wakes:?}");
        assert!(
            !wakes[0].1.contains("required checks passed"),
            "an unknown requirement must not read as met: {wakes:?}"
        );

        service.poll_once().await;
        assert_eq!(sink.wakes().len(), 1);
    }

    #[tokio::test]
    async fn other_checks_finishing_after_a_failure_wake_once() {
        let (service, source, sink) = service().await;
        let thread_id = thread("th_finish");
        source.set(|state| {
            state.checks = checks(
                "sha-1",
                vec![
                    check("build", ForgeCheckStatus::InProgress, Some(true), None),
                    check("test", ForgeCheckStatus::InProgress, Some(false), None),
                ],
            );
        });
        watched(&service, &sink, &thread_id).await;

        source.set(|state| {
            state.checks = checks(
                "sha-1",
                vec![
                    check("build", ForgeCheckStatus::Failure, Some(true), Some(3)),
                    check("test", ForgeCheckStatus::InProgress, Some(false), None),
                ],
            );
        });
        service.poll_once().await;
        assert_eq!(sink.wakes().len(), 1);
        assert!(sink.wakes()[0].1.contains("Checks failed"));

        source.set(|state| {
            state.checks = checks(
                "sha-1",
                vec![
                    check("build", ForgeCheckStatus::Failure, Some(true), Some(3)),
                    check("test", ForgeCheckStatus::Success, Some(false), Some(4)),
                ],
            );
        });
        service.poll_once().await;
        let wakes = sink.wakes();
        assert_eq!(wakes.len(), 2, "{wakes:?}");
        assert!(wakes[1].1.contains("other checks"));
        assert!(wakes[1].1.contains("1 passed, 1 failed"));

        service.poll_once().await;
        assert_eq!(sink.wakes().len(), 2);
    }

    #[tokio::test]
    async fn comments_and_reviews_from_others_wake_once_but_own_do_not() {
        let (service, source, sink) = service().await;
        let thread_id = thread("th_comments");
        watched(&service, &sink, &thread_id).await;

        source.set(|state| {
            state.comments = comments(
                vec![comment("c1", "alice", "Looks good")],
                vec![ForgeReview {
                    author: "bob".into(),
                    state: ForgeReviewState::ChangesRequested,
                    submitted_at: Some(at(5)),
                    body: Some("Please add a test".into()),
                }],
            );
        });
        service.poll_once().await;
        let wakes = sink.wakes();
        assert_eq!(wakes.len(), 1, "{wakes:?}");
        assert!(wakes[0].1.contains("alice commented"));
        assert!(wakes[0].1.contains("bob left a review"));
        assert!(wakes[0].1.contains("changes requested"));

        // My own comment is never news.
        source.set(|state| {
            state.comments = comments(
                vec![
                    comment("c1", "alice", "Looks good"),
                    comment("c2", "me", "Thanks"),
                ],
                Vec::new(),
            );
        });
        service.poll_once().await;
        assert_eq!(sink.wakes().len(), 1);

        // The same comments are not reported again.
        service.poll_once().await;
        assert_eq!(sink.wakes().len(), 1);
    }

    #[tokio::test]
    async fn a_new_conflict_wakes_once() {
        let (service, source, sink) = service().await;
        let thread_id = thread("th_conflict");
        watched(&service, &sink, &thread_id).await;

        source.set(|state| {
            state.pr = detail(ForgePrState::Open, "sha-1", ForgeMergeable::Conflicting);
        });
        service.poll_once().await;
        assert_eq!(sink.wakes().len(), 1);
        assert!(sink.wakes()[0].1.contains("merge conflicts"));

        service.poll_once().await;
        assert_eq!(sink.wakes().len(), 1);
    }

    #[tokio::test]
    async fn merging_wakes_once_and_ends_the_watch() {
        let (service, source, sink) = service().await;
        let thread_id = thread("th_merge");
        watched(&service, &sink, &thread_id).await;

        source.set(|state| {
            state.pr = detail(ForgePrState::Merged, "sha-1", ForgeMergeable::Mergeable);
        });
        service.poll_once().await;
        let wakes = sink.wakes();
        assert_eq!(wakes.len(), 1, "{wakes:?}");
        assert!(wakes[0].1.contains("was merged"));
        assert!(wakes[0].1.contains("watch has ended"));
        assert!(service.watching_threads(&repo(), 7).is_empty());

        source.set(|state| {
            state.comments = comments(vec![comment("c9", "alice", "after")], Vec::new());
        });
        service.poll_once().await;
        assert_eq!(sink.wakes().len(), 1);
        // The link survives the watch ending.
        assert_eq!(service.list(&thread_id).await.expect("list").len(), 1);
    }

    #[tokio::test]
    async fn watching_a_pr_that_is_already_merged_ends_at_once() {
        let (service, source, sink) = service().await;
        let thread_id = thread("th_merged_first");
        source.set(|state| {
            state.pr = detail(ForgePrState::Merged, "sha-1", ForgeMergeable::Mergeable);
        });
        watched(&service, &sink, &thread_id).await;

        // Nothing can change on a merged PR, so the watch never starts.
        assert!(service.watching_threads(&repo(), 7).is_empty());
        service.poll_once().await;
        assert!(sink.wakes().is_empty());
        assert_eq!(service.list(&thread_id).await.expect("list").len(), 1);
    }

    #[tokio::test]
    async fn closing_wakes_and_ends_the_watch() {
        let (service, source, sink) = service().await;
        let thread_id = thread("th_close");
        watched(&service, &sink, &thread_id).await;

        source.set(|state| {
            state.pr = detail(ForgePrState::Closed, "sha-1", ForgeMergeable::Mergeable);
        });
        service.poll_once().await;
        let wakes = sink.wakes();
        assert_eq!(wakes.len(), 1);
        assert!(wakes[0].1.contains("closed without merging"));
        assert!(service.watching_threads(&repo(), 7).is_empty());
    }

    #[tokio::test]
    async fn ten_comment_only_wakes_end_the_watch() {
        let (service, source, sink) = service().await;
        let thread_id = thread("th_comments_end");
        watched(&service, &sink, &thread_id).await;

        for index in 0..MAX_COMMENT_ONLY_WAKES {
            source.set(|state| {
                state.comments = comments(
                    vec![comment(
                        &format!("c{index}"),
                        "alice",
                        &format!("comment {index}"),
                    )],
                    Vec::new(),
                );
            });
            service.poll_once().await;
        }
        assert_eq!(sink.wakes().len(), MAX_COMMENT_ONLY_WAKES as usize);
        assert!(service.watching_threads(&repo(), 7).is_empty());
    }

    #[tokio::test]
    async fn eight_failed_reads_end_the_watch() {
        let (service, source, sink) = service().await;
        let thread_id = thread("th_fail_reads");
        watched(&service, &sink, &thread_id).await;

        source.set(|state| {
            state.error = Some(PrSourceError::Other("network down".into()));
        });
        for _ in 0..MAX_FAILED_READS {
            service.poll_once().await;
        }
        assert!(service.watching_threads(&repo(), 7).is_empty());
        assert!(sink.wakes().is_empty());
    }

    #[tokio::test]
    async fn a_rate_limit_pauses_instead_of_counting_failed_reads() {
        let (service, source, sink) = service().await;
        let thread_id = thread("th_rate_limit");
        watched(&service, &sink, &thread_id).await;

        source.set(|state| {
            state.error = Some(PrSourceError::RateLimited {
                retry_after: Some(60),
            });
        });
        for _ in 0..(MAX_FAILED_READS + 4) {
            service.poll_once().await;
        }
        assert_eq!(service.watching_threads(&repo(), 7).len(), 1);
        assert!(sink.wakes().is_empty());
    }

    #[tokio::test]
    async fn two_threads_on_one_pr_share_one_poll() {
        let (service, source, sink) = service().await;
        let first = thread("th_shared_a");
        let second = thread("th_shared_b");
        watched(&service, &sink, &first).await;
        watched(&service, &sink, &second).await;

        source.reset_calls();
        source.set(|state| {
            state.checks = checks(
                "sha-1",
                vec![check(
                    "build",
                    ForgeCheckStatus::Failure,
                    Some(true),
                    Some(3),
                )],
            );
        });
        service.poll_once().await;

        assert_eq!(source.get_pr_calls(), 1);
        assert_eq!(source.check_calls(), 1);
        let wakes = sink.wakes();
        assert_eq!(wakes.len(), 2, "{wakes:?}");
        assert_eq!(
            wakes
                .iter()
                .map(|(thread, _)| thread.as_str())
                .collect::<HashSet<_>>(),
            HashSet::from(["th_shared_a", "th_shared_b"])
        );
    }

    #[tokio::test]
    async fn a_new_watcher_does_not_swallow_the_change_an_older_watcher_has_not_seen() {
        let (service, source, sink) = service().await;
        let first = thread("th_per_watch_a");
        let second = thread("th_per_watch_b");
        watched(&service, &sink, &first).await;

        // The check fails after the first watcher's baseline.
        source.set(|state| {
            state.checks = checks(
                "sha-1",
                vec![check(
                    "build",
                    ForgeCheckStatus::Failure,
                    Some(true),
                    Some(3),
                )],
            );
        });

        // A second thread starts watching before the next poll. It starts from
        // the current snapshot, but it must not take the first thread's
        // baseline with it.
        watched(&service, &sink, &second).await;
        service.poll_once().await;

        let wakes = sink.wakes();
        assert_eq!(wakes.len(), 1, "{wakes:?}");
        assert_eq!(wakes[0].0, "th_per_watch_a");
        assert!(wakes[0].1.contains("Checks failed"));

        // Each watcher hears it exactly once.
        service.poll_once().await;
        assert_eq!(sink.wakes().len(), 1);
    }

    #[tokio::test]
    async fn re_watching_from_one_thread_leaves_the_other_threads_baseline_alone() {
        let (service, source, sink) = service().await;
        let first = thread("th_rewatch_a");
        let second = thread("th_rewatch_b");
        watched(&service, &sink, &first).await;
        watched(&service, &sink, &second).await;

        source.set(|state| {
            state.checks = checks(
                "sha-1",
                vec![check(
                    "build",
                    ForgeCheckStatus::Failure,
                    Some(true),
                    Some(3),
                )],
            );
        });

        // The first thread watches again before the poll. Its fresh baseline
        // starts now, but the second thread still has not seen the failure.
        service.watch(&first, &repo(), 7).await.expect("re-watch");
        service.poll_once().await;

        let wakes = sink.wakes();
        assert_eq!(wakes.len(), 1, "{wakes:?}");
        assert_eq!(wakes[0].0, "th_rewatch_b");

        // The re-watch does not repeat news for the thread that restarted.
        service.poll_once().await;
        assert_eq!(sink.wakes().len(), 1);
    }

    /// A wake turn that re-watches without the triple keeps the watch's grant.
    ///
    /// The wake runs as the grant's turn, so a `watch_pull_request` inside it
    /// names the same grant. A wake turn that lost it must still not clear the
    /// grant the watch was created under: after this, the watch would run
    /// uncapped and outlive a revocation.
    #[tokio::test]
    async fn a_re_watch_without_a_grant_keeps_the_watch_grant() {
        let (service, source, sink) = service().await;
        let thread_id = thread("th_watch_grant");
        sink.add(&thread_id);
        service
            .link_known(&thread_id, "acct_1", &repo(), 7)
            .await
            .expect("link");
        let grant = WatchGrant {
            client_id: "client-1".into(),
            family: "family-1".into(),
            ceiling: Some(RuntimeMode::ApprovalRequired),
        };
        service
            .watch_with_grant(&thread_id, &repo(), 7, Some(grant.clone()))
            .await
            .expect("watch");
        // The re-watch the wake turn makes, with no grant of its own.
        service
            .watch_with_grant(&thread_id, &repo(), 7, None)
            .await
            .expect("re-watch");

        source.set(|state| {
            state.checks = checks(
                "sha-1",
                vec![check(
                    "build",
                    ForgeCheckStatus::Failure,
                    Some(true),
                    Some(3),
                )],
            );
        });
        service.poll_once().await;

        assert_eq!(
            sink.wake_grants(),
            vec![Some(grant)],
            "the wake carried no grant after the re-watch"
        );
    }

    /// The wake turn carries the watch's grant into its own dispatch.
    ///
    /// A wake is a turn like any other work that can create more work: a
    /// `watch_pull_request` inside it must see the same triple, or the re-watch
    /// stores no grant and the next wake runs uncapped.
    #[tokio::test]
    async fn the_wake_turn_carries_the_watch_grant() {
        use rein_harness::FakeHarness;
        use rein_protocol::{HostId, OutsideAgentLevel, WorkGrant};

        use crate::harnesses::StaticHarnessCatalog;
        use crate::threads::{NewThread, ThreadManagerOptions};

        struct StoreAuthority(Arc<OAuthStore>);
        impl crate::threads::GrantAuthority for StoreAuthority {
            fn family_is_live(&self, family: &str) -> bool {
                self.0.grant_is_live(family)
            }
        }

        let dir = tempfile::tempdir().expect("tempdir");
        let host = HostId::new("host_test");
        let store = Arc::new(OAuthStore::open(dir.path()).expect("store"));
        store.set_enabled(true).expect("turn on");
        let client = store
            .register_client(None, &["http://localhost:1455/cb".into()])
            .expect("register");
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk".to_owned();
        let pending = store
            .begin_authorization(
                &client.client_id,
                "http://localhost:1455/cb",
                None,
                &crate::mcp_server::url::s256(&verifier),
                None,
            )
            .expect("begin");
        let redirect = store
            .approve(&pending.id, OutsideAgentLevel::Supervised)
            .expect("approve");
        let code = url::Url::parse(&redirect.location)
            .expect("url")
            .query_pairs()
            .find(|(key, _)| key == "code")
            .map(|(_, value)| value.to_string())
            .expect("code");
        let pair = store
            .exchange_code(&code, &verifier, &client.client_id, None, None)
            .expect("exchange");
        let grant = store
            .verify_access(&pair.access_token, None)
            .expect("grant");
        let work = WorkGrant {
            client_id: grant.client_id.clone(),
            family: grant.family.clone(),
            ceiling: Some(RuntimeMode::ApprovalRequired),
        };

        let (harness, _completion) = FakeHarness::new().with_later_completion_gate();
        let manager = Arc::new(
            ThreadManager::open(
                Arc::new(SqliteJournal::in_memory().await.expect("journal")),
                Arc::new(StaticHarnessCatalog::with(Arc::new(harness))),
                host.clone(),
                ThreadManagerOptions {
                    tick_interval: Duration::from_secs(3600),
                    ..ThreadManagerOptions::default()
                },
                None,
            )
            .await
            .expect("manager"),
        );
        manager.set_grant_authority(Arc::new(StoreAuthority(Arc::clone(&store))));
        let created = manager
            .create_thread(NewThread {
                thread_id: None,
                parent_thread_id: None,
                subagent_id: None,
                host,
                harness: rein_protocol::HarnessKind::ClaudeCode,
                agent_id: None,
                workspace_path: dir.path().display().to_string(),
                model: "default".into(),
                prompt: "first".into(),
                attachments: Vec::new(),
                runtime_mode: RuntimeMode::ApprovalRequired,
                reasoning_effort: None,
                fast: false,
                worktree: None,
                start_from_origin: false,
                chat: false,
                start_id: None,
            })
            .await
            .expect("create");
        // The first turn completes; the wake's own completion is held.
        tokio::time::sleep(Duration::from_millis(100)).await;

        let sink = ThreadWakeSink::new(Arc::clone(&manager), Arc::clone(&store));
        sink.wake(
            &created.thread_id,
            "a check changed".into(),
            Some(WatchGrant {
                client_id: work.client_id.clone(),
                family: work.family.clone(),
                ceiling: work.ceiling,
            }),
        )
        .await
        .expect("wake");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut active = None;
        while std::time::Instant::now() < deadline {
            active = manager.active_turn_grant(&created.thread_id).await;
            if active.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            active,
            Some(work),
            "the wake turn did not carry the watch's grant"
        );
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn another_threads_watch_does_not_clear_a_rate_limit_pause() {
        let (service, source, sink) = service().await;
        let first = thread("th_pause_a");
        let second = thread("th_pause_b");
        watched(&service, &sink, &first).await;

        source.set(|state| {
            state.error = Some(PrSourceError::RateLimited {
                retry_after: Some(60),
            });
        });
        service.poll_once().await;

        watched(&service, &sink, &second).await;

        // The pause belongs to the account and the PR, not to one thread.
        source.set(|state| state.error = None);
        source.reset_calls();
        service.poll_once().await;
        assert_eq!(
            source.get_pr_calls(),
            0,
            "a new watch must not clear the poller's pause"
        );
    }

    #[tokio::test]
    async fn a_shrinking_failure_set_is_not_a_new_failure() {
        let (service, source, sink) = service().await;
        let thread_id = thread("th_shrink");
        source.set(|state| {
            state.checks = checks(
                "sha-1",
                vec![
                    check("build", ForgeCheckStatus::Failure, Some(false), Some(3)),
                    check("lint", ForgeCheckStatus::Failure, Some(false), Some(4)),
                ],
            );
        });
        watched(&service, &sink, &thread_id).await;

        // Lint was re-run and passed; build still fails. That is not a new
        // failure, so the agent is not woken again.
        source.set(|state| {
            state.checks = checks(
                "sha-1",
                vec![
                    check("build", ForgeCheckStatus::Failure, Some(false), Some(3)),
                    check("lint", ForgeCheckStatus::Success, Some(false), Some(5)),
                ],
            );
        });
        service.poll_once().await;
        assert!(sink.wakes().is_empty(), "{:?}", sink.wakes());
    }

    #[tokio::test]
    async fn a_read_with_no_checks_does_not_replay_a_known_failure() {
        let (service, source, sink) = service().await;
        let thread_id = thread("th_empty_read");
        watched(&service, &sink, &thread_id).await;

        let failed = || {
            checks(
                "sha-1",
                vec![check(
                    "build",
                    ForgeCheckStatus::Failure,
                    Some(true),
                    Some(3),
                )],
            )
        };
        source.set(|state| state.checks = failed());
        service.poll_once().await;
        assert_eq!(sink.wakes().len(), 1);

        // Branch protection can pad an empty read with an expected build.
        // Neither that nor a completely empty read can erase the failure.
        let mut expected = check("build", ForgeCheckStatus::Queued, Some(true), None);
        expected.expected = Some(true);
        source.set(|state| state.checks = checks("sha-1", vec![expected]));
        service.poll_once().await;
        source.set(|state| state.checks = failed());
        service.poll_once().await;
        assert_eq!(sink.wakes().len(), 1);

        source.set(|state| state.checks = checks("sha-1", Vec::new()));
        service.poll_once().await;
        source.set(|state| state.checks = failed());
        service.poll_once().await;
        let wakes = sink.wakes();
        assert_eq!(wakes.len(), 1, "{wakes:?}");
    }

    #[tokio::test]
    async fn a_read_with_no_checks_does_not_say_the_checks_finished() {
        let (service, source, sink) = service().await;
        let thread_id = thread("th_empty_finish");
        source.set(|state| {
            state.checks = checks(
                "sha-1",
                vec![
                    check("build", ForgeCheckStatus::Failure, Some(true), Some(3)),
                    check("test", ForgeCheckStatus::InProgress, Some(true), None),
                ],
            );
        });
        watched(&service, &sink, &thread_id).await;

        // `test` is still running; a read that lists nothing must not read as
        // "the other checks finished".
        source.set(|state| state.checks = checks("sha-1", Vec::new()));
        service.poll_once().await;
        assert!(sink.wakes().is_empty(), "{:?}", sink.wakes());

        // An expected row must preserve the failure flag too.
        let mut expected = check("build", ForgeCheckStatus::Queued, Some(true), None);
        expected.expected = Some(true);
        source.set(|state| state.checks = checks("sha-1", vec![expected]));
        service.poll_once().await;
        assert!(sink.wakes().is_empty());

        // When `test` really finishes, that is the one wake.
        source.set(|state| {
            state.checks = checks(
                "sha-1",
                vec![
                    check("build", ForgeCheckStatus::Failure, Some(true), Some(3)),
                    check("test", ForgeCheckStatus::Success, Some(true), Some(5)),
                ],
            );
        });
        service.poll_once().await;
        let wakes = sink.wakes();
        assert_eq!(wakes.len(), 1, "{wakes:?}");
        assert!(wakes[0].1.contains("other checks"), "{wakes:?}");
    }

    #[tokio::test]
    async fn losing_a_rule_source_cannot_announce_that_required_checks_passed() {
        let (service, source, sink) = service().await;
        let build = check("build", ForgeCheckStatus::Success, Some(true), Some(3));
        let mut expected = check("test", ForgeCheckStatus::Queued, Some(true), None);
        expected.expected = Some(true);
        source.set(|state| state.checks = checks("sha-1", vec![build.clone(), expected]));
        watched(&service, &sink, &thread("th_rule_outage")).await;

        source.set(|state| {
            state.checks = checks("sha-1", vec![build]);
            state.checks_error = Some(PrSourceError::Other("rules returned HTTP 502".into()));
        });
        service.poll_once().await;
        assert!(sink.wakes().is_empty());
        source.set(|state| {
            state.checks_error = None;
            let test = check("test", ForgeCheckStatus::Success, Some(true), Some(4));
            state.checks = checks("sha-1", vec![state.checks.checks[0].clone(), test]);
        });
        service.poll_once().await;
        assert_eq!(sink.wakes().len(), 1);
        assert!(sink.wakes()[0].1.contains("required checks passed"));
    }

    #[tokio::test]
    async fn a_rule_blip_cannot_say_the_other_checks_finished_early_or_twice() {
        // Gitea: `build` failed and the required `deploy-?` has not
        // reported. One poll loses the rule read (a 502 on the branch, a 403
        // on the admin-only fallback); the forge fails that read instead of
        // dropping the placeholder.
        let (service, source, sink) = service().await;
        let build = check("build", ForgeCheckStatus::Failure, Some(true), Some(3));
        let mut expected = check("deploy-?", ForgeCheckStatus::Queued, Some(true), None);
        expected.expected = Some(true);
        let waiting = checks("sha-1", vec![build.clone(), expected]);
        source.set(|state| state.checks = waiting.clone());
        watched(&service, &sink, &thread("th_gitea_rule_blip")).await;

        source.set(|state| {
            state.checks = checks("sha-1", vec![build.clone()]);
            state.checks_error = Some(PrSourceError::Other("Gitea returned HTTP 502".into()));
        });
        service.poll_once().await;
        source.set(|state| {
            state.checks_error = None;
            state.checks = waiting.clone();
        });
        service.poll_once().await;
        assert!(sink.wakes().is_empty(), "{:?}", sink.wakes());

        // `deploy-1` really finishes: that is the one wake.
        source.set(|state| {
            let deploy = check("deploy-1", ForgeCheckStatus::Success, Some(true), Some(5));
            state.checks = checks("sha-1", vec![build.clone(), deploy]);
        });
        service.poll_once().await;
        service.poll_once().await;
        let wakes = sink.wakes();
        assert_eq!(wakes.len(), 1, "{wakes:?}");
        assert!(wakes[0].1.contains("other checks"), "{wakes:?}");
    }

    #[tokio::test]
    async fn a_flapping_workflow_runs_read_never_revives_a_replaced_cancellation() {
        // GitHub drops a cancelled run a newer run replaced. When the runs
        // read fails, the check read fails too, so the cancellation never
        // comes back as a failure the watch has not seen.
        let (service, source, sink) = service().await;
        let newer = checks(
            "sha-1",
            vec![check(
                "build",
                ForgeCheckStatus::InProgress,
                Some(false),
                None,
            )],
        );
        source.set(|state| state.checks = newer.clone());
        watched(&service, &sink, &thread("th_runs_flap")).await;
        for _ in 0..3 {
            source.set(|state| {
                state.checks_error = Some(PrSourceError::Other(
                    "GitHub returned HTTP 502 for workflow runs".into(),
                ));
            });
            service.poll_once().await;
            source.set(|state| {
                state.checks_error = None;
                state.checks = newer.clone();
            });
            service.poll_once().await;
        }
        assert!(sink.wakes().is_empty(), "{:?}", sink.wakes());
    }

    #[tokio::test]
    async fn a_failed_check_read_keeps_the_baseline_and_wakes_nothing() {
        let (service, source, sink) = service().await;
        let thread_id = thread("th_failed_read");
        source.set(|state| {
            state.checks = checks(
                "sha-1",
                vec![
                    check("build", ForgeCheckStatus::Failure, Some(true), Some(3)),
                    check("test", ForgeCheckStatus::InProgress, Some(true), None),
                ],
            );
        });
        watched(&service, &sink, &thread_id).await;

        source.reset_calls();
        source.set(|state| {
            state.checks_error = Some(PrSourceError::Other("the forge returned HTTP 502".into()));
        });
        service.poll_once().await;
        assert_eq!(source.check_calls(), 1);
        source.set(|state| state.checks_error = None);
        service.poll_once().await;
        assert_eq!(source.check_calls(), 2);
        assert!(sink.wakes().is_empty(), "{:?}", sink.wakes());
    }

    #[tokio::test]
    async fn a_failure_that_is_new_is_named_on_its_own() {
        let (service, source, sink) = service().await;
        let thread_id = thread("th_new_failure");
        source.set(|state| {
            state.checks = checks(
                "sha-1",
                vec![check(
                    "build",
                    ForgeCheckStatus::Failure,
                    Some(false),
                    Some(3),
                )],
            );
        });
        watched(&service, &sink, &thread_id).await;

        source.set(|state| {
            state.checks = checks(
                "sha-1",
                vec![
                    check("build", ForgeCheckStatus::Failure, Some(false), Some(3)),
                    check("lint", ForgeCheckStatus::Failure, Some(false), Some(5)),
                ],
            );
        });
        service.poll_once().await;
        let wakes = sink.wakes();
        assert_eq!(wakes.len(), 1, "{wakes:?}");
        assert!(wakes[0].1.contains("lint"), "{wakes:?}");
        assert!(!wakes[0].1.contains("build"), "{wakes:?}");
    }

    #[tokio::test]
    async fn an_unknown_login_skips_comment_and_review_triggers() {
        let (service, source, sink) = service().await;
        let thread_id = thread("th_no_login");
        source.forget_logins();
        watched(&service, &sink, &thread_id).await;

        source.set(|state| {
            state.comments = comments(
                vec![comment("c1", "alice", "Looks good")],
                vec![ForgeReview {
                    author: "bob".into(),
                    state: ForgeReviewState::ChangesRequested,
                    submitted_at: Some(at(5)),
                    body: Some("Please add a test".into()),
                }],
            );
        });
        service.poll_once().await;
        assert!(
            sink.wakes().is_empty(),
            "without a login every author would look like someone else: {:?}",
            sink.wakes()
        );

        // The linked-items panel can say what this watch cannot cover.
        let pulls = service.list(&thread_id).await.expect("list");
        let notice = pulls[0].watch_notice.as_deref().expect("watch notice");
        assert!(notice.contains("login"), "{notice}");

        // The other triggers are untouched: a merge still wakes the agent.
        source.set(|state| {
            state.pr = detail(ForgePrState::Merged, "sha-1", ForgeMergeable::Mergeable);
        });
        service.poll_once().await;
        assert_eq!(sink.wakes().len(), 1, "{:?}", sink.wakes());
        assert!(sink.wakes()[0].1.contains("was merged"));
    }

    /// Links `thread_id` to PR 7 at an exact time.
    async fn link_at(service: &Arc<PrLinkService>, thread_id: &ThreadId, linked_at: DateTime<Utc>) {
        service
            .journal
            .upsert_pr_link(&PrLinkRecord {
                thread_id: thread_id.clone(),
                account_id: "acct_1".into(),
                repo: repo(),
                number: 7,
                linked_at,
                outcome: None,
            })
            .await
            .expect("link");
    }

    fn set_pr(source: &MockSource, state: ForgePrState, ended: Option<DateTime<Utc>>) {
        source.set(|mock| {
            mock.pr.summary.state = state;
            mock.pr.summary.merged_at = (state == ForgePrState::Merged).then_some(ended).flatten();
            mock.pr.summary.closed_at = (state == ForgePrState::Closed).then_some(ended).flatten();
            mock.error = None;
        });
    }

    async fn outcome_of(
        service: &Arc<PrLinkService>,
        thread_id: &ThreadId,
    ) -> Option<PrLinkOutcome> {
        service.records(thread_id).await.expect("records")[0].outcome
    }

    #[tokio::test]
    async fn settle_reads_keep_to_the_interval_and_back_off_on_failures() {
        let (service, source, _sink) = service().await;
        let thread_id = thread("th_cadence");
        link_at(&service, &thread_id, at(0)).await;
        let start = at(10);
        let minutes = |n: i64| start + chrono::TimeDelta::minutes(n);

        assert!(
            !service
                .refresh_pull_requests(&thread_id, start, false)
                .await
        );
        assert_eq!(source.get_pr_calls(), 1);
        let facts = crate::threads::LinkFactsSource::link_facts(&*service, &thread_id).await;
        assert_eq!(facts.pull_request, rein_core::PullRequestOutcome::NotEnded);
        service
            .refresh_pull_requests(&thread_id, minutes(9), false)
            .await;
        assert_eq!(source.get_pr_calls(), 1, "inside the interval");
        service
            .refresh_pull_requests(&thread_id, minutes(10), false)
            .await;
        assert_eq!(source.get_pr_calls(), 2);

        // Failed reads wait 10, then 20 minutes.
        source.set(|mock| mock.error = Some(PrSourceError::Other("offline".into())));
        service
            .refresh_pull_requests(&thread_id, minutes(20), false)
            .await;
        assert_eq!(source.get_pr_calls(), 3);
        service
            .refresh_pull_requests(&thread_id, minutes(29), false)
            .await;
        assert_eq!(source.get_pr_calls(), 3);
        service
            .refresh_pull_requests(&thread_id, minutes(30), false)
            .await;
        assert_eq!(source.get_pr_calls(), 4);
        service
            .refresh_pull_requests(&thread_id, minutes(49), false)
            .await;
        assert_eq!(source.get_pr_calls(), 4, "the wait doubled");
        // A rate limit that asks for an hour gets the hour.
        source.set(|mock| {
            mock.error = Some(PrSourceError::RateLimited {
                retry_after: Some(3600),
            });
        });
        service
            .refresh_pull_requests(&thread_id, minutes(50), false)
            .await;
        assert_eq!(source.get_pr_calls(), 5);
        service
            .refresh_pull_requests(&thread_id, minutes(109), false)
            .await;
        assert_eq!(source.get_pr_calls(), 5, "the forge asked for an hour");
        // A failed read knows nothing: the link is unknown, not open.
        let facts = crate::threads::LinkFactsSource::link_facts(&*service, &thread_id).await;
        assert_eq!(facts.pull_request, rein_core::PullRequestOutcome::NotEnded);

        set_pr(&source, ForgePrState::Merged, Some(minutes(100)));
        assert!(
            service
                .refresh_pull_requests(&thread_id, minutes(110), false)
                .await
        );
        assert_eq!(source.get_pr_calls(), 6);
        let facts = crate::threads::LinkFactsSource::link_facts(&*service, &thread_id).await;
        assert_eq!(
            facts.pull_request,
            rein_core::PullRequestOutcome::Ended(rein_core::PullRequestLinkState::Merged {
                at: Some(minutes(100))
            })
        );
    }

    #[tokio::test]
    async fn a_merge_is_kept_for_every_linking_thread_and_never_read_again() {
        let (service, source, _sink) = service().await;
        let first = thread("th_first");
        let second = thread("th_second");
        link_at(&service, &first, at(0)).await;
        link_at(&service, &second, at(1)).await;
        set_pr(&source, ForgePrState::Merged, Some(at(40)));

        assert!(service.refresh_pull_requests(&first, at(50), false).await);
        assert_eq!(source.get_pr_calls(), 1);
        let cached = outcome_of(&service, &second)
            .await
            .expect("cached for both");
        assert_eq!(cached.state, PrLinkEnd::Merged);
        assert_eq!(cached.merged_at, Some(at(40)));

        let much_later = at(50) + chrono::TimeDelta::days(30);
        service
            .refresh_pull_requests(&second, much_later, true)
            .await;
        service
            .refresh_pull_requests(&first, much_later, true)
            .await;
        assert_eq!(source.get_pr_calls(), 1, "a merged PR is final");
    }

    #[tokio::test]
    async fn a_reopened_pr_clears_its_cached_close() {
        let (service, source, _sink) = service().await;
        let thread_id = thread("th_reopen");
        link_at(&service, &thread_id, at(0)).await;
        set_pr(&source, ForgePrState::Closed, Some(at(40)));
        assert!(
            service
                .refresh_pull_requests(&thread_id, at(50), false)
                .await
        );
        assert_eq!(
            outcome_of(&service, &thread_id)
                .await
                .map(|outcome| outcome.state),
            Some(PrLinkEnd::Closed)
        );

        // The PR is reopened on the forge. A plain sweep read keeps to the
        // ten-minute interval; only a confirmation reads it sooner.
        set_pr(&source, ForgePrState::Open, None);
        let later = at(50) + chrono::TimeDelta::minutes(5);
        assert!(
            !service
                .refresh_pull_requests(&thread_id, later, false)
                .await
        );
        assert_eq!(source.get_pr_calls(), 1);
        // The confirmation skips the ten-minute interval.
        assert!(service.refresh_pull_requests(&thread_id, later, true).await);
        assert_eq!(source.get_pr_calls(), 2);
        assert_eq!(outcome_of(&service, &thread_id).await, None);
        let facts = crate::threads::LinkFactsSource::link_facts(&*service, &thread_id).await;
        assert_eq!(facts.pull_request, rein_core::PullRequestOutcome::NotEnded);
    }

    #[tokio::test]
    async fn a_fallback_end_time_never_moves_past_the_first_read_that_saw_the_end() {
        let (service, source, _sink) = service().await;
        let thread_id = thread("th_fallback");
        link_at(&service, &thread_id, at(0)).await;
        // Bitbucket reports no decline time, so the close time is its last
        // update; the forge clock here even runs ahead of the read.
        set_pr(&source, ForgePrState::Closed, Some(at(55)));
        service
            .refresh_pull_requests(&thread_id, at(50), false)
            .await;
        let first = outcome_of(&service, &thread_id).await.expect("closed");
        assert_eq!(first.closed_at, Some(at(50)), "capped at the read");

        // A comment after the close moves the fallback time later; the
        // confirming read keeps the earlier one.
        set_pr(
            &source,
            ForgePrState::Closed,
            Some(at(50) + chrono::TimeDelta::minutes(4)),
        );
        let later = at(50) + chrono::TimeDelta::minutes(5);
        assert!(service.refresh_pull_requests(&thread_id, later, true).await);
        assert_eq!(source.get_pr_calls(), 2);
        let confirmed = outcome_of(&service, &thread_id).await.expect("closed");
        assert_eq!(confirmed.closed_at, Some(at(50)), "never moved later");
        assert_eq!(confirmed.checked_at, later, "the read itself is new");

        // A reopen clears it, so the next close gets its own time.
        set_pr(&source, ForgePrState::Open, None);
        let reopened = later + chrono::TimeDelta::minutes(5);
        service
            .refresh_pull_requests(&thread_id, reopened, true)
            .await;
        assert_eq!(outcome_of(&service, &thread_id).await, None);
        let closed_again = reopened + chrono::TimeDelta::minutes(20);
        set_pr(&source, ForgePrState::Closed, Some(closed_again));
        service
            .refresh_pull_requests(&thread_id, closed_again, false)
            .await;
        assert_eq!(
            outcome_of(&service, &thread_id)
                .await
                .and_then(|outcome| outcome.closed_at),
            Some(closed_again)
        );
    }

    fn state_check_count(service: &PrLinkService) -> usize {
        service.state_checks.lock().unwrap().len()
    }

    #[tokio::test]
    async fn the_settle_read_schedule_is_dropped_with_the_last_link_and_when_stale() {
        let (service, _source, sink) = service().await;
        let first = thread("th_first");
        let second = thread("th_second");
        sink.add(&first);
        sink.add(&second);
        link_at(&service, &first, at(0)).await;
        link_at(&service, &second, at(1)).await;
        service.refresh_pull_requests(&first, at(10), false).await;
        assert_eq!(state_check_count(&service), 1);

        // Another thread still links the PR: its schedule stays.
        service.unlink(&first, &repo(), 7).await.expect("unlink");
        assert_eq!(state_check_count(&service), 1);
        service.unlink(&second, &repo(), 7).await.expect("unlink");
        assert_eq!(state_check_count(&service), 0, "no link uses it");

        // A schedule nobody reads again ages out on the next read.
        let third = thread("th_third");
        link_at(&service, &third, at(2)).await;
        service.refresh_pull_requests(&third, at(20), false).await;
        assert_eq!(state_check_count(&service), 1);
        let other = thread("th_other");
        service
            .refresh_pull_requests(&other, at(20) + chrono::TimeDelta::hours(6), false)
            .await;
        assert_eq!(state_check_count(&service), 1, "still within the window");
        service
            .refresh_pull_requests(&other, at(20) + chrono::TimeDelta::hours(7), false)
            .await;
        assert_eq!(state_check_count(&service), 0, "aged out");
    }

    #[tokio::test]
    async fn a_fresh_close_needs_no_confirmation_read() {
        let (service, source, _sink) = service().await;
        let thread_id = thread("th_fresh");
        link_at(&service, &thread_id, at(0)).await;
        set_pr(&source, ForgePrState::Closed, Some(at(40)));
        service
            .refresh_pull_requests(&thread_id, at(50), false)
            .await;
        service
            .refresh_pull_requests(&thread_id, at(50) + chrono::TimeDelta::seconds(90), true)
            .await;
        assert_eq!(source.get_pr_calls(), 1, "a read 90 s old is current");
    }

    /// Stores a link with a cached outcome, as an earlier read left it.
    async fn link_with(
        service: &Arc<PrLinkService>,
        thread_id: &ThreadId,
        account_id: &str,
        number: u32,
        linked_at: DateTime<Utc>,
        outcome: Option<PrLinkOutcome>,
    ) {
        service
            .journal
            .upsert_pr_link(&PrLinkRecord {
                thread_id: thread_id.clone(),
                account_id: account_id.into(),
                repo: repo(),
                number,
                linked_at,
                outcome: None,
            })
            .await
            .expect("link");
        service
            .journal
            .set_pr_link_outcome(thread_id, &repo(), number, outcome.as_ref())
            .await
            .expect("outcome");
    }

    fn cached_close(closed_at: DateTime<Utc>, checked_at: DateTime<Utc>) -> PrLinkOutcome {
        PrLinkOutcome {
            state: PrLinkEnd::Closed,
            merged_at: None,
            closed_at: Some(closed_at),
            checked_at,
        }
    }

    #[tokio::test]
    async fn a_close_that_does_not_settle_is_still_read_so_a_later_merge_counts() {
        // The close is counted but settles nothing (say it came before the
        // person's last message), so the sweep asks for no confirmation.
        let (service, source, _sink) = service().await;
        let thread_id = thread("th_ignored_close");
        let closed = at(40);
        link_with(
            &service,
            &thread_id,
            "acct_1",
            7,
            at(0),
            Some(cached_close(closed, closed)),
        )
        .await;
        set_pr(&source, ForgePrState::Closed, Some(closed));

        let first = closed + chrono::TimeDelta::minutes(30);
        assert!(
            !service
                .refresh_pull_requests(&thread_id, first, false)
                .await,
            "the same close again changes no decision"
        );
        assert_eq!(source.get_pr_calls(), 1, "a cached close is read again");
        service
            .refresh_pull_requests(&thread_id, first + chrono::TimeDelta::minutes(9), false)
            .await;
        assert_eq!(source.get_pr_calls(), 1, "at the normal interval");

        // Reopened and merged on the forge: the next read finds the merge.
        let merged = first + chrono::TimeDelta::minutes(5);
        set_pr(&source, ForgePrState::Merged, Some(merged));
        let second = first + chrono::TimeDelta::minutes(10);
        assert!(
            service
                .refresh_pull_requests(&thread_id, second, false)
                .await
        );
        assert_eq!(source.get_pr_calls(), 2);
        let facts = crate::threads::LinkFactsSource::link_facts(&*service, &thread_id).await;
        assert_eq!(
            facts.pull_request,
            rein_core::PullRequestOutcome::Ended(rein_core::PullRequestLinkState::Merged {
                at: Some(merged)
            })
        );
        // Merged is final.
        service
            .refresh_pull_requests(&thread_id, second + chrono::TimeDelta::days(1), false)
            .await;
        assert_eq!(source.get_pr_calls(), 2);
    }

    #[tokio::test]
    async fn a_close_before_the_link_is_read_again_and_a_later_merge_counts() {
        let (service, source, _sink) = service().await;
        let thread_id = thread("th_closed_before_link");
        let closed = at(10);
        let linked = at(40);
        link_with(
            &service,
            &thread_id,
            "acct_1",
            7,
            linked,
            Some(cached_close(closed, linked)),
        )
        .await;
        let facts = crate::threads::LinkFactsSource::link_facts(&*service, &thread_id).await;
        assert_eq!(
            facts.pull_request,
            rein_core::PullRequestOutcome::None,
            "the rules ignore a close from before the link"
        );

        // Reopened after the link and merged: the plain sweep read sees it.
        let merged = linked + chrono::TimeDelta::minutes(20);
        set_pr(&source, ForgePrState::Merged, Some(merged));
        assert!(
            service
                .refresh_pull_requests(&thread_id, merged + chrono::TimeDelta::minutes(1), false)
                .await
        );
        assert_eq!(source.get_pr_calls(), 1);
        let facts = crate::threads::LinkFactsSource::link_facts(&*service, &thread_id).await;
        assert_eq!(
            facts.pull_request,
            rein_core::PullRequestOutcome::Ended(rein_core::PullRequestLinkState::Merged {
                at: Some(merged)
            })
        );
    }

    #[tokio::test]
    async fn a_rate_limit_pauses_every_read_on_that_account() {
        let (service, source, _sink) = service().await;
        let thread_id = thread("th_rate_limited");
        for number in [7, 8, 9] {
            link_with(&service, &thread_id, "acct_1", number, at(0), None).await;
        }
        link_with(&service, &thread_id, "acct_2", 10, at(0), None).await;
        source.set(|mock| {
            mock.error = Some(PrSourceError::RateLimited {
                retry_after: Some(1800),
            });
        });

        let start = at(10);
        service
            .refresh_pull_requests(&thread_id, start, false)
            .await;
        let reads = source.state().get_pr_reads.clone();
        let on_first: Vec<_> = reads
            .iter()
            .filter(|(account, _)| account == "acct_1")
            .collect();
        assert_eq!(
            on_first.len(),
            1,
            "one rate-limited read stops the account: {reads:?}"
        );
        assert!(
            reads.contains(&("acct_2".into(), 10)),
            "another account is still read: {reads:?}"
        );

        // Past the interval but inside the forge's half hour: nothing on the
        // limited account is read, even the PRs that never failed.
        source.set(|mock| mock.error = None);
        source.set(|mock| mock.get_pr_reads.clear());
        service
            .refresh_pull_requests(&thread_id, start + chrono::TimeDelta::minutes(20), false)
            .await;
        let reads = source.state().get_pr_reads.clone();
        assert!(
            reads.iter().all(|(account, _)| account != "acct_1"),
            "{reads:?}"
        );

        // Once the wait is over, the account's PRs are read again.
        service
            .refresh_pull_requests(&thread_id, start + chrono::TimeDelta::minutes(31), false)
            .await;
        let reads = source.state().get_pr_reads.clone();
        let mut numbers: Vec<u32> = reads
            .iter()
            .filter(|(account, _)| account == "acct_1")
            .map(|(_, number)| *number)
            .collect();
        numbers.sort_unstable();
        assert_eq!(numbers, vec![7, 8, 9], "{reads:?}");
    }

    #[tokio::test]
    async fn listing_a_still_closed_pr_counts_as_its_confirmation() {
        let (service, source, sink) = service().await;
        let thread_id = thread("th_listed_close");
        sink.add(&thread_id);
        let stale = Utc::now() - chrono::TimeDelta::minutes(30);
        let closed = stale - chrono::TimeDelta::minutes(5);
        link_with(
            &service,
            &thread_id,
            "acct_1",
            7,
            closed - chrono::TimeDelta::hours(1),
            Some(cached_close(closed, stale)),
        )
        .await;
        set_pr(&source, ForgePrState::Closed, Some(closed));

        service.list(&thread_id).await.expect("list");
        assert_eq!(source.get_pr_calls(), 1);
        let cached = outcome_of(&service, &thread_id).await.expect("closed");
        assert!(cached.checked_at > stale, "the read is recorded");
        assert_eq!(cached.closed_at, Some(closed), "the close time is kept");

        // The sweep's confirmation finds the close current: no second read.
        service
            .refresh_pull_requests(&thread_id, Utc::now(), true)
            .await;
        assert_eq!(source.get_pr_calls(), 1);
    }

    #[tokio::test]
    async fn linking_an_already_merged_pr_records_it_and_it_never_settles_the_thread() {
        let (service, source, sink) = service().await;
        let thread_id = thread("th_late");
        sink.add(&thread_id);
        set_pr(&source, ForgePrState::Merged, Some(at(5)));
        service
            .link(&thread_id, None, &repo(), 7)
            .await
            .expect("link");
        assert_eq!(
            outcome_of(&service, &thread_id)
                .await
                .map(|outcome| outcome.state),
            Some(PrLinkEnd::Merged)
        );
        let facts = crate::threads::LinkFactsSource::link_facts(&*service, &thread_id).await;
        assert!(facts.has_link);
        assert_eq!(
            facts.pull_request,
            rein_core::PullRequestOutcome::None,
            "linked after it merged: a record of finished work"
        );
    }

    #[tokio::test]
    async fn a_merged_link_settles_a_real_thread_from_the_sweep() {
        use rein_harness::FakeHarness;

        use crate::harnesses::StaticHarnessCatalog;
        use crate::threads::{NewThread, ThreadManagerOptions};

        let workspace = tempfile::tempdir().expect("temp dir");
        let host = rein_protocol::HostId::new("host_test");
        let journal: Arc<dyn Journal> =
            Arc::new(SqliteJournal::in_memory().await.expect("journal"));
        let manager = Arc::new(
            ThreadManager::open(
                journal.clone(),
                Arc::new(StaticHarnessCatalog::with(Arc::new(FakeHarness::new()))),
                host.clone(),
                ThreadManagerOptions {
                    tick_interval: Duration::from_secs(3600),
                    ..ThreadManagerOptions::default()
                },
                None,
            )
            .await
            .expect("manager"),
        );
        let created = manager
            .create_thread(NewThread {
                thread_id: None,
                parent_thread_id: None,
                subagent_id: None,
                host,
                harness: rein_protocol::HarnessKind::ClaudeCode,
                agent_id: None,
                workspace_path: workspace.path().display().to_string(),
                model: "fake-model".into(),
                prompt: "first".into(),
                attachments: Vec::new(),
                runtime_mode: rein_protocol::RuntimeMode::ApprovalRequired,
                reasoning_effort: None,
                fast: false,
                worktree: None,
                start_from_origin: false,
                chat: false,
                start_id: None,
            })
            .await
            .expect("create");
        let thread_id = created.thread_id;
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let summary = manager.thread_summary(&thread_id).await.expect("summary");
                if summary.lifecycle.last_turn_completed_at.is_some() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the first turn finished");
        // Past the two-second exit grace and any queued-turn window.
        tokio::time::sleep(Duration::from_millis(50)).await;

        let source = MockSource::new();
        let grants = Arc::new(
            crate::mcp_server::OAuthStore::open(&tempfile::tempdir().expect("tempdir").keep())
                .expect("grant store"),
        );
        let sink = Arc::new(ThreadWakeSink::new(Arc::clone(&manager), grants));
        let service = PrLinkService::new(journal, source.clone(), sink);
        manager.set_link_facts_source(
            Arc::clone(&service) as Arc<dyn crate::threads::LinkFactsSource>
        );
        service
            .link_known(&thread_id, "acct_1", &repo(), 7)
            .await
            .expect("link");
        set_pr(
            &source,
            ForgePrState::Merged,
            Some(Utc::now() + chrono::TimeDelta::seconds(1)),
        );

        manager.sweep_settlement_and_read_for_test().await;
        let summary = manager.thread_summary(&thread_id).await.expect("summary");
        assert_eq!(
            summary.lifecycle.settled_override,
            Some(SettledOverride::Settled),
            "the merge settled the thread"
        );
        assert_eq!(source.get_pr_calls(), 1);
        assert_eq!(
            outcome_of(&service, &thread_id)
                .await
                .map(|outcome| outcome.state),
            Some(PrLinkEnd::Merged)
        );
    }

    #[tokio::test]
    async fn a_watch_event_wakes_a_real_thread_manager() {
        use rein_harness::FakeHarness;

        use crate::harnesses::StaticHarnessCatalog;
        use crate::threads::{NewThread, ThreadManagerOptions};

        let workspace = tempfile::tempdir().expect("temp dir");
        let (harness, sends) = FakeHarness::new().with_send_count();
        let host = rein_protocol::HostId::new("host_test");
        let journal: Arc<dyn Journal> =
            Arc::new(SqliteJournal::in_memory().await.expect("journal"));
        let manager = Arc::new(
            ThreadManager::open(
                journal.clone(),
                Arc::new(StaticHarnessCatalog::with(Arc::new(harness))),
                host.clone(),
                ThreadManagerOptions {
                    // The manager reacts only to this test's own calls.
                    tick_interval: Duration::from_secs(3600),
                    ..ThreadManagerOptions::default()
                },
                None,
            )
            .await
            .expect("manager"),
        );
        let created = manager
            .create_thread(NewThread {
                thread_id: None,
                parent_thread_id: None,
                subagent_id: None,
                host,
                harness: rein_protocol::HarnessKind::ClaudeCode,
                agent_id: None,
                workspace_path: workspace.path().display().to_string(),
                model: "fake-model".into(),
                prompt: "first".into(),
                attachments: Vec::new(),
                runtime_mode: rein_protocol::RuntimeMode::ApprovalRequired,
                reasoning_effort: None,
                fast: false,
                worktree: None,
                start_from_origin: false,
                chat: false,
                start_id: None,
            })
            .await
            .expect("create");

        let source = MockSource::new();
        let grants = Arc::new(
            crate::mcp_server::OAuthStore::open(&tempfile::tempdir().expect("tempdir").keep())
                .expect("grant store"),
        );
        let sink = Arc::new(ThreadWakeSink::new(manager, grants));
        let service = PrLinkService::new(journal, source.clone(), sink);
        service
            .link_known(&created.thread_id, "acct_1", &repo(), 7)
            .await
            .expect("link");
        service
            .watch(&created.thread_id, &repo(), 7)
            .await
            .expect("watch");

        source.set(|state| {
            state.checks = checks(
                "sha-1",
                vec![check(
                    "build",
                    ForgeCheckStatus::Failure,
                    Some(true),
                    Some(3),
                )],
            );
        });
        service.poll_once().await;

        // The wake appends a message and a turn runs: the first prompt and the
        // wake each reached the fake harness.
        tokio::time::timeout(Duration::from_secs(10), async {
            while sends.get() < 2 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the watch wake started a turn");
        assert!(sends.get() >= 2);
    }

    #[tokio::test]
    async fn an_archived_thread_stops_watching_but_keeps_its_link() {
        let (service, _source, sink) = service().await;
        let thread_id = thread("th_archive");
        watched(&service, &sink, &thread_id).await;

        sink.deactivate(&thread_id);
        service.poll_once().await;
        assert!(service.watching_threads(&repo(), 7).is_empty());
        assert_eq!(service.list(&thread_id).await.expect("list").len(), 1);
    }

    #[tokio::test]
    async fn watching_requires_a_link() {
        let (service, _source, sink) = service().await;
        let thread_id = thread("th_unlinked");
        sink.add(&thread_id);
        let error = service
            .watch(&thread_id, &repo(), 7)
            .await
            .expect_err("watching an unlinked PR must fail");
        assert!(matches!(error, PrLinkError::NotLinked(_)));
    }

    #[tokio::test]
    async fn relinking_after_unlinking_does_not_replay_old_news() {
        let (service, source, sink) = service().await;
        let thread_id = thread("th_relink");
        watched(&service, &sink, &thread_id).await;

        source.set(|state| {
            state.checks = checks(
                "sha-1",
                vec![check(
                    "build",
                    ForgeCheckStatus::Failure,
                    Some(true),
                    Some(3),
                )],
            );
        });
        service.poll_once().await;
        assert_eq!(sink.wakes().len(), 1);

        service.unwatch(&thread_id, &repo(), 7).await;
        service
            .unlink(&thread_id, &repo(), 7)
            .await
            .expect("unlink");
        watched(&service, &sink, &thread_id).await;
        service.poll_once().await;
        assert_eq!(sink.wakes().len(), 1, "re-watching must not repeat news");
    }

    #[tokio::test]
    async fn another_readers_cache_refresh_does_not_hide_a_merge() {
        // The account client's ETag cache is shared by every reader. Another
        // reader refreshes it after the PR merges; the watch's next poll gets
        // a 304 for the refreshed validator. Its snapshot must come from the
        // cached body (merged), not from the watch's own earlier read.
        use serde_json::json;
        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        use rein_forge::Forge;

        let server = MockServer::start().await;
        let repo_ref = ForgeRepoRef {
            forge: rein_protocol::ForgeKind::GitHub,
            base_url: server.uri(),
            owner: "acme".into(),
            repo: "widget".into(),
        };
        let detail = |state: &str, merged: bool| {
            json!({
                "number": 7,
                "title": "Add PR watch",
                "state": state,
                "merged": merged,
                "merged_at": if merged { json!("2026-01-01T00:03:00Z") } else { json!(null) },
                "draft": false,
                "user": {"login": "alice"},
                "head": {"ref": "rein/pr-watch", "sha": "she-1", "repo": {"full_name": "acme/widget"}},
                "base": {"ref": "main", "sha": "base"},
                "updated_at": "2026-01-01T00:00:01Z",
                "html_url": "https://github.com/acme/widget/pull/7",
                "body": "",
                "mergeable": true,
                "additions": 1,
                "deletions": 0,
                "changed_files": 1,
                "commits": 1,
                "created_at": "2026-01-01T00:00:00Z"
            })
        };

        // Conditional mocks first: all of them match the path, and wiremock
        // keeps registration order for equal priorities.
        Mock::given(method("GET"))
            .and(path("/api/v3/repos/acme/widget/pulls/7"))
            .and(header("if-none-match", "\"v1\""))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(detail("closed", true))
                    .insert_header("etag", "\"v2\""),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v3/repos/acme/widget/pulls/7"))
            .and(header("if-none-match", "\"v2\""))
            .respond_with(ResponseTemplate::new(304))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v3/repos/acme/widget/pulls/7"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(detail("open", false))
                    .insert_header("etag", "\"v1\""),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v3/repos/acme/widget/pulls/7/reviews"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .mount(&server)
            .await;

        struct SharedClient {
            client: rein_forge::GitHubClient,
            checks: Mutex<ForgeChecks>,
        }

        #[async_trait]
        impl PrSource for SharedClient {
            async fn resolve_account(
                &self,
                _account_id: Option<&str>,
                _repo: &ForgeRepoRef,
            ) -> Result<String, PrSourceError> {
                Ok("acct_1".into())
            }

            fn account_login(&self, _account_id: &str) -> Option<String> {
                Some("me".into())
            }

            async fn get_pr(
                &self,
                _account_id: &str,
                repo: &ForgeRepoRef,
                number: u32,
            ) -> Result<ForgePullRequest, PrSourceError> {
                self.client
                    .get_pr(repo, number)
                    .await
                    .map_err(|error| PrSourceError::Other(error.to_string()))
            }

            async fn list_comments(
                &self,
                _account_id: &str,
                _repo: &ForgeRepoRef,
                _number: u32,
            ) -> Result<ForgeCommentPage, PrSourceError> {
                Ok(comments(Vec::new(), Vec::new()))
            }

            async fn list_checks(
                &self,
                _account_id: &str,
                _repo: &ForgeRepoRef,
                _number: u32,
            ) -> Result<ForgeChecks, PrSourceError> {
                Ok(self
                    .checks
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone())
            }
        }

        let source = Arc::new(SharedClient {
            // A token-shaped literal is avoided on purpose; GitHub accepts any
            // bearer token and secret scanners flag realistic fakes.
            client: rein_forge::GitHubClient::new(&server.uri(), "test-token", 120)
                .expect("client"),
            checks: Mutex::new(checks(
                "she-1",
                vec![check(
                    "build",
                    ForgeCheckStatus::InProgress,
                    Some(true),
                    None,
                )],
            )),
        });
        let sink = Arc::new(MockSink::default());
        let journal: Arc<dyn Journal> =
            Arc::new(SqliteJournal::in_memory().await.expect("journal"));
        let service = PrLinkService::new(journal, source.clone(), sink.clone());
        let thread_id = thread("th_shared_cache");
        sink.add(&thread_id);
        service
            .link_known(&thread_id, "acct_1", &repo_ref, 7)
            .await
            .expect("link");
        service
            .watch(&thread_id, &repo_ref, 7)
            .await
            .expect("watch");

        // Another reader (checks, the badge, the PR page) reads after the
        // merge and refreshes the account client's cache.
        let refreshed = source.client.get_pr(&repo_ref, 7).await.expect("read");
        assert_eq!(refreshed.summary.state, ForgePrState::Merged);

        service.poll_once().await;
        let wakes = sink.wakes();
        assert_eq!(wakes.len(), 1, "{wakes:?}");
        assert!(wakes[0].1.contains("was merged"), "{wakes:?}");
        assert!(service.watching_threads(&repo_ref, 7).is_empty());
    }

    #[tokio::test]
    async fn a_poll_that_overtakes_a_rewatch_does_not_move_the_baseline_back() {
        let (service, source, sink) = service().await;
        let thread_id = thread("th_rewatch_race");
        watched(&service, &sink, &thread_id).await;

        // The re-watch read holds the pre-failure checks while a poll runs.
        let (started, release) = source.gate_next_checks();
        let service_for_watch = Arc::clone(&service);
        let thread_for_watch = thread_id.clone();
        let rewatch = tokio::spawn(async move {
            service_for_watch
                .watch(&thread_for_watch, &repo(), 7)
                .await
                .expect("re-watch");
        });
        started.await.expect("the re-watch read is waiting");

        source.set(|state| {
            state.checks = checks(
                "sha-1",
                vec![check(
                    "build",
                    ForgeCheckStatus::Failure,
                    Some(true),
                    Some(3),
                )],
            );
        });
        service.poll_once().await;
        assert_eq!(sink.wakes().len(), 1, "{:?}", sink.wakes());

        // The held read now finishes with the older body. It must not replace
        // the post-failure baseline the poll just stored.
        release.send(()).expect("release the re-watch read");
        rewatch.await.expect("re-watch finished");

        service.poll_once().await;
        assert_eq!(
            sink.wakes().len(),
            1,
            "the failure is news once, not again after the re-watch: {:?}",
            sink.wakes()
        );
    }

    #[tokio::test]
    async fn a_rewatch_that_overtakes_a_poll_does_not_replay_a_delivered_failure() {
        let (service, source, sink) = service().await;
        let thread_id = thread("th_poll_race");
        watched(&service, &sink, &thread_id).await;

        // The failure is delivered once.
        source.set(|state| {
            state.checks = checks(
                "sha-1",
                vec![check(
                    "build",
                    ForgeCheckStatus::Failure,
                    Some(true),
                    Some(3),
                )],
            );
        });
        service.poll_once().await;
        assert_eq!(sink.wakes().len(), 1, "{:?}", sink.wakes());

        // A poll read starts with that failing body and is held in checks.
        let (started, release) = source.gate_next_checks();
        let service_for_poll = Arc::clone(&service);
        let poll = tokio::spawn(async move { service_for_poll.poll_once().await });
        started.await.expect("the poll read is waiting");

        // The checks pass and a re-watch reads that state to completion.
        source.set(|state| {
            state.checks = checks(
                "sha-1",
                vec![check(
                    "build",
                    ForgeCheckStatus::Success,
                    Some(true),
                    Some(4),
                )],
            );
        });
        service
            .watch(&thread_id, &repo(), 7)
            .await
            .expect("re-watch");

        // The held poll now finishes with the older, failing body. It must
        // not replace the fresh passing baseline and report the failure again.
        release.send(()).expect("release the poll read");
        poll.await.expect("poll finished");

        service.poll_once().await;
        assert_eq!(
            sink.wakes().len(),
            1,
            "a stale poll body must not re-report a delivered failure: {:?}",
            sink.wakes()
        );
    }

    #[tokio::test]
    async fn a_terminal_rewatch_does_not_delete_a_watcher_retrying_its_wake() {
        let (service, source, sink) = service().await;
        let thread_id = thread("th_terminal_rewatch");
        watched(&service, &sink, &thread_id).await;

        source.set(|state| {
            state.pr = detail(ForgePrState::Merged, "sha-1", ForgeMergeable::Mergeable);
        });

        // The re-watch read starts with the merged body and is held in checks.
        let (started, release) = source.gate_next_checks();
        let service_for_watch = Arc::clone(&service);
        let thread_for_watch = thread_id.clone();
        let rewatch = tokio::spawn(async move {
            service_for_watch
                .watch(&thread_for_watch, &repo(), 7)
                .await
                .expect("re-watch");
        });
        started.await.expect("the re-watch read is waiting");

        // A poll reports the merge, but its wake fails, so the watcher stays
        // alive to retry it.
        sink.fail_next_wakes(1);
        service.poll_once().await;
        assert!(sink.wakes().is_empty());
        assert_eq!(service.watching_threads(&repo(), 7).len(), 1);

        // The held re-watch now finishes. It must not delete the watcher that
        // is waiting to retry the undelivered merge.
        release.send(()).expect("release the re-watch read");
        rewatch.await.expect("re-watch finished");
        assert_eq!(
            service.watching_threads(&repo(), 7).len(),
            1,
            "a terminal re-watch must not delete a watcher retrying its wake"
        );

        // The retry delivers the merge exactly once and ends the watch.
        service.poll_once().await;
        let wakes = sink.wakes();
        assert_eq!(wakes.len(), 1, "{wakes:?}");
        assert!(wakes[0].1.contains("was merged"), "{wakes:?}");
        assert!(service.watching_threads(&repo(), 7).is_empty());

        service.poll_once().await;
        assert_eq!(sink.wakes().len(), 1);
    }

    #[tokio::test]
    async fn a_failed_tenth_comment_only_wake_is_retried() {
        let (service, source, sink) = service().await;
        let thread_id = thread("th_comment_retry");
        watched(&service, &sink, &thread_id).await;

        // Fail exactly the wake that reaches the comment-only cap.
        sink.fail_wake_at(MAX_COMMENT_ONLY_WAKES as usize);
        for index in 0..MAX_COMMENT_ONLY_WAKES {
            source.set(|state| {
                state.comments = comments(
                    vec![comment(
                        &format!("c{index}"),
                        "alice",
                        &format!("comment {index}"),
                    )],
                    Vec::new(),
                );
            });
            service.poll_once().await;
        }
        assert_eq!(
            sink.wakes().len(),
            (MAX_COMMENT_ONLY_WAKES - 1) as usize,
            "the failed final wake must not be delivered: {:?}",
            sink.wakes()
        );
        assert_eq!(
            service.watching_threads(&repo(), 7).len(),
            1,
            "a failed final comment wake must keep the watcher for its retry"
        );

        service.poll_once().await;
        let wakes = sink.wakes();
        assert_eq!(wakes.len(), MAX_COMMENT_ONLY_WAKES as usize, "{wakes:?}");
        assert!(
            wakes
                .last()
                .is_some_and(|(_, message)| message.contains("comment 9")),
            "{wakes:?}"
        );
        assert!(
            service.watching_threads(&repo(), 7).is_empty(),
            "the retried wake is the watch's last"
        );

        service.poll_once().await;
        assert_eq!(sink.wakes().len(), MAX_COMMENT_ONLY_WAKES as usize);
    }

    #[tokio::test]
    async fn a_watch_during_a_rate_limit_pause_spends_no_read() {
        let (service, source, sink) = service().await;
        let first = thread("th_pause_watch_a");
        watched(&service, &sink, &first).await;

        source.set(|state| {
            state.error = Some(PrSourceError::RateLimited {
                retry_after: Some(60),
            });
        });
        service.poll_once().await;
        source.set(|state| state.error = None);
        source.reset_calls();

        let second = thread("th_pause_watch_b");
        sink.add(&second);
        service
            .link_known(&second, "acct_1", &repo(), 7)
            .await
            .expect("link");
        service.watch(&first, &repo(), 7).await.expect("re-watch");
        service.watch(&second, &repo(), 7).await.expect("watch");

        assert_eq!(
            source.get_pr_calls(),
            0,
            "a watch must not read while the PR is paused"
        );
        assert_eq!(
            source.check_calls(),
            0,
            "a watch must not read checks while the PR is paused"
        );

        // The first poll after the pause takes the baseline, so a change that
        // happened before it is not replayed as news.
        service.clear_pause(&repo(), 7);
        source.set(|state| {
            state.checks = checks(
                "sha-1",
                vec![check(
                    "build",
                    ForgeCheckStatus::Failure,
                    Some(true),
                    Some(3),
                )],
            );
        });
        service.poll_once().await;
        assert!(sink.wakes().is_empty(), "{:?}", sink.wakes());

        // A failure that happens after that baseline is news for each watch.
        source.set(|state| {
            state.checks = checks(
                "sha-1",
                vec![check(
                    "build",
                    ForgeCheckStatus::Failure,
                    Some(true),
                    Some(4),
                )],
            );
        });
        service.poll_once().await;
        assert_eq!(sink.wakes().len(), 2, "{:?}", sink.wakes());
        service.poll_once().await;
        assert_eq!(sink.wakes().len(), 2);
    }

    #[tokio::test]
    async fn a_failed_wake_is_retried_and_delivered_once() {
        let (service, source, sink) = service().await;
        let thread_id = thread("th_wake_retry");
        watched(&service, &sink, &thread_id).await;

        source.set(|state| {
            state.pr = detail(ForgePrState::Merged, "sha-1", ForgeMergeable::Mergeable);
        });
        sink.fail_next_wakes(1);
        service.poll_once().await;
        assert!(sink.wakes().is_empty());
        assert_eq!(
            service.watching_threads(&repo(), 7).len(),
            1,
            "a terminal watch stays alive for its retry"
        );

        service.poll_once().await;
        let wakes = sink.wakes();
        assert_eq!(wakes.len(), 1, "{wakes:?}");
        assert!(wakes[0].1.contains("was merged"), "{wakes:?}");
        assert!(service.watching_threads(&repo(), 7).is_empty());

        service.poll_once().await;
        assert_eq!(sink.wakes().len(), 1);
    }

    #[tokio::test]
    async fn repeated_failed_wakes_end_the_watch() {
        let (service, source, sink) = service().await;
        let thread_id = thread("th_wake_retry_bound");
        watched(&service, &sink, &thread_id).await;

        source.set(|state| {
            state.pr = detail(ForgePrState::Merged, "sha-1", ForgeMergeable::Mergeable);
        });
        sink.fail_next_wakes(MAX_FAILED_WAKES as usize);
        for _ in 0..MAX_FAILED_WAKES {
            service.poll_once().await;
        }
        assert!(service.watching_threads(&repo(), 7).is_empty());
        assert!(sink.wakes().is_empty());
    }

    #[tokio::test]
    async fn a_poll_that_overtakes_an_unwatch_and_rewatch_cannot_seed_the_new_watcher() {
        let (service, source, sink) = service().await;
        let thread_id = thread("th_generation_reuse");
        sink.add(&thread_id);
        service
            .link_known(&thread_id, "acct_1", &repo(), 7)
            .await
            .expect("link");

        // The first watch is slow in checks. Its watcher exists with a fresh
        // generation and no baseline; its read holds the passing body.
        source.set(|state| {
            state.checks = checks(
                "sha-1",
                vec![check(
                    "build",
                    ForgeCheckStatus::Success,
                    Some(true),
                    Some(3),
                )],
            );
        });
        let (first_started, release_first) = source.gate_next_checks();
        let service_for_first = Arc::clone(&service);
        let thread_for_first = thread_id.clone();
        let first_watch = tokio::spawn(async move {
            service_for_first
                .watch(&thread_for_first, &repo(), 7)
                .await
                .expect("watch");
        });
        first_started
            .await
            .expect("the first watch read is waiting");

        // A poll starts, captures that watcher's generation and is held in
        // checks with an older, still-running body.
        source.set(|state| {
            state.checks = checks(
                "sha-1",
                vec![check(
                    "build",
                    ForgeCheckStatus::InProgress,
                    Some(true),
                    None,
                )],
            );
        });
        let (poll_started, release_poll) = source.gate_next_checks();
        let service_for_poll = Arc::clone(&service);
        let poll = tokio::spawn(async move { service_for_poll.poll_once().await });
        poll_started.await.expect("the poll read is waiting");

        // The thread unwatches and watches again while that poll is in flight.
        // The replacement's read is held too, so it is still at its fresh
        // generation when the older poll is released.
        service.unwatch(&thread_id, &repo(), 7).await;
        source.set(|state| {
            state.checks = checks(
                "sha-1",
                vec![check(
                    "build",
                    ForgeCheckStatus::Success,
                    Some(true),
                    Some(3),
                )],
            );
        });
        let (second_started, release_second) = source.gate_next_checks();
        let service_for_second = Arc::clone(&service);
        let thread_for_second = thread_id.clone();
        let second_watch = tokio::spawn(async move {
            service_for_second
                .watch(&thread_for_second, &repo(), 7)
                .await
                .expect("re-watch");
        });
        second_started.await.expect("the re-watch read is waiting");

        // The in-flight poll finishes first, with the older body.
        release_poll.send(()).expect("release the poll read");
        poll.await.expect("poll finished");

        // Then the two watch reads finish.
        release_first
            .send(())
            .expect("release the first watch read");
        release_second.send(()).expect("release the re-watch read");
        first_watch.await.expect("first watch finished");
        second_watch.await.expect("re-watch finished");

        // The replacement's baseline is its own fresh read, never the older
        // body a poll captured under the generation of the watcher it
        // replaced.
        let baseline = service
            .lock_watches()
            .prs
            .values()
            .flat_map(|watched| watched.watchers.values())
            .find_map(|watch| {
                watch
                    .baseline
                    .as_ref()
                    .map(|baseline| baseline.checks.state)
            });
        assert_eq!(
            baseline,
            Some(ForgeChecksState::Passing),
            "the new watcher's baseline must come from its own read"
        );

        // And the passing body is not reported as news.
        service.poll_once().await;
        assert!(sink.wakes().is_empty(), "{:?}", sink.wakes());
    }

    #[tokio::test]
    async fn a_delivered_terminal_wake_does_not_delete_a_rewatched_watcher() {
        let (service, source, sink) = service().await;
        let thread_id = thread("th_wake_rewatch");
        watched(&service, &sink, &thread_id).await;

        source.set(|state| {
            state.pr = detail(ForgePrState::Merged, "sha-1", ForgeMergeable::Mergeable);
        });

        // The merge wake is held inside delivery, where a re-watch can happen.
        let (started, release) = sink.gate_next_wake();
        let service_for_poll = Arc::clone(&service);
        let poll = tokio::spawn(async move { service_for_poll.poll_once().await });
        started.await.expect("the merge wake is waiting");

        // The thread re-watches while that wake is in flight. Its read fails
        // (the forge is briefly unavailable), so the replacement waits for its
        // first poll instead of ending on a merged body it could not read.
        source.set(|state| {
            state.error = Some(PrSourceError::Other("network down".into()));
        });
        service.unwatch(&thread_id, &repo(), 7).await;
        service
            .watch(&thread_id, &repo(), 7)
            .await
            .expect("re-watch");
        source.set(|state| state.error = None);

        // The delivery finishes. It may end only the watcher it was for.
        release.send(()).expect("release the merge wake");
        poll.await.expect("poll finished");

        assert_eq!(
            service.watching_threads(&repo(), 7).len(),
            1,
            "a delivered merge wake must not delete a watcher a re-watch created"
        );
        let wakes = sink.wakes();
        assert_eq!(wakes.len(), 1, "{wakes:?}");
        assert!(wakes[0].1.contains("was merged"), "{wakes:?}");

        // The replacement now reads the merged PR and ends as a fresh watch
        // would, without repeating the merge as news.
        service.poll_once().await;
        assert!(service.watching_threads(&repo(), 7).is_empty());
        assert_eq!(sink.wakes().len(), 1);
    }

    #[tokio::test]
    async fn a_failed_wake_a_rewatch_overtook_does_not_restore_the_old_baseline() {
        let (service, source, sink) = service().await;
        let thread_id = thread("th_failed_wake_rewatch");
        watched(&service, &sink, &thread_id).await;

        // A check fails. The poll reports it, but its wake is held inside
        // delivery and is going to fail.
        source.set(|state| {
            state.checks = checks(
                "sha-1",
                vec![check(
                    "build",
                    ForgeCheckStatus::Failure,
                    Some(true),
                    Some(3),
                )],
            );
        });
        let (started, release) = sink.gate_next_wake();
        sink.fail_next_wakes(1);
        let service_for_poll = Arc::clone(&service);
        let poll = tokio::spawn(async move { service_for_poll.poll_once().await });
        started.await.expect("the failure wake is waiting");

        // The thread unwatches and watches again while that wake is in
        // flight. The re-watch reads a body that already contains the
        // failure, so the failure is not news for the replacement.
        service.unwatch(&thread_id, &repo(), 7).await;
        service
            .watch(&thread_id, &repo(), 7)
            .await
            .expect("re-watch");

        // Releasing the failed wake must not put the pre-failure snapshot
        // back on the replacement: that would make the next poll report the
        // same failure for a watcher that already has it.
        release.send(()).expect("release the failure wake");
        poll.await.expect("poll finished");
        assert!(sink.wakes().is_empty(), "{:?}", sink.wakes());

        service.poll_once().await;
        assert!(
            sink.wakes().is_empty(),
            "a failed wake a re-watch overtook must not re-report its change: {:?}",
            sink.wakes()
        );
        assert_eq!(service.watching_threads(&repo(), 7).len(), 1);
    }

    fn wiremock_repo(server: &wiremock::MockServer) -> ForgeRepoRef {
        ForgeRepoRef {
            forge: rein_protocol::ForgeKind::GitHub,
            base_url: server.uri(),
            owner: "acme".into(),
            repo: "widget".into(),
        }
    }

    fn pr_json(state: &str, merged: bool) -> serde_json::Value {
        serde_json::json!({
            "number": 7,
            "title": "Add PR watch",
            "state": state,
            "merged": merged,
            "merged_at": if merged { serde_json::json!("2026-01-01T00:03:00Z") } else { serde_json::json!(null) },
            "draft": false,
            "user": {"login": "alice"},
            "head": {"ref": "rein/pr-watch", "sha": "sha-1", "repo": {"full_name": "acme/widget"}},
            "base": {"ref": "main", "sha": "base"},
            "updated_at": "2026-01-01T00:00:01Z",
            "html_url": "https://github.com/acme/widget/pull/7",
            "body": "",
            "mergeable": true,
            "additions": 1,
            "deletions": 0,
            "changed_files": 1,
            "commits": 1,
            "created_at": "2026-01-01T00:00:00Z"
        })
    }

    /// A real forge service whose one GitHub account points at the mock server.
    async fn forge_over(
        server: &wiremock::MockServer,
    ) -> (Arc<crate::forge::ForgeService>, tempfile::TempDir) {
        use rein_protocol::{ForgeAccount, ForgeCredentialSource};

        let dir = tempfile::tempdir().expect("forge data dir");
        let account = ForgeAccount {
            account_id: "acct_1".into(),
            forge: rein_protocol::ForgeKind::GitHub,
            base_url: server.uri(),
            username: Some("alice".into()),
            display_name: None,
            scopes: Vec::new(),
            source: ForgeCredentialSource::Pat,
            created_at: Utc::now(),
        };
        std::fs::write(
            dir.path().join(crate::forge::ACCOUNTS_FILE),
            serde_json::to_vec(&vec![account]).expect("accounts"),
        )
        .expect("write accounts");
        std::fs::write(
            dir.path().join(crate::forge::HOSTS_FILE),
            serde_json::to_vec(&serde_json::json!({
                "hosts": [{"host": "github.com", "forge": "github", "base_url": server.uri()}]
            }))
            .expect("hosts"),
        )
        .expect("write hosts");
        rein_transport::keys::write_secret_file(
            &dir.path().join("forge-token-acct_1"),
            b"test-token",
        )
        .expect("store the token");
        let forge = crate::forge::ForgeService::open(dir.path()).expect("forge service");
        forge.shutdown();
        (forge, dir)
    }

    #[tokio::test]
    async fn watch_reads_do_not_enrol_the_pr_in_the_checks_poller() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v3/repos/acme/widget/pulls/7"))
            .respond_with(ResponseTemplate::new(200).set_body_json(pr_json("open", false)))
            .mount(&server)
            .await;
        // The watch's full read: comments, reviews and checks. All of them
        // must succeed, or the watch never takes a baseline and a leak would
        // go unnoticed.
        for quiet in [
            "/api/v3/repos/acme/widget/issues/7/comments",
            "/api/v3/repos/acme/widget/pulls/7/comments",
            "/api/v3/repos/acme/widget/pulls/7/reviews",
        ] {
            Mock::given(method("GET"))
                .and(path(quiet))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
                .mount(&server)
                .await;
        }
        Mock::given(method("GET"))
            .and(path("/api/v3/repos/acme/widget/commits/sha-1/check-runs"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"total_count": 0, "check_runs": []})),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v3/repos/acme/widget/commits/sha-1/status"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"state": "success", "total_count": 0, "statuses": []}),
            ))
            .mount(&server)
            .await;

        let (forge, _forge_dir) = forge_over(&server).await;
        let repo_ref = wiremock_repo(&server);
        let journal: Arc<dyn Journal> =
            Arc::new(SqliteJournal::in_memory().await.expect("journal"));
        let sink = Arc::new(MockSink::default());
        let service = PrLinkService::new(
            journal,
            Arc::new(ForgePrSource::new(Arc::clone(&forge))),
            sink.clone(),
        );
        let thread_id = thread("th_no_leak");
        sink.add(&thread_id);

        service
            .link(&thread_id, None, &repo_ref, 7)
            .await
            .expect("link");
        service
            .watch(&thread_id, &repo_ref, 7)
            .await
            .expect("watch");
        // The watch's own read completed: it has a baseline to compare with.
        assert!(
            service
                .lock_watches()
                .prs
                .values()
                .flat_map(|watched| watched.watchers.values())
                .all(|watch| watch.baseline.is_some()),
            "the watch read must complete and take a baseline"
        );
        assert!(
            forge.watched_prs().is_empty(),
            "a watch read must not add the PR to the checks poller: {:?}",
            forge.watched_prs()
        );

        // A full poll reads all three quiet paths again and still enrols
        // nothing.
        service.poll_once().await;
        assert_eq!(service.watching_threads(&repo_ref, 7).len(), 1);
        assert!(sink.wakes().is_empty(), "{:?}", sink.wakes());
        assert!(
            forge.watched_prs().is_empty(),
            "a watch poll must not add the PR to the checks poller: {:?}",
            forge.watched_prs()
        );

        service.unwatch(&thread_id, &repo_ref, 7).await;
        service
            .unlink(&thread_id, &repo_ref, 7)
            .await
            .expect("unlink");
        assert!(
            forge.watched_prs().is_empty(),
            "unlinking must not leave a poll behind: {:?}",
            forge.watched_prs()
        );

        // The PR page's own read still registers the PR for its checks poll.
        forge
            .get_pr(Some("acct_1"), &repo_ref, 7)
            .await
            .expect("page read");
        assert_eq!(forge.watched_prs().len(), 1);
    }

    /// On the real thread manager, a watch change is ordered with settling:
    /// settling ends the watches it finds, a settled thread refuses a new
    /// watch, and a settle hook that runs after the thread came back to
    /// Active leaves the watch started since alone.
    #[tokio::test]
    async fn watches_are_ordered_with_settling_on_the_thread_manager() {
        use rein_harness::FakeHarness;
        use rein_protocol::HostId;

        use crate::harnesses::StaticHarnessCatalog;
        use crate::threads::{NewThread, SettleHook, ThreadManagerOptions};

        let dir = tempfile::tempdir().expect("tempdir");
        let host = HostId::new("host_test");
        let store = Arc::new(OAuthStore::open(dir.path()).expect("store"));
        let manager = Arc::new(
            ThreadManager::open(
                Arc::new(SqliteJournal::in_memory().await.expect("journal")),
                Arc::new(StaticHarnessCatalog::with(Arc::new(FakeHarness::new()))),
                host.clone(),
                ThreadManagerOptions {
                    tick_interval: Duration::from_secs(3600),
                    ..ThreadManagerOptions::default()
                },
                None,
            )
            .await
            .expect("manager"),
        );
        let links: Arc<dyn Journal> =
            Arc::new(SqliteJournal::in_memory().await.expect("links journal"));
        let service = PrLinkService::new(
            links,
            MockSource::new(),
            Arc::new(ThreadWakeSink::new(Arc::clone(&manager), store)),
        );
        manager.set_settle_hook(Arc::clone(&service) as Arc<dyn SettleHook>);
        manager.set_link_facts_source(
            Arc::clone(&service) as Arc<dyn crate::threads::LinkFactsSource>
        );
        let thread_id = manager
            .create_thread(NewThread {
                thread_id: None,
                parent_thread_id: None,
                subagent_id: None,
                host,
                harness: rein_protocol::HarnessKind::ClaudeCode,
                agent_id: None,
                workspace_path: dir.path().display().to_string(),
                model: "default".into(),
                prompt: "first".into(),
                attachments: Vec::new(),
                runtime_mode: RuntimeMode::ApprovalRequired,
                reasoning_effort: None,
                fast: false,
                worktree: None,
                start_from_origin: false,
                chat: false,
                start_id: None,
            })
            .await
            .expect("create")
            .thread_id;
        tokio::time::timeout(Duration::from_secs(5), async {
            while manager.thread_is_busy(&thread_id).await {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the first turn finishes");
        service
            .link_known(&thread_id, "acct_1", &repo(), 7)
            .await
            .expect("link");
        service.watch(&thread_id, &repo(), 7).await.expect("watch");
        assert!(service.is_watched(&thread_id));

        manager.settle_thread(&thread_id).await.expect("settle");
        assert!(!service.is_watched(&thread_id), "settling ends the watch");

        let refused = service.watch(&thread_id, &repo(), 7).await;
        assert!(
            matches!(refused, Err(PrLinkError::Settled(_))),
            "a settled thread watches nothing: {refused:?}"
        );
        assert!(!service.is_watched(&thread_id));

        manager
            .unsettle_thread(&thread_id, false, None)
            .await
            .expect("unsettle");
        service
            .watch(&thread_id, &repo(), 7)
            .await
            .expect("watch again once Active");
        // The hook of the earlier settle, arriving late, must not end the
        // watch started after the thread came back.
        SettleHook::settled(&*service, &thread_id).await;
        assert!(service.is_watched(&thread_id));

        // A thread the manager does not know cannot watch either.
        let gone = thread("th_gone");
        service
            .link_known(&gone, "acct_1", &repo(), 7)
            .await
            .expect("link");
        assert!(matches!(
            service.watch(&gone, &repo(), 7).await,
            Err(PrLinkError::ThreadNotFound(_))
        ));
        manager.shutdown().await;
    }
}
