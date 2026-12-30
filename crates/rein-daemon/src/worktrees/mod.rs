//! Worktree tracking (subagent isolation, thread workspaces, harness-made).
//!
//! rein creates git worktrees for isolated subagents, and threads (or the
//! harness CLIs under them) work in or create others. The [`WorktreeTracker`]
//! keeps a picture of all of them so Settings can show what is in use, what is
//! settled, and clear the leftovers.
//!
//! Three origins feed the picture:
//!
//! - **subagent**: derived live from [`SubagentManager`]; rein owns the
//!   directory and the `rein/sa-*` branch.
//! - **thread**: derived live from every thread whose workspace is a linked
//!   worktree rein did not create.
//! - **harness**: observed by a watcher over the thread event stream (a turn
//!   that leaves a new linked worktree behind, or a tool call that touches
//!   one) and persisted in `worktrees.db`.
//!
//! Listing is computed fresh on every call; only harness observations are
//! stored. Clearing removes checkouts from disk and, for owned entries, the
//! `rein/` branch rein created.

mod branch_naming;
pub mod cleanup;
pub mod create;
pub(crate) mod git;
pub(crate) mod ownership;
mod remove_command;
pub mod settings;
pub(crate) mod staging;
mod store;
#[cfg(test)]
mod tests;
pub(crate) mod trash;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use rein_protocol::{
    AgentState, Event, Item, SkippedWorktree, SubagentId, SubagentIsolation, SubagentView,
    ThreadFilter, ThreadId, TrackedWorktree, WorktreeAccess, WorktreeOrigin, WorktreeStatus,
};
use store::{StoredWorktree, WorktreeStore};
use tokio::sync::{Mutex, broadcast};
use tokio::task::JoinHandle;

use crate::coalesce::Coalescer;
use crate::journal::WireEvent;
use crate::subagents::SubagentManager;
use crate::threads::ThreadManager;

/// Minimum gap between `git worktree list` refreshes for one repository.
const CACHE_REFRESH: Duration = Duration::from_secs(2);

/// Minimum gap between persisted writes for one (worktree, thread) pair.
const RECORD_THROTTLE: Duration = Duration::from_secs(15);

/// Entries the throttle map may hold before stale ones are dropped.
const RECENT_LIMIT: usize = 1024;

/// How long an unfinished turn's snapshot can make overlapping turns shared.
const SNAPSHOT_TTL: Duration = Duration::from_secs(6 * 60 * 60);

/// Longest a listing may spend in git before giving up. Clearing is bounded by
/// the removal itself, so it has no budget.
const GIT_BUDGET: Duration = Duration::from_secs(60);

/// How many nested subagent worktrees a repository lookup may follow.
const MAX_REPO_HOPS: usize = 8;

/// How often the first turn's thread row may still be missing.
const META_RETRIES: usize = 20;

/// Wait between those retries.
const META_RETRY_GAP: Duration = Duration::from_millis(25);

/// Failures opening the tracker.
#[derive(Debug, thiserror::Error)]
pub enum WorktreeError {
    /// The observation store could not be opened.
    #[error("could not open the worktree store: {0}")]
    Store(String),
}

/// The result of a clear request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClearOutcome {
    /// Paths removed.
    pub removed: Vec<String>,
    /// Paths left in place, with reasons.
    pub skipped: Vec<SkippedWorktree>,
    /// The fresh list after clearing.
    pub worktrees: Vec<TrackedWorktree>,
}

/// The daemon-wide worktree tracker.
#[derive(Clone)]
pub struct WorktreeTracker {
    inner: Arc<Inner>,
}

struct Inner {
    threads: Arc<ThreadManager>,
    subagents: Arc<SubagentManager>,
    data_dir: PathBuf,
    /// Normalised `<data_dir>/subagents`; worktrees under it are rein's own.
    subagents_root: PathBuf,
    store: WorktreeStore,
    /// Worktree lists taken at turn start, keyed by thread id.
    snapshots: std::sync::Mutex<HashMap<String, Snapshot>>,
    /// Per-repository worktree lists for tool-call matching.
    repo_cache: RepoCaches,
    /// Thread id to the main worktree of its repository and the top level of
    /// its own checkout.
    thread_repos: std::sync::Mutex<HashMap<String, ThreadRepo>>,
    /// Threads whose checkout is being noted after a turn, and whether another
    /// turn ended meanwhile (see [`Inner::note_checkout_aside`]).
    noting: std::sync::Mutex<HashMap<ThreadId, bool>>,
    /// Last persisted write per (worktree, thread).
    recent: std::sync::Mutex<HashMap<(String, String), Instant>>,
    /// Serialises clears so two requests cannot race on one directory.
    clear_lock: Mutex<()>,
    /// Scheduled tasks whose threads keep their worktrees through a clear.
    schedules: std::sync::Mutex<Option<Arc<crate::schedules::ScheduleService>>>,
    /// The daemon's terminals: a clear ends the idle ones in its checkout.
    terminals: std::sync::Mutex<Option<Arc<crate::terminal::TerminalManager>>>,
    watcher: std::sync::Mutex<Option<JoinHandle<()>>>,
    /// This machine's worktree settings, for the location a clear's trash
    /// folder may sit in (ADR-208).
    settings: std::sync::Mutex<Option<Arc<settings::WorktreeSettingsStore>>>,
    /// Approvals of the projects' own remove commands (ADR-280).
    project_config: std::sync::Mutex<Option<Arc<crate::project_config::ProjectConfigStore>>>,
    closed: AtomicBool,
    /// The Settings listing, keyed by a fingerprint of everything it reads
    /// outside git (threads, their state, subagents, recorded observations):
    /// one computation at a time, reused for [`LISTING_TTL`] while those are
    /// unchanged (ADR-125). The flag says the computation finished; a
    /// timed-out one is never reused.
    listing: Arc<Coalescer<u64, (Vec<TrackedWorktree>, bool)>>,
    /// The automatic cleanup and what it did (ADR-267).
    cleanup: cleanup::Cleanup,
}

/// How long a worktree listing is reused while nothing it reads outside git
/// changed. Each one runs git in every tracked checkout, and Settings, every
/// window and every reconnect ask for it. A thread starting, settling or
/// moving, a subagent, or a new observation changes the fingerprint and so
/// computes a new listing at once; only what git alone reports (a checkout's
/// dirtiness, a branch, a checkout removed by hand) can be this old. Clearing
/// and saving the settings start over.
const LISTING_TTL: Duration = Duration::from_secs(20);

#[derive(Clone)]
struct ThreadRepo {
    /// Main worktree of the repository.
    repo: PathBuf,
    /// Top level of the checkout the thread itself works in.
    own: PathBuf,
}

struct Snapshot {
    /// The repository the snapshot belongs to.
    repo: PathBuf,
    worktrees: Vec<git::GitWorktree>,
    /// Another turn on the same repository overlapped this one, so a new
    /// worktree cannot be attributed to this thread alone.
    shared: bool,
    /// When the turn started; a snapshot whose turn never reported completion
    /// stops counting as an overlapping turn after [`SNAPSHOT_TTL`].
    opened: Instant,
}

struct RepoCache {
    worktrees: Vec<git::GitWorktree>,
    refreshed: Instant,
}

/// Per-repository worktree lists, refreshed at most once per
/// [`CACHE_REFRESH`], so tool-call matching never shells out per event.
#[derive(Default)]
struct RepoCaches(std::sync::Mutex<HashMap<PathBuf, RepoCache>>);

impl RepoCaches {
    fn put(&self, repo: &Path, worktrees: Vec<git::GitWorktree>) {
        lock(&self.0).insert(
            repo.to_path_buf(),
            RepoCache {
                worktrees,
                refreshed: Instant::now(),
            },
        );
    }

    fn clear(&self) {
        lock(&self.0).clear();
    }

    fn matching(&self, repo: &Path, candidate: &Path) -> Option<git::GitWorktree> {
        lock(&self.0)
            .get(repo)?
            .worktrees
            .iter()
            .find(|worktree| candidate.starts_with(&worktree.path))
            .cloned()
    }

    fn stale(&self, repo: &Path) -> bool {
        lock(&self.0)
            .get(repo)
            .is_none_or(|cache| cache.refreshed.elapsed() >= CACHE_REFRESH)
    }

    /// Linked worktrees of `repo` that contain one of `candidates`.
    ///
    /// Blocking. Only shells out when a candidate sits under the repository's
    /// parent tree (or the call mentions `worktree`), matches no cached
    /// worktree and the cache is stale. A failed refresh still counts as an
    /// attempt, so a missing repository is not retried on every event.
    fn match_candidates(
        &self,
        repo: &Path,
        candidates: &[String],
        mentions: bool,
    ) -> Vec<git::GitWorktree> {
        let parent = repo.parent().map(Path::to_path_buf);
        let mut hits: Vec<git::GitWorktree> = Vec::new();
        let mut refreshed = false;
        for candidate in candidates {
            let candidate = git::norm(Path::new(candidate));
            let mut hit = self.matching(repo, &candidate);
            if hit.is_none()
                && !refreshed
                && (mentions || parent.as_ref().is_some_and(|p| candidate.starts_with(p)))
                && self.stale(repo)
            {
                refreshed = true;
                match git::list_worktrees(repo) {
                    Ok(list) => self.put(repo, list),
                    Err(error) => {
                        tracing::debug!(
                            %error,
                            repo = %repo.display(),
                            "could not refresh a worktree list for tool-call matching"
                        );
                        // A failed refresh still counts as an attempt, so a
                        // missing repository is not retried on every event.
                        self.put(repo, Vec::new());
                    }
                }
                hit = self.matching(repo, &candidate);
            }
            if let Some(hit) = hit
                && hits.iter().all(|seen| seen.path != hit.path)
            {
                hits.push(hit);
            }
        }
        hits
    }
}

/// What one listing needs from the async world, as plain data.
pub(crate) struct ListInput {
    pub subagents: Vec<SubagentView>,
    /// Parent thread id to its workspace path.
    pub parent_workspaces: HashMap<String, String>,
    /// Subagent id to the repository stored when it was spawned.
    pub subagent_repos: HashMap<String, PathBuf>,
    pub threads: Vec<ThreadInfo>,
    pub stored: Vec<StoredWorktree>,
    pub subagents_root: PathBuf,
}

impl ListInput {
    /// A hash of everything here, so a cached listing is reused only while
    /// none of it changed. Maps are hashed in key order.
    fn fingerprint(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        format!("{:?}", self.subagents).hash(&mut hasher);
        let parents: std::collections::BTreeMap<_, _> = self.parent_workspaces.iter().collect();
        parents.hash(&mut hasher);
        let repos: std::collections::BTreeMap<_, _> = self.subagent_repos.iter().collect();
        repos.hash(&mut hasher);
        format!("{:?}", self.threads).hash(&mut hasher);
        format!("{:?}", self.stored).hash(&mut hasher);
        self.subagents_root.hash(&mut hasher);
        hasher.finish()
    }
}

/// One thread as the listing sees it.
#[derive(Clone, Debug)]
pub(crate) struct ThreadInfo {
    pub thread_id: ThreadId,
    pub title: String,
    pub workspace: String,
    pub working: bool,
    pub last_activity: DateTime<Utc>,
}

/// One thread's workspace, in every form clearing compares entries against.
#[derive(Clone, Debug)]
pub(crate) struct ThreadWorkspace {
    pub thread_id: ThreadId,
    /// See [`workspace_forms`]; the listing also adds the top level of the
    /// checkout the workspace is in when that is a linked worktree.
    pub forms: Vec<PathBuf>,
}

/// Every form of a recorded thread workspace a comparison must consider.
///
/// The normalised path, plus, when the recorded path does not exist (a branch
/// switch removed `src/`, a symlinked parent now points elsewhere), the
/// recorded path with `.`/`..` folded lexically: the checkout it was recorded
/// in still holds it, whatever the filesystem resolves it to now. Blocking
/// (touches the filesystem). Both the Clear-all selection and the bulk live
/// re-check use exactly this, with [`workspace_inside`].
pub(crate) fn workspace_forms(recorded: &Path) -> Vec<PathBuf> {
    let mut forms = vec![git::norm(recorded)];
    if !recorded.exists() {
        let folded = git::fold(recorded.to_path_buf());
        if !forms.contains(&folded) {
            forms.push(folded);
        }
    }
    forms
}

/// Whether any form of a thread workspace is `entry` or lies inside it, by
/// whole path components (a sibling `wt-a2` is not inside `wt-a`).
fn workspace_inside(forms: &[PathBuf], entry: &Path) -> bool {
    forms.iter().any(|form| form.starts_with(entry))
}

/// The threads whose workspace never protects `entry`: an owned entry's own
/// subagent child, which works in exactly the worktree it leaves behind.
///
/// Recognised as the accessor carrying the entry's own subagent id. Every
/// other thread counts, and a non-owned entry exempts none.
fn own_child_threads(entry: &TrackedWorktree) -> HashSet<ThreadId> {
    if !entry.owned {
        return HashSet::new();
    }
    entry
        .accessed_by
        .iter()
        .filter(|access| access.subagent_id.is_some() && access.subagent_id == entry.subagent_id)
        .map(|access| access.thread_id.clone())
        .collect()
}

/// What the live re-check found using an entry.
enum LiveUse {
    /// Something is busy in it; the entry with fresh `working` flags.
    Active(TrackedWorktree),
    /// Nothing is busy, but a bulk clear found a thread working in it.
    ThreadWorkspace,
    /// A thread with an enabled scheduled task works in it.
    ScheduledThread,
}

/// The reason for an entry a bulk clear leaves alone because it is (or holds)
/// a thread's workspace (never forceable).
const THREAD_WORKSPACE: &str = "is a thread workspace";

/// The reason for an entry a clear leaves alone because a thread with an
/// enabled scheduled task works in it (never forceable).
const SCHEDULED_THREAD: &str = "has an enabled scheduled task";

/// A thread that might still use an entry, gathered from one of the sources a
/// live re-check consults. Its activity is read only once all are collected.
struct Candidate {
    thread_id: ThreadId,
    title: String,
    subagent_id: Option<SubagentId>,
    last_seen: DateTime<Utc>,
}

/// Tells the threads from before the token of their worktree was recorded when
/// it was made: rein noted each one in `worktrees.db` right after it made it
/// (ADR-264). Their forks and side chats learn it from them.
///
/// Before anything at startup asks whose a worktree is, or starts a turn: a
/// thread that does not know its own yet would be refused, or take it for
/// another one in its place.
///
/// A clear forgets the row, so one that names the thread is about the worktree
/// it got. The branch in it is the thread's only while no other thread is named,
/// since any of them may have written it.
pub(crate) async fn tell_older_threads(
    threads: &ThreadManager,
    data_dir: &Path,
    deadline: Option<std::time::Instant>,
) {
    let stored = match WorktreeStore::connect(data_dir.join("worktrees.db")).await {
        Ok(store) => store.load().await,
        Err(error) => Err(error),
    };
    let stored = match stored {
        Ok(stored) => stored,
        Err(error) => {
            tracing::warn!(%error, "could not load worktree observations");
            Vec::new()
        }
    };
    for worktree in stored {
        if worktree.origin != WorktreeOrigin::Thread {
            continue;
        }
        let branch = match worktree.accesses.as_slice() {
            [_] => worktree.branch.as_deref(),
            _ => None,
        };
        for access in &worktree.accesses {
            let thread_id = ThreadId::new(&access.thread_id);
            threads
                .note_minted(
                    &thread_id,
                    &worktree.path,
                    access.last_seen,
                    branch,
                    deadline,
                )
                .await;
        }
    }
    threads.note_forked_checkouts(deadline).await;
}

/// Finishes the rollback of creates that never reached a thread.
///
/// Runs once the threads are read, and before anything at startup can start a
/// turn, a subagent's run or another create: a checkout that is in use, or about
/// to be, is then the workspace of a thread that is known here. That thread keeps
/// it: the sweep drops the record without touching the worktree.
pub(crate) async fn sweep_unfinished_creates(
    threads: &ThreadManager,
    data_dir: &Path,
    startup: &crate::fs::startup::StartupPaths,
) {
    if !create::has_pending_creates(data_dir) {
        return;
    }
    if startup.cleanup_deferred() {
        tracing::warn!(
            "workspace probes still outstanding, leaving unfinished creates for the next start"
        );
        return;
    }
    let Some(in_use) = threads.protected_workspaces().await else {
        return;
    };
    let data_dir = data_dir.to_path_buf();
    let swept = tokio::task::spawn_blocking(move || {
        crate::worktrees::create::sweep_pending(&data_dir, &in_use)
    })
    .await;
    match swept {
        Ok(paths) if !paths.is_empty() => {
            tracing::info!(
                count = paths.len(),
                "removed worktrees left by creates that never finished"
            );
        }
        Ok(_) => {}
        Err(error) => tracing::warn!(%error, "could not sweep unfinished worktree creates"),
    }
}

impl WorktreeTracker {
    pub(crate) fn staging_backups(&self) -> PathBuf {
        self.inner.data_dir.join("git-staging")
    }

    /// Opens the tracker over `<data_dir>/worktrees.db`.
    ///
    /// Call [`Self::start`] once the daemon is ready.
    pub async fn open(
        threads: Arc<ThreadManager>,
        subagents: Arc<SubagentManager>,
        data_dir: PathBuf,
    ) -> Result<Self, WorktreeError> {
        let store = WorktreeStore::connect(data_dir.join("worktrees.db"))
            .await
            .map_err(|error| WorktreeError::Store(error.to_string()))?;
        // Checkouts a clear moved aside before this daemon stopped (ADR-208).
        trash::sweep(std::slice::from_ref(&data_dir));
        Ok(Self::with_store(threads, subagents, data_dir, store))
    }

    /// An in-memory tracker for tests.
    pub async fn in_memory(
        threads: Arc<ThreadManager>,
        subagents: Arc<SubagentManager>,
        data_dir: PathBuf,
    ) -> Result<Self, WorktreeError> {
        let store = WorktreeStore::in_memory()
            .await
            .map_err(|error| WorktreeError::Store(error.to_string()))?;
        Ok(Self::with_store(threads, subagents, data_dir, store))
    }

