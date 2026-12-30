//! The daemon's memory service (ADR-085; model v2: ADR-240).
//!
//! It owns `memory.db` and `memory-settings.json`, decides every caller's
//! scope, applies the write rules (who may change what), hands memory to turns
//! and runs retention. Clients and agents never name another thread's or
//! project's scope id: the daemon maps a thread to the scopes it may see.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use rein_core::secrets::LiveSecrets;
use rein_memory::handles::Resolved;
use rein_memory::project::{Probe, ProjectIdentity, Unresolved};
use rein_memory::retrieve::{QueryContext, Ranked, agent_search, assemble, retrieve, search};
use rein_memory::store::{
    AgentChange, AgentWrite, Change, DeleteScope, ForgetAs, InjectionRecord, NewMemory, Refusal,
    Review, WriteAuthority,
};
use rein_memory::{Access, Actor, MemoryError, MemoryStore, ScopeSet};
use rein_protocol::{
    HarnessKind, HostId, Memory, MemoryChangeReason, MemoryDeleteScope, MemoryDelivery,
    MemoryDraft, MemoryExport, MemoryExportRevision, MemoryFilter, MemoryId, MemoryInjection,
    MemoryKind, MemoryOrigin, MemoryPage, MemoryPatch, MemoryProject, MemoryProjectAction,
    MemoryProjectOutcome, MemoryProposal, MemoryReviewDecision, MemoryRevision, MemoryScopeInput,
    MemoryScopeKind, MemorySettingsUpdate, MemorySettingsView, MemoryStats, MemoryStatus,
    MemoryThreadView, MemoryTier, ProtoError, ProtoErrorCode, ThreadId, ThreadSection, TurnId,
};
use tokio::sync::{Notify, broadcast};
use tokio::task::JoinHandle;

use super::external::{EXTERNAL_WAIT, GatedTool, TurnReader};
use super::inject::{MEMORY_DEADLINE, MemoryContextRequest, MemoryContextSource, PreparedMemory};
use super::scope::{ProjectResolver, RESOLVE_WAIT};
use super::settings::MemorySettingsStore;
use crate::projects::ProjectService;
use crate::threads::ThreadManager;

/// Memory as text: Markdown, export and import, Try a prompt (ADR-240).
mod text;

/// The database file inside the data directory.
pub const DB_FILE: &str = "memory.db";

/// Agent writes allowed per thread per window.
pub const AGENT_WRITES_PER_HOUR: usize = 30;
const AGENT_WRITE_WINDOW: Duration = Duration::from_secs(3600);

/// How often retention runs.
const RETENTION_INTERVAL: Duration = Duration::from_secs(3600);
/// How long after start retention first runs.
const RETENTION_FIRST_RUN: Duration = Duration::from_secs(60);

/// One change for the protocol forwarder.
#[derive(Clone, Debug)]
pub struct MemoryEvent {
    /// Changed memories.
    pub ids: Vec<MemoryId>,
    /// What happened.
    pub reason: MemoryChangeReason,
    /// The thread involved.
    pub thread_id: Option<ThreadId>,
}

/// Who an agent caller is and what it may reach.
#[derive(Clone, Debug)]
pub struct AgentContext {
    /// The calling thread.
    pub thread_id: ThreadId,
    /// Its harness.
    pub harness: HarnessKind,
    /// Its project, resolved: a thread whose project is not known has no
    /// context at all.
    pub project: Arc<ProjectIdentity>,
    /// What it may read: global and project notes, and its own and its
    /// ancestors' legacy thread notes.
    pub access: Access,
    /// What it may change: its project, and global notes as suggestions.
    /// Enforced by the store inside the write transaction.
    pub write: ScopeSet,
    /// Its own thread and its fork, side-chat and delegation ancestors:
    /// the start of its lineage (descendants are added per write).
    pub lineage: Vec<String>,
    /// The model the thread runs, when one was chosen.
    pub model: Option<String>,
}

impl AgentContext {
    /// Its project key.
    pub fn project_key(&self) -> &str {
        &self.project.key
    }

    fn authority(&self, lineage: Vec<String>, external: bool) -> WriteAuthority {
        WriteAuthority {
            actor: Actor::Agent {
                harness: self.harness,
                thread_id: self.thread_id.clone(),
            },
            read: self.access.clone(),
            write: self.write.clone(),
            thread_id: Some(self.thread_id.clone()),
            lineage,
            external,
            suggest_only: false,
        }
    }
}

/// An outside OAuth agent's reach.
#[derive(Clone, Debug)]
pub struct OutsideContext {
    /// The client's registered name.
    pub client: String,
    /// The project it named, resolved.
    pub project_key: Option<String>,
    /// What it may read.
    pub access: Access,
}

/// What `memory_remember` asks to save. Content is cleaned by the service.
#[derive(Clone, Debug)]
pub struct RememberInput {
    /// One-line title.
    pub title: String,
    /// The note.
    pub body: String,
    /// Its kind.
    pub kind: MemoryKind,
    /// `project` or `global`.
    pub scope: String,
    /// Free-form tags.
    pub tags: Vec<String>,
    /// The note it replaces, resolved from the agent's ref.
    pub supersedes: Option<MemoryId>,
    /// Keep it on this computer only.
    pub local_only: bool,
}

/// What `memory_update` asks to change; absent fields are kept.
#[derive(Clone, Debug, Default)]
pub struct UpdateInput {
    /// New title.
    pub title: Option<String>,
    /// New body.
    pub body: Option<String>,
    /// New kind.
    pub kind: Option<MemoryKind>,
    /// New tags.
    pub tags: Option<Vec<String>>,
}

/// One thread's live memory session key and what it received.
///
/// The initial bundle (core and title index) is tracked apart from the
/// notes sent in full, and a title shown in the index is not a note sent:
/// core is packed once per session key, a title can still graduate to a
/// full relevant match, and a withdrawal line stops counting once the note
/// is shown again.
#[derive(Clone, Debug, Default)]
struct SessionSent {
    /// The session key.
    key: String,
    /// The session's initial bundle (core, title index) was delivered.
    bundled: bool,
    /// (memory, revision) pairs delivered in full (core, relevant, a
    /// replacement line), and (memory, 0) for a withdrawal line that is the
    /// latest thing the session was told about that note.
    full: HashSet<(MemoryId, u32)>,
}

impl SessionSent {
    fn new(key: &str) -> Self {
        Self {
            key: key.to_owned(),
            ..Self::default()
        }
    }

    /// Takes one delivered block.
    fn record(&mut self, prepared: &PreparedMemory) {
        if prepared.bundle {
            self.bundled = true;
        }
        for item in &prepared.entries {
            match item.tier {
                // A title is not the note: it may still be sent in full.
                MemoryTier::Index => {}
                MemoryTier::Update if item.revision == 0 => {
                    // Withdrawn: earlier full deliveries no longer stand.
                    self.full.retain(|(id, _)| id != &item.memory_id);
                    self.full.insert((item.memory_id.clone(), 0));
                }
                _ => {
                    // Shown again: an earlier withdrawal is settled.
                    self.full.remove(&(item.memory_id.clone(), 0));
                    self.full.insert((item.memory_id.clone(), item.revision));
                }
            }
        }
    }
}

/// A test hook run inside a pre-send check.
type CheckHook = Box<dyn FnOnce(&MemoryService) + Send>;

#[derive(Default)]
struct Counters {
    injected: AtomicU64,
    /// Retrievals (and project resolutions for them or a tool call) that
    /// missed their deadline.
    timeouts: AtomicU64,
    /// Pre-send checks that missed their own deadline.
    check_timeouts: AtomicU64,
    failures: AtomicU64,
    last_error: Mutex<Option<(String, DateTime<Utc>)>>,
}

/// How long a fork waits for its source's injection rows to be written.
const RECORDING_WAIT: Duration = Duration::from_secs(2);

/// Injection rows a delivery is still writing, per thread.
///
/// A delivery is counted synchronously when the harness took the block,
/// before its write is spawned, so a fork that settles first sees it.
#[derive(Default)]
struct Recording {
    threads: Mutex<HashMap<ThreadId, usize>>,
    done: Notify,
}

impl Recording {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<ThreadId, usize>> {
        self.threads
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Counts one write for `thread`; dropping the guard ends it, also when
    /// the write fails or its task panics.
    fn start(self: &Arc<Self>, thread: &ThreadId) -> RecordingGuard {
        *self.lock().entry(thread.clone()).or_default() += 1;
        RecordingGuard {
            recording: Arc::clone(self),
            thread: thread.clone(),
        }
    }

    /// Whether every write of `thread` finished, waiting until `deadline`.
    async fn settled(&self, thread: &ThreadId, deadline: tokio::time::Instant) -> bool {
        loop {
            let notified = self.done.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if !self.lock().contains_key(thread) {
                return true;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return !self.lock().contains_key(thread);
            }
        }
    }
}

struct RecordingGuard {
    recording: Arc<Recording>,
    thread: ThreadId,
}

impl Drop for RecordingGuard {
    fn drop(&mut self) {
        {
            let mut threads = self.recording.lock();
            if let Some(count) = threads.get_mut(&self.thread) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    threads.remove(&self.thread);
                }
            }
        }
        self.recording.done.notify_waiters();
    }
}

/// The memory service.
pub struct MemoryService {
    store: MemoryStore,
    settings: MemorySettingsStore,
    manager: Arc<ThreadManager>,
    projects: Option<Arc<ProjectService>>,
    host: HostId,
    host_label: String,
    resolver: Arc<ProjectResolver>,
    events: broadcast::Sender<MemoryEvent>,
    /// Per thread: the live session key and what it received.
    sessions: Mutex<HashMap<ThreadId, SessionSent>>,
    /// Injection rows still being written, per thread: a native fork waits
    /// for its source's before it copies them (final council B7).
    recording: Arc<Recording>,
    counters: Counters,
    rate: Mutex<HashMap<ThreadId, VecDeque<Instant>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
    /// Follows the event stream for the external-context gate and
    /// citations (ADR-240).
    reader: Arc<TurnReader>,
    reader_task: Mutex<Option<JoinHandle<()>>>,
    /// Moves on whenever the settings file changes. Everything in
    /// `memory.db` (a delete, an archive, a thread or project switch, an
    /// agent's write, retention) moves the store's own generation as it
    /// commits; a block prepared under an older pair is not sent.
    epoch: AtomicU64,
    closed: AtomicBool,
    wake: Notify,
    /// Test hook: retrieval sleeps this long first. Production never sets it.
    test_delay: Mutex<Option<Duration>>,
    /// Test hook: retrieval fails. Production never sets it.
    test_fail: AtomicBool,
    /// Test hook: memory is turned off right after the next block is read,
    /// before it is handed back. Production never sets it.
    test_off_after_prepare: AtomicBool,
    /// Test hook: runs right after the next block is read, before it is
    /// handed back. Production never sets it.
    test_after_prepare: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Test hook: memory is turned off when the next prompt asks for its
    /// block, after a fresh session took its native instructions.
    /// Production never sets it.
    test_off_before_prompt: AtomicBool,
    /// The turn's memory budget and the pre-send check's, in milliseconds:
    /// [`MEMORY_DEADLINE`] unless a test widened it.
    budget_ms: AtomicU64,
    /// Test hook: runs inside the next pre-send check of a prompt's block,
    /// while its git probe is answering. Production never sets it.
    test_during_prompt_check: Mutex<Option<CheckHook>>,
}