    fn with_store(
        threads: Arc<ThreadManager>,
        subagents: Arc<SubagentManager>,
        data_dir: PathBuf,
        store: WorktreeStore,
    ) -> Self {
        let subagents_root = git::norm(&data_dir.join("subagents"));
        let cleanup = cleanup::Cleanup::open(&data_dir);
        Self {
            inner: Arc::new(Inner {
                threads,
                subagents,
                data_dir,
                subagents_root,
                store,
                snapshots: std::sync::Mutex::new(HashMap::new()),
                repo_cache: RepoCaches::default(),
                thread_repos: std::sync::Mutex::new(HashMap::new()),
                noting: std::sync::Mutex::new(HashMap::new()),
                recent: std::sync::Mutex::new(HashMap::new()),
                clear_lock: Mutex::new(()),
                schedules: std::sync::Mutex::new(None),
                terminals: std::sync::Mutex::new(None),
                watcher: std::sync::Mutex::new(None),
                settings: std::sync::Mutex::new(None),
                project_config: std::sync::Mutex::new(None),
                closed: AtomicBool::new(false),
                // A listing that timed out or failed is never reused.
                listing: Arc::new(Coalescer::with_reusable(LISTING_TTL, 4, |(_, complete)| {
                    *complete
                })),
                cleanup,
            }),
        }
    }

    /// Installs this machine's worktree settings: a checkout inside the
    /// configured location is moved into that location's trash folder when
    /// cleared, and what an earlier daemon left there is finished now
    /// (ADR-208).
    pub fn set_settings(&self, store: Arc<settings::WorktreeSettingsStore>) {
        *lock(&self.inner.settings) = Some(store);
        if let Some(location) = self.inner.location() {
            trash::sweep(&[location]);
        }
    }

    /// Installs the `rein.json` approvals, so a project's own approved remove
    /// command removes the worktrees rein made for its threads (ADR-280).
    /// Without them every worktree is removed by rein.
    pub fn set_project_config(&self, store: Arc<crate::project_config::ProjectConfigStore>) {
        *lock(&self.inner.project_config) = Some(store);
    }

    /// Installs the schedule service so an enabled task protects its thread's
    /// checkout from a clear.
    pub fn set_schedule_service(&self, service: Arc<crate::schedules::ScheduleService>) {
        *lock(&self.inner.schedules) = Some(service);
    }

    /// Installs the terminals, so a clear can end the shells left at their
    /// prompt in the checkout it removes (ADR-258).
    pub fn set_terminals(&self, terminals: Arc<crate::terminal::TerminalManager>) {
        *lock(&self.inner.terminals) = Some(terminals);
    }

    /// Starts the observation watcher over the thread event stream.
    pub fn start(&self) {
        let mut slot = lock(&self.inner.watcher);
        if slot.is_some() {
            return;
        }
        let root = self.staging_backups();
        tokio::task::spawn_blocking(move || staging::sweep(&root));
        let weak = Arc::downgrade(&self.inner);
        let handle = tokio::spawn(async move {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            let mut events = inner.threads.subscribe();
            drop(inner);
            loop {
                let item = events.recv().await;
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                if inner.closed.load(Ordering::Relaxed) {
                    return;
                }
                match item {
                    Ok(event) => inner.observe(event, git::OBSERVATION_GIT_TIMEOUT).await,
                    Err(broadcast::error::RecvError::Lagged(missed)) => {
                        tracing::debug!(missed, "worktree watcher skipped thread events");
                    }
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            }
        });
        *slot = Some(handle);
    }

    /// Stops the watcher. Tracked worktrees stay on disk.
    pub async fn shutdown(&self) {
        self.inner.closed.store(true, Ordering::Relaxed);
        if let Some(handle) = lock(&self.inner.watcher).take() {
            handle.abort();
        }
        // A removal under way sees the flag and puts its folder back, or the
        // next start finishes it from its record (ADR-208).
        if let Some(handle) = lock(&self.inner.cleanup.task).take() {
            handle.abort();
        }
    }

    /// Persists a thread's own worktree, so it stays in Settings after the
    /// thread is deleted.
    ///
    /// While the thread exists the listing derives the same row live from its
    /// workspace; this record is what keeps the checkout clearable once there
    /// is no thread left to derive it from. Best-effort: a failure is logged
    /// and the thread is not affected.
    pub async fn register_thread_worktree(&self, thread_id: &ThreadId, path: &str) {
        let worktree = std::path::PathBuf::from(path);
        // Resolve outside the async runtime: both calls shell out to git.
        let resolved = tokio::task::spawn_blocking({
            let worktree = worktree.clone();
            move || {
                let repo = git::repo_of(&worktree)?;
                if repo == worktree {
                    return None;
                }
                let branch = git::current_branch(&worktree, GIT_BUDGET).ok().flatten();
                Some((repo, branch))
            }
        })
        .await;
        let Ok(Some((repo, branch))) = resolved else {
            tracing::warn!(%path, "could not resolve a thread worktree for tracking");
            return;
        };
        self.record(thread_id, &worktree, &repo, branch.as_deref())
            .await;
    }

    /// Records the worktree that `thread_id` has as `checkout`, also while there is
    /// nothing of it yet (ADR-264).
    pub(crate) async fn record_checkout(
        &self,
        thread_id: &ThreadId,
        checkout: &crate::journal::ThreadCheckout,
    ) {
        let common = PathBuf::from(&checkout.common_dir);
        let repo = tokio::task::spawn_blocking(move || git::repo_of(&common)).await;
        if let Ok(Some(repo)) = repo {
            let (path, branch) = (Path::new(&checkout.path), checkout.branch.as_deref());
            self.record(thread_id, path, &repo, branch).await;
        }
    }

    async fn record(&self, thread_id: &ThreadId, path: &Path, repo: &Path, branch: Option<&str>) {
        let (Some(repo), Some(path)) = (repo.to_str(), path.to_str()) else {
            return;
        };
        if let Err(error) = self
            .inner
            .store
            .record(
                path,
                repo,
                branch,
                WorktreeOrigin::Thread,
                thread_id.as_str(),
                None,
                Utc::now(),
            )
            .await
        {
            tracing::warn!(%error, %path, "could not record a thread worktree");
        }
    }

    /// Lists every tracked worktree.
    ///
    /// Active first, then orphaned, then settled; newest `last_seen` first
    /// within each group. Concurrent requests share one computation, and its
    /// answer is reused for [`LISTING_TTL`] until something it shows changes
    /// (see [`Self::invalidate_listing`]).
    pub async fn list(&self) -> Vec<TrackedWorktree> {
        let input = Arc::new(self.inner.list_input().await);
        let key = input.fingerprint();
        let this = self.clone();
        let (entries, _complete) = self
            .inner
            .listing
            .get(key, move || {
                let this = this.clone();
                let input = Arc::clone(&input);
                async move {
                    match this.list_once(true, Some(input)).await {
                        Some((entries, _)) => (entries, true),
                        None => (Vec::new(), false),
                    }
                }
            })
            .await;
        entries
    }

    /// Makes the next [`Self::list`] compute again.
    pub fn invalidate_listing(&self) {
        self.inner.listing.invalidate_all();
    }

    /// [`Self::list`], optionally without the dirty check.
    ///
    /// Clearing first lists without `git status` for every entry because the
    /// per-entry removal checks dirtiness again anyway; the final response
    /// listing asks git for it.
    ///
    /// Also returns every thread workspace (and its checkout's top level),
    /// which clearing everything must leave alone whatever row names it.
    async fn list_with(&self, with_dirty: bool) -> (Vec<TrackedWorktree>, Vec<ThreadWorkspace>) {
        self.list_once(with_dirty, None).await.unwrap_or_default()
    }

    /// [`Self::list_with`] over `input` (read now when `None`); `None` when
    /// the listing failed or timed out.
    async fn list_once(
        &self,
        with_dirty: bool,
        input: Option<Arc<ListInput>>,
    ) -> Option<(Vec<TrackedWorktree>, Vec<ThreadWorkspace>)> {
        let input = match input {
            Some(input) => input,
            None => Arc::new(self.inner.list_input().await),
        };
        let inner = Arc::clone(&self.inner);
        let computed = tokio::time::timeout(
            GIT_BUDGET,
            tokio::task::spawn_blocking(move || compute_listing(&input, with_dirty)),
        )
        .await;
        let (entries, gone, thread_workspaces) = match computed {
            Ok(Ok(result)) => result,
            Ok(Err(error)) => {
                tracing::warn!(%error, "worktree listing task failed");
                return None;
            }
            Err(_) => {
                tracing::warn!("worktree listing timed out");
                return None;
            }
        };
        // A harness worktree whose directory is gone has nothing left to clear.
        for path in gone {
            if let Err(error) = inner.store.delete(&path).await {
                tracing::warn!(%error, %path, "could not forget a vanished worktree");
            }
        }
        Some((entries, thread_workspaces))
    }

    /// Removes tracked worktrees from disk.
    ///
    /// `paths: None` targets every non-active entry except thread workspaces
    /// (by origin, or a row that is a listed thread's workspace or holds one),
    /// which are only removed when named explicitly. `bulk` applies that
    /// thread-workspace exclusion to the given paths too (Settings' Clear all
    /// sends the paths it showed with `bulk: true`). Every entry the exclusion
    /// leaves out is reported as skipped, and a bulk clear's live re-check
    /// leaves out an entry that any thread, busy or settled, now works in.
    /// Active entries are never removed. Without `force`, dirty worktrees and
    /// owned branches with unmerged commits are skipped.
    ///
    /// `seen` has the [`TrackedWorktree::identity`] each path was shown with. An
    /// entry that is about another checkout by now is left alone, and with
    /// `force` so is one without: what it holds would go unseen (ADR-264).
    pub async fn clear(
        &self,
        paths: Option<Vec<String>>,
        force: bool,
        bulk: bool,
        seen: &BTreeMap<String, String>,
    ) -> ClearOutcome {
        self.clear_with(paths, force, bulk, seen, |_| std::future::ready(()))
            .await
    }

    /// [`Self::clear`], running `after_preflight` for every entry between its
    /// preflight and prepare (see [`run_clear_entry`]); tests use it to change
    /// one entry's surroundings while another is being cleared.
    async fn clear_with<F, Fut>(
        &self,
        paths: Option<Vec<String>>,
        force: bool,
        bulk: bool,
        seen: &BTreeMap<String, String>,
        mut after_preflight: F,
    ) -> ClearOutcome
    where
        F: FnMut(String) -> Fut,
        Fut: std::future::Future<Output = ()>,
    {
        let _guard = self.inner.clear_lock.lock().await;
        let bulk = bulk || paths.is_none();
        let (entries, thread_workspaces) = self.list_with(false).await;
        let selection = select_entries(&entries, paths.as_deref(), bulk, &thread_workspaces);
        let mut removed = Vec::new();
        let mut skipped = selection.skipped;
        // Each repository's common dir is resolved once for the whole clear.
        let commons = Arc::new(git::CommonDirs::default());
        // One entry at a time: the listing is a snapshot, so each removal runs
        // a blocking preflight, then asks the live thread and subagent state
        // again, and only then touches the disk. Both spawn_blocking calls are
        // awaited rather than timed out.
        for entry in selection.targets {
            let entry = entry.clone();
            let path = entry.path.clone();
            let identity = entry.identity.clone();
            let mut unseen = false;
            let is_the_one_shown = match seen.get(&path) {
                Some(shown) => {
                    let known = shown.strip_suffix(UNSEEN_SHOWN);
                    unseen = force && known.is_some();
                    is_as_shown(identity.as_deref(), known.unwrap_or(shown))
                }
                None => !force,
            };
            if !is_the_one_shown {
                skipped.push(SkippedWorktree {
                    path,
                    reason: NOT_AS_SHOWN.into(),
                    identity: None,
                });
                continue;
            }
            let commons = Arc::clone(&commons);
            match run_clear_entry(
                &self.inner,
                entry,
                force,
                unseen,
                bulk,
                commons,
                &mut after_preflight,
            )
            .await
            {
                Ok(ClearOne::Removed) => removed.push(path),
                Ok(ClearOne::RemovedWithBranchFailure(reason)) => {
                    skipped.push(SkippedWorktree {
                        path,
                        reason,
                        identity,
                    });
                }
                Err(reason) => skipped.push(SkippedWorktree {
                    path,
                    identity: identity.map(|identity| {
                        let read = if reason == UNSEEN { UNSEEN_SHOWN } else { "" };
                        identity + read
                    }),
                    reason,
                }),
            }
        }
        for path in &removed {
            if let Err(error) = self.inner.store.delete(path).await {
                tracing::warn!(%error, %path, "could not forget a cleared worktree");
            }
        }
        self.inner.repo_cache.clear();
        self.invalidate_listing();
        let worktrees = self.list().await;
        ClearOutcome {
            removed,
            skipped,
            worktrees,
        }
    }
}

impl Inner {
    /// The configured worktree location, expanded, when there is one.
    fn location(&self) -> Option<PathBuf> {
        let store = lock(&self.settings).clone()?;
        let location = store.get().location?;
        settings::expand_location(&location, dirs::home_dir().as_deref()).ok()
    }

    /// The folders whose trash a cleared checkout may be moved into: the
    /// data directory (default location, subagents) and the configured
    /// location (see [`trash::trash_dir_for`]).
    fn trash_roots(&self) -> Vec<PathBuf> {
        let mut roots = vec![self.data_dir.clone()];
        roots.extend(self.location());
        roots
    }
}

fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Every thread the listing considers, children and snoozed included.
fn thread_filter() -> ThreadFilter {
    ThreadFilter {
        include_snoozed: true,
        include_children: true,
        ..ThreadFilter::default()
    }
}

// ---------------------------------------------------------------------------
// Observation
// ---------------------------------------------------------------------------

/// Opens a turn-start snapshot for `thread`, returning whether another turn on
/// `repo` is already running.
///
/// Both overlapping snapshots become `shared`: neither turn can claim a
/// worktree that appears while the other is running.
fn open_snapshot(
    snapshots: &mut HashMap<String, Snapshot>,
    thread: &str,
    repo: &Path,
    worktrees: Vec<git::GitWorktree>,
) -> bool {
    // A turn that never reported completion (a crashed harness, a deleted
    // thread) must not mark every later turn on its repository as shared.
    snapshots.retain(|_, snapshot| snapshot.opened.elapsed() < SNAPSHOT_TTL);
    let mut shared = false;
    for snapshot in snapshots.values_mut() {
        if snapshot.repo == repo {
            snapshot.shared = true;
            shared = true;
        }
    }
    snapshots.insert(
        thread.to_owned(),
        Snapshot {
            repo: repo.to_path_buf(),
            worktrees,
            shared,
            opened: Instant::now(),
        },
    );
    shared
}

/// Whether a turn's new worktrees can be attributed to its own thread.
fn diff_attributable(snapshot: &Snapshot) -> bool {
    !snapshot.shared
}

impl Inner {
    /// Handles one event within `limit`. One event can take several git calls
    /// and file reads, and every thread's next event waits behind it, so a
    /// repository on a dead drive costs its own event and no more.
    async fn observe(self: &Arc<Self>, wire: WireEvent, limit: Duration) {
        let thread_id = wire.thread_id.clone();
        if tokio::time::timeout(limit, self.handle_wire(wire))
            .await
            .is_err()
        {
            tracing::debug!(%thread_id, "gave up on a thread event whose repository does not answer");
        }
    }

    /// Notes what the thread's worktree has checked out, beside the event
    /// loop: git may take long there. One note at a time per thread, so an
    /// older answer never replaces a newer one; a turn that ends meanwhile is
    /// noted after it.
    fn note_checkout_aside(self: &Arc<Self>, thread_id: ThreadId) {
        {
            let mut noting = lock(&self.noting);
            if let Some(again) = noting.get_mut(&thread_id) {
                *again = true;
                return;
            }
            noting.insert(thread_id.clone(), false);
        }
        let inner = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                inner.threads.note_checkout(&thread_id).await;
                let mut noting = lock(&inner.noting);
                let again = noting.get_mut(&thread_id).is_some_and(std::mem::take);
                if !again || inner.closed.load(Ordering::Relaxed) {
                    noting.remove(&thread_id);
                    return;
                }
            }
        });
    }

    async fn handle_wire(self: &Arc<Self>, wire: WireEvent) {
        match wire.event {
            Event::TurnStarted { thread_id, .. } => self.turn_started(&thread_id).await,
            Event::TurnCompleted { thread_id, .. } => {
                // The agent may have committed or switched branches; that is
                // what a removed worktree comes back to (ADR-264).
                self.note_checkout_aside(thread_id.clone());
                self.turn_completed(&thread_id).await;
            }
            Event::ToolCall {
                thread_id,
                tool_call,
                ..
            } => {
                if let Some(input) = tool_call.input {
                    self.tool_input(&thread_id, &input).await;
                }
            }
            Event::ItemCompleted {
                thread_id,
                item: Item::ToolCall { tool_call, .. },
                ..
            } => {
                if let Some(input) = tool_call.input {
                    self.tool_input(&thread_id, &input).await;
                }
            }
            _ => {}
        }
    }

    /// The main worktree of the repository a thread works in.
    async fn repo_for_thread(self: &Arc<Self>, thread_id: &ThreadId) -> Option<PathBuf> {
        self.thread_repo(thread_id).await.map(|found| found.repo)
    }

    async fn thread_repo(self: &Arc<Self>, thread_id: &ThreadId) -> Option<ThreadRepo> {
        if let Some(found) = lock(&self.thread_repos).get(thread_id.as_str()) {
            return Some(found.clone());
        }
        let meta = self.threads.thread_meta(thread_id).await?;
        self.thread_repo_at(thread_id, &meta.workspace_path).await
    }

    /// The repository and checkout top for a thread working at `workspace`.
    async fn thread_repo_at(
        self: &Arc<Self>,
        thread_id: &ThreadId,
        workspace: &str,
    ) -> Option<ThreadRepo> {
        let workspace = PathBuf::from(workspace);
        let found = tokio::task::spawn_blocking(move || {
            let repo = git::repo_of(&workspace)?;
            let own = git::toplevel(&workspace).unwrap_or_else(|| git::norm(&workspace));
            Some(ThreadRepo { repo, own })
        })
        .await
        .ok()
        .flatten()?;
        lock(&self.thread_repos).insert(thread_id.as_str().to_owned(), found.clone());
        Some(found)
    }

    /// [`Self::thread_repo`], but waits out the window where a brand-new
    /// thread has broadcast `TurnStarted` before its row exists.
    async fn thread_repo_when_known(self: &Arc<Self>, thread_id: &ThreadId) -> Option<ThreadRepo> {
        for attempt in 0..META_RETRIES {
            if let Some(meta) = self.threads.thread_meta(thread_id).await {
                return self.thread_repo_at(thread_id, &meta.workspace_path).await;
            }
            if attempt + 1 < META_RETRIES {
                tokio::time::sleep(META_RETRY_GAP).await;
            }
        }
        None
    }

    async fn list_repo(self: &Arc<Self>, repo: &Path) -> Option<Vec<git::GitWorktree>> {
        let repo = repo.to_path_buf();
        let listed = {
            let repo = repo.clone();
            tokio::task::spawn_blocking(move || git::list_worktrees(&repo))
                .await
                .ok()?
        };
        match listed {
            Ok(list) => {
                self.repo_cache.put(&repo, list.clone());
                Some(list)
            }
            Err(error) => {
                tracing::debug!(%error, repo = %repo.display(), "could not list worktrees");
                None
            }
        }
    }

    async fn turn_started(self: &Arc<Self>, thread_id: &ThreadId) {
        // `create_thread` broadcasts `TurnStarted` before it inserts the thread,
        // so the very first turn can arrive before `thread_meta` knows it.
        let Some(found) = self.thread_repo_when_known(thread_id).await else {
            return;
        };
        let repo = found.repo;
        let Some(worktrees) = self.list_repo(&repo).await else {
            return;
        };
        let mut snapshots = lock(&self.snapshots);
        open_snapshot(&mut snapshots, thread_id.as_str(), &repo, worktrees);
    }

    async fn turn_completed(self: &Arc<Self>, thread_id: &ThreadId) {
        let Some(snapshot) = lock(&self.snapshots).remove(thread_id.as_str()) else {
            return;
        };
        // Another turn on the same repository overlapped this one, so a
        // worktree that appeared belongs to neither thread alone. Tool calls
        // still record the accesses they can prove.
        if !diff_attributable(&snapshot) {
            return;
        }
        let Some(repo) = self.repo_for_thread(thread_id).await else {
            return;
        };
        let Some(after) = self.list_repo(&repo).await else {
            return;
        };
        for worktree in git::new_worktrees(&snapshot.worktrees, &after) {
            self.record(&repo, &worktree, thread_id).await;
        }
    }

    async fn tool_input(self: &Arc<Self>, thread_id: &ThreadId, input: &serde_json::Value) {
        let candidates = git::path_candidates(input);
        if candidates.is_empty() {
            return;
        }
        let mentions = git::mentions_worktree(input);
        let Some(repo) = self.repo_for_thread(thread_id).await else {
            return;
        };
        let inner = Arc::clone(self);
        let search_repo = repo.clone();
        let hits = tokio::task::spawn_blocking(move || {
            inner
                .repo_cache
                .match_candidates(&search_repo, &candidates, mentions)
        })
        .await
        .unwrap_or_default();
        for worktree in hits {
            self.record(&repo, &worktree, thread_id).await;
        }
    }

    /// Persists one access. Best-effort: failures are logged.
    async fn record(self: &Arc<Self>, repo: &Path, worktree: &git::GitWorktree, thread: &ThreadId) {
        // rein's own subagent worktrees are origin `subagent`, and a thread's
        // own checkout is origin `thread`; both are derived live.
        if worktree.path.starts_with(&self.subagents_root) || worktree.path == repo {
            return;
        }
        // The protocol carries paths as strings. A path that cannot round-trip
        // through UTF-8 is never offered lossily, so it is never stored either.
        let (Some(path_text), Some(repo_text)) = (worktree.path.to_str(), repo.to_str()) else {
            return;
        };
        if self
            .thread_repo(thread)
            .await
            .is_some_and(|found| found.own == worktree.path)
        {
            return;
        }
        let key = (path_text.to_owned(), thread.as_str().to_owned());
        {
            let mut recent = lock(&self.recent);
            if recent
                .get(&key)
                .is_some_and(|at| at.elapsed() < RECORD_THROTTLE)
            {
                return;
            }
            recent.insert(key.clone(), Instant::now());
            if recent.len() > RECENT_LIMIT {
                recent.retain(|_, at| at.elapsed() < RECORD_THROTTLE);
            }
        }
        let subagent_id = self
            .threads
            .thread_meta(thread)
            .await
            .and_then(|meta| meta.subagent_id);
        if let Err(error) = self
            .store
            .record(
                &key.0,
                repo_text,
                worktree.branch.as_deref(),
                WorktreeOrigin::Harness,
                thread.as_str(),
                subagent_id.as_ref().map(SubagentId::as_str),
                Utc::now(),
            )
            .await
        {
            tracing::warn!(%error, path = %key.0, "could not record a worktree observation");
        }
    }

    async fn list_input(&self) -> ListInput {
        let subagents: Vec<SubagentView> = self
            .subagents
            .list(None, true)
            .await
            .into_iter()
            .filter(|view| view.isolation == SubagentIsolation::Worktree)
            .collect();
        let mut parent_workspaces = HashMap::new();
        for view in &subagents {
            let parent = view.parent_thread_id.as_str();
            if parent_workspaces.contains_key(parent) {
                continue;
            }
            if let Some(meta) = self.threads.thread_meta(&view.parent_thread_id).await {
                parent_workspaces.insert(parent.to_owned(), meta.workspace_path);
            }
        }
        let subagent_repos = self.subagents.worktree_repos().await;
        let mut threads = Vec::new();
        for summary in self.threads.list_threads(&thread_filter()).await {
            let working_now = self.threads.working_without_grace(&summary.thread_id).await;
            let working = is_busy(summary.pinned, summary.agent_state, working_now);
            // Its checkouts of other project folders (ADR-278) are its
            // workspaces too: listed, and kept by a bulk clear.
            let checkouts = self.threads.folder_checkouts(&summary.thread_id);
            for workspace in std::iter::once(summary.workspace_path).chain(checkouts) {
                threads.push(ThreadInfo {
                    thread_id: summary.thread_id.clone(),
                    title: summary.title.clone(),
                    workspace,
                    working,
                    last_activity: summary.last_activity,
                });
            }
        }
        let mut stored = match self.store.load().await {
            Ok(stored) => stored,
            Err(error) => {
                tracing::warn!(%error, "could not load worktree observations");
                Vec::new()
            }
        };
        // What a failed or killed create left, which has no thread or subagent.
        let data_dir = self.data_dir.clone();
        let left = tokio::task::spawn_blocking(move || create::left_behind(&data_dir)).await;
        for left in left.unwrap_or_default() {
            if stored.iter().all(|known| known.path != left.path) {
                stored.push(left);
            }
        }
        ListInput {
            subagents,
            parent_workspaces,
            subagent_repos,
            threads,
            stored,
            subagents_root: self.subagents_root.clone(),
        }
    }

    /// Re-reads an entry's activity from the live thread and subagent state.
    ///
    /// Returns the entry with fresh `working` flags when something still uses
    /// it, `None` when nothing does. The listing is only a snapshot, so this
    /// also looks for users the listing did not know: every thread whose
    /// workspace is the entry or inside it, and every access recorded in the
    /// store since the listing was taken. Those sources only *collect*
    /// candidates; activity is checked once, at the end, over the whole set, so
    /// a thread found by one source while it was idle cannot be dropped before
    /// a later source would have seen it busy.
    ///
    /// In a `bulk` clear, a thread whose workspace is the entry or inside it
    /// protects the entry even while it is settled (the Clear all exclusion,
    /// checked live, with the same comparison as the selection: see
    /// [`workspace_forms`]): the answer is then [`LiveUse::ThreadWorkspace`]
    /// unless something is busy. Only an owned entry's own subagent child is
    /// exempt from that (it works in the very worktree it leaves behind); its
    /// activity still counts like any thread's.
    async fn still_active(
        self: &Arc<Self>,
        entry: &TrackedWorktree,
        bulk: bool,
    ) -> Option<LiveUse> {
        let mut fresh = entry.clone();
        // The owned entry's subagent, read once: its child is exempt from the
        // thread-workspace protection, and a live subagent keeps it active.
        let view = match (&entry.subagent_id, entry.owned) {
            (Some(id), true) => self.subagents.get(id).await,
            _ => None,
        };
        let mut own_child = own_child_threads(entry);
        if let Some(child) = view.as_ref().and_then(|view| view.child_thread_id.clone()) {
            own_child.insert(child);
        }
        // Normalising touches the filesystem, so it stays off the async runtime.
        let entry_path = entry.path.clone();
        let target = tokio::task::spawn_blocking(move || git::norm(Path::new(&entry_path)))
            .await
            .unwrap_or_else(|_| PathBuf::from(&entry.path));
        let mut candidates: Vec<Candidate> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for access in &entry.accessed_by {
            if seen.insert(access.thread_id.as_str().to_owned()) {
                candidates.push(Candidate {
                    thread_id: access.thread_id.clone(),
                    title: access.title.clone(),
                    subagent_id: access.subagent_id.clone(),
                    last_seen: access.last_seen,
                });
            }
        }
        // Accesses persisted since the listing was taken.
        match self.store.load().await {
            Ok(stored) => {
                let wanted = target.clone();
                let matching = tokio::task::spawn_blocking(move || {
                    stored
                        .into_iter()
                        .filter(|observation| git::norm(Path::new(&observation.path)) == wanted)
                        .collect::<Vec<_>>()
                })
                .await
                .unwrap_or_default();
                for observation in matching {
                    for access in observation.accesses {
                        if seen.insert(access.thread_id.clone()) {
                            candidates.push(Candidate {
                                thread_id: ThreadId::new(access.thread_id),
                                title: String::new(),
                                subagent_id: access.subagent_id.map(SubagentId::new),
                                last_seen: access.last_seen,
                            });
                        }
                    }
                }
            }
            Err(error) => {
                tracing::warn!(%error, "could not reload worktree observations");
            }
        }
        // Any thread working in the entry, listed or not, compared exactly as
        // the selection compares (the listed path; its normalised form too).
        if self
            .threads
            .recovery_holds_folder(Path::new(&entry.path))
            .await
        {
            return Some(LiveUse::ThreadWorkspace);
        }
        let mut workspace_thread = false;
        let threads = self.threads.list_threads(&thread_filter()).await;
        let listed = PathBuf::from(&entry.path);
        let threads: Vec<_> = threads
            .into_iter()
            .map(|summary| {
                let checkouts = self.threads.folder_checkouts(&summary.thread_id);
                (summary, checkouts)
            })
            .collect();
        let inside = tokio::task::spawn_blocking(move || {
            threads
                .into_iter()
                .filter(|(summary, checkouts)| {
                    std::iter::once(&summary.workspace_path)
                        .chain(checkouts)
                        .any(|workspace| {
                            let forms = workspace_forms(Path::new(workspace));
                            workspace_inside(&forms, &listed) || workspace_inside(&forms, &target)
                        })
                })
                .map(|(summary, _)| summary)
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();
        for summary in &inside {
            workspace_thread |= !own_child.contains(&summary.thread_id);
            if seen.insert(summary.thread_id.as_str().to_owned()) {
                let subagent_id = self
                    .threads
                    .thread_meta(&summary.thread_id)
                    .await
                    .and_then(|meta| meta.subagent_id);
                candidates.push(Candidate {
                    thread_id: summary.thread_id.clone(),
                    title: summary.title.clone(),
                    subagent_id,
                    last_seen: summary.last_activity,
                });
            }
        }
        // The one activity check, with every candidate known.
        let mut active = false;
        for candidate in candidates {
            let mut access = WorktreeAccess {
                thread_id: candidate.thread_id,
                title: candidate.title,
                subagent_id: candidate.subagent_id,
                working: false,
                last_seen: candidate.last_seen,
            };
            self.refresh_access(&mut access).await;
            active |= access.working;
            match fresh
                .accessed_by
                .iter_mut()
                .find(|seen| seen.thread_id == access.thread_id)
            {
                Some(existing) => {
                    existing.working = access.working;
                    if !access.title.is_empty() {
                        existing.title = access.title;
                    }
                }
                None if access.working => fresh.accessed_by.push(access),
                None => {}
            }
        }
        if view.is_some_and(|view| !view.is_terminal()) {
            active = true;
        }
        let schedules = lock(&self.schedules).clone();
        let scheduled = match schedules {
            Some(schedules) => {
                let kept = schedules.kept_threads().await;
                inside
                    .iter()
                    .any(|summary| kept.contains(&summary.thread_id))
            }
            None => false,
        };
        if active {
            Some(LiveUse::Active(fresh))
        } else if scheduled {
            Some(LiveUse::ScheduledThread)
        } else if bulk && workspace_thread {
            Some(LiveUse::ThreadWorkspace)
        } else {
            None
        }
    }

    /// Has every thread that works in the checkout at `path`, or in one inside it,
    /// record what is checked out there.
    async fn note_checkouts(&self, path: &str) {
        let threads = self.threads.list_threads(&thread_filter()).await;
        let checkout = PathBuf::from(path);
        let there = tokio::task::spawn_blocking(move || {
            threads
                .into_iter()
                .filter(|summary| {
                    let forms = workspace_forms(Path::new(&summary.workspace_path));
                    workspace_inside(&forms, &checkout)
                })
                .map(|summary| summary.thread_id)
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();
        for thread_id in there {
            self.threads.note_checkout(&thread_id).await;
        }
    }

    /// Refreshes one accessor's busy flag and title from the live thread.
    async fn refresh_access(&self, access: &mut WorktreeAccess) {
        let Some(summary) = self.threads.thread_summary(&access.thread_id).await else {
            access.working = false;
            return;
        };
        let working_now = self.threads.working_without_grace(&access.thread_id).await;
        access.working = is_busy(summary.pinned, summary.agent_state, working_now);
        if !summary.title.is_empty() {
            access.title = summary.title;
        }
    }
}

// ---------------------------------------------------------------------------
// Listing
// ---------------------------------------------------------------------------

/// Whether a thread is actually busy, not merely sitting in a list section.
///
/// `working_now` is [`ThreadManager::working_without_grace`]: a turn in
/// flight (which can still write whatever the agent state says: a harness
/// error sets `Error` while the turn keeps going), or the
/// lifecycle's Working without its 2-second exit grace, which includes
/// background work (a watched pull request or a working subagent child) that
/// will wake the thread in this workspace later. The grace is left out on
/// purpose: a thread that just stopped and holds nothing is not busy.
/// Beyond that, a pinned thread that is Idle is held as busy (the person keeps
/// it at hand), and an auto-resume armed for a rate limit is not running yet.
/// So the thread is busy when it is working now, when it is pinned and
/// `Idle`, or when its agent state is running, queued, scheduled or waiting on
/// the user. `Done`, `Error` and `Unreachable` are never busy on their own,
/// even inside the Working section's exit grace.
fn is_busy(pinned: bool, agent_state: AgentState, working_now: bool) -> bool {
    working_now
        || (pinned && agent_state == AgentState::Idle)
        || matches!(
            agent_state,
            AgentState::Queued
                | AgentState::Scheduled
                | AgentState::Thinking
                | AgentState::Searching
                | AgentState::Reading
                | AgentState::Editing
                | AgentState::RunningTool
                | AgentState::AwaitingApproval
                | AgentState::RateLimited
        )
}

/// The main worktree of the repository an isolated subagent's worktree is in.
///
/// The stored repository comes first, because an entry outlives its directory:
/// a child whose parent workspace is a removed subagent worktree only knows its
/// repository from the record written at spawn. Then the parent thread's
/// workspace, then git itself.
fn subagent_repo(
    input: &ListInput,
    view: &SubagentView,
    path: &Path,
    commons: &git::CommonDirs,
) -> Option<PathBuf> {
    if let Some(stored) = input.subagent_repos.get(view.subagent_id.as_str())
        && let Some(repo) = repo_through_subagents(input, stored, commons)
    {
        return Some(repo);
    }
    if let Some(workspace) = input.parent_workspaces.get(view.parent_thread_id.as_str())
        && let Some(repo) = repo_through_subagents(input, Path::new(workspace), commons)
    {
        return Some(repo);
    }
    git::repo_of_with(path, commons)
}

/// The repository at `path`, following rein's own subagent worktrees.
///
/// A nested child's parent workspace is `<data_dir>/subagents/<id>/worktree`,
/// which is deleted when that subagent settles. Its recorded repository is the
/// only reliable answer then, so follow it, bounded against a stale loop.
fn repo_through_subagents(
    input: &ListInput,
    path: &Path,
    commons: &git::CommonDirs,
) -> Option<PathBuf> {
    let mut path = git::norm(path);
    for _ in 0..MAX_REPO_HOPS {
        match subagent_worktree_owner(&path, &input.subagents_root) {
            Some(id) => match input.subagent_repos.get(&id) {
                Some(stored) => path = git::norm(stored),
                None => return git::repo_of_with(&path, commons),
            },
            None => return git::repo_of_with(&path, commons),
        }
    }
    None
}

/// The subagent whose worktree is at `path`, when it is one of rein's.
///
/// rein puts them at `<data_dir>/subagents/<id>/worktree`.
fn subagent_worktree_owner(path: &Path, subagents_root: &Path) -> Option<String> {
    let mut parts = path.strip_prefix(subagents_root).ok()?.components();
    let id = parts.next()?.as_os_str().to_str()?.to_owned();
    (parts.next()?.as_os_str() == "worktree").then_some(id)
}

fn status_rank(status: WorktreeStatus) -> u8 {
    match status {
        WorktreeStatus::Active => 0,
        WorktreeStatus::Orphaned => 1,
        WorktreeStatus::Settled => 2,
    }
}

fn access_of(
    info: Option<&ThreadInfo>,
    thread_id: &ThreadId,
    subagent_id: Option<SubagentId>,
    last_seen: DateTime<Utc>,
) -> WorktreeAccess {
    WorktreeAccess {
        thread_id: thread_id.clone(),
        title: info.map(|info| info.title.clone()).unwrap_or_default(),
        subagent_id,
        working: info.is_some_and(|info| info.working),
        last_seen,
    }
}

/// The registrations of `repo`, read once for the listing; `None` when git could
/// not answer.
fn listed_registrations<'a>(
    repo: &Path,
    lists: &'a mut HashMap<PathBuf, Option<git::RegistrationSnapshot>>,
    commons: &git::CommonDirs,
) -> Option<&'a git::RegistrationSnapshot> {
    lists
        .entry(repo.to_path_buf())
        .or_insert_with(|| {
            let common = commons.get(repo, git::OBSERVATION_GIT_TIMEOUT).ok()?;
            git::registrations_in(repo, &common, git::OBSERVATION_GIT_TIMEOUT, commons).ok()
        })
        .as_ref()
}

/// The [`TrackedWorktree::identity`] of a path that git has nothing registered
/// at: only a branch may be left to clear.
const UNREGISTERED: &str = "unregistered";

/// Which registration a row for `path` is about; `None` when that cannot be
/// told.
fn row_identity(snapshot: &git::RegistrationSnapshot, path: &Path) -> Option<String> {
    match snapshot.admin_dirs(path) {
        Ok([admin]) => ownership::identity(admin),
        Err(git::AdminLookup::NotFound)
            if snapshot.complete && exact_registration(snapshot, path).is_none() =>
        {
            Some(UNREGISTERED.to_owned())
        }
        _ => None,
    }
}

/// The branch that a clear of `entry` deletes with it: one rein made.
fn owned_branch(entry: &TrackedWorktree) -> Option<&str> {
    entry.branch.as_deref().filter(|name| {
        entry.owned && rein_protocol::legacy::has_managed_branch_prefix(name, "rein/")
    })
}

/// The [`TrackedWorktree::identity`] of a row with a branch that goes with it:
/// the `registration` the row is about, and the full ref in this repository with
/// the commit it was at (`None` when it is gone). The commits a person gives up
/// are the ones that branch had when they saw it.
fn with_tip(registration: &str, repo: &Path, branch: &str, tip: Option<&str>) -> String {
    let mut hash = blake3::Hasher::new();
    for text in [
        git::norm(repo).as_os_str().as_encoded_bytes(),
        format!("refs/heads/{branch}").as_bytes(),
        tip.unwrap_or_default().as_bytes(),
    ] {
        hash.update(&text.len().to_le_bytes());
        hash.update(text);
    }
    format!("{registration}/{}", hash.finalize().to_hex())
}

/// What [`with_tip`] says of a branch: its commit, or that git could not tell.
fn shown_tip(read: &Result<Option<String>, String>) -> Option<String> {
    read.clone().unwrap_or_else(|_| Some("unknown".to_owned()))
}

/// The part of an identity that is about the registration.
fn registration_part(identity: Option<&str>) -> Option<&str> {
    identity.and_then(|identity| identity.split('/').next())
}

/// Whether a row with the identity `now` is still about what a person was
/// `shown`: the same registration, or none any more, and the branch as it was.
fn is_as_shown(now: Option<&str>, shown: &str) -> bool {
    let Some(now) = now else {
        return false;
    };
    let rest = |identity: &str| identity.split_once('/').map(|(_, rest)| rest.to_owned());
    now == shown || (registration_part(Some(now)) == Some(UNREGISTERED) && rest(now) == rest(shown))
}

/// Whether `path` still has its own registration in `repo`.
///
/// `Some(true)` / `Some(false)` once the repository's snapshot was read;
/// `None` when git could not answer, or when the path is not in a snapshot
/// that is not complete. A caller must never treat `None` as absence: a failed
/// or partial snapshot says nothing about what is still registered.
///
/// `lists` caches one snapshot per repository for the listing, so a repository
/// with many vanished observations is asked only once.
fn registration_exists(
    repo: &Path,
    path: &Path,
    lists: &mut HashMap<PathBuf, Option<git::RegistrationSnapshot>>,
    commons: &git::CommonDirs,
) -> Option<bool> {
    if repo.as_os_str().is_empty() {
        return Some(false);
    }
    let snapshot = listed_registrations(repo, lists, commons)?;
    let found = exact_registration(snapshot, path).is_some();
    (found || snapshot.complete).then_some(found)
}

/// Whether a real directory is at `path`. A symlink there is never followed:
/// it is not a checkout, whatever it points at.
fn is_real_dir(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|meta| meta.is_dir())
}