/// The "memory is off" refusal.
pub fn memory_off() -> ProtoError {
    ProtoError::new(
        ProtoErrorCode::Unsupported,
        "Memory is off on this machine",
        "Turn it on in Settings → Labs → Memory.",
    )
}

/// Maps a store error to the protocol.
pub fn proto(error: MemoryError) -> ProtoError {
    let code = match &error {
        MemoryError::Invalid(_) | MemoryError::Secret(_) => ProtoErrorCode::InvalidRequest,
        MemoryError::NotFound(_) => ProtoErrorCode::NotFound,
        MemoryError::Conflict(_) => ProtoErrorCode::Conflict,
        MemoryError::Forbidden(_) => ProtoErrorCode::Forbidden,
        MemoryError::Store(_) => ProtoErrorCode::Internal,
    };
    ProtoError::plain(code, error.to_string())
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn truncate_chars(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        return value.to_owned();
    }
    let mut out: String = value.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

impl MemoryService {
    /// Opens `memory.db` and the settings file.
    pub async fn open(
        data_dir: &Path,
        manager: Arc<ThreadManager>,
        projects: Option<Arc<ProjectService>>,
        host: HostId,
        host_label: String,
    ) -> Result<Self, MemoryError> {
        let store = MemoryStore::open(data_dir.join(DB_FILE)).await?;
        let settings = MemorySettingsStore::open(data_dir);
        let resolver = Arc::new(ProjectResolver::new(
            host.as_str().to_owned(),
            store.clone(),
        ));
        let (events, _) = broadcast::channel(256);
        Ok(Self {
            store,
            settings,
            manager,
            projects,
            host,
            host_label,
            resolver,
            events,
            sessions: Mutex::new(HashMap::new()),
            recording: Arc::default(),
            counters: Counters::default(),
            rate: Mutex::new(HashMap::new()),
            worker: Mutex::new(None),
            reader: Arc::new(TurnReader::new()),
            reader_task: Mutex::new(None),
            epoch: AtomicU64::new(0),
            closed: AtomicBool::new(false),
            wake: Notify::new(),
            test_delay: Mutex::new(None),
            test_fail: AtomicBool::new(false),
            test_off_after_prepare: AtomicBool::new(false),
            test_after_prepare: Mutex::new(None),
            test_off_before_prompt: AtomicBool::new(false),
            test_during_prompt_check: Mutex::new(None),
            budget_ms: AtomicU64::new(millis(MEMORY_DEADLINE)),
        })
    }

    /// The store, for tests.
    #[doc(hidden)]
    pub fn store(&self) -> &MemoryStore {
        &self.store
    }

    /// Names the live secret values every memory write and every note about
    /// to reach a model is checked against (ADR-240): the daemon's redactor.
    pub fn set_live_secrets(&self, live: Arc<dyn LiveSecrets>) {
        self.store.set_live_secrets(live);
    }

    /// The reader behind the external-context gate and citations.
    #[doc(hidden)]
    pub fn turn_reader(&self) -> &Arc<TurnReader> {
        &self.reader
    }

    /// Makes every retrieval for a turn wait `delay` first (tests prove the
    /// turn's deadline).
    #[doc(hidden)]
    pub fn delay_retrieval_for_tests(&self, delay: Option<Duration>) {
        *self
            .test_delay
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = delay;
    }

    /// Makes every retrieval for a turn fail (tests prove the turn goes on).
    #[doc(hidden)]
    pub fn fail_retrieval_for_tests(&self, fail: bool) {
        self.test_fail.store(fail, Ordering::SeqCst);
    }

    /// Turns memory off right after the next block is read and before the
    /// turn gets it: what a person switching Labs off mid-turn does (tests
    /// prove the block is not sent).
    #[doc(hidden)]
    pub fn turn_off_after_next_prepare_for_tests(&self) {
        self.test_off_after_prepare.store(true, Ordering::SeqCst);
    }

    /// Runs `hook` right after the next block is read and before the turn
    /// gets it (tests replace the checkout there).
    #[doc(hidden)]
    pub fn after_next_prepare_for_tests(&self, hook: impl FnOnce() + Send + 'static) {
        *self
            .test_after_prepare
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Box::new(hook));
    }

    /// Holds every project resolution that starts from now on until
    /// released (tests prove an unknown project gets no memory).
    #[doc(hidden)]
    pub fn hold_project_resolution_for_tests(&self, hold: bool) {
        self.resolver.hold_for_tests(hold);
    }

    /// Makes memory run `program` instead of `git` to establish projects
    /// (tests use one that hangs).
    #[doc(hidden)]
    pub fn use_git_for_project_tests(&self, program: std::path::PathBuf) {
        self.resolver.use_git_for_tests(program);
    }

    /// How many git probes started while the resolver held one of its
    /// locks: always zero.
    #[doc(hidden)]
    pub fn project_probes_under_lock_for_tests(&self) -> u64 {
        self.resolver.probes_under_lock_for_tests()
    }

    /// Turns memory off when the next prompt asks for its block: what a
    /// person switching Labs off between a fresh session's start and its
    /// first prompt does (tests prove the native instructions never reach a
    /// request).
    #[doc(hidden)]
    pub fn turn_off_before_next_prompt_for_tests(&self) {
        self.test_off_before_prompt.store(true, Ordering::SeqCst);
    }

    /// Sets the turn's memory budget and the pre-send check's (production:
    /// [`MEMORY_DEADLINE`]). Functional tests widen it so a loaded machine
    /// does not race 150 ms; deadline tests keep the production value.
    #[doc(hidden)]
    pub fn set_budget_for_tests(&self, budget: Duration) {
        self.budget_ms.store(millis(budget), Ordering::SeqCst);
    }

    /// Turns memory off inside the next pre-send check of a prompt's block,
    /// while git is answering it: what a person switching Labs off during
    /// that probe does (tests prove a fresh session's native instructions
    /// are not sent either).
    #[doc(hidden)]
    pub fn turn_off_during_next_prompt_check_for_tests(&self) {
        *self
            .test_during_prompt_check
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Box::new(|service| {
            let _ = service.apply_settings(&MemorySettingsUpdate {
                enabled: Some(false),
                ..MemorySettingsUpdate::default()
            });
        }));
    }

    /// Change events.
    pub fn subscribe(&self) -> broadcast::Receiver<MemoryEvent> {
        self.events.subscribe()
    }

    /// Invalidates every prepared block.
    fn bump_epoch(&self) {
        self.epoch.fetch_add(1, Ordering::SeqCst);
    }

    fn emit(&self, ids: Vec<MemoryId>, reason: MemoryChangeReason, thread_id: Option<ThreadId>) {
        let _ = self.events.send(MemoryEvent {
            ids,
            reason,
            thread_id,
        });
    }

    /// Whether Labs → Memory is on.
    pub fn enabled(&self) -> bool {
        self.settings.enabled()
    }

    fn note_error(&self, message: impl Into<String>) {
        let message = message.into();
        tracing::warn!(error = %message, "memory");
        *self
            .counters
            .last_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some((message, Utc::now()));
    }

    // ----- lifecycle -------------------------------------------------------

    /// Starts retention, the turn reader, and warms every known workspace.
    pub fn start(self: &Arc<Self>) {
        let reader = tokio::spawn(
            Arc::clone(&self.reader).run(self.manager.subscribe_shared(), self.store.clone()),
        );
        *self
            .reader_task
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(reader);
        let this = Arc::clone(self);
        let handle = tokio::spawn(async move {
            if this.enabled() {
                for path in this.manager.workspace_paths().await {
                    this.resolver.warm(&path);
                }
            }
            let mut delay = RETENTION_FIRST_RUN;
            loop {
                tokio::select! {
                    () = tokio::time::sleep(delay) => {}
                    () = this.wake.notified() => {}
                }
                if this.closed.load(Ordering::SeqCst) {
                    return;
                }
                if this.enabled() {
                    this.run_retention().await;
                }
                delay = RETENTION_INTERVAL;
            }
        });
        *self
            .worker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(handle);
    }

    /// Stops the worker and closes the store.
    pub async fn shutdown(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.wake.notify_waiters();
        let handle = self
            .worker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(handle) = handle {
            handle.abort();
            let _ = handle.await;
        }
        let reader = self
            .reader_task
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(reader) = reader {
            reader.abort();
            let _ = reader.await;
        }
        self.store.close().await;
    }

    pub(crate) async fn may_retire_notes(manager: &ThreadManager, thread: &ThreadId) -> bool {
        match manager.lookup_thread(thread).await {
            Err(_) => false,
            Ok(Some(summary)) => summary.lifecycle.section == Some(ThreadSection::Settled),
            // A deleted thread keeps no working memory.
            Ok(None) => true,
        }
    }

    /// Removes expired working memory, past-due memories and (when the policy
    /// is on) unused agent memories. Returns how many were touched.
    ///
    /// Each candidate is re-checked inside its own write transaction against
    /// the row as it is then: a memory edited, pinned, verified, restored or
    /// given a later expiry after the list was read is left alone. Every
    /// change commits through the store, which invalidates prepared blocks.
    pub async fn run_retention(&self) -> usize {
        let settings = self.settings.get();
        let now = Utc::now();
        let mut removed = Vec::new();
        let mut archived = Vec::new();
        let actor = Actor::System("retention");
        let held = |memory: &Memory| {
            memory.scope.kind == MemoryScopeKind::Thread
                && self.manager.quarantined(&ThreadId::new(&memory.scope.id))
        };
        let cutoff = now - chrono::TimeDelta::days(i64::from(settings.working_retention_days));
        match self.store.working_memories_before(cutoff).await {
            Ok(rows) => {
                for (id, thread) in rows {
                    if !Self::may_retire_notes(&self.manager, &ThreadId::new(&thread)).await {
                        continue;
                    }
                    let still = |memory: &Memory| {
                        Ok(memory.scope.kind == MemoryScopeKind::Thread
                            && memory.scope.id == thread
                            && memory.updated_at < cutoff)
                    };
                    if let Ok(Some(_)) = self.store.delete_checked(&id, &actor, still).await {
                        removed.push(id);
                    }
                }
            }
            Err(error) => self.note_error(format!("retention: {error}")),
        }
        match self.store.expired(now).await {
            Ok(ids) => {
                for id in ids {
                    let still = |memory: &Memory| {
                        Ok(memory.expires_at.is_some_and(|at| at <= now) && !held(memory))
                    };
                    if let Ok(Some(_)) = self.store.delete_checked(&id, &actor, still).await {
                        removed.push(id);
                    }
                }
            }
            Err(error) => self.note_error(format!("retention: {error}")),
        }
        if let Some(days) = settings.archive_unused_after_days {
            let before = now - chrono::TimeDelta::days(i64::from(days));
            match self.store.unused_agent_memories(before).await {
                Ok(ids) => {
                    for id in ids {
                        let still = |memory: &Memory| {
                            let last = memory
                                .last_used_at
                                .map_or(memory.updated_at, |used| used.max(memory.updated_at));
                            let unused = !held(memory)
                                && memory.status == MemoryStatus::Active
                                && !memory.pinned
                                && !memory.accepted
                                && !memory.origin.is_from_person()
                                && last < before;
                            Ok(unused.then(|| {
                                (
                                    Change {
                                        status: Some(MemoryStatus::Archived),
                                        ..Change::default()
                                    },
                                    "unused for too long".to_owned(),
                                )
                            }))
                        };
                        if let Ok((_, true)) = self.store.update_checked(&id, &actor, still).await {
                            archived.push(id);
                        }
                    }
                }
                Err(error) => self.note_error(format!("retention: {error}")),
            }
        }
        let total = removed.len() + archived.len();
        if total > 0 {
            removed.extend(archived);
            self.emit(removed, MemoryChangeReason::Expired, None);
        }
        total
    }

    // ----- labels ----------------------------------------------------------

    async fn decorate(&self, mut memories: Vec<Memory>) -> Vec<Memory> {
        let mut projects: HashMap<String, String> = HashMap::new();
        if memories
            .iter()
            .any(|memory| memory.scope.kind == MemoryScopeKind::Project)
            && let Ok(rows) = self.store.projects().await
        {
            for (row, _) in rows {
                projects.insert(row.key, row.display_name);
            }
            // A repository project is named by its remote (ADR-247).
            for project in self.store.registry_projects().await.unwrap_or_default() {
                if let Some(remote) = project.remotes.first() {
                    projects.insert(project.project_id, remote.clone());
                }
            }
        }
        let mut titles: HashMap<ThreadId, Option<String>> = HashMap::new();
        for memory in &mut memories {
            match memory.scope.kind {
                MemoryScopeKind::Global => {}
                MemoryScopeKind::Project => {
                    memory.scope.label =
                        projects.get(&memory.scope.id).cloned().unwrap_or_default();
                }
                MemoryScopeKind::Thread => {
                    let id = ThreadId::new(&memory.scope.id);
                    if !titles.contains_key(&id) {
                        let title = self.manager.thread_meta(&id).await.map(|meta| meta.title);
                        titles.insert(id.clone(), title);
                    }
                    memory.scope.label = titles.get(&id).cloned().flatten().unwrap_or_default();
                }
                MemoryScopeKind::Machine => {
                    if memory.scope.id == self.host.as_str() {
                        memory.scope.label = self.host_label.clone();
                    }
                }
            }
            if let Some(thread) = memory.source_thread_id.clone() {
                if !titles.contains_key(&thread) {
                    let title = self
                        .manager
                        .thread_meta(&thread)
                        .await
                        .map(|meta| meta.title);
                    titles.insert(thread.clone(), title);
                }
                memory.source_thread_title = titles.get(&thread).cloned().flatten();
            }
        }
        memories
    }

    async fn decorate_one(&self, memory: Memory) -> Memory {
        self.decorate(vec![memory])
            .await
            .pop()
            .expect("one memory in, one out")
    }

    // ----- the person's operations (UI) -------------------------------------

    fn require_on(&self) -> Result<(), ProtoError> {
        if self.enabled() {
            Ok(())
        } else {
            Err(memory_off())
        }
    }

    /// One page for the Memory page.
    pub async fn list(
        &self,
        filter: MemoryFilter,
        cursor: Option<String>,
        limit: Option<u32>,
    ) -> Result<MemoryPage, ProtoError> {
        self.require_on()?;
        let (access, filter) = self.filter_access(filter).await?;
        let (memories, next_cursor) = self
            .store
            .list(&access, &filter, cursor.as_deref(), limit.unwrap_or(50))
            .await
            .map_err(proto)?;
        let (suggested_count, needs_review_count) = self
            .store
            .review_counts(&Access::Everything)
            .await
            .map_err(proto)?;
        Ok(MemoryPage {
            memories: self.decorate(memories).await,
            next_cursor,
            suggested_count,
            needs_review_count,
        })
    }

    /// The Memory page's project filter reads the project with its aliases
    /// (ADR-247): it becomes the access, equal text shown once.
    async fn filter_access(
        &self,
        mut filter: MemoryFilter,
    ) -> Result<(Access, MemoryFilter), ProtoError> {
        match filter.project_key.take() {
            Some(key) => Ok((
                self.resolver.project_access(&key).await.map_err(proto)?,
                filter,
            )),
            None => Ok((Access::Everything, filter)),
        }
    }

    /// Ranked keyword search for the Memory page.
    pub async fn search(
        &self,
        query: String,
        filter: MemoryFilter,
        limit: Option<u32>,
    ) -> Result<MemoryPage, ProtoError> {
        self.require_on()?;
        let limit = limit
            .unwrap_or(50)
            .clamp(1, rein_protocol::memory::MEMORY_PAGE_MAX);
        let (access, filter) = self.filter_access(filter).await?;
        let mut hits = search(&self.store, &access, &query, &filter, limit)
            .await
            .map_err(proto)?;
        // Pinned first, then by rank.
        hits.sort_by_key(|hit| std::cmp::Reverse(hit.memory.pinned));
        let (suggested_count, needs_review_count) = self
            .store
            .review_counts(&Access::Everything)
            .await
            .map_err(proto)?;
        Ok(MemoryPage {
            memories: self
                .decorate(hits.into_iter().map(|hit| hit.memory).collect())
                .await,
            next_cursor: None,
            suggested_count,
            needs_review_count,
        })
    }

    /// One memory.
    pub async fn get(&self, id: &MemoryId) -> Result<Memory, ProtoError> {
        self.require_on()?;
        let memory = self
            .store
            .get(id, &Access::Everything)
            .await
            .map_err(proto)?
            .ok_or_else(|| proto(MemoryError::NotFound(id.clone())))?;
        Ok(self.decorate_one(memory).await)
    }

    async fn resolve_scope_input(
        &self,
        input: &MemoryScopeInput,
    ) -> Result<(MemoryScopeKind, String), MemoryError> {
        Ok(match input {
            MemoryScopeInput::Global => (MemoryScopeKind::Global, "global".into()),
            MemoryScopeInput::Project { key } => {
                if self.store.project(key).await?.is_none() {
                    return Err(MemoryError::Invalid(
                        "memory has not seen that project; pick one from the list".into(),
                    ));
                }
                (MemoryScopeKind::Project, key.clone())
            }
            MemoryScopeInput::RegisteredProject { project_id } => {
                let key = self.registered_project_key(project_id).await?;
                (MemoryScopeKind::Project, key)
            }
        })
    }

    /// The project key behind a project in the sidebar.
    pub async fn registered_project_key(&self, project_id: &str) -> Result<String, MemoryError> {
        let projects = self
            .projects
            .as_ref()
            .ok_or_else(|| MemoryError::Invalid("this daemon has no project list".into()))?;
        let project = projects
            .list()
            .await
            .into_iter()
            .find(|project| project.id == project_id)
            .ok_or_else(|| MemoryError::Invalid(format!("no registered project {project_id}")))?;
        self.workspace_project(&project.path)
            .await
            .map(|identity| identity.key.clone())
            .ok_or_else(|| MemoryError::Store("could not resolve that project".into()))
    }

    /// Writes a memory as the person.
    pub async fn create(&self, draft: MemoryDraft) -> Result<Memory, ProtoError> {
        self.require_on()?;
        let (kind, scope_id) = self
            .resolve_scope_input(&draft.scope)
            .await
            .map_err(proto)?;
        let clean = rein_memory::model::clean_content(&draft.title, &draft.body, &draft.tags)
            .map_err(proto)?;
        let memory = self
            .store
            .insert(
                NewMemory {
                    kind: Some(draft.kind),
                    scope_kind: kind,
                    scope_id,
                    title: clean.title,
                    body: clean.body,
                    details: None,
                    tags: clean.tags,
                    origin: MemoryOrigin::UserAuthored,
                    status: MemoryStatus::Active,
                    pinned: draft.pinned,
                    accepted: true,
                    local_only: draft.local_only,
                    external_ctx: false,
                    origin_model: None,
                    proposal: None,
                    source_harness: None,
                    source_thread_id: None,
                    source_turn_id: None,
                    expires_at: None,
                },
                &Actor::User,
                "written in rein",
            )
            .await
            .map_err(proto)?;
        self.emit(vec![memory.id.clone()], MemoryChangeReason::Created, None);
        Ok(self.decorate_one(memory).await)
    }

    fn patch_to_change(current: &Memory, patch: &MemoryPatch) -> Result<Change, MemoryError> {
        let mut change = Change::default();
        if patch.title.is_some() || patch.body.is_some() || patch.tags.is_some() {
            let clean = rein_memory::model::clean_content(
                patch.title.as_deref().unwrap_or(&current.title),
                patch.body.as_deref().unwrap_or(&current.body),
                patch.tags.as_deref().unwrap_or(&current.tags),
            )?;
            if patch.title.is_some() {
                change.title = Some(clean.title);
            }
            if patch.body.is_some() {
                change.body = Some(clean.body);
            }
            if patch.tags.is_some() {
                change.tags = Some(clean.tags);
            }
        }
        change.kind = patch.kind;
        change.local_only = patch.local_only;
        Ok(change)
    }

    /// Edits a memory as the person. The patch is checked and applied
    /// against the row inside the write transaction.
    pub async fn update(
        &self,
        id: &MemoryId,
        patch: MemoryPatch,
        expected_revision: Option<u32>,
    ) -> Result<Memory, ProtoError> {
        self.require_on()?;
        let (memory, _) = self
            .store
            .update_checked(id, &Actor::User, |current| {
                if let Some(expected) = expected_revision
                    && expected != current.revision
                {
                    return Err(MemoryError::Conflict(format!(
                        "this memory changed since you opened it (revision {} is newer than \
                         {expected}); reload it and edit again",
                        current.revision
                    )));
                }
                let mut change = Self::patch_to_change(current, &patch)?;
                // The person's edit means they stand behind the note.
                if current.status == MemoryStatus::Active {
                    change.accepted = Some(true);
                }
                Ok(Some((change, "edited in rein".to_owned())))
            })
            .await
            .map_err(proto)?;
        self.emit(vec![memory.id.clone()], MemoryChangeReason::Updated, None);
        Ok(self.decorate_one(memory).await)
    }

    async fn get_raw(&self, id: &MemoryId) -> Result<Memory, ProtoError> {
        self.store
            .get(id, &Access::Everything)
            .await
            .map_err(proto)?
            .ok_or_else(|| proto(MemoryError::NotFound(id.clone())))
    }

    /// Pins or unpins, decided against the row inside the write transaction.
    pub async fn set_pinned(&self, id: &MemoryId, pinned: bool) -> Result<Memory, ProtoError> {
        self.require_on()?;
        let (memory, changed) = self
            .store
            .update_checked(id, &Actor::User, |current| {
                if current.status == MemoryStatus::Suggested {
                    return Err(MemoryError::Conflict(
                        "a suggestion is accepted or rejected, not pinned".into(),
                    ));
                }
                Ok((current.pinned != pinned).then(|| {
                    (
                        Change {
                            pinned: Some(pinned),
                            ..Change::default()
                        },
                        if pinned { "pinned" } else { "unpinned" }.to_owned(),
                    )
                }))
            })
            .await
            .map_err(proto)?;
        if changed {
            self.emit(vec![memory.id.clone()], MemoryChangeReason::Updated, None);
        }
        Ok(self.decorate_one(memory).await)
    }

    /// Archives or restores, decided against the row inside the write
    /// transaction.
    pub async fn set_archived(&self, id: &MemoryId, archived: bool) -> Result<Memory, ProtoError> {
        self.require_on()?;
        let status = if archived {
            MemoryStatus::Archived
        } else {
            MemoryStatus::Active
        };
        let (memory, changed) = self
            .store
            .update_checked(id, &Actor::User, |current| {
                if current.status == MemoryStatus::Suggested {
                    return Err(MemoryError::Conflict(
                        "a suggestion is accepted or rejected, not archived".into(),
                    ));
                }
                Ok((current.status != status).then(|| {
                    let change = if archived {
                        Change {
                            status: Some(status),
                            ..Change::default()
                        }
                    } else {
                        // Restored means in use again: a forgotten note's
                        // `valid_to` and a superseded note's replacement go
                        // with the status, or no tier would ever pick it.
                        Change {
                            status: Some(status),
                            valid_to: Some(None),
                            superseded_by: Some(None),
                            ..Change::default()
                        }
                    };
                    (
                        change,
                        if archived { "archived" } else { "restored" }.to_owned(),
                    )
                }))
            })
            .await
            .map_err(proto)?;
        if changed {
            self.emit(
                vec![memory.id.clone()],
                if archived {
                    MemoryChangeReason::Archived
                } else {
                    MemoryChangeReason::Restored
                },
                None,
            );
        }
        Ok(self.decorate_one(memory).await)
    }

    /// Deletes one memory. Thread history is not touched.
    pub async fn delete(&self, id: &MemoryId) -> Result<(), ProtoError> {
        self.require_on()?;
        self.store.delete(id, &Actor::User).await.map_err(proto)?;
        self.emit(vec![id.clone()], MemoryChangeReason::Deleted, None);
        Ok(())
    }

    /// Stored versions, newest first.
    pub async fn revisions(&self, id: &MemoryId) -> Result<Vec<MemoryRevision>, ProtoError> {
        self.require_on()?;
        self.get_raw(id).await?;
        self.store.revisions(id).await.map_err(proto)
    }

    /// Accepts, rejects or edits a suggestion. The store decides inside one
    /// write transaction, against the suggestion and its target as they are
    /// then; a suggestion another client already decided, or a target that
    /// changed since the agent read it, is a conflict and nothing changes.
    pub async fn review(
        &self,
        id: &MemoryId,
        decision: MemoryReviewDecision,
    ) -> Result<Option<Memory>, ProtoError> {
        self.require_on()?;
        let decision = match decision {
            MemoryReviewDecision::Reject => Review::Reject,
            MemoryReviewDecision::Accept => Review::Accept(None),
            MemoryReviewDecision::Edit { patch } => {
                // Cleaned and checked against the suggestion as shown; the
                // store applies it only if the suggestion is still waiting.
                let suggestion = self.get_raw(id).await?;
                Review::Accept(Some(
                    Self::patch_to_change(&suggestion, &patch).map_err(proto)?,
                ))
            }
        };
        let reviewed = self
            .store
            .review_suggestion(id, decision, &Actor::User)
            .await
            .map_err(proto)?;
        let mut ids = vec![id.clone()];
        ids.extend(reviewed.target);
        self.emit(ids, MemoryChangeReason::Reviewed, None);
        match reviewed.memory {
            Some(memory) => Ok(Some(self.decorate_one(memory).await)),
            None => Ok(None),
        }
    }

    /// The person accepts an agent's active note (ADR-240).
    pub async fn accept(&self, id: &MemoryId) -> Result<Memory, ProtoError> {
        self.require_on()?;
        let (memory, changed) = self.store.accept(id).await.map_err(proto)?;
        if changed {
            self.emit(vec![memory.id.clone()], MemoryChangeReason::Updated, None);
        }
        Ok(self.decorate_one(memory).await)
    }

    /// "Keep this one" on an open conflict pair (ADR-240).
    pub async fn resolve_conflict(&self, keep: &MemoryId) -> Result<Memory, ProtoError> {
        self.require_on()?;
        let (memory, other) = self
            .store
            .resolve_conflict(keep, &Actor::User)
            .await
            .map_err(proto)?;
        self.emit(
            vec![memory.id.clone(), other],
            MemoryChangeReason::Reviewed,
            None,
        );
        Ok(self.decorate_one(memory).await)
    }

    /// What memory did in one thread.
    pub async fn thread_view(&self, thread_id: &ThreadId) -> Result<MemoryThreadView, ProtoError> {
        self.require_on()?;
        let meta = self.manager.thread_meta(thread_id).await.ok_or_else(|| {
            ProtoError::plain(ProtoErrorCode::NotFound, format!("no thread {thread_id}"))
        })?;
        let disabled = self.store.thread_disabled(thread_id).await.map_err(proto)?;
        let project = match self.thread_project(thread_id, &meta.workspace_path).await {
            Some(identity) => self.project_view(&identity.key).await,
            None => None,
        };
        let rows = self
            .store
            .thread_injections(thread_id, 200)
            .await
            .map_err(proto)?;
        let current = rows.first().map(|(row, _)| row.session_key.clone());
        let mut injections = Vec::new();
        let mut earlier = 0u32;
        for (row, title) in rows {
            if Some(&row.session_key) == current.as_ref() {
                injections.push(MemoryInjection {
                    handle: rein_memory::handles::handle(&row.memory_id),
                    memory_id: row.memory_id,
                    title,
                    revision: row.revision,
                    tier: row.tier,
                    delivery: row.delivery,
                    tokens: row.tokens,
                    reasons: row.reasons,
                    turn_id: row.turn_id,
                    at: row.at,
                });
            } else {
                earlier += 1;
            }
        }
        let filter = MemoryFilter {
            source_thread_id: Some(thread_id.clone()),
            statuses: vec![
                MemoryStatus::Active,
                MemoryStatus::Suggested,
                MemoryStatus::Archived,
            ],
            ..MemoryFilter::default()
        };
        let (created, _) = self
            .store
            .list(&Access::Everything, &filter, None, 50)
            .await
            .map_err(proto)?;
        let updated = self
            .store
            .updated_by_thread(thread_id, 50)
            .await
            .map_err(proto)?
            .into_iter()
            .filter(|memory| memory.source_thread_id.as_ref() != Some(thread_id))
            .collect();
        Ok(MemoryThreadView {
            thread_id: thread_id.clone(),
            disabled,
            project,
            injections,
            earlier_injections: earlier,
            created: self.decorate(created).await,
            updated: self.decorate(updated).await,
        })
    }

    async fn project_view(&self, key: &str) -> Option<MemoryProject> {
        let rows = self.store.projects().await.ok()?;
        rows.into_iter()
            .find(|(row, _)| row.key == key)
            .map(|(row, count)| MemoryProject {
                key: row.key,
                display_name: row.display_name,
                last_path: row.last_path,
                excluded: row.excluded,
                memory_count: count,
                identity: None,
            })
    }

    /// Turns memory off (or on) for a thread.
    pub async fn set_thread_disabled(
        &self,
        thread_id: &ThreadId,
        disabled: bool,
    ) -> Result<MemoryThreadView, ProtoError> {
        self.require_on()?;
        if self.manager.thread_meta(thread_id).await.is_none() {
            return Err(ProtoError::plain(
                ProtoErrorCode::NotFound,
                format!("no thread {thread_id}"),
            ));
        }
        self.store
            .set_thread_disabled(thread_id, disabled)
            .await
            .map_err(proto)?;
        self.emit(
            Vec::new(),
            MemoryChangeReason::Settings,
            Some(thread_id.clone()),
        );
        self.thread_view(thread_id).await
    }

    /// Settings and projects. `editable` is what the connection may do to
    /// settings, exports and bulk deletes (admin); `can_write` is what it may
    /// do to memories themselves (approve).
    pub async fn settings_view(
        &self,
        editable: bool,
        can_write: bool,
    ) -> Result<MemorySettingsView, ProtoError> {
        let rows = self.store.projects().await.map_err(proto)?;
        let (projects, hints) = super::scope::project_views(&self.store, rows)
            .await
            .map_err(proto)?;
        Ok(MemorySettingsView {
            settings: self.settings.get(),
            projects,
            hints,
            editable,
            can_write,
        })
    }

    /// Changes settings, answering with the view the caller may see.
    pub async fn set_settings(
        &self,
        update: MemorySettingsUpdate,
        editable: bool,
        can_write: bool,
    ) -> Result<MemorySettingsView, ProtoError> {
        let was_on = self.enabled();
        self.apply_settings(&update)
            .map_err(|message| ProtoError::plain(ProtoErrorCode::InvalidRequest, message))?;
        if !was_on && self.enabled() {
            // Warm what the first turns will need.
            for path in self.manager.workspace_paths().await {
                self.resolver.warm(&path);
            }
        }
        self.emit(Vec::new(), MemoryChangeReason::Settings, None);
        self.settings_view(editable, can_write).await
    }

    /// Saves a settings change and invalidates every prepared block; turning
    /// memory off also forgets what each session received.
    fn apply_settings(&self, update: &MemorySettingsUpdate) -> Result<(), String> {
        let was_on = self.enabled();
        self.settings.update(update)?;
        self.bump_epoch();
        if was_on && !self.enabled() {
            self.sessions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clear();
        }
        Ok(())
    }

    /// Turns memory off (or on) for one project, answering with the view
    /// the caller may see.
    pub async fn set_project_excluded(
        &self,
        key: &str,
        excluded: bool,
        editable: bool,
        can_write: bool,
    ) -> Result<MemorySettingsView, ProtoError> {
        // The switch covers the project and every project merged into it,
        // so turning a merged project back on really turns it on.
        let (head, aliases) = self.store.project_alias_set(key).await.map_err(proto)?;
        let mut found = false;
        for member in std::iter::once(key.to_owned())
            .chain(std::iter::once(head))
            .chain(aliases)
        {
            found |= self
                .store
                .set_project_excluded(&member, excluded)
                .await
                .map_err(proto)?;
        }
        if !found {
            return Err(ProtoError::plain(
                ProtoErrorCode::NotFound,
                "memory has not seen that project",
            ));
        }
        self.emit(Vec::new(), MemoryChangeReason::Settings, None);
        self.settings_view(editable, can_write).await
    }

    /// A project identity action (ADR-247): link, merge, split a fork, move
    /// notes, dismiss a suggestion. Answers with what it did and the view
    /// the caller may see.
    pub async fn project_action(
        &self,
        action: MemoryProjectAction,
        editable: bool,
        can_write: bool,
    ) -> Result<MemoryProjectOutcome, ProtoError> {
        self.require_on()?;
        let (outcome, changes) = super::scope::apply_project_action(&self.store, action)
            .await
            .map_err(proto)?;
        if changes {
            // Which notes a project reads changed: every prepared block.
            self.bump_epoch();
        }
        self.emit(Vec::new(), MemoryChangeReason::Settings, None);
        Ok(MemoryProjectOutcome {
            moved: outcome.moved,
            merged: outcome.merged,
            skipped: outcome.skipped,
            settings: self.settings_view(editable, can_write).await?,
        })
    }

    /// Counts and storage.
    pub async fn stats(&self) -> Result<MemoryStats, ProtoError> {
        let counts = self.store.status_counts().await.map_err(proto)?;
        let last = self
            .counters
            .last_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        Ok(MemoryStats {
            active: counts.active,
            suggested: counts.suggested,
            archived: counts.archived,
            superseded: counts.superseded,
            needs_review: counts.needs_review,
            storage_bytes: self.store.storage_bytes().await,
            injected_since_start: self.counters.injected.load(Ordering::Relaxed),
            injection_timeouts: self.counters.timeouts.load(Ordering::Relaxed),
            check_timeouts: self.counters.check_timeouts.load(Ordering::Relaxed),
            injection_failures: self.counters.failures.load(Ordering::Relaxed),
            last_error_at: last.as_ref().map(|(_, at)| *at),
            last_error: last.map(|(message, _)| message),
        })
    }

    /// Everything, for a download.
    pub async fn export(&self) -> Result<MemoryExport, ProtoError> {
        let (memories, revisions) = self.store.export().await.map_err(proto)?;
        Ok(MemoryExport {
            version: 1,
            exported_at: Utc::now(),
            memories: self.decorate(memories).await,
            revisions: revisions
                .into_iter()
                .map(|(memory_id, revision)| MemoryExportRevision {
                    memory_id,
                    revision,
                })
                .collect(),
        })
    }

    /// Deletes every memory in a scope.
    pub async fn delete_all(&self, scope: MemoryDeleteScope) -> Result<u32, ProtoError> {
        let scope = match scope {
            MemoryDeleteScope::All => DeleteScope::All,
            MemoryDeleteScope::Global => DeleteScope::Global,
            MemoryDeleteScope::Project { key } => DeleteScope::Scope(MemoryScopeKind::Project, key),
            MemoryDeleteScope::Thread { thread_id } => {
                DeleteScope::Scope(MemoryScopeKind::Thread, thread_id.into_inner())
            }
        };
        let ids = self
            .store
            .delete_where(&scope, &Actor::User)
            .await
            .map_err(proto)?;
        let count = u32::try_from(ids.len()).unwrap_or(u32::MAX);
        self.sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        self.emit(ids, MemoryChangeReason::Deleted, None);
        Ok(count)
    }

    // ----- scope resolution ------------------------------------------------

    /// The project a thread's memory uses: its root ancestor's workspace, so
    /// a subagent shares its parent's project. `None` while it is not known.
    async fn thread_project(
        &self,
        thread_id: &ThreadId,
        workspace: &str,
    ) -> Option<Arc<ProjectIdentity>> {
        let mut root_workspace = workspace.to_owned();
        let mut current = self.manager.thread_meta(thread_id).await?.parent_thread_id;
        for _ in 0..8 {
            let Some(parent) = current else { break };
            let Some(meta) = self.manager.thread_meta(&parent).await else {
                break;
            };
            root_workspace = meta.workspace_path.clone();
            current = meta.parent_thread_id;
        }
        self.workspace_project(&root_workspace).await
    }

    /// A workspace's project for one use, asked of git within
    /// [`RESOLVE_WAIT`] (a turn's own deadline cuts it shorter). A use that
    /// cannot establish it is counted and goes without memory.
    async fn workspace_project(&self, workspace: &str) -> Option<Arc<ProjectIdentity>> {
        let deadline = tokio::time::Instant::now() + RESOLVE_WAIT;
        match self.resolver.resolve(workspace, deadline).await {
            Ok(identity) => Some(identity),
            Err(why) => {
                self.note_unresolved(why, false);
                None
            }
        }
    }

    /// Counts a use that went without memory because its project could not
    /// be established: a timeout as a timeout (a pre-send check's apart from
    /// a retrieval's), anything else as a failure.
    fn note_unresolved(&self, why: Unresolved, check: bool) {
        match why {
            Unresolved::TimedOut if check => {
                self.counters.check_timeouts.fetch_add(1, Ordering::Relaxed)
            }
            Unresolved::TimedOut => self.counters.timeouts.fetch_add(1, Ordering::Relaxed),
            Unresolved::Failed(_) => self.counters.failures.fetch_add(1, Ordering::Relaxed),
        };
        self.note_error(format!("memory could not establish a project: {why}"));
    }

    /// What a harness token bound to `thread_id` may reach, or `None` when
    /// memory is off for it (Labs off, thread off, project excluded) or its
    /// project is not known (being resolved, or it could not be): then it
    /// gets nothing of any scope, so an exclusion is never skipped.
    pub async fn agent_context(
        &self,
        thread_id: &ThreadId,
    ) -> Result<Option<AgentContext>, MemoryError> {
        if !self.enabled() {
            return Ok(None);
        }
        let Some(meta) = self.manager.thread_meta(thread_id).await else {
            return Ok(None);
        };
        if self.store.thread_disabled(thread_id).await? {
            return Ok(None);
        }
        let Some(project) = self.thread_project(thread_id, &meta.workspace_path).await else {
            return Ok(None);
        };
        // Off for the project, a project merged into it or the checkout's
        // own folder key: off (ADR-247).
        if super::scope::checkout_excluded(&self.store, &project.key, Some(&project.anchor_key))
            .await?
        {
            return Ok(None);
        }
        // Own legacy working memory, plus the ancestors' (read only).
        let mut threads = vec![thread_id.as_str().to_owned()];
        let mut current = meta.parent_thread_id.clone();
        for _ in 0..8 {
            let Some(parent) = current else { break };
            threads.push(parent.as_str().to_owned());
            current = self
                .manager
                .thread_meta(&parent)
                .await
                .and_then(|meta| meta.parent_thread_id);
        }
        let mut lineage = vec![thread_id.as_str().to_owned()];
        lineage.extend(self.ancestors(thread_id).await);
        let model = meta
            .reported_model
            .clone()
            .or_else(|| Some(meta.model.clone()))
            .filter(|model| !model.is_empty() && model != "default");
        let scope = self.resolver.scope_set(&project.key, true).await?;
        Ok(Some(AgentContext {
            thread_id: thread_id.clone(),
            harness: meta.harness,
            // The project and the projects merged into it (ADR-247).
            access: Access::Scoped(ScopeSet {
                threads,
                ..scope.clone()
            }),
            write: scope,
            lineage,
            model,
            project,
        }))
    }

    /// What an outside agent may reach: personal memory plus a registered
    /// project it names.
    pub async fn outside_context(
        &self,
        client: &str,
        project_id: Option<&str>,
    ) -> Result<Option<OutsideContext>, MemoryError> {
        if !self.enabled() {
            return Ok(None);
        }
        let project_key = match project_id {
            Some(id) => {
                let key = self.registered_project_key(id).await?;
                if super::scope::checkout_excluded(&self.store, &key, None).await? {
                    return Err(MemoryError::Forbidden(
                        "memory is turned off for that project".into(),
                    ));
                }
                Some(key)
            }
            None => None,
        };
        let access = match &project_key {
            Some(key) => self.resolver.scope_set(key, true).await?,
            None => ScopeSet {
                global: true,
                ..ScopeSet::default()
            },
        };
        Ok(Some(OutsideContext {
            client: client.to_owned(),
            access: Access::Scoped(access),
            project_key,
        }))
    }

    // ----- agent operations (MCP) ------------------------------------------

    /// Takes one of the thread's agent writes for the hour; `false` when the
    /// limit is reached.
    fn take_rate(&self, thread_id: &ThreadId) -> bool {
        let mut rate = self
            .rate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        take_rate_slot(&mut rate, thread_id, Instant::now())
    }

    /// A thread's fork, side-chat and delegation ancestors, nearest first.
    async fn ancestors(&self, thread_id: &ThreadId) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut queue: VecDeque<ThreadId> = VecDeque::from([thread_id.clone()]);
        while let Some(current) = queue.pop_front() {
            if out.len() >= 32 {
                break;
            }
            let Some(meta) = self.manager.thread_meta(&current).await else {
                continue;
            };
            let parents = [
                meta.parent_thread_id.clone(),
                meta.forked_from.as_ref().map(|fork| fork.thread_id.clone()),
                meta.side_chat_of.clone(),
            ];
            for parent in parents.into_iter().flatten() {
                let id = parent.as_str().to_owned();
                if id != thread_id.as_str() && !out.contains(&id) {
                    out.push(id);
                    queue.push_back(parent);
                }
            }
        }
        out
    }

    /// The caller's lineage for a write touching `targets`: its own thread
    /// and ancestors, plus the thread behind each target's (and its pair
    /// partner's) latest revision when that thread descends from the caller.
    async fn lineage_for(&self, context: &AgentContext, targets: &[MemoryId]) -> Vec<String> {
        let mut lineage = context.lineage.clone();
        let caller = context.thread_id.as_str();
        let mut ids: Vec<MemoryId> = targets.to_vec();
        for id in targets {
            if let Ok(Some(memory)) = self.store.get(id, &Access::Everything).await
                && let Some(partner) = memory.conflicts_with
            {
                ids.push(partner);
            }
        }
        for id in ids {
            let Ok(Some(Some(actor))) = self.store.latest_actor_thread(&id).await else {
                continue;
            };
            if lineage.contains(&actor) {
                continue;
            }
            if self
                .ancestors(&ThreadId::new(&actor))
                .await
                .iter()
                .any(|ancestor| ancestor == caller)
            {
                lineage.push(actor);
            }
        }
        lineage
    }

    /// Maps a tool's `scope` word to the caller's own scope.
    fn agent_scope(
        &self,
        context: &AgentContext,
        scope: &str,
    ) -> Result<(MemoryScopeKind, String), MemoryError> {
        match scope {
            "global" => Ok((MemoryScopeKind::Global, "global".into())),
            "project" => Ok((MemoryScopeKind::Project, context.project_key().to_owned())),
            other => Err(MemoryError::Invalid(format!(
                "scope is project or global, not `{other}`"
            ))),
        }
    }

    /// A filter for a tool's optional `scope` (`all`, `project`, `global`)
    /// and `kind`.
    pub fn agent_filter(
        &self,
        context: &AgentContext,
        scope: Option<&str>,
        kind: Option<MemoryKind>,
        statuses: Vec<MemoryStatus>,
    ) -> Result<MemoryFilter, MemoryError> {
        let mut filter = MemoryFilter {
            kinds: kind.into_iter().collect(),
            statuses,
            ..MemoryFilter::default()
        };
        if let Some(scope) = scope.filter(|scope| *scope != "all") {
            // The scope kind only: the caller's access already names its
            // project and every project merged into it (ADR-247), and an
            // exact key here would drop the merged ones.
            let (kind, _) = self.agent_scope(context, scope)?;
            filter.scopes = vec![kind];
        }
        Ok(filter)
    }

    /// Search inside an access set.
    pub async fn search_in(
        &self,
        access: &Access,
        query: &str,
        filter: &MemoryFilter,
        limit: u32,
    ) -> Result<Vec<Ranked>, MemoryError> {
        // A note holding a value rein holds now never reaches a model, not
        // even as a search hit (ADR-240, secret path 8), and neither does a
        // quarantined one: the search leaves it out (B13).
        let hits = self
            .clean_hits_for_model(agent_search(&self.store, access, query, filter, limit).await?);
        let ids: Vec<MemoryId> = hits.iter().map(|hit| hit.memory.id.clone()).collect();
        let _ = self.store.touch(&ids).await;
        Ok(hits)
    }

    /// Remembers the handles `memory_search` returned to a thread, so a
    /// citation of one marks it used (ADR-240).
    pub fn note_searched(&self, thread_id: &ThreadId, handles: Vec<(String, MemoryId)>) {
        self.reader.note_searched(thread_id, handles);
    }

    /// Handles over a caller's visible set.
    pub async fn handles_in(
        &self,
        access: &Access,
    ) -> Result<HashMap<MemoryId, String>, MemoryError> {
        self.store.handles(access).await
    }

    /// What a reference names inside a caller's visible set.
    pub async fn resolve_in(
        &self,
        access: &Access,
        reference: &str,
    ) -> Result<Resolved, MemoryError> {
        self.store.resolve_ref(reference, access).await
    }

    /// Marks notes used today (`memory_get`).
    pub async fn touch_used(&self, ids: &[MemoryId]) {
        let _ = self.store.touch_used(ids).await;
    }

    /// Stored versions of a note the caller can see, newest first, for a
    /// model (`memory_get{history}`).
    ///
    /// The note itself must be readable now ([`Self::get_in`]). Each older
    /// version is checked on its own: one whose text holds a secret value
    /// rein holds now is left out, and a reason holding one is withheld, so
    /// editing a value out of a note never leaves it readable in history.
    pub async fn revisions_in(
        &self,
        access: &Access,
        id: &MemoryId,
    ) -> Result<Vec<MemoryRevision>, MemoryError> {
        let current = self
            .store
            .get(id, access)
            .await?
            .ok_or_else(|| MemoryError::NotFound(id.clone()))?;
        self.model_may_read(&current).await?;
        let live = self.store.live_secrets();
        Ok(self
            .store
            .revisions(id)
            .await?
            .into_iter()
            .filter(|revision| !self.holds_secret(&revision.snapshot))
            .map(|mut revision| {
                if rein_core::secrets::check(&revision.reason, live.as_ref()).is_some() {
                    revision.reason = rein_core::secrets::REDACTED.to_owned();
                }
                revision
            })
            .collect())
    }

    /// A list page inside an access set.
    pub async fn list_in(
        &self,
        access: &Access,
        filter: &MemoryFilter,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<(Vec<Memory>, Option<String>), MemoryError> {
        let (memories, next) = self.store.list(access, filter, cursor, limit).await?;
        let memories = self
            .without_quarantined(self.clean_for_model(memories))
            .await?;
        Ok((self.decorate(memories).await, next))
    }

    /// One memory inside an access set, for a model; outside it is "not
    /// found". A note holding a value rein holds now is refused without
    /// quoting it (ADR-240).
    pub async fn get_in(&self, access: &Access, id: &MemoryId) -> Result<Memory, MemoryError> {
        let memory = self
            .store
            .get(id, access)
            .await?
            .ok_or_else(|| MemoryError::NotFound(id.clone()))?;
        self.model_may_read(&memory).await?;
        let _ = self.store.touch(std::slice::from_ref(id)).await;
        Ok(self.decorate_one(memory).await)
    }

    /// Refuses a note no model may read now: one holding a value rein holds
    /// (ADR-240), or one whose newer version from another computer was
    /// quarantined, so its row holds a revision that is no longer current
    /// (final council B13). The one check `memory_get` and its history
    /// make; search and list leave the same notes out.
    async fn model_may_read(&self, memory: &Memory) -> Result<(), MemoryError> {
        if self.holds_secret(memory) {
            return Err(held_error());
        }
        if !self
            .store
            .quarantined_among(std::slice::from_ref(&memory.id))
            .await?
            .is_empty()
        {
            return Err(quarantined_error());
        }
        Ok(())
    }

    /// `memories` without the quarantined ones (B13).
    async fn without_quarantined(&self, memories: Vec<Memory>) -> Result<Vec<Memory>, MemoryError> {
        let ids: Vec<MemoryId> = memories.iter().map(|memory| memory.id.clone()).collect();
        let quarantined = self.store.quarantined_among(&ids).await?;
        Ok(memories
            .into_iter()
            .filter(|memory| !quarantined.contains(&memory.id))
            .collect())
    }

    /// The values rein holds now, for the tools' last masking pass
    /// (`rein_core::secrets::mask_all`).
    pub fn live_secrets(&self) -> Arc<dyn LiveSecrets> {
        self.store.live_secrets()
    }

    /// A write's answer with every note a model may not read now left out
    /// of its candidate lists (ADR-240): a near-duplicate or similar note
    /// that holds a live value is never quoted back to the agent.
    pub fn clean_write(&self, write: AgentWrite) -> AgentWrite {
        match write {
            AgentWrite::Created {
                memory,
                similar,
                superseded,
            } => AgentWrite::Created {
                memory,
                similar: self.clean_for_model(similar),
                superseded,
            },
            AgentWrite::Similar(candidates) => {
                AgentWrite::Similar(self.clean_for_model(candidates))
            }
            other => other,
        }
    }

    /// A rendered context block inside an access set, for `memory_context`.
    pub async fn context_in(
        &self,
        access: &Access,
        query: Option<&str>,
        budget: u32,
    ) -> Result<Option<String>, MemoryError> {
        let settings = self.settings.get();
        let core_budget = settings
            .core_budget_tokens
            .min(budget / 3)
            .max(budget.min(100));
        let relevant_budget = budget.saturating_sub(core_budget);
        let core = self.clean_for_model(self.store.core_candidates(access, 50).await?);
        // The same gate as a turn's relevant tier (ADR-241), without the
        // missing-file guard: an outside client names no workspace.
        let relevant = match query {
            Some(query) => self.clean_hits_for_model(
                retrieve(
                    &self.store,
                    access,
                    &QueryContext::inject(query),
                    &MemoryFilter::default(),
                    20,
                )
                .await?,
            ),
            None => Vec::new(),
        };
        Ok(assemble(
            core,
            relevant,
            &HashSet::new(),
            core_budget,
            relevant_budget,
        )
        .block)
    }

    /// Whether a note's text holds a secret now (secret path 8): a pattern,
    /// or a value rein holds. Such a note is never sent, by injection, a
    /// tool answer or the title index; the person sees a notice in the stats.
    pub(crate) fn holds_secret(&self, memory: &Memory) -> bool {
        let live = self.store.live_secrets();
        let held = rein_memory::secrets::memory_holds_secret(memory, live.as_ref());
        if held {
            self.note_error(format!(
                "memory {} was held back: it contains a secret value rein holds",
                memory.handle
            ));
        }
        held
    }

    fn clean_for_model(&self, memories: Vec<Memory>) -> Vec<Memory> {
        memories
            .into_iter()
            .filter(|memory| !self.holds_secret(memory))
            .collect()
    }

    fn clean_hits_for_model(&self, hits: Vec<Ranked>) -> Vec<Ranked> {
        hits.into_iter()
            .filter(|hit| !self.holds_secret(&hit.memory))
            .collect()
    }

    fn emit_write(&self, write: &AgentWrite, thread_id: Option<ThreadId>) {
        let (ids, reason) = match write {
            AgentWrite::Created {
                memory, superseded, ..
            } => {
                let mut ids = vec![memory.id.clone()];
                ids.extend(superseded.clone());
                (ids, MemoryChangeReason::Created)
            }
            AgentWrite::Sibling { memory, target } => (
                vec![memory.id.clone(), target.id.clone()],
                MemoryChangeReason::Created,
            ),
            AgentWrite::Proposed(memory) => (vec![memory.id.clone()], MemoryChangeReason::Created),
            AgentWrite::Updated(memory) => (vec![memory.id.clone()], MemoryChangeReason::Updated),
            AgentWrite::Archived(memory) => (vec![memory.id.clone()], MemoryChangeReason::Archived),
            AgentWrite::Duplicate(_)
            | AgentWrite::Similar(_)
            | AgentWrite::Stale { .. }
            | AgentWrite::Refused(_) => return,
        };
        self.emit(ids, reason, thread_id);
    }

    /// `memory_remember` from a harness session (ADR-240).
    ///
    /// Project notes are active, unless the calling turn touched external
    /// content (web, browser, another MCP server, an outside agent's grant)
    /// or the project wants review: then, like every global note, they are
    /// suggestions.
    pub async fn agent_remember(
        &self,
        context: &AgentContext,
        input: RememberInput,
        turn_id: Option<TurnId>,
        outside_grant: bool,
    ) -> Result<AgentWrite, MemoryError> {
        let (kind, scope_id) = self.agent_scope(context, &input.scope)?;
        let clean = rein_memory::model::clean_content(&input.title, &input.body, &input.tags)?;
        if !self.take_rate(&context.thread_id) {
            return Ok(AgentWrite::Refused(Refusal::RateLimited));
        }
        let external = outside_grant
            || self
                .reader
                .external(
                    &context.thread_id,
                    turn_id.as_ref(),
                    GatedTool::Remember,
                    EXTERNAL_WAIT,
                )
                .await;
        let review = kind == MemoryScopeKind::Global
            || external
            || (kind == MemoryScopeKind::Project
                && self.settings.get().review_agent_project_memories);
        let status = if review {
            MemoryStatus::Suggested
        } else {
            MemoryStatus::Active
        };
        let targets: Vec<MemoryId> = input.supersedes.iter().cloned().collect();
        let lineage = self.lineage_for(context, &targets).await;
        let write = self
            .store
            .agent_insert(
                NewMemory {
                    kind: Some(input.kind),
                    scope_kind: kind,
                    scope_id,
                    title: clean.title,
                    body: clean.body,
                    details: None,
                    tags: clean.tags,
                    origin: MemoryOrigin::AgentProposed,
                    proposal: review.then_some(MemoryProposal::Create),
                    status,
                    pinned: false,
                    accepted: false,
                    local_only: input.local_only,
                    external_ctx: external,
                    origin_model: context.model.clone(),
                    source_harness: Some(context.harness),
                    source_thread_id: Some(context.thread_id.clone()),
                    source_turn_id: turn_id,
                    expires_at: None,
                },
                &context.authority(lineage, external),
                "remembered by an agent",
                input.supersedes.as_ref(),
            )
            .await?;
        self.emit_write(&write, Some(context.thread_id.clone()));
        Ok(write)
    }

    /// `memory_update` from a harness session, against the revision the
    /// agent read (ADR-240).
    #[allow(clippy::too_many_arguments)]
    pub async fn agent_update(
        &self,
        context: &AgentContext,
        id: &MemoryId,
        input: UpdateInput,
        revision: u32,
        reason: &str,
        turn_id: Option<TurnId>,
        outside_grant: bool,
    ) -> Result<AgentWrite, MemoryError> {
        // Only the fields the agent changed are cleaned and carried; the
        // rest stay as stored.
        let tags = match &input.tags {
            Some(tags) => Some(rein_memory::model::clean_content("t", "", tags)?.tags),
            None => None,
        };
        let change = AgentChange {
            title: input
                .title
                .as_deref()
                .map(rein_memory::model::clean_title)
                .transpose()?,
            body: input
                .body
                .as_deref()
                .map(rein_memory::model::clean_body)
                .transpose()?,
            kind: input.kind,
            tags,
        };
        if !self.take_rate(&context.thread_id) {
            return Ok(AgentWrite::Refused(Refusal::RateLimited));
        }
        let reason = truncate_chars(reason.trim(), 280);
        // A sibling becomes the version agents get, so an update made in a
        // turn that read external content proposes instead of pairing.
        let external = outside_grant
            || self
                .reader
                .external(
                    &context.thread_id,
                    turn_id.as_ref(),
                    GatedTool::Update,
                    EXTERNAL_WAIT,
                )
                .await;
        let lineage = self.lineage_for(context, std::slice::from_ref(id)).await;
        let write = self
            .store
            .agent_update(
                id,
                change,
                revision,
                &context.authority(lineage, external),
                &reason,
            )
            .await?;
        self.emit_write(&write, Some(context.thread_id.clone()));
        Ok(write)
    }

    /// `memory_forget` from a harness session, against the revision the
    /// agent read (ADR-240).
    pub async fn agent_forget(
        &self,
        context: &AgentContext,
        id: &MemoryId,
        revision: u32,
        reason: &str,
        as_: ForgetAs,
    ) -> Result<AgentWrite, MemoryError> {
        if !self.take_rate(&context.thread_id) {
            return Ok(AgentWrite::Refused(Refusal::RateLimited));
        }
        let reason = truncate_chars(reason.trim(), 280);
        let lineage = self.lineage_for(context, std::slice::from_ref(id)).await;
        let write = self
            .store
            .agent_forget(
                id,
                revision,
                &context.authority(lineage, false),
                &reason,
                as_,
            )
            .await?;
        self.emit_write(&write, Some(context.thread_id.clone()));
        Ok(write)
    }

    /// `memory_remember` from an outside agent: always a suggestion, only in
    /// global memory or the project it named.
    pub async fn outside_remember(
        &self,
        context: &OutsideContext,
        title: &str,
        body: &str,
        kind: Option<MemoryKind>,
        tags: &[String],
    ) -> Result<AgentWrite, MemoryError> {
        let (scope_kind, scope_id) = match &context.project_key {
            Some(key) => (MemoryScopeKind::Project, key.clone()),
            None => (MemoryScopeKind::Global, "global".to_owned()),
        };
        let kind = kind.unwrap_or(match scope_kind {
            MemoryScopeKind::Project => MemoryKind::Fact,
            _ => MemoryKind::Preference,
        });
        let clean = rein_memory::model::clean_content(title, body, tags)?;
        let authority = WriteAuthority {
            actor: Actor::Outside {
                client: context.client.clone(),
            },
            read: context.access.clone(),
            write: ScopeSet {
                global: true,
                project: context.project_key.clone(),
                aliases: match &context.access {
                    Access::Scoped(set) => set.aliases.clone(),
                    Access::Everything => Vec::new(),
                },
                threads: Vec::new(),
            },
            thread_id: None,
            lineage: Vec::new(),
            external: true,
            suggest_only: true,
        };
        let write = self
            .store
            .agent_insert(
                NewMemory {
                    kind: Some(kind),
                    scope_kind,
                    scope_id,
                    title: clean.title,
                    body: clean.body,
                    details: None,
                    tags: clean.tags,
                    origin: MemoryOrigin::AgentProposed,
                    proposal: Some(MemoryProposal::Create),
                    status: MemoryStatus::Suggested,
                    pinned: false,
                    accepted: false,
                    local_only: false,
                    external_ctx: true,
                    origin_model: None,
                    source_harness: None,
                    source_thread_id: None,
                    source_turn_id: None,
                    expires_at: None,
                },
                &authority,
                "proposed by an outside agent",
                None,
            )
            .await?;
        self.emit_write(&write, None);
        Ok(write)
    }

    // ----- injection --------------------------------------------------------

    /// Whether this session key's initial bundle went, and what it
    /// received in full.
    fn already_sent(
        &self,
        thread_id: &ThreadId,
        session_key: &str,
    ) -> (bool, HashSet<(MemoryId, u32)>) {
        let sessions = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match sessions.get(thread_id) {
            Some(sent) if sent.key == session_key => (sent.bundled, sent.full.clone()),
            _ => (false, HashSet::new()),
        }
    }

    async fn prepare(
        &self,
        request: MemoryContextRequest,
        with_relevant: bool,
        delivery: MemoryDelivery,
    ) -> Result<Option<PreparedMemory>, MemoryError> {
        // Read before anything else: a change from here on invalidates the
        // block.
        let settings_epoch = self.epoch.load(Ordering::SeqCst);
        let store_generation = self.store.generation();
        let settings = self.settings.get();
        if !settings.enabled || !settings.automatic_retrieval {
            return Ok(None);
        }
        let delay = *self
            .test_delay
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(delay) = delay {
            tokio::time::sleep(delay).await;
        }
        if self.test_fail.load(Ordering::SeqCst) {
            return Err(MemoryError::Store("retrieval failed (test hook)".into()));
        }
        let Some(context) = self.agent_context(&request.thread_id).await? else {
            return Ok(None);
        };
        let (bundled, already) = self.already_sent(&request.thread_id, &request.session_key);
        let core_budget = rein_memory::budget::clamp_to_window(
            settings.core_budget_tokens,
            request.context_window,
        );
        let relevant_budget = rein_memory::budget::clamp_to_window(
            settings
                .relevant_budget_tokens
                .min(rein_memory::budget::RELEVANT_MAX_TOKENS),
            request.context_window,
        );
        // Core goes with the session's initial bundle only (DESIGN §3.6): a
        // note that did not fit then waits for the next session key, so a
        // later prompt never repacks what is left.
        // Secret path 8: a final check per note before it can reach a model.
        let core = if bundled {
            Vec::new()
        } else {
            self.clean_for_model(self.store.core_candidates(&context.access, 50).await?)
        };
        // The gated relevant tier (ADR-241). With the tier's default off
        // (DL-23), it goes with a session's first prompt only.
        let relevant_now = rein_memory::retrieve::RELEVANT_TIER_DEFAULT_ON || !bundled;
        let relevant = if with_relevant && relevant_now && !request.prompt.trim().is_empty() {
            let (root, cwd_rel) = workspace_scope(&context.project, &request.workspace_path);
            let query = QueryContext {
                cwd_rel: cwd_rel.as_deref(),
                workspace_root: Some(root.as_path()),
                already: Some(&already),
                ..QueryContext::inject(&request.prompt)
            };
            self.clean_hits_for_model(
                retrieve(
                    &self.store,
                    &context.access,
                    &query,
                    &MemoryFilter::default(),
                    20,
                )
                .await?,
            )
        } else {
            Vec::new()
        };
        let assembly = assemble(
            core,
            relevant,
            &already,
            core_budget,
            if with_relevant { relevant_budget } else { 0 },
        );
        // The bundle's memory slots (ADR-243): withdrawals, core, the title
        // index and the relevant tier.
        let live = self.store.live_secrets();
        let Some((slots, entries)) = super::inject::finish(
            &self.store,
            super::inject::FinishInput {
                request: &request,
                access: &context.access,
                assembly,
                already: &already,
                bundle: !bundled,
                live: live.as_ref(),
            },
        )
        .await?
        else {
            return Ok(None);
        };
        if self.test_off_after_prepare.swap(false, Ordering::SeqCst) {
            let _ = self.apply_settings(&MemorySettingsUpdate {
                enabled: Some(false),
                ..MemorySettingsUpdate::default()
            });
        }
        let hook = self
            .test_after_prepare
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(hook) = hook {
            hook();
        }
        Ok(Some(PreparedMemory {
            thread_id: request.thread_id,
            session_key: request.session_key,
            generation: request.generation,
            settings_epoch,
            store_generation,
            project: context.project,
            slots,
            delivery,
            entries,
            bundle: !bundled,
        }))
    }

    fn record_failure(&self, error: MemoryError) {
        self.counters.failures.fetch_add(1, Ordering::Relaxed);
        self.note_error(format!("retrieval failed: {error}"));
    }
}