/// A missing ancestor, an empty mount point or a failed directory read
/// cannot tell us that someone deleted a repository. Forget only the
/// tracking row when its parent still lists other entries but no such name.
fn repository_removed(repo: &Path) -> bool {
    if !repo
        .symlink_metadata()
        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    {
        return false;
    }
    let (Some(parent), Some(name)) = (repo.parent(), repo.file_name()) else {
        return false;
    };
    let Ok(entries) = std::fs::read_dir(parent) else {
        return false;
    };
    let mut populated = false;
    for entry in entries {
        let Ok(entry) = entry else { return false };
        if entry.file_name() == name {
            return false;
        }
        populated = true;
    }
    populated
}

/// [`compute_listing`] without the thread workspaces.
#[cfg(test)]
pub(crate) fn compute(input: &ListInput, with_dirty: bool) -> (Vec<TrackedWorktree>, Vec<String>) {
    let (entries, gone, _) = compute_listing(input, with_dirty);
    (entries, gone)
}

/// Computes the tracked list from plain data. Blocking (shells out to git).
///
/// Returns the entries, sorted; the stored harness paths whose directory is
/// gone and can be forgotten; and every listed thread's workspace (see
/// [`workspace_forms`]), with the top level of each one outside rein's own
/// subagent worktrees that is a linked worktree. Subagent children are
/// included: only the entry a child's own subagent left behind exempts it
/// (see [`own_child_threads`]). `with_dirty` asks git for uncommitted changes;
/// clearing's selection listing skips it because `clear_one` checks again.
pub(crate) fn compute_listing(
    input: &ListInput,
    with_dirty: bool,
) -> (Vec<TrackedWorktree>, Vec<String>, Vec<ThreadWorkspace>) {
    let now = Utc::now();
    let infos: HashMap<&str, &ThreadInfo> = input
        .threads
        .iter()
        .map(|info| (info.thread_id.as_str(), info))
        .collect();
    let child_subagent: HashMap<&str, SubagentId> = input
        .subagents
        .iter()
        .filter_map(|view| {
            view.child_thread_id
                .as_ref()
                .map(|child| (child.as_str(), view.subagent_id.clone()))
        })
        .collect();

    let mut entries: Vec<TrackedWorktree> = Vec::new();
    let mut index: HashMap<PathBuf, usize> = HashMap::new();
    let mut repo_lists: HashMap<PathBuf, Vec<git::GitWorktree>> = HashMap::new();
    // One `for-each-ref` per repository answers every owned branch lookup;
    // `None` records that git could not answer for that repository.
    let mut branch_lists: HashMap<PathBuf, Option<HashSet<String>>> = HashMap::new();
    // Registrations are asked for once per repository.
    let mut registration_lists: HashMap<PathBuf, Option<git::RegistrationSnapshot>> =
        HashMap::new();
    // Each repository's common dir (and whether it is bare) is resolved once
    // for the whole listing.
    let commons = git::CommonDirs::default();

    // 1. Worktrees rein made for isolated subagents.
    for view in &input.subagents {
        // Listed under the recorded path with only its parent normalised:
        // clearing acts on the path as listed, and a recorded path that is now
        // a symlink must keep its own name (which `checkout_at` then refuses)
        // rather than turn into whatever the symlink points at. Normalising
        // the parent keeps a data directory reached through a symlink
        // clearable, matching how git records registration paths.
        let path = git::norm_listed(Path::new(&view.workspace_path));
        let repo = subagent_repo(input, view, &path, &commons);
        // The protocol carries paths as strings, so a path that cannot
        // round-trip through UTF-8 is never listed.
        if path.to_str().is_none() || repo.as_ref().is_some_and(|repo| repo.to_str().is_none()) {
            continue;
        }
        let exists = is_real_dir(&path);
        let mut branch = view.branch.clone();
        // A missing checkout is dropped only when git proved there is nothing
        // left to clear: the branch lookup succeeded without it AND a
        // successful snapshot holds no registration of its own. A lookup git
        // could not answer keeps the row with its recorded branch, and so does
        // a repository that could not be found at all (the row is listed with
        // an empty repo; clearing it says so).
        if !exists && let Some(repo) = &repo {
            // `Some(present)` once git answered; `None` when it could not.
            let branch_known = match &view.branch {
                Some(name) => branch_lists
                    .entry(repo.clone())
                    .or_insert_with(|| git::rein_branches(repo).ok())
                    .as_ref()
                    .map(|branches| branches.contains(name)),
                None => Some(false),
            };
            if branch_known == Some(false) {
                match registration_exists(repo, &path, &mut registration_lists, &commons) {
                    // Only the registration is left; never promise the branch.
                    Some(true) => branch = None,
                    None => {}
                    Some(false) => continue,
                }
            }
        }
        let status = if !view.is_terminal() {
            WorktreeStatus::Active
        } else if exists {
            WorktreeStatus::Orphaned
        } else {
            WorktreeStatus::Settled
        };
        let accessed_by = view
            .child_thread_id
            .as_ref()
            .map(|child| {
                vec![access_of(
                    infos.get(child.as_str()).copied(),
                    child,
                    Some(view.subagent_id.clone()),
                    view.finished_at.unwrap_or(now),
                )]
            })
            .unwrap_or_default();
        index.insert(path.clone(), entries.len());
        entries.push(TrackedWorktree {
            path: path.to_string_lossy().into_owned(),
            repo: repo
                .map(|repo| repo.to_string_lossy().into_owned())
                .unwrap_or_default(),
            branch,
            origin: WorktreeOrigin::Subagent,
            status,
            exists,
            dirty: None,
            owned: true,
            subagent_id: Some(view.subagent_id.clone()),
            task: Some(view.task.clone()),
            accessed_by,
            first_seen: view.created_at,
            last_seen: view.finished_at.unwrap_or(now),
            identity: None,
        });
    }

    // 2. Thread workspaces that are linked worktrees rein did not create.
    // A workspace may be a subdirectory of its checkout; group by the
    // checkout's top level, which is what `git worktree remove` takes.
    let mut tops: HashMap<PathBuf, Option<PathBuf>> = HashMap::new();
    let mut by_workspace: HashMap<PathBuf, Vec<&ThreadInfo>> = HashMap::new();
    let mut thread_workspaces: Vec<ThreadWorkspace> = Vec::new();
    for info in &input.threads {
        let mut forms = workspace_forms(Path::new(&info.workspace));
        let workspace = forms[0].clone();
        // A subagent child's workspace still protects other entries, but it
        // never makes a thread row: its worktree is listed as `subagent`.
        if !workspace.starts_with(&input.subagents_root) && workspace.is_dir() {
            let top = tops
                .entry(workspace.clone())
                .or_insert_with(|| git::linked_toplevel(&workspace))
                .clone();
            if let Some(top) = top {
                if !forms.contains(&top) {
                    forms.push(top.clone());
                }
                by_workspace.entry(top).or_default().push(info);
            }
        }
        thread_workspaces.push(ThreadWorkspace {
            thread_id: info.thread_id.clone(),
            forms,
        });
    }
    for (path, group) in by_workspace {
        if path.starts_with(&input.subagents_root) || index.contains_key(&path) {
            continue;
        }
        let Some(repo) = git::repo_of_with(&path, &commons) else {
            continue;
        };
        if path.to_str().is_none() || repo.to_str().is_none() {
            continue;
        }
        let list = repo_lists
            .entry(repo.clone())
            .or_insert_with(|| git::list_worktrees_with(&repo, &commons).unwrap_or_default());
        let branch = list
            .iter()
            .find(|worktree| worktree.path == path)
            .and_then(|worktree| worktree.branch.clone());
        let accessed_by: Vec<WorktreeAccess> = group
            .iter()
            .map(|info| {
                access_of(
                    Some(info),
                    &info.thread_id,
                    child_subagent.get(info.thread_id.as_str()).cloned(),
                    info.last_activity,
                )
            })
            .collect();
        let first_seen = group.iter().map(|info| info.last_activity).min();
        let last_seen = group.iter().map(|info| info.last_activity).max();
        let working = accessed_by.iter().any(|access| access.working);
        index.insert(path.clone(), entries.len());
        entries.push(TrackedWorktree {
            path: path.to_string_lossy().into_owned(),
            repo: repo.to_string_lossy().into_owned(),
            branch,
            origin: WorktreeOrigin::Thread,
            status: if working {
                WorktreeStatus::Active
            } else {
                WorktreeStatus::Settled
            },
            exists: true,
            dirty: None,
            owned: false,
            subagent_id: None,
            task: None,
            accessed_by,
            first_seen: first_seen.unwrap_or(now),
            last_seen: last_seen.unwrap_or(now),
            identity: None,
        });
    }

    // 3. Observed harness worktrees, merged by path.
    let mut gone = Vec::new();
    for stored in &input.stored {
        // Listed under exactly the stored path: clearing acts on the path as
        // listed, so it is never re-canonicalised (through a symlink that
        // replaced the checkout, say) into some other path.
        let path = PathBuf::from(&stored.path);
        // A row of a subagent's worktree is derived live, unless the subagent
        // never started. An inaccessible repository may be an unmounted
        // volume. A missing name in a readable parent is stronger evidence.
        let derived = path.starts_with(&input.subagents_root)
            && (stored.origin != WorktreeOrigin::Subagent || index.contains_key(&path));
        if derived || repository_removed(Path::new(&stored.repo)) {
            gone.push(stored.path.clone());
            continue;
        }
        let exists = is_real_dir(&path);
        // A checkout whose directory is gone is still clearable while its own
        // registration remains: removing that registration is the only cleanup
        // left, and forgetting the row here would report it as untracked.
        // Only a successful snapshot that no longer names the path may forget
        // it; a failed snapshot keeps the row (exists: false) for a later try.
        if !exists {
            match registration_exists(
                Path::new(&stored.repo),
                &path,
                &mut registration_lists,
                &commons,
            ) {
                Some(true) => {}
                Some(false) => {
                    gone.push(stored.path.clone());
                    continue;
                }
                None => {}
            }
        }
        let accesses: Vec<WorktreeAccess> = stored
            .accesses
            .iter()
            .map(|access| {
                let thread_id = ThreadId::new(access.thread_id.clone());
                access_of(
                    infos.get(access.thread_id.as_str()).copied(),
                    &thread_id,
                    access.subagent_id.clone().map(SubagentId::new),
                    access.last_seen,
                )
            })
            .collect();
        match index.get(&path).copied() {
            Some(position) => {
                let entry = &mut entries[position];
                for access in accesses {
                    if entry
                        .accessed_by
                        .iter()
                        .all(|seen| seen.thread_id != access.thread_id)
                    {
                        entry.accessed_by.push(access);
                    }
                }
                entry.last_seen = entry.last_seen.max(stored.last_seen);
                if entry.origin != WorktreeOrigin::Subagent
                    && entry.accessed_by.iter().any(|access| access.working)
                {
                    entry.status = WorktreeStatus::Active;
                }
            }
            None => {
                let working = accesses.iter().any(|access| access.working);
                index.insert(path.clone(), entries.len());
                entries.push(TrackedWorktree {
                    path: path.to_string_lossy().into_owned(),
                    repo: stored.repo.clone(),
                    branch: stored.branch.clone(),
                    origin: stored.origin,
                    status: if working {
                        WorktreeStatus::Active
                    } else {
                        WorktreeStatus::Settled
                    },
                    exists,
                    dirty: None,
                    owned: stored.origin == WorktreeOrigin::Subagent,
                    subagent_id: None,
                    task: None,
                    accessed_by: accesses,
                    first_seen: stored.first_seen,
                    last_seen: stored.last_seen,
                    identity: None,
                });
            }
        }
    }

    let mut tip_lists: HashMap<PathBuf, Option<HashMap<String, String>>> = HashMap::new();
    for entry in &mut entries {
        // First: a checkout that takes this one's place while the row is read is
        // not the one with this identity.
        if !entry.repo.is_empty() {
            let repo = Path::new(&entry.repo);
            entry.identity = listed_registrations(repo, &mut registration_lists, &commons)
                .and_then(|snapshot| row_identity(snapshot, Path::new(&entry.path)))
                .map(|registration| {
                    let Some(branch) = owned_branch(entry) else {
                        return registration;
                    };
                    let tips = tip_lists
                        .entry(repo.to_path_buf())
                        .or_insert_with(|| git::rein_branch_tips(repo).ok());
                    // A broken ref beside it says nothing about this one.
                    let tip = match tips {
                        Some(tips) => tips.get(branch).cloned(),
                        None => shown_tip(&branch_tip(repo, branch)),
                    };
                    with_tip(&registration, repo, branch, tip.as_deref())
                });
        }
        entry.exists = is_real_dir(Path::new(&entry.path));
        entry.dirty = if with_dirty && entry.exists {
            git::is_dirty(Path::new(&entry.path))
        } else {
            None
        };
    }

    entries.sort_by(|a, b| {
        status_rank(a.status)
            .cmp(&status_rank(b.status))
            .then(b.last_seen.cmp(&a.last_seen))
    });
    (entries, gone, thread_workspaces)
}

// ---------------------------------------------------------------------------
// Clearing
// ---------------------------------------------------------------------------

fn in_use_reason(entry: &TrackedWorktree) -> String {
    let titles: Vec<&str> = entry
        .accessed_by
        .iter()
        .filter(|access| access.working)
        .map(|access| access.title.as_str())
        .filter(|title| !title.is_empty())
        .collect();
    if titles.is_empty() {
        match &entry.task {
            Some(task) => format!("in use by subagent: {task}"),
            None => "in use".to_owned(),
        }
    } else {
        format!("in use by {}", titles.join(", "))
    }
}

/// What clearing one entry did.
#[derive(Debug)]
enum ClearOne {
    /// The checkout is gone (and its branch, when rein owned one).
    Removed,
    /// The checkout is gone but the owned branch could not be deleted.
    RemovedWithBranchFailure(String),
}

/// Deadline for each git command run while clearing one entry.
const CLEAR_GIT_TIMEOUT: Duration = Duration::from_secs(30);

/// The reason for a decision a partial registration snapshot cannot make
/// (blocked).
const INCOMPLETE_SNAPSHOT: &str = "could not read every worktree registration";

/// The common dir of `repo` (resolved once per clear through `commons`) and a
/// fresh registration snapshot taken with it, carrying the checkout→admin dir
/// mapping read in the same pass.
fn snapshot(
    repo: &Path,
    commons: &git::CommonDirs,
) -> Result<(PathBuf, git::RegistrationSnapshot), String> {
    let common = commons.get(repo, CLEAR_GIT_TIMEOUT)?;
    let registrations = git::registrations_in(repo, &common, CLEAR_GIT_TIMEOUT, commons)?;
    Ok((common, registrations))
}

/// The reason for a listed registration whose admin dir the snapshot's
/// mapping does not hold (forceable).
const REGISTRATION_LOST: &str = "the registration could no longer be located";

/// The reason for a missing checkout whose registration's index differs from
/// its `HEAD` (forceable).
const STAGED_CHANGES: &str = "has staged changes";

/// The admin dirs of the registration at `path`, from the mapping `snapshot`
/// carries (never a fresh walk of `<common>/worktrees`).
///
/// A complete mapping without the path is [`REGISTRATION_LOST`]; a timed-out
/// enumeration is its `git timed out after Ns` reason (blocked, like every
/// timeout); any other read failure is `unreadable`, the caller's own
/// forceable reason.
fn own_admin_dirs<'a>(
    snapshot: &'a git::RegistrationSnapshot,
    path: &Path,
    unreadable: &str,
) -> Result<&'a [PathBuf], String> {
    snapshot.admin_dirs(path).map_err(|lookup| match lookup {
        git::AdminLookup::NotFound => REGISTRATION_LOST.to_owned(),
        git::AdminLookup::TimedOut(message) => message,
        git::AdminLookup::Unreadable => unreadable.to_owned(),
    })
}

/// Refuses a missing checkout whose registration's index holds staged work.
/// Blocking.
///
/// With the checkout directory gone, git skips its cleanliness check and
/// deletes the admin dir, index included, so the index is compared with the
/// registration's `HEAD` first (see [`git::index_matches`]): its detached
/// commit, or its branch's current tip. Anything that differs, and anything
/// unknown (an unknown `HEAD`, an unborn branch, an index that cannot be
/// read, any git failure), is [`STAGED_CHANGES`]; a timeout is its own
/// (blocked) reason. A missing `index` file is clean: nothing is staged.
fn verify_nothing_staged(
    snapshot: &git::RegistrationSnapshot,
    path: &Path,
    registration: &git::Registration,
) -> Result<(), String> {
    let admins = own_admin_dirs(snapshot, path, STAGED_CHANGES)?;
    let treeish = match &registration.head {
        git::Head::Detached(sha) => sha.clone(),
        git::Head::Branch(branch) => format!("refs/heads/{branch}"),
        git::Head::Unknown => return Err(STAGED_CHANGES.into()),
    };
    for admin in admins {
        match git::index_matches(admin, &treeish, CLEAR_GIT_TIMEOUT) {
            Ok(true) => {}
            Ok(false) => return Err(STAGED_CHANGES.into()),
            Err(error) if git::timed_out(&error) => return Err(error),
            Err(_) => return Err(STAGED_CHANGES.into()),
        }
    }
    Ok(())
}

/// The reason for a checkout whose registration has a git operation in
/// progress (forceable).
const OPERATION_IN_PROGRESS: &str = "has a git operation in progress";

/// What git leaves in a worktree's own admin dir while an operation is
/// unfinished: a rebase (its autostash included), a merge, a cherry-pick, a
/// revert, a bisect, a sequencer run, or a merge's conflicted result.
const OPERATION_STATE: [&str; 8] = [
    "rebase-merge",
    "rebase-apply",
    "MERGE_HEAD",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "BISECT_LOG",
    "sequencer",
    "AUTO_MERGE",
];

/// A move and a removal must agree on what counts as unfinished work.
/// Refuse unreadable state and dangling links as well as ordinary markers.
pub(crate) fn operation_idle(admin: &Path) -> bool {
    admin.symlink_metadata().is_ok_and(|meta| meta.is_dir())
        && OPERATION_STATE.iter().all(|name| {
            matches!(
                admin.join(name).symlink_metadata(),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound
            )
        })
}

/// Refuses a registered checkout (existing or missing) whose own admin dir
/// shows a git operation in progress. Blocking.
///
/// The admin dir is `<common>/worktrees/<id>` whose `gitdir` names `path`
/// (the main worktree is refused long before this), looked up in the mapping
/// `snapshot` carries (see [`own_admin_dirs`]): a registration the mapping no
/// longer holds is [`REGISTRATION_LOST`], a timed-out enumeration its timeout
/// reason. State is checked by presence only, never following a symlink:
/// whatever is there means the operation is unfinished, and removing the
/// registration would throw away its state (a rebase's autostash, say). An
/// admin dir that cannot be read is refused with the same (forceable) reason.
fn verify_no_operation(snapshot: &git::RegistrationSnapshot, path: &Path) -> Result<(), String> {
    let admins = own_admin_dirs(snapshot, path, OPERATION_IN_PROGRESS)?;
    for admin in admins {
        if !operation_idle(admin) {
            return Err(OPERATION_IN_PROGRESS.into());
        }
    }
    Ok(())
}

/// Checks an existing checkout against one snapshot: it is registered at
/// exactly `path` and holds no other registered worktree.
///
/// Containment is a decision by absence (no registration lies inside), so a
/// snapshot that is not complete refuses: the unreadable registration may be
/// the nested one, or this checkout's own.
///
/// With `force` a person gives up what is inside, too, once they were told that
/// something is. Two things are never given up with it: a worktree inside that
/// somebody locked, and the repository itself. Nor is another repository's
/// worktree ([`verify_no_foreign_worktree`]).
fn verify_registered(
    snapshot: &git::RegistrationSnapshot,
    path: &Path,
    repo: &Path,
    common: &Path,
    force: bool,
) -> Result<(), String> {
    if !snapshot.complete && !force {
        return Err(INCOMPLETE_SNAPSHOT.into());
    }
    // `git worktree remove` acts on whatever registration git resolves the
    // path to; only exactly this path's own registration may be removed.
    if exact_registration(snapshot, path).is_none() {
        return Err(if snapshot.complete {
            NOT_REGISTERED.into()
        } else {
            INCOMPLETE_SNAPSHOT.into()
        });
    }
    let main = git::norm(repo);
    for at in [main.as_path(), common] {
        if at != path && at.starts_with(path) {
            return Err(format!(
                "contains the repository itself at {}; move that out first",
                at.display()
            ));
        }
    }
    let mut inside = contained_worktrees(snapshot, path);
    if force {
        // A lock is somebody's word that it is still needed.
        return match inside.find(|inner| inner.locked) {
            Some(inner) => Err(format!(
                "contains a locked worktree at {at}; run `git worktree unlock {word}` in the repository first",
                at = inner.path.display(),
                word = git::shell_word(&inner.path),
            )),
            None => Ok(()),
        };
    }
    // `git worktree remove` would leave a nested registration pointing into a
    // directory that no longer exists.
    match inside.next() {
        Some(inner) => Err(format!(
            "contains another worktree at {}",
            inner.path.display()
        )),
        None => Ok(()),
    }
}

/// A missing checkout's own registration, from one snapshot.
///
/// `Ok(None)` means none is left, which only a complete snapshot can say;
/// otherwise the absence is unknown and refused.
fn own_registration<'a>(
    snapshot: &'a git::RegistrationSnapshot,
    path: &Path,
) -> Result<Option<&'a git::Registration>, String> {
    match exact_registration(snapshot, path) {
        Some(registration) => Ok(Some(registration)),
        None if snapshot.complete => Ok(None),
        None => Err(INCOMPLETE_SNAPSHOT.into()),
    }
}

/// The other registered worktrees nested inside `path`, from one snapshot.
fn contained_worktrees<'a>(
    registrations: &'a [git::Registration],
    path: &'a Path,
) -> impl Iterator<Item = &'a git::Registration> {
    registrations.iter().filter(move |registration| {
        registration.path != path && registration.path.starts_with(path)
    })
}

/// The registration for exactly `path`, from one snapshot.
///
/// Exact: `path` is the listed path a clear acts on, never re-canonicalised.
fn exact_registration<'a>(
    registrations: &'a [git::Registration],
    path: &Path,
) -> Option<&'a git::Registration> {
    registrations
        .iter()
        .find(|registration| registration.path == path)
}

/// The reason for a path that is not exactly a registered worktree (blocked).
const NOT_REGISTERED: &str = "not a registered worktree";

/// What is at a selected path: `Ok(true)` a real directory, `Ok(false)`
/// nothing at all.
///
/// Git resolves every path it is given through symlinks, so a path that is a
/// symlink (or a file), or that resolves elsewhere through a symlinked parent,
/// is never handed to it: git would act on whatever the symlink points at,
/// which may be another worktree entirely. Such a path is refused as
/// [`NOT_REGISTERED`].
fn checkout_at(path: &Path) -> Result<bool, String> {
    let exists = match path.symlink_metadata() {
        Ok(meta) if meta.is_dir() => true,
        Ok(_) => return Err(NOT_REGISTERED.into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(format!("could not check the checkout: {error}")),
    };
    if git::norm(path) != path {
        return Err(NOT_REGISTERED.into());
    }
    Ok(exists)
}

/// Whether the selected row was an owned checkout with nothing left on disk or
/// in its branch: a directory at its path now is someone else's new checkout.
fn recreated(entry: &TrackedWorktree, exists: bool) -> bool {
    exists && !entry.exists && entry.owned && entry.branch.is_none()
}

/// An owned branch and the way preflight verified it.
enum BranchDelete {
    /// Delete only while the ref still points at this sha, and it is merged.
    Verified { sha: String },
    /// Delete only while the ref still points at this sha, which is the one the
    /// person gave up.
    GivenUp { sha: String },
    /// The ref is symbolic; leave it, and its target, alone.
    Symbolic,
}

/// What preflight verified, for removal to act on.
struct Preflight {
    /// The owned `rein/` branch to handle once the checkout is gone.
    branch: Option<BranchDelete>,
}

/// What the removal phase saw, for [`execute`] to compare against.
///
/// Prepared before the (async) live activity check, so the destructive command
/// can run immediately after it.
struct Prepared {
    /// Whether the checkout's directory existed when [`prepare`] checked it.
    was_dir: bool,
    /// Which registration it had then ([`row_identity`]): the one the row was
    /// about.
    identity: Option<String>,
    /// The automatic cleanup's checks once the checkout is moved aside
    /// (ADR-267); `None` for a clear a person asked for.
    last_look: Option<cleanup::LastLook>,
    /// Whether the person gave up what a scan could not look at ([`UNSEEN`]).
    unseen: bool,
}

/// The sha `refs/heads/<branch>` points at; `None` when the branch is gone.
///
/// `for-each-ref` prints nothing for an absent ref and fails only when git
/// itself fails, so an error is never mistaken for a missing branch. It also
/// skips a broken ref with only a warning on stderr: no matching line plus
/// anything on stderr is an error too, never "absent".
pub(crate) fn branch_tip(repo: &Path, branch: &str) -> Result<Option<String>, String> {
    let reference = format!("refs/heads/{branch}");
    let (out, stderr) = git::run_capture_with_timeout(
        repo,
        [
            "for-each-ref",
            "--format=%(objectname) %(refname)",
            &reference,
        ],
        CLEAR_GIT_TIMEOUT,
    )?;
    let tip = out.lines().find_map(|line| {
        let (sha, name) = line.split_once(' ')?;
        (name == reference).then(|| sha.to_owned())
    });
    if tip.is_none() && !stderr.is_empty() {
        return Err(stderr);
    }
    Ok(tip)
}

/// Whether `refs/heads/<branch>` is a symbolic ref.
fn branch_is_symbolic(repo: &Path, branch: &str) -> Result<bool, String> {
    match git::run_with_timeout(
        repo,
        ["symbolic-ref", "-q", &format!("refs/heads/{branch}")],
        CLEAR_GIT_TIMEOUT,
    ) {
        Ok(_) => Ok(true),
        Err(error) if git::timed_out(&error) => Err(error),
        Err(_) => Ok(false),
    }
}

/// Whether the verified `sha` is fully merged into `HEAD`.
fn branch_is_merged(repo: &Path, sha: &str) -> Result<bool, String> {
    match git::run_with_timeout(
        repo,
        ["merge-base", "--is-ancestor", sha, "HEAD"],
        CLEAR_GIT_TIMEOUT,
    ) {
        Ok(_) => Ok(true),
        Err(error) if git::timed_out(&error) => Err(error),
        Err(_) => Ok(false),
    }
}

/// The owned branch, verified down to the sha preflight must delete.
///
/// A symbolic ref is recorded instead of resolved: it is never deleted, and the
/// branch part is reported as skipped so the user sees which ref was left
/// behind (its target is untouched too). Resolving to a sha first means an
/// unmerged branch is refused before the checkout is touched, and the sha then
/// binds the deletion to exactly what was checked.
fn verified_branch(repo: &Path, branch: &str) -> Result<Option<BranchDelete>, String> {
    if branch_is_symbolic(repo, branch)? {
        return Ok(Some(BranchDelete::Symbolic));
    }
    let tip = branch_tip(repo, branch).map_err(|error| {
        if git::timed_out(&error) {
            error
        } else {
            format!("branch {branch} could not be checked: {error}")
        }
    })?;
    let Some(sha) = tip else {
        return Ok(None);
    };
    if !branch_is_merged(repo, &sha)? {
        return Err(format!("branch {branch} has unmerged commits"));
    }
    Ok(Some(BranchDelete::Verified { sha }))
}

/// Whether any branch, remote-tracking branch or tag reaches `sha`.
fn any_ref_contains(repo: &Path, sha: &str) -> Result<bool, String> {
    let refs = git::run_with_timeout(
        repo,
        [
            "for-each-ref",
            "--contains",
            sha,
            "--format=%(refname)",
            "refs/heads",
            "refs/remotes",
            "refs/tags",
        ],
        CLEAR_GIT_TIMEOUT,
    )?;
    Ok(!refs.trim().is_empty())
}

/// Checks an existing checkout is still on its listed branch and holds no
/// detached commit that no ref reaches.
///
/// Preflight runs this, and removal runs it again immediately before
/// `git worktree remove`, so a checkout detached or replaced after preflight is
/// still caught. Both callers report the same reasons.
fn verify_checkout(path: &Path, repo: &Path, branch: Option<&str>) -> Result<(), String> {
    match git::current_branch(path, CLEAR_GIT_TIMEOUT) {
        Ok(Some(current)) => {
            if let Some(branch) = branch
                && current != *branch
            {
                return Err(format!("checkout is no longer on {branch}"));
            }
        }
        Err(error) if git::timed_out(&error) => return Err(error),
        // A detached HEAD can hold commits no branch reaches; removing the
        // checkout would leave them unreachable.
        Ok(None) | Err(_) => {
            let sha = git::run_with_timeout(path, ["rev-parse", "HEAD"], CLEAR_GIT_TIMEOUT)?;
            if !any_ref_contains(repo, &sha)? {
                return Err("detached HEAD has commits on no branch".into());
            }
        }
    }
    Ok(())
}

/// Checks a registration whose directory is gone for detached work no ref
/// reaches; removing it would lose the only name for that commit. A `HEAD`
/// that could not be read is unknown, never "nothing to protect".
fn verify_missing_registration(
    repo: &Path,
    registration: &git::Registration,
) -> Result<(), String> {
    match &registration.head {
        git::Head::Branch(_) => Ok(()),
        git::Head::Detached(sha) => {
            if any_ref_contains(repo, sha)? {
                Ok(())
            } else {
                Err("detached HEAD has commits on no branch".into())
            }
        }
        git::Head::Unknown => Err(UNKNOWN_HEAD.into()),
    }
}

/// The reason for an owned checkout whose selected row had no directory and no
/// branch left, but whose directory exists at prepare or execute (never
/// forceable).
const RECREATED: &str = "the checkout was recreated during the clear; reload this page, look at it again, then remove it";

/// The reason for a path that may hold another checkout than the one a person
/// was shown (never forceable: they have to look again first). Also what a
/// client gets that does not say what it showed.
const NOT_AS_SHOWN: &str =
    "may not be the worktree you were shown; reload this page, look at it again, then remove it";

/// The reason for a missing checkout whose registration `HEAD` is unknown.
const UNKNOWN_HEAD: &str = "could not read the registration's HEAD";

/// A rebase or bisect in progress in any worktree of the repository whose
/// common dir is `common` that names `branch`.
///
/// The main git dir is `<common>` and every linked worktree's admin dir is
/// under `<common>/worktrees`, so both are inspected for the files git writes
/// while a rebase or bisect is running.
fn branch_in_progress(common: &Path, branch: &str) -> Result<Option<String>, String> {
    let mut dirs = vec![common.to_path_buf()];
    if let Ok(entries) = std::fs::read_dir(common.join("worktrees")) {
        for entry in entries.flatten() {
            if entry.path().is_dir() {
                dirs.push(entry.path());
            }
        }
    }
    let reference = format!("refs/heads/{branch}");
    // Git writes the checked-out ref to `head-name`, `update-refs` lines and
    // `BISECT_START`; matching must be by whole line or whole token, never a
    // substring, or a rebase on `rein/sa-abc2` would block `rein/sa-abc`.
    let needles = [reference.as_str(), branch];
    for dir in dirs {
        for name in ["rebase-merge/head-name", "rebase-apply/head-name"] {
            if file_has_line(&dir.join(name), &needles) {
                return Ok(Some("it is in use by a rebase".into()));
            }
        }
        if file_has_token(&dir.join("rebase-merge/update-refs"), &needles) {
            return Ok(Some("it is in use by a rebase".into()));
        }
        if file_has_line(&dir.join("BISECT_START"), &needles) {
            return Ok(Some("it is in use by a bisect".into()));
        }
    }
    Ok(None)
}

/// One rebase or bisect state file: `None` when it does not exist, `Some(None)`
/// when something is there but cannot be read safely, `Some(Some(text))`
/// otherwise.
///
/// Only a regular file of at most 4 KiB is read (see [`git::read_bounded`]);
/// a FIFO, a symlink, a directory, an oversized or unreadable file is
/// "something there, unknown", which callers read as in progress.
fn state_file(path: &Path) -> Option<Option<String>> {
    match path.symlink_metadata() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        _ => {
            Some(git::read_bounded(path).map(|bytes| String::from_utf8_lossy(&bytes).into_owned()))
        }
    }
}