/// The root the missing-file guard checks repository paths under, and the
/// thread's directory relative to it (ADR-241): the repository's top level
/// when the workspace is inside it, else the workspace itself.
fn workspace_scope(
    project: &ProjectIdentity,
    workspace: &str,
) -> (std::path::PathBuf, Option<String>) {
    let workspace = std::path::Path::new(workspace);
    let top = match &project.probe {
        Probe::Repo(repo) => repo.toplevel.as_path(),
        Probe::Folder { canonical, .. } => canonical.as_path(),
    };
    let canonical = std::fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    match canonical.strip_prefix(top) {
        Ok(rest) => {
            let rest = rest
                .components()
                .map(|part| part.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            (top.to_path_buf(), (!rest.is_empty()).then_some(rest))
        }
        Err(_) => (workspace.to_path_buf(), None),
    }
}

#[async_trait::async_trait]
impl MemoryContextSource for MemoryService {
    fn budget(&self) -> Duration {
        Duration::from_millis(self.budget_ms.load(Ordering::SeqCst))
    }

    fn warm(&self, workspace_path: &str) {
        if self.enabled() {
            self.resolver.warm(workspace_path);
        }
    }

    async fn prompt_context(&self, request: MemoryContextRequest) -> Option<PreparedMemory> {
        if self.test_off_before_prompt.swap(false, Ordering::SeqCst) {
            let _ = self.apply_settings(&MemorySettingsUpdate {
                enabled: Some(false),
                ..MemorySettingsUpdate::default()
            });
        }
        match self.prepare(request, true, MemoryDelivery::Prompt).await {
            Ok(prepared) => prepared,
            Err(error) => {
                self.record_failure(error);
                None
            }
        }
    }

    async fn reaches_thread(&self, thread_id: &ThreadId) -> bool {
        matches!(self.agent_context(thread_id).await, Ok(Some(_)))
    }

    async fn inherit_deliveries(
        &self,
        from: &ThreadId,
        to: &ThreadId,
        since: Option<DateTime<Utc>>,
        turns: &[TurnId],
        untagged_until: DateTime<Utc>,
    ) -> bool {
        // A delivery the harness took is counted before its row is written:
        // the copy waits for it, so an immediate fork never misses one.
        let deadline = tokio::time::Instant::now() + RECORDING_WAIT;
        let settled = self.recording.settled(from, deadline).await;
        // What is written is copied now (the copy skips rows the fork already
        // holds); a delivery still being recorded is copied by the retry.
        match self
            .store
            .inherit_injections(from, to, since, turns, untagged_until)
            .await
        {
            Ok(_) if settled => true,
            Ok(_) => {
                self.note_error(
                    "a fork copied its notes while one delivery was still being recorded; \
                     it copies again",
                );
                false
            }
            Err(error) => {
                self.note_error(format!("a fork could not inherit its notes: {error}"));
                false
            }
        }
    }

    async fn still_valid(&self, prepared: &PreparedMemory) -> bool {
        if !self.still_fresh(prepared) {
            return false;
        }
        // Git is asked again, within the check's own deadline, and must
        // describe the checkout the block was read for: same top level, git
        // and common dir, anchor, HEAD commit and shallowness.
        let deadline = tokio::time::Instant::now() + self.budget();
        let current = self
            .resolver
            .still_current(&prepared.project, deadline)
            .await;
        if prepared.delivery == MemoryDelivery::Prompt {
            let hook = self
                .test_during_prompt_check
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
            if let Some(hook) = hook {
                hook(self);
            }
        }
        match current {
            // Settings or memory could have changed while git ran.
            Ok(current) => current && self.still_fresh(prepared),
            Err(why) => {
                self.note_unresolved(why, true);
                false
            }
        }
    }

    fn still_fresh(&self, prepared: &PreparedMemory) -> bool {
        let settings = self.settings.get();
        settings.enabled
            && settings.automatic_retrieval
            && self.epoch.load(Ordering::SeqCst) == prepared.settings_epoch
            && self.store.generation() == prepared.store_generation
    }

    fn delivered(&self, prepared: PreparedMemory, turn_id: Option<TurnId>) {
        {
            let mut sessions = self
                .sessions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let entry = sessions
                .entry(prepared.thread_id.clone())
                .or_insert_with(|| SessionSent::new(&prepared.session_key));
            if entry.key != prepared.session_key {
                *entry = SessionSent::new(&prepared.session_key);
            }
            entry.record(&prepared);
        }
        self.counters
            .injected
            .fetch_add(prepared.entries.len() as u64, Ordering::Relaxed);
        let at = Utc::now();
        let records: Vec<InjectionRecord> = prepared
            .entries
            .iter()
            .map(|item| InjectionRecord {
                thread_id: prepared.thread_id.clone(),
                session_key: prepared.session_key.clone(),
                memory_id: item.memory_id.clone(),
                revision: item.revision,
                tier: item.tier,
                delivery: prepared.delivery,
                tokens: item.tokens,
                reasons: item.reasons.clone(),
                turn_id: turn_id.clone(),
                at,
            })
            .collect();
        let ids: Vec<MemoryId> = prepared
            .entries
            .iter()
            .map(|item| item.memory_id.clone())
            .collect();
        let store = self.store.clone();
        let events = self.events.clone();
        let thread_id = prepared.thread_id.clone();
        let recording = self.recording.start(&thread_id);
        tokio::spawn(async move {
            let written = store.record_injections(&records).await;
            drop(recording);
            if let Err(error) = written {
                tracing::warn!(%error, "memory could not record an injection");
            }
            let _ = events.send(MemoryEvent {
                ids,
                reason: MemoryChangeReason::Injected,
                thread_id: Some(thread_id),
            });
        });
    }

    fn replaces_claude_auto_memory(&self) -> bool {
        MemoryService::replaces_claude_auto_memory(self)
    }

    fn note_timeout(&self) {
        self.counters.timeouts.fetch_add(1, Ordering::Relaxed);
        self.note_error("retrieval missed its 150 ms deadline; the turn went without memory");
    }
}

/// Takes one of `thread_id`'s agent writes for the hour, or refuses it.
///
/// A thread whose writes all left the window is forgotten (ADR-123): the map
/// kept one entry for every thread that ever wrote a memory.
fn take_rate_slot(
    rate: &mut HashMap<ThreadId, VecDeque<Instant>>,
    thread_id: &ThreadId,
    now: Instant,
) -> bool {
    for hits in rate.values_mut() {
        while hits
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) >= AGENT_WRITE_WINDOW)
        {
            hits.pop_front();
        }
    }
    rate.retain(|id, hits| !hits.is_empty() || id == thread_id);
    let hits = rate.entry(thread_id.clone()).or_default();
    if hits.len() >= AGENT_WRITES_PER_HOUR {
        return false;
    }
    hits.push_back(now);
    true
}