/// Whether `path` exists and has a whole (trimmed) line equal to a needle; a
/// state file that cannot be read safely counts as a match.
fn file_has_line(path: &Path, needles: &[&str]) -> bool {
    state_file(path).is_some_and(|text| {
        text.is_none_or(|text| text.lines().any(|line| needles.contains(&line.trim())))
    })
}

/// Whether `path` exists and has a whole whitespace-separated token equal to a
/// needle; a state file that cannot be read safely counts as a match.
fn file_has_token(path: &Path, needles: &[&str]) -> bool {
    state_file(path).is_some_and(|text| {
        text.is_none_or(|text| {
            text.split_whitespace()
                .any(|token| needles.contains(&token))
        })
    })
}

/// The standard wording for a branch the checkout removal left behind.
fn branch_delete_failure(branch: &str, why: &str) -> String {
    format!("checkout removed, but branch {branch} could not be deleted: {why}")
}

/// `git worktree remove [--force] <path>`, run in `repo`; never prunes.
///
/// Git's own dirtiness refusal is the backstop for anything written after
/// preflight. It runs `git status` under the user's config, so the config is
/// overridden for that call: untracked files and submodules always count.
/// [`git::SAFETY_CONFIG`] keeps a filesystem monitor or the untracked cache
/// from hiding anything from that `git status` either.
fn worktree_remove(repo: &Path, path: &Path, force: bool) -> Result<(), String> {
    // In place this deletes the whole tree (a big `node_modules`, `target`
    // or `.venv`), which can take minutes: only the leak guard bounds it
    // (ADR-208). After a move aside it only drops the registration.
    worktree_remove_within(repo, path, force, crate::process_tree::LONG_WRITE_CEILING)
}

/// [`worktree_remove`] with a deadline of its own, also for a settled
/// subagent's checkout (ADR-250).
pub(crate) fn worktree_remove_within(
    repo: &Path,
    path: &Path,
    force: bool,
    limit: Duration,
) -> Result<(), String> {
    let mut args: Vec<&OsStr> = git::SAFETY_CONFIG
        .into_iter()
        .chain(git::mode_config(path).iter().copied())
        .chain([
            "-c",
            "status.showUntrackedFiles=all",
            "-c",
            "diff.ignoreSubmodules=none",
            "worktree",
            "remove",
        ])
        .map(OsStr::new)
        .collect();
    if force {
        args.push(OsStr::new("--force"));
    }
    args.push(path.as_os_str());
    git::run_on_checkout(repo, path, args, limit).map(|_| ())
}

/// Whether two paths name the same directory entry (without following a final
/// symlink).
fn same_entry(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (a.symlink_metadata(), b.symlink_metadata()) {
            (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        matches!(
            (std::fs::canonicalize(a), std::fs::canonicalize(b)),
            (Ok(a), Ok(b)) if a == b
        )
    }
}

/// The reason a nested-checkout scan could not finish (forceable).
const NESTED_SCAN_UNKNOWN: &str = "could not check for nested checkouts";

/// The reason of a clear that could not look for another repository's worktree
/// everywhere in the folder. Forceable, but only by a person who read exactly
/// this: the identity that goes with it says so ([`UNSEEN_SHOWN`]).
const UNSEEN: &str = "rein could not look through all of it; a worktree of another repository inside would be lost with it";

/// What the identity that goes with [`UNSEEN`] ends in, for a request to remove it
/// anyway to bring back.
const UNSEEN_SHOWN: &str = "/unseen";

#[cfg(test)]
thread_local! {
    /// Test-only: the nested-checkout scan's deadline on this thread.
    pub(crate) static NESTED_SCAN_LIMIT: std::cell::Cell<Option<Duration>> =
        const { std::cell::Cell::new(None) };
}

/// The nested-checkout scan's deadline: the per-command clear deadline.
fn nested_scan_limit() -> Duration {
    #[cfg(test)]
    if let Some(limit) = NESTED_SCAN_LIMIT.with(std::cell::Cell::get) {
        return limit;
    }
    CLEAR_GIT_TIMEOUT
}

/// Whether a nested `.git` file's target is a submodule repository of this
/// one.
///
/// Git keeps a submodule's repository under the superproject's common dir:
/// `<common>/modules/...`, or `<common>/worktrees/<id>/modules/...` for a
/// submodule initialised in a linked worktree. A `worktrees` component after
/// `modules` is a linked worktree *of* that submodule, a separate checkout. A
/// gitfile pointing anywhere else (or one that cannot be read) is another
/// repository's checkout.
fn is_own_submodule(gitfile: &Path, common: &Path) -> bool {
    let Some(target) = git::gitfile_target(gitfile) else {
        return false;
    };
    let under_modules = match target.strip_prefix(common.join("modules")) {
        Ok(rest) => rest,
        Err(_) => {
            let Ok(rest) = target.strip_prefix(common.join("worktrees")) else {
                return false;
            };
            let mut parts = rest.components();
            if parts.next().is_none()
                || parts
                    .next()
                    .is_none_or(|part| part.as_os_str() != "modules")
            {
                return false;
            }
            parts.as_path()
        }
    };
    !under_modules.as_os_str().is_empty()
        && under_modules
            .components()
            .all(|part| part.as_os_str() != "worktrees")
}

/// A repository inside a checkout.
#[derive(Debug, PartialEq, Eq)]
struct Nested {
    /// The folder of the checkout, or the repository itself when it is bare.
    at: PathBuf,
    bare: bool,
}

/// The first checkout nested inside `root`, of any repository.
///
/// Walks the tree without following symlinks and looks for a `.git` file or
/// directory other than the checkout's own top-level one, so an ignored clone
/// of an unrelated repository is found too. A `.git` file is a submodule of
/// this checkout, not a hit, only when both hold: its directory is a gitlink
/// (mode `160000`) in the checkout's index (one `git ls-files -s`, run the
/// first time a nested `.git` file is met and bounded by the time left), and
/// its `gitdir:` is a submodule repository under this repository's common dir
/// (`common`, see [`is_own_submodule`]). Git itself refuses (without force) to
/// remove a checkout holding a submodule.
///
/// Without `common`, a submodule is a hit as well, and so is a bare repository:
/// what [`ownership`] asks before anything goes that nobody gave up.
///
/// Bounded by `limit`, checked for every directory and directory entry
/// and once more before answering "nothing found"; running out of time, or a
/// directory that cannot be read, is "could not check", never "nothing
/// found".
fn nested_checkout(
    root: &Path,
    common: Option<&Path>,
    limit: Duration,
) -> Result<Option<Nested>, String> {
    let deadline = Instant::now() + limit;
    let expired = || Instant::now() >= deadline;
    let mut stack = vec![root.to_path_buf()];
    // Checkouts whose index decides which nested `.git` files are submodules:
    // the checkout itself, then every submodule already found exempt, so a
    // submodule of a submodule is judged by its own superproject's index.
    // The walk is depth-first and a directory's `.git` is seen before its
    // subdirectories are popped, so a parent is exempt before its children.
    let mut exempt: Vec<PathBuf> = vec![root.to_path_buf()];
    // Asked for lazily, per superproject: most checkouts hold no nested `.git`
    // at all. A failed lookup proves no gitlink, so the nested checkout is
    // refused.
    let mut gitlinks: HashMap<PathBuf, HashSet<PathBuf>> = HashMap::new();
    while let Some(dir) = stack.pop() {
        // An empty folder has no entry to ask it for.
        if expired() {
            return Err(NESTED_SCAN_UNKNOWN.into());
        }
        let entries = std::fs::read_dir(&dir).map_err(|_| NESTED_SCAN_UNKNOWN.to_owned())?;
        // What every git dir has, whatever it is called.
        let mut git_parts = 0;
        for entry in entries {
            if expired() {
                return Err(NESTED_SCAN_UNKNOWN.into());
            }
            let entry = entry.map_err(|_| NESTED_SCAN_UNKNOWN.to_owned())?;
            // `DirEntry::file_type` does not follow symlinks.
            let file_type = entry
                .file_type()
                .map_err(|_| NESTED_SCAN_UNKNOWN.to_owned())?;
            // Case-insensitively: on a case-insensitive volume a `.GIT`
            // directory is a working git dir; on a case-sensitive one this can
            // only over-report, which keeps the checkout.
            if entry.file_name().eq_ignore_ascii_case(".git") {
                // At the root only the checkout's own `.git` is exempt: the
                // exact name, or a case variant that is the very same entry
                // (a case-insensitive volume). A separate `.GIT` beside it on
                // a case-sensitive volume is another checkout.
                if dir == root
                    && (entry.file_name() == ".git"
                        || same_entry(&entry.path(), &root.join(".git")))
                {
                    continue;
                }
                if let Some(common) = common.filter(|_| file_type.is_file()) {
                    // The nearest enclosing checkout (the root or an exempt
                    // submodule) whose index may list `dir` as a gitlink.
                    let parent = exempt
                        .iter()
                        .filter(|candidate| dir != **candidate && dir.starts_with(candidate))
                        .max_by_key(|candidate| candidate.components().count())
                        .cloned()
                        .unwrap_or_else(|| root.to_path_buf());
                    let links = gitlinks.entry(parent.clone()).or_insert_with(|| {
                        git::gitlinks(&parent, deadline.saturating_duration_since(Instant::now()))
                            .unwrap_or_default()
                    });
                    let gitlink = dir
                        .strip_prefix(&parent)
                        .is_ok_and(|relative| links.contains(relative));
                    if gitlink && is_own_submodule(&entry.path(), common) {
                        exempt.push(dir.clone());
                        continue;
                    }
                }
                return Ok(Some(Nested {
                    at: dir,
                    bare: false,
                }));
            }
            let part = |name: &str| entry.file_name() == name;
            git_parts += usize::from(part("HEAD") || part("objects") || part("refs"));
            if file_type.is_dir() {
                stack.push(entry.path());
            }
        }
        if common.is_none() && git_parts == 3 {
            return Ok(Some(Nested {
                at: dir,
                bare: true,
            }));
        }
    }
    if expired() {
        return Err(NESTED_SCAN_UNKNOWN.into());
    }
    Ok(None)
}

/// Refuses a checkout with a worktree of another repository in it: that repository
/// would keep a registration without a folder, and a lock there is somebody's word
/// that it is still needed. `common`'s own are in its snapshot
/// ([`verify_registered`]), and a repository that goes with `root`, a clone in it
/// or one of its submodules, takes its worktrees along, unless one is locked.
///
/// `Ok(false)` when it could not look everywhere: something could not be read, or
/// not within `limit`.
fn verify_no_foreign_worktree(root: &Path, common: &Path, limit: Duration) -> Result<bool, String> {
    let deadline = Instant::now() + limit;
    let record = git::checkout_at(root).map(|found| found.admin);
    let goes_too = |repository: &Path| {
        repository.starts_with(git::norm(root))
            || record
                .as_ref()
                .is_some_and(|record| repository.starts_with(record))
    };
    let mut all = true;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if Instant::now() >= deadline {
            return Ok(false);
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            all = false;
            continue;
        };
        for entry in entries {
            if Instant::now() >= deadline {
                return Ok(false);
            }
            let Ok((entry, file_type)) = entry.and_then(|it| it.file_type().map(|kind| (it, kind)))
            else {
                all = false;
                continue;
            };
            if file_type.is_dir() {
                stack.push(entry.path());
                continue;
            }
            if dir == root || !entry.file_name().eq_ignore_ascii_case(".git") {
                continue;
            }
            let Some(found) = git::checkout_at(&dir) else {
                if let Some(admin) = git::led_to(&dir)
                    && admin.join("locked").symlink_metadata().is_ok()
                {
                    return Err(format!(
                        "contains a locked worktree at {}; git's record of it is {}. Unlock it in its repository first",
                        dir.display(),
                        admin.display()
                    ));
                }
                all &= !git::is_unreadable(&dir);
                continue;
            };
            if found.common == git::norm(common) {
                continue;
            }
            let at = dir.display();
            let word = git::shell_word(&dir);
            if found.admin.join("locked").symlink_metadata().is_ok() {
                return Err(format!(
                    "contains a locked worktree at {at}; run `git worktree unlock {word}` in its repository {} first",
                    found.common.display()
                ));
            }
            if !goes_too(&found.common) {
                return Err(format!(
                    "contains a worktree of another repository at {at}; remove or move it there first: `git -C {} worktree remove {word}`",
                    git::shell_word(&found.common)
                ));
            }
        }
    }
    Ok(all)
}

/// The reason for a checkout holding files git hides from `status`.
const HIDDEN_FILES: &str = "has files hidden from git status";

/// The checks for the checkout's state as it is now. Blocking.
///
/// An existing checkout must be registered at exactly its path. Without force it
/// must hold no registered worktree (both from `snapshot`, which must be
/// complete; see [`verify_registered`]), and, when `thorough`, no nested checkout
/// of any repository; and it must still be on its listed branch with no
/// unreachable detached work and no file git hides from `status`
/// (assume-unchanged or skip-worktree). For a missing checkout, a partial
/// snapshot without its registration is refused (see [`own_registration`]);
/// without force, its own registration's `HEAD` must be known, a detached one
/// reachable from some ref, and its index must hold nothing staged (see
/// [`verify_nothing_staged`]).
///
/// Without force, a registered checkout (existing or missing) must have no git
/// operation in progress in its own admin dir (see [`verify_no_operation`]).
///
/// A person who read that a scan could not finish gave that up with `unseen`.
///
/// `thorough` gates only the nested-checkout scans, a whole tree walk each: they run
/// in [`prepare`] and again on a state flip, never in the final pass before an
/// unchanged checkout's removal, which must stay short. The hidden-file check
/// is one `ls-files` and runs in every pass, as does the operation check.
/// `common` is the repository's common dir, resolved once per clear.
fn verify_current(
    entry: &TrackedWorktree,
    snapshot: &git::RegistrationSnapshot,
    common: &Path,
    exists: bool,
    force: bool,
    unseen: bool,
    thorough: bool,
) -> Result<(), String> {
    let path = PathBuf::from(&entry.path);
    let repo = PathBuf::from(&entry.repo);
    if exists {
        verify_registered(snapshot, &path, &repo, common, force)?;
        let nested = if thorough && !force {
            nested_checkout(&path, Some(common), nested_scan_limit())
                .map_err(|_| UNSEEN.to_owned())?
        } else {
            None
        };
        // Named at once, before anybody is offered to give it up.
        if (nested.is_some() || (thorough && force))
            && !verify_no_foreign_worktree(&path, common, nested_scan_limit())?
            && !unseen
        {
            return Err(UNSEEN.into());
        }
        if let Some(nested) = nested {
            return Err(format!(
                "contains another git checkout at {}",
                nested.at.display()
            ));
        }
        if !force {
            verify_no_operation(snapshot, &path)?;
            verify_checkout(&path, &repo, entry.branch.as_deref())?;
            // An edit to an assume-unchanged or skip-worktree file never shows
            // in `git status`, so neither our dirty check nor git's removal
            // backstop would see it.
            match git::hidden_file(&path, CLEAR_GIT_TIMEOUT) {
                Ok(None) => {}
                Ok(Some(_)) => return Err(HIDDEN_FILES.into()),
                Err(error) if git::timed_out(&error) => return Err(error),
                Err(_) => return Err("could not check for uncommitted changes".into()),
            }
        }
    } else if let Some(registration) = own_registration(snapshot, &path)?
        && !force
    {
        verify_no_operation(snapshot, &path)?;
        // Only the registration is left. Its HEAD may hold a commit that no
        // branch, remote-tracking branch or tag reaches; deleting the
        // registration would lose the only name for that work.
        verify_missing_registration(&repo, registration)?;
        // Removing it also deletes its index: staged work there is lost.
        verify_nothing_staged(snapshot, &path, registration)?;
    }
    Ok(())
}