/// The answer to a direct lookup of a note a model may not read now: says
/// why, never quotes it.
fn quarantined_error() -> MemoryError {
    MemoryError::Forbidden(
        "this note is held back: its newer version from another computer is waiting for the \
         person's review in Settings → Sync"
            .to_owned(),
    )
}

fn held_error() -> MemoryError {
    MemoryError::Forbidden(
        "this note is held back: it contains a secret value rein is holding now; the person \
         can edit it in Settings → Memory"
            .to_owned(),
    )
}

#[cfg(test)]
mod rate_tests {
    use super::*;

    #[test]
    fn a_thread_whose_writes_left_the_window_is_forgotten() {
        let mut rate = HashMap::new();
        let start = Instant::now();
        let first = ThreadId::new("th_first");
        let second = ThreadId::new("th_second");
        assert!(take_rate_slot(&mut rate, &first, start));
        assert_eq!(rate.len(), 1);
        assert!(take_rate_slot(
            &mut rate,
            &second,
            start + AGENT_WRITE_WINDOW
        ));
        assert_eq!(rate.len(), 1, "the first thread's entry is gone");
        assert!(rate.contains_key(&second));
    }

    #[test]
    fn the_hourly_limit_still_holds() {
        let mut rate = HashMap::new();
        let start = Instant::now();
        let thread = ThreadId::new("th_busy");
        for _ in 0..AGENT_WRITES_PER_HOUR {
            assert!(take_rate_slot(&mut rate, &thread, start));
        }
        assert!(!take_rate_slot(&mut rate, &thread, start));
        assert!(take_rate_slot(
            &mut rate,
            &thread,
            start + AGENT_WRITE_WINDOW
        ));
    }
}

#[cfg(test)]
mod session_tests {
    use super::*;

    fn project() -> ProjectIdentity {
        let dir = std::env::temp_dir();
        let anchor = rein_memory::project::FileId::of(&dir).expect("the temp dir exists");
        rein_memory::project::identify(
            "host",
            &dir.display().to_string(),
            Probe::Folder {
                canonical: dir.clone(),
                anchor,
            },
            None,
        )
        .expect("a folder identity")
    }

    fn prepared(bundle: bool, entries: &[(&str, u32, MemoryTier)]) -> PreparedMemory {
        PreparedMemory {
            thread_id: ThreadId::new("th_s"),
            session_key: "k1".into(),
            generation: 1,
            settings_epoch: 0,
            store_generation: 0,
            project: Arc::new(project()),
            slots: Default::default(),
            delivery: MemoryDelivery::Prompt,
            entries: entries
                .iter()
                .map(|(id, revision, tier)| super::super::inject::PreparedEntry {
                    memory_id: MemoryId::new(*id),
                    revision: *revision,
                    tier: *tier,
                    tokens: 1,
                    reasons: Vec::new(),
                })
                .collect(),
            bundle,
        }
    }

    #[test]
    fn a_title_is_not_a_delivery_and_a_withdrawal_settles_when_shown_again() {
        let mut sent = SessionSent::new("k1");
        sent.record(&prepared(
            true,
            &[
                ("mem_core", 1, MemoryTier::Core),
                ("mem_title", 3, MemoryTier::Index),
            ],
        ));
        assert!(sent.bundled);
        assert!(sent.full.contains(&(MemoryId::new("mem_core"), 1)));
        // The title can still go in full as a relevant match.
        assert!(!sent.full.contains(&(MemoryId::new("mem_title"), 3)));

        // Withdrawn, shown again, withdrawn again: each withdrawal counts.
        sent.record(&prepared(false, &[("mem_core", 0, MemoryTier::Update)]));
        assert!(sent.full.contains(&(MemoryId::new("mem_core"), 0)));
        assert!(!sent.full.contains(&(MemoryId::new("mem_core"), 1)));
        sent.record(&prepared(false, &[("mem_core", 2, MemoryTier::Relevant)]));
        assert!(!sent.full.contains(&(MemoryId::new("mem_core"), 0)));
        assert!(sent.full.contains(&(MemoryId::new("mem_core"), 2)));
        sent.record(&prepared(false, &[("mem_core", 0, MemoryTier::Update)]));
        assert!(sent.full.contains(&(MemoryId::new("mem_core"), 0)));
    }