/// Runs one entry's clear: preflight, prepare, live re-check, destructive act.
///
/// The order matters. Preflight refuses what can be refused cheaply; the test
/// hook then runs; `prepare` re-runs every check that can go stale behind
/// preflight (the checkout's branch, containment, the nested-checkout scan,
/// hidden files, detached reachability); only then does the async activity
/// check run; and `execute` takes the registration snapshot the removal acts
/// on and launches the destructive command right after its short re-check.
///
/// `after_preflight` runs between preflight and prepare; a test uses it to
/// change the checkout in that window and prove prepare still catches it.
/// `bulk` makes the live check leave out an entry any thread works in (see
/// [`Inner::still_active`]).
async fn run_clear_entry<F, Fut>(
    inner: &Arc<Inner>,
    entry: TrackedWorktree,
    force: bool,
    unseen: bool,
    bulk: bool,
    commons: Arc<git::CommonDirs>,
    after_preflight: F,
) -> Result<ClearOne, String>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let path = entry.path.clone();
    let preflight_entry = entry.clone();
    let preflight_commons = Arc::clone(&commons);
    let plan = match tokio::task::spawn_blocking(move || {
        preflight(&preflight_entry, force, &preflight_commons)
    })
    .await
    {
        Ok(Ok(plan)) => plan,
        Ok(Err(reason)) => return Err(reason),
        Err(error) => {
            tracing::warn!(%error, %path, "worktree preflight task failed");
            return Err("the clear task failed".into());
        }
    };
    after_preflight(path.clone()).await;
    let prepare_entry = entry.clone();
    let prepare_commons = Arc::clone(&commons);
    let prepared = match tokio::task::spawn_blocking(move || {
        prepare(&prepare_entry, force, unseen, &prepare_commons)
    })
    .await
    {
        Ok(Ok(prepared)) => prepared,
        Ok(Err(reason)) => return Err(reason),
        Err(error) => {
            tracing::warn!(%error, %path, "worktree prepare task failed");
            return Err("the clear task failed".into());
        }
    };
    match inner.still_active(&entry, bulk).await {
        Some(LiveUse::Active(active)) => return Err(in_use_reason(&active)),
        Some(LiveUse::ThreadWorkspace) => return Err(THREAD_WORKSPACE.into()),
        Some(LiveUse::ScheduledThread) => return Err(SCHEDULED_THREAD.into()),
        None => {}
    }
    // The last look before the folder goes: with it, a message to one of its
    // threads brings the worktree back (ADR-264).
    crate::server::check_effect().map_err(|e| e.message)?;
    inner.note_checkouts(&path).await;
    let data_dir = inner.data_dir.clone();
    let trash_roots = inner.trash_roots();
    let project_config = lock(&inner.project_config).clone();
    // A shell left at its prompt in the checkout outlives the thread's view
    // (ADR-258) and would only make the clear say the folder is in use.
    let terminals = lock(&inner.terminals).clone();
    if let Some(terminals) = terminals {
        terminals.close_idle_in(Path::new(&path)).await;
    }
    match tokio::task::spawn_blocking(crate::server::checked_worker(move || {
        crate::server::check_effect().map_err(|e| e.message)?;
        let prepared = remove_command::remove_first(
            &entry,
            force,
            prepared,
            project_config.as_ref(),
            &commons,
        )?;
        execute(
            &entry,
            force,
            &data_dir,
            &trash_roots,
            &plan,
            &prepared,
            &commons,
        )
    }))
    .await
    {
        Ok(result) => result,
        Err(error) => {
            tracing::warn!(%error, %path, "worktree clear task failed");
            Err("the clear task failed".into())
        }
    }
}

/// Whether an entry may be removed, without touching the disk. Blocking.
///
/// Every git call is bounded by [`CLEAR_GIT_TIMEOUT`]; a timeout is a skip with
/// that reason. A directory that vanished between the listing and now still
/// passes (a removed harness checkout leaves only the branch), after its own
/// registration has been checked for detached work no ref reaches. The owned
/// branch is resolved to a sha here so removal deletes exactly the tip this
/// phase verified.
fn preflight(
    entry: &TrackedWorktree,
    force: bool,
    commons: &git::CommonDirs,
) -> Result<Preflight, String> {
    let path = PathBuf::from(&entry.path);
    if entry.repo.is_empty() {
        return Err("its repository could not be found".into());
    }
    let repo = PathBuf::from(&entry.repo);
    if git::norm(&path) == git::norm(&repo) {
        return Err("is the repository's main worktree".into());
    }
    let exists = checkout_at(&path)?;
    // One snapshot answers the exact-registration check, the nested-worktree
    // check and the missing checkout's own registration.
    let (common, registrations) = snapshot(&repo, commons)?;
    // Git would happily remove a checkout that holds another worktree, leaving
    // the nested registration pointing into a directory that no longer exists.
    // Only a person who read that it does may give both up. Only an existing
    // checkout can hold a nested one: when the selected directory is gone there
    // is no working tree to protect, and dropping its own registration must
    // leave the nested registration alone.
    if exists {
        verify_registered(&registrations, &path, &repo, &common, force)?;
    } else {
        own_registration(&registrations, &path)?;
    }
    let mut branch = None;
    if !force {
        // A paused rebase, merge, cherry-pick, revert or bisect keeps its
        // state (a rebase's autostash, say) in the registration's admin dir;
        // removing the registration would throw it away.
        if exists || exact_registration(&registrations, &path).is_some() {
            verify_no_operation(&registrations, &path)?;
        }
        // The listing is only a snapshot: a turn may have written since. Ask
        // git again here, and never read "could not ask" as clean.
        // `status --porcelain` with untracked files always counted, whatever
        // the user's config says, and no filesystem monitor or untracked cache
        // trusted. Anything written after this is caught by git's own refusal
        // in `worktree_remove`.
        match git::status(&path, CLEAR_GIT_TIMEOUT) {
            Ok(out) if !out.is_empty() => return Err("has uncommitted changes".into()),
            Ok(_) => {}
            Err(error) if git::timed_out(&error) => return Err(error),
            Err(_) if exists => {
                return Err("could not check for uncommitted changes".into());
            }
            Err(_) => {}
        }
        if exists {
            // The checkout at this path must still be the one the listing
            // described. A replacement checkout recreated here on another
            // branch would otherwise be removed as if it were that entry.
            verify_checkout(&path, &repo, entry.branch.as_deref())?;
        } else if let Some(registration) = exact_registration(&registrations, &path) {
            // Only the registration is left. Its HEAD may hold a commit that no
            // branch, remote-tracking branch or tag reaches; deleting the
            // registration would lose the only name for that work.
            verify_missing_registration(&repo, registration)?;
            // Git skips its cleanliness check for a missing checkout and
            // deletes the admin dir, index included.
            verify_nothing_staged(&registrations, &path, registration)?;
        }
        if let Some(name) = owned_branch(entry) {
            branch = verified_branch(&repo, name)?;
        }
    } else if let Some(name) = owned_branch(entry) {
        branch = if branch_is_symbolic(&repo, name)? {
            Some(BranchDelete::Symbolic)
        } else {
            let tip = branch_tip(&repo, name);
            let registration = registration_part(entry.identity.as_deref())
                .ok_or_else(|| NOT_AS_SHOWN.to_owned())?;
            let now = with_tip(registration, &repo, name, shown_tip(&tip).as_deref());
            if entry.identity.as_deref() != Some(now.as_str()) {
                return Err(NOT_AS_SHOWN.into());
            }
            // One that cannot be read stays, and does not keep the checkout.
            tip.unwrap_or_default()
                .map(|sha| BranchDelete::GivenUp { sha })
        };
    }
    Ok(Preflight { branch })
}

/// The removal phase's own verification. Blocking.
///
/// Takes its own snapshot, then re-runs the checks that can go stale between
/// preflight and the destructive command: a checkout replaced on another
/// branch or detached with unreachable work, a nested worktree or checkout
/// created in the meantime (the nested-checkout scan runs here), files hidden
/// from `status`, and a missing checkout's registration `HEAD`. An owned row
/// with no branch and no directory whose directory exists now is refused as
/// recreated, and any other whose registration is not the one the row was about
/// as [`NOT_AS_SHOWN`]. The live activity check runs after this, and only then does
/// [`execute`] touch the disk.
fn prepare(
    entry: &TrackedWorktree,
    force: bool,
    unseen: bool,
    commons: &git::CommonDirs,
) -> Result<Prepared, String> {
    let repo = PathBuf::from(&entry.repo);
    let (common, registrations) = snapshot(&repo, commons)?;
    let was_dir = checkout_at(Path::new(&entry.path))?;
    if recreated(entry, was_dir) {
        return Err(RECREATED.into());
    }
    verify_current(entry, &registrations, &common, was_dir, force, unseen, true)?;
    let identity = row_identity(&registrations, Path::new(&entry.path));
    if identity.as_deref() != registration_part(entry.identity.as_deref())
        && identity.as_deref() != Some(UNREGISTERED)
    {
        return Err(NOT_AS_SHOWN.into());
    }
    Ok(Prepared {
        was_dir,
        identity,
        last_look: None,
        unseen,
    })
}

/// Removes one entry from disk and settles its owned branch. Blocking.
///
/// Runs only after [`prepare`] passed and the live re-check found nothing using
/// the entry. Immediately before `git worktree remove` it takes a fresh
/// registration snapshot and then reads whether the directory exists. For an
/// existing checkout that prepare also saw, it re-checks containment, the
/// listed branch, detached reachability and hidden files against that
/// snapshot; for a missing checkout, its registration's `HEAD` (unknown or
/// detached and unreachable) from that snapshot; if the directory appeared or
/// vanished since prepare, every check for the state that exists now (see
/// [`verify_current`]), and an owned checkout with no branch whose selected
/// row had no directory is refused outright if one is there now. A path that
/// is not exactly a registered checkout (a symlink there, say) is never handed
/// to git (see [`checkout_at`]). A missing checkout with no
/// registration in that snapshot is reported removed only because both were
/// read after the activity check and the snapshot is complete: no directory
/// and no registration remain.
/// The branch delete that follows re-checks everything from another fresh
/// snapshot (see [`delete_owned_branch`]). Every git call is bounded by
/// [`CLEAR_GIT_TIMEOUT`]; a timeout is a skip with that reason, or a branch
/// failure once the checkout is already gone.
///
/// An existing checkout inside one of `trash_roots` is moved into that root's
/// trash folder before its registration is dropped (see
/// [`remove_by_moving`]), so a removal that fails partway loses nothing.
fn execute(
    entry: &TrackedWorktree,
    force: bool,
    data_dir: &Path,
    trash_roots: &[PathBuf],
    plan: &Preflight,
    prepared: &Prepared,
    commons: &git::CommonDirs,
) -> Result<ClearOne, String> {
    let path = PathBuf::from(&entry.path);
    let repo = PathBuf::from(&entry.repo);
    // The snapshot first, then the directory: whatever the snapshot does not
    // show (a nested worktree, the checkout's own registration) was registered
    // after this point, and the directory check below is newer still.
    let (common, registrations) = snapshot(&repo, commons)?;
    let exists = checkout_at(&path)?;
    let flipped = exists != prepared.was_dir;
    // The selected row was an owned checkout with no branch and no directory,
    // so nothing was on disk to protect; a directory there now is someone
    // else's new checkout, whatever force says.
    if recreated(entry, exists) {
        return Err(RECREATED.into());
    }
    // Every pass checks the state that exists now against this snapshot: a
    // missing checkout's registration (already missing at prepare or just
    // vanished) gets its HEAD checks here too, so a ref deleted since prepare
    // is seen. Only a flip repeats the nested-checkout scan.
    verify_current(
        entry,
        &registrations,
        &common,
        exists,
        force,
        prepared.unseen,
        flipped,
    )?;
    crate::server::check_effect().map_err(|e| e.message)?;
    let picked = prepared.identity.as_deref();
    let trash = trash::trash_dir_for(&path, trash_roots);
    let last_look = prepared.last_look.as_ref();
    if last_look.is_some() {
        cleanup::refuse_without_move(exists, trash.as_ref())?;
    }
    if exists {
        // Worktrees inside go with their folders; only one whose folder is away
        // just now keeps its registration.
        let inside: Vec<(PathBuf, String)> = contained_worktrees(&registrations, &path)
            .filter(|inner| force && is_real_dir(&inner.path))
            .filter_map(|inner| {
                Some((
                    inner.path.clone(),
                    row_identity(&registrations, &inner.path)?,
                ))
            })
            .collect();
        let admin = own_admin_dir(&registrations, &path)?;
        match trash {
            Some(trash) => {
                remove_by_moving(&repo, &path, &trash, force, picked, admin, last_look)?;
            }
            None => remove_in_place(&repo, &path, force, picked, admin)?,
        }
        for (at, identity) in inside {
            let is_it =
                |admin: &Path, _: bool| ownership::identity(admin).as_deref() == Some(&*identity);
            let dropped = ownership::forget(&common, &at, &is_it, content(force), &|_| Ok(()));
            if let Err(refusal) = dropped {
                tracing::warn!(path = %at.display(), "left the registration of a worktree that went with the one around it: {refusal}");
            }
        }
    } else {
        // The directory is already gone (the supervisor removed it, or the user
        // did) but its own registration may still be there. Drop exactly that
        // registration; never prune the repository, which would also forget a
        // worktree whose directory is only temporarily away. A failure is a
        // reported skip rather than a removal: the row is still clearable.
        let is_picked = |admin: &Path, _: bool| {
            picked.is_some() && ownership::identity(admin).as_deref() == picked
        };
        ownership::forget(&common, &path, &is_picked, content(force), &|_| Ok(()))
            .map_err(clear_reason)?;
    }
    let mut branch_failure = None;
    if let Some(branch) = owned_branch(entry) {
        // The checkout is gone (or was never there), so every failure from
        // here on is a left-behind branch, timeouts included.
        let exists = match branch_tip(&repo, branch) {
            Ok(tip) => tip.is_some(),
            Err(error) => {
                return Ok(ClearOne::RemovedWithBranchFailure(format!(
                    "checkout removed, but branch {branch} could not be checked: {error}"
                )));
            }
        };
        if exists {
            branch_failure = delete_owned_branch(&repo, branch, plan, commons)?;
        }
    }
    if let Some(subagent_id) = &entry.subagent_id {
        // `remove_dir` only succeeds on an empty directory, which is the point.
        let _ = std::fs::remove_dir(data_dir.join("subagents").join(subagent_id.as_str()));
    }
    match branch_failure {
        Some(reason) => Ok(ClearOne::RemovedWithBranchFailure(reason)),
        None => Ok(ClearOne::Removed),
    }
}

/// The reason for a checkout git will not remove because it is locked.
const LOCKED: &str = "is locked; unlock it first";

/// The reason for a checkout something holds open (blocked: nothing moved).
const IN_USE_BY_PROGRAM: &str =
    "in use by another program; close what has its files open and try again";

/// The admin dir of the one registration at `path`.
fn own_admin_dir<'a>(
    registrations: &'a git::RegistrationSnapshot,
    path: &Path,
) -> Result<&'a Path, String> {
    match registrations.admin_dirs(path) {
        Ok([admin]) => Ok(admin),
        Err(git::AdminLookup::TimedOut(message)) => Err(message),
        // No admin dir, or two naming the same checkout: which one is its
        // own is not known.
        Ok(_) | Err(_) => Err(NOT_PROVEN.into()),
    }
}

/// What a person may give up with a checkout: everything with **Remove
/// anyway**, nothing git would call work without.
fn content(force: bool) -> ownership::Content<'static> {
    if force {
        ownership::Content::GivenUp
    } else {
        ownership::Content::Clean
    }
}

/// A refusal in the words the listing uses, some of which offer to clear the
/// row anyway.
fn clear_reason(refusal: ownership::Refusal) -> String {
    use ownership::Refusal;
    match refusal {
        Refusal::NotTheirs(why) => {
            tracing::info!("a worktree to clear is not the one that was picked: {why}");
            NOT_PROVEN.to_owned()
        }
        Refusal::Locked => LOCKED.to_owned(),
        Refusal::InUse => IN_USE_BY_PROGRAM.to_owned(),
        Refusal::Failed(reason) if reason == ownership::FOLDER_IS_BACK => RECREATED.to_owned(),
        Refusal::Holds { reason, .. } | Refusal::Failed(reason) => reason,
    }
}

/// Removes an existing checkout in place with `git worktree remove`, for a
/// checkout outside rein's folders or one whose trash folder is on another
/// filesystem, once [`ownership::may_delete`] allows it.
///
/// Git's own remove semantics: without `--force` it refuses a checkout with
/// modifications, which is what we want. Ignored files go with the checkout
/// either way; that is git's contract.
fn remove_in_place(
    repo: &Path,
    path: &Path,
    force: bool,
    picked: Option<&str>,
    admin: &Path,
) -> Result<(), String> {
    ownership::may_delete(&ownership::Delete {
        admin,
        path,
        folder: path,
        whose: ownership::Whose::Picked(picked),
        content: content(force),
        running: &|| ownership::in_use(path),
        own_lock: false,
    })
    .map_err(clear_reason)?;
    ownership::drop_empty_modules(admin);
    let Err(error) = worktree_remove(repo, path, force) else {
        return Ok(());
    };
    if locked_worktree(&error) {
        return Err(LOCKED.into());
    }
    // Git can find work our own checks did not (a fresh write, a
    // submodule). Report it as the forceable dirty reason so the UI
    // offers the same retry as any other uncommitted work.
    if !force && error.contains("contains modified or untracked files") {
        return Err(UNCOMMITTED.into());
    }
    // Submodules of this repository are not foreign checkouts (the
    // nested scan lets them through); git itself refuses to remove a
    // checkout holding one unless forced.
    if !force && error.contains("containing submodules cannot be moved or removed") {
        return Err(SUBMODULES.into());
    }
    Err(error)
}

/// The forceable reason for work git would refuse to throw away.
const UNCOMMITTED: &str = "has uncommitted changes";

/// The forceable reason for a checkout holding a populated submodule.
const SUBMODULES: &str = "contains submodules";

/// The reason for a checkout whose folder could not be proven to be its
/// registration's own (blocked: nothing moved).
const NOT_PROVEN: &str = "could not confirm the folder is this worktree's checkout; reload this page, or move or delete the folder yourself";

/// Removes an existing checkout by moving it into `trash` first (ADR-208,
/// t3code #53508). Blocking.
///
/// 1. A locked checkout is refused, as git refuses it.
/// 2. The folder must prove it is the registration's own ([`trash::prove`]):
///    a plain `.git` file naming exactly the admin dir from `registrations`,
///    whose `gitdir` names it back. Anything else (another repository put at
///    the old path, a link, a junction) is refused before anything moves.
/// 3. A record is written beside the trash entry and the registration is
///    locked (`rein: clearing`), so `git worktree prune` and another clear
///    leave it alone while the checkout is away.
/// 4. The checkout is renamed into the trash folder: atomic on one
///    filesystem, and it fails before anything is lost when something holds
///    the folder open (Windows). A trash on another filesystem falls back to
///    [`remove_in_place`].
/// 5. The moved folder is checked to be the one proven, and then
///    [`ownership::may_delete`] is asked about it: the registration is still the
///    one that was picked, without force there is nothing in it git would call
///    work, and no program works inside it (Linux, macOS), which could still
///    write there. A refusal puts the checkout back and lifts the lock. So
///    does `last_look`, the automatic cleanup's own checks (ADR-267).
/// 6. The registration is dropped (`--force --force`: the lock is rein's).
/// 7. The folder is deleted in the background: after a grace period when it
///    was checked, and kept instead if anything wrote to it after the check.
///    A daemon that stops first leaves it for the startup sweep
///    ([`trash::sweep`]), which acts on the record only.
fn remove_by_moving(
    repo: &Path,
    path: &Path,
    trash: &Path,
    force: bool,
    picked: Option<&str>,
    admin: &Path,
    last_look: Option<&cleanup::LastLook>,
) -> Result<(), String> {
    let mut ask = ownership::Delete {
        admin,
        path,
        folder: path,
        whose: ownership::Whose::Picked(picked),
        content: content(force),
        running: &|| false,
        own_lock: false,
    };
    ask.still_theirs().map_err(clear_reason)?;
    let identity = trash::prove(path, admin).map_err(|why| {
        tracing::info!(path = %path.display(), "a worktree to clear did not prove its identity: {why}");
        NOT_PROVEN.to_owned()
    })?;
    let mut aside = trash::Aside::begin(path, trash, &identity).map_err(|error| {
        format!("could not move the checkout aside, so nothing was removed: {error}")
    })?;
    if let Err(error) = lock_registration(repo, path) {
        aside.abandon();
        // Someone locked it since the snapshot.
        return Err(
            if locked_worktree(&error) || error.contains("already locked") {
                LOCKED.into()
            } else {
                format!("could not move the checkout aside, so nothing was removed: {error}")
            },
        );
    }
    match aside.move_from(path) {
        trash::MoveAside::Moved => {}
        trash::MoveAside::CrossDevice => {
            aside.abandon();
            if last_look.is_some() {
                return Err(cleanup::cannot_move());
            }
            return remove_in_place(repo, path, force, picked, admin);
        }
        trash::MoveAside::InUse(error) => {
            aside.abandon();
            tracing::info!(%error, path = %path.display(), "a worktree to clear is in use");
            return Err(IN_USE_BY_PROGRAM.into());
        }
        trash::MoveAside::Failed(error) => {
            aside.abandon();
            return Err(format!(
                "could not move the checkout aside, so nothing was removed: {error}"
            ));
        }
    }
    let moved = aside.moved();
    if let Err(why) = trash::verify_moved(&moved, &identity) {
        tracing::warn!(path = %path.display(), "a worktree moved for a clear changed: {why}");
        return Err(put_back_or_say(aside, path, NOT_PROVEN.into()));
    }
    #[cfg(test)]
    if let Some(hook) = AFTER_MOVE_ASIDE.with(|hook| hook.borrow_mut().take()) {
        hook(moved.as_path());
    }
    // The moment the last check starts: anything written into the folder
    // from here on keeps it in the trash instead of being deleted.
    if let Err(error) = aside.stamp() {
        return Err(put_back_or_say(
            aside,
            path,
            format!("could not record the clear, so nothing was removed: {error}"),
        ));
    }
    let running = || {
        #[cfg(test)]
        if let Some(hook) = AFTER_CLEAN_CHECK.with(|hook| hook.borrow_mut().take()) {
            hook(moved.as_path());
        }
        ownership::in_use(&moved)
    };
    ask.folder = &moved;
    ask.running = &running;
    ask.own_lock = true;
    if let Err(refusal) = ownership::may_delete(&ask) {
        return Err(put_back_or_say(aside, path, clear_reason(refusal)));
    }
    if let Some(look) = last_look
        && let Err(reason) = look(admin)
    {
        return Err(put_back_or_say(aside, path, reason));
    }
    // Git only drops a registration whose folder is missing or proves to be
    // its own, but nothing new at the old path is ever handed to it.
    if !matches!(path.symlink_metadata(), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
    {
        return Err(put_back_or_say(aside, path, RECREATED.into()));
    }
    if let Err(reason) = drop_locked_registration(repo, path) {
        return Err(put_back_or_say(aside, path, reason));
    }
    aside.finish(force);
    Ok(())
}

/// Locks the registration at `path` for a clear ([`trash::LOCK_REASON`]).
fn lock_registration(repo: &Path, path: &Path) -> Result<(), String> {
    git::run_with_timeout(
        repo,
        [
            OsStr::new("worktree"),
            OsStr::new("lock"),
            OsStr::new("--reason"),
            OsStr::new(trash::LOCK_REASON),
            path.as_os_str(),
        ],
        CLEAR_GIT_TIMEOUT,
    )
    .map(|_| ())
}

/// Drops the registration of a checkout this clear moved aside and locked:
/// `--force --force` passes rein's own lock (a person's lock was refused
/// before the move). The folder is gone, so git only deletes the admin dir.
fn drop_locked_registration(repo: &Path, path: &Path) -> Result<(), String> {
    git::run_with_timeout(
        repo,
        [
            OsStr::new("worktree"),
            OsStr::new("remove"),
            OsStr::new("--force"),
            OsStr::new("--force"),
            path.as_os_str(),
        ],
        CLEAR_GIT_TIMEOUT,
    )
    .map(|_| ())
    .map_err(|error| format!("registration left in place: {error}"))
}

/// Moves a checkout back from the trash after a refusal and lifts rein's
/// lock; returns the reason to report, which says where the checkout is when
/// it could not go back. Its registration then stays locked and recorded, so
/// nothing drops it and the startup sweep puts it back later.
fn put_back_or_say(aside: trash::Aside, path: &Path, reason: String) -> String {
    let moved = aside.moved();
    match aside.put_back(path) {
        Ok(()) => reason,
        Err(error) => {
            tracing::warn!(
                %error,
                path = %path.display(),
                "could not put back a worktree moved aside for a clear"
            );
            format!(
                "{reason}; the checkout was moved to {} and could not be put back: {error}",
                moved.display()
            )
        }
    }
}

/// Drops the registration of a checkout whose folder is already gone, for
/// [`ownership`]. A registration rein locked for a clear whose put-back failed
/// stays locked and is refused here. Never forced: git then looks at a folder
/// that is back by now.
fn drop_registration(repo: &Path, path: &Path) -> Result<(), String> {
    worktree_remove(repo, path, false).map_err(|error| {
        if locked_worktree(&error) {
            LOCKED.to_owned()
        } else {
            format!("registration left in place: {error}")
        }
    })
}

/// Test-only: a hook given the folder a clear moved a checkout to.
#[cfg(test)]
type MoveAsideHook = Box<dyn FnOnce(&Path)>;

#[cfg(test)]
thread_local! {
    /// Test-only: runs once on this thread right after a clear moved a
    /// checkout aside, with the folder it moved to.
    pub(crate) static AFTER_MOVE_ASIDE: std::cell::RefCell<Option<MoveAsideHook>> =
        std::cell::RefCell::new(None);
    /// Test-only: runs once on this thread right after a clear's last clean
    /// check of a moved checkout, with the folder it is in.
    pub(crate) static AFTER_CLEAN_CHECK: std::cell::RefCell<Option<MoveAsideHook>> =
        std::cell::RefCell::new(None);
}

#[cfg(test)]
thread_local! {
    /// Test-only: runs once on this thread between the final branch checks
    /// and `update-ref`, so a test can move the ref in that window.
    pub(crate) static BEFORE_UPDATE_REF: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
}

/// Whether git refused because the worktree is locked.
fn locked_worktree(error: &str) -> bool {
    error.contains("cannot remove a locked working tree") || error.contains("is locked")
}

/// Refuses a branch that a worktree, a rebase or a bisect uses, or may use for all
/// this snapshot can say. The error is the reason a clear gives.
fn verify_branch_free(
    common: &Path,
    registrations: &git::RegistrationSnapshot,
    branch: &str,
) -> Result<(), String> {
    if let Some(holder) = registrations
        .iter()
        .find(|registration| registration.branch() == Some(branch))
    {
        return Err(branch_delete_failure(
            branch,
            &format!("it is checked out in {}", holder.path.display()),
        ));
    }
    // No holder in a partial snapshot proves nothing: the unreadable
    // registration may have the branch checked out.
    if !registrations.complete {
        return Err(format!(
            "checkout removed, but branch {branch} could not be checked: the worktree list \
             is incomplete"
        ));
    }
    // Likewise a registration whose HEAD could not be read may be the one holding
    // the branch. A bare repository's main registration has no working tree and
    // never holds a branch, so its (always unknown) HEAD proves nothing either way.
    if let Some(unknown) = registrations
        .iter()
        .find(|registration| !registration.bare && registration.head == git::Head::Unknown)
    {
        return Err(format!(
            "checkout removed, but branch {branch} could not be checked: the HEAD of {} \
             could not be read",
            unknown.path.display()
        ));
    }
    match branch_in_progress(common, branch) {
        Ok(None) => Ok(()),
        Ok(Some(why)) | Err(why) => Err(branch_delete_failure(branch, &why)),
    }
}

/// Deletes `branch` while it is still at `sha`: git compares in the same step.
fn delete_ref(repo: &Path, branch: &str, sha: &str) -> Result<(), String> {
    #[cfg(test)]
    if let Some(hook) = BEFORE_UPDATE_REF.with(|hook| hook.borrow_mut().take()) {
        hook();
    }
    let reference = format!("refs/heads/{branch}");
    git::run_with_timeout(
        repo,
        ["update-ref", "--no-deref", "-d", &reference, sha],
        CLEAR_GIT_TIMEOUT,
    )
    .map(drop)
}

/// **The one way rein deletes a branch by itself**: one it made, while it is at
/// `sha`, the commit that is given up with it, and under the same rules as a clear
/// ([`delete_owned_branch`]). `Ok` when it is gone, or at another commit and so
/// somebody's. Blocking.
pub(crate) fn delete_branch_at(repo: &Path, branch: &str, sha: &str) -> Result<(), String> {
    match branch_tip(repo, branch)? {
        Some(tip) if tip == sha => {}
        _ => return Ok(()),
    }
    if branch_is_symbolic(repo, branch)? {
        return Err(format!("branch {branch} is a symbolic ref"));
    }
    let (common, registrations) = snapshot(repo, &git::CommonDirs::default())?;
    verify_branch_free(&common, &registrations, branch)?;
    delete_ref(repo, branch, sha).or_else(|error| match branch_tip(repo, branch) {
        Ok(tip) if tip.as_deref() != Some(sha) => Ok(()),
        _ => Err(error),
    })
}

/// Deletes one owned `rein/` branch after its checkout is gone. Blocking.
///
/// An ordinary clear re-checks everything immediately before `update-ref`,
/// from a fresh registration snapshot: occupancy (refused when the snapshot is
/// not complete, since then no holder proves nothing, or when a registration
/// other than a bare main one has an unknown `HEAD`), an in-progress rebase or
/// bisect, and the verified sha's ancestry in `HEAD`. A forced clear checks all
/// but the last, and deletes only the commit the person saw
/// ([`BranchDelete::GivenUp`]). `Err` is a forceable skip; `Ok(Some(reason))` is a
/// branch left in place that force cannot fix.
fn delete_owned_branch(
    repo: &Path,
    branch: &str,
    plan: &Preflight,
    commons: &git::CommonDirs,
) -> Result<Option<String>, String> {
    // The checkout just went away, so a fresh snapshot no longer contains its
    // registration but does show any worktree that took the branch over.
    let (common, registrations) = match snapshot(repo, commons) {
        Ok(found) => found,
        Err(error) => return Ok(Some(branch_delete_failure(branch, &error))),
    };
    match plan.branch.as_ref() {
        // The branch did not exist at preflight. If it does now, someone made
        // it after the checkout was removed; deleting it is not ours to do.
        None => Ok(Some(format!(
            "checkout removed, but branch {branch} was left in place"
        ))),
        Some(BranchDelete::Symbolic) => Ok(Some(format!("branch {branch} is a symbolic ref"))),
        Some(BranchDelete::Verified { sha } | BranchDelete::GivenUp { sha }) => {
            let given_up = matches!(plan.branch, Some(BranchDelete::GivenUp { .. }));
            if let Err(why) = verify_branch_free(&common, &registrations, branch) {
                return Ok(Some(why));
            }
            // The repository's HEAD can move behind an ordinary clear. If the
            // verified tip is no longer an ancestor, the branch gained work
            // that only force may discard.
            if !given_up {
                match branch_is_merged(repo, sha) {
                    Ok(true) => {}
                    Ok(false) => {
                        return Err(format!("branch {branch} has unmerged commits"));
                    }
                    Err(error) => return Ok(Some(branch_delete_failure(branch, &error))),
                }
            }
            if let Err(error) = delete_ref(repo, branch, sha) {
                // The delete may have raced another writer. Re-read the ref:
                // gone means the branch is gone; a new tip already merged
                // into HEAD changed during the clear, and an unmerged one is
                // unmerged work (both forceable); anything else is an
                // ordinary branch failure.
                return match branch_tip(repo, branch) {
                    Ok(None) => Ok(None),
                    Ok(Some(current)) if current != *sha => {
                        match branch_is_merged(repo, &current) {
                            Ok(true) => Err(format!("branch {branch} changed during the clear")),
                            Ok(false) => Err(format!("branch {branch} has unmerged commits")),
                            Err(read_error) => Ok(Some(branch_delete_failure(branch, &read_error))),
                        }
                    }
                    Ok(Some(_)) => Ok(Some(branch_delete_failure(branch, &error))),
                    Err(read_error) => Ok(Some(branch_delete_failure(branch, &read_error))),
                };
            }
            Ok(None)
        }
    }
}

/// The entries a clear request targets, plus requested paths it cannot act on.
struct Selection<'a> {
    targets: Vec<&'a TrackedWorktree>,
    skipped: Vec<SkippedWorktree>,
}

/// `path` without trailing separators (unless that would leave nothing).
fn trim_separator(path: &str) -> &str {
    match path.trim_end_matches(std::path::is_separator) {
        "" => path,
        trimmed => trimmed,
    }
}

/// Whether clearing everything leaves `entry` alone because it is a thread
/// workspace.
///
/// A thread workspace belongs to whoever made it (another tool, the user) and
/// the thread may still be resumed in it, so only a non-bulk explicit path
/// removes one. That holds by path too: a row of any origin that is a listed
/// thread's workspace (or its checkout's top level), or that holds one
/// anywhere inside it, from the fresh listing, is left alone (see
/// [`workspace_inside`]). Only an owned entry's own subagent child does not
/// count (see [`own_child_threads`]). What a failed create left has no thread
/// ([`create::left_behind`]).
fn thread_workspace(entry: &TrackedWorktree, thread_workspaces: &[ThreadWorkspace]) -> bool {
    if entry.origin == WorktreeOrigin::Thread && !entry.accessed_by.is_empty() {
        return true;
    }
    let path = Path::new(&entry.path);
    let own_child = own_child_threads(entry);
    thread_workspaces.iter().any(|workspace| {
        !own_child.contains(&workspace.thread_id) && workspace_inside(&workspace.forms, path)
    })
}

/// Picks the entries a clear request names.
///
/// Pure: a requested path matches a listed one only when the two strings are
/// byte-equal after trailing separators are trimmed. Nothing is normalised,
/// so a request can never reach a row through a symlink. A `bulk` request
/// (Clear all with the paths it showed) leaves thread workspaces out exactly
/// as `paths: None` does, and both report each one left out as skipped with
/// [`THREAD_WORKSPACE`] (active rows `paths: None` passes over are not
/// reported).
fn select_entries<'a>(
    entries: &'a [TrackedWorktree],
    paths: Option<&[String]>,
    bulk: bool,
    thread_workspaces: &[ThreadWorkspace],
) -> Selection<'a> {
    let mut targets: Vec<&TrackedWorktree> = Vec::new();
    let mut skipped = Vec::new();
    match paths {
        None => {
            for entry in entries {
                if entry.status == WorktreeStatus::Active {
                    continue;
                }
                if thread_workspace(entry, thread_workspaces) {
                    skipped.push(SkippedWorktree {
                        path: entry.path.clone(),
                        reason: THREAD_WORKSPACE.into(),
                        identity: None,
                    });
                } else {
                    targets.push(entry);
                }
            }
        }
        Some(paths) => {
            let mut seen = HashSet::new();
            for requested in paths {
                let wanted = trim_separator(requested);
                if !seen.insert(wanted) {
                    continue;
                }
                match entries
                    .iter()
                    .find(|entry| trim_separator(&entry.path) == wanted)
                {
                    Some(entry) if bulk && thread_workspace(entry, thread_workspaces) => {
                        skipped.push(SkippedWorktree {
                            path: requested.clone(),
                            reason: THREAD_WORKSPACE.into(),
                            identity: None,
                        });
                    }
                    Some(entry) => targets.push(entry),
                    None => skipped.push(SkippedWorktree {
                        path: requested.clone(),
                        reason: "not tracked".into(),
                        identity: None,
                    }),
                }
            }
        }
    }
    Selection { targets, skipped }
}