    #[test]
    fn a_block_without_the_bundle_does_not_mark_the_session_bundled() {
        let mut sent = SessionSent::new("k1");
        sent.record(&prepared(false, &[("mem_rel", 1, MemoryTier::Relevant)]));
        assert!(!sent.bundled);
    }
}

#[cfg(test)]
mod recording_tests {
    use super::*;

    /// A fork right after a delivery waits for its row: the count is taken
    /// before the write is spawned and dropped when it ends (B7).
    #[tokio::test]
    async fn a_fork_waits_for_its_sources_delivery_rows() {
        let recording = Arc::new(Recording::default());
        let source = ThreadId::new("th_source");
        let other = ThreadId::new("th_other");
        let soon = || tokio::time::Instant::now() + Duration::from_millis(30);
        assert!(
            recording.settled(&source, soon()).await,
            "nothing in flight"
        );

        let first = recording.start(&source);
        let second = recording.start(&source);
        let busy = recording.start(&other);
        assert!(
            !recording.settled(&source, soon()).await,
            "a write still in flight is waited for, up to the deadline"
        );
        let waiting = {
            let recording = Arc::clone(&recording);
            let source = source.clone();
            tokio::spawn(async move {
                recording
                    .settled(
                        &source,
                        tokio::time::Instant::now() + Duration::from_secs(5),
                    )
                    .await
            })
        };
        tokio::task::yield_now().await;
        drop(first);
        tokio::task::yield_now().await;
        assert!(!waiting.is_finished(), "one write of the source remains");
        drop(second);
        assert!(waiting.await.unwrap(), "settled once both rows are written");
        // Another thread's write never holds the source's fork up.
        assert!(recording.settled(&source, soon()).await);
        drop(busy);
        assert!(recording.lock().is_empty());
    }
}
