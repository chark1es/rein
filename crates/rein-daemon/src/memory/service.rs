//! The daemon's memory service (ADR-082).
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
use rein_memory::retrieve::{Ranked, assemble, search};
use rein_memory::store::{Change, DeleteScope, InjectionRecord, NewMemory};
use rein_memory::{Access, Actor, MemoryError, MemoryStore, ScopeSet};
use rein_protocol::{
    HarnessKind, HostId, Memory, MemoryCategory, MemoryChangeReason, MemoryDeleteScope,
    MemoryDelivery, MemoryDraft, MemoryExport, MemoryExportRevision, MemoryFilter, MemoryId,
    MemoryInjection, MemoryOrigin, MemoryPage, MemoryPatch, MemoryProject, MemoryProposal,
    MemoryReviewDecision, MemoryRevision, MemoryScopeInput, MemoryScopeKind, MemorySettingsUpdate,
    MemorySettingsView, MemoryStats, MemoryStatus, MemoryThreadView, MemoryVerification,
    ProtoError, ProtoErrorCode, ThreadId, ThreadSection, TurnId,
};
use tokio::sync::{Notify, broadcast};
use tokio::task::JoinHandle;

use super::inject::{MemoryContextRequest, MemoryContextSource, PreparedEntry, PreparedMemory};
use super::scope::ProjectResolver;
use super::settings::MemorySettingsStore;
use crate::projects::ProjectService;
use crate::threads::ThreadManager;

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
    /// Its project key, when it has one.
    pub project_key: Option<String>,
    /// What it may read.
    pub access: Access,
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

/// What an agent write did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WriteOutcome {
    /// Saved and in use.
    Saved,
    /// Saved as a suggestion the person reviews.
    Suggested,
    /// The same memory already exists; nothing new was written.
    Duplicate,
    /// Archived (an agent's forget of its own memory).
    Archived,
}

/// One thread's live memory session key and the (memory, revision) pairs it
/// received.
type SessionSent = (String, HashSet<(MemoryId, u32)>);

#[derive(Default)]
struct Counters {
    injected: AtomicU64,
    timeouts: AtomicU64,
    failures: AtomicU64,
    last_error: Mutex<Option<(String, DateTime<Utc>)>>,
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
    counters: Counters,
    rate: Mutex<HashMap<ThreadId, VecDeque<Instant>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
    closed: AtomicBool,
    wake: Notify,
    /// Test hook: retrieval sleeps this long first. Production never sets it.
    test_delay: Mutex<Option<Duration>>,
    /// Test hook: retrieval fails. Production never sets it.
    test_fail: AtomicBool,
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

fn is_protected(memory: &Memory) -> bool {
    memory.pinned || memory.origin.is_from_person()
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
            counters: Counters::default(),
            rate: Mutex::new(HashMap::new()),
            worker: Mutex::new(None),
            closed: AtomicBool::new(false),
            wake: Notify::new(),
            test_delay: Mutex::new(None),
            test_fail: AtomicBool::new(false),
        })
    }

    /// The store, for tests.
    #[doc(hidden)]
    pub fn store(&self) -> &MemoryStore {
        &self.store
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

    /// Change events.
    pub fn subscribe(&self) -> broadcast::Receiver<MemoryEvent> {
        self.events.subscribe()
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

    /// Starts retention and warms every known workspace.
    pub fn start(self: &Arc<Self>) {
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
        self.store.close().await;
    }

    /// Removes expired working memory, past-due memories and (when the policy
    /// is on) unused agent memories. Returns how many were touched.
    pub async fn run_retention(&self) -> usize {
        let settings = self.settings.get();
        let now = Utc::now();
        let mut removed = Vec::new();
        let mut archived = Vec::new();
        let actor = Actor::System("retention");
        let cutoff = now - chrono::TimeDelta::days(i64::from(settings.working_retention_days));
        match self.store.working_memories_before(cutoff).await {
            Ok(rows) => {
                for (id, thread) in rows {
                    let settled = match self.manager.thread_summary(&ThreadId::new(&thread)).await {
                        Some(summary) => summary.lifecycle.section == Some(ThreadSection::Settled),
                        // A thread that no longer exists keeps no working memory.
                        None => true,
                    };
                    if settled && self.store.delete(&id, &actor).await.is_ok() {
                        removed.push(id);
                    }
                }
            }
            Err(error) => self.note_error(format!("retention: {error}")),
        }
        match self.store.expired(now).await {
            Ok(ids) => {
                for id in ids {
                    if self.store.delete(&id, &actor).await.is_ok() {
                        removed.push(id);
                    }
                }
            }
            Err(error) => self.note_error(format!("retention: {error}")),
        }
        if let Some(days) = settings.archive_unused_after_days {
            match self
                .store
                .unused_agent_memories(now - chrono::TimeDelta::days(i64::from(days)))
                .await
            {
                Ok(ids) => {
                    for id in ids {
                        let change = Change {
                            status: Some(MemoryStatus::Archived),
                            ..Change::default()
                        };
                        if self
                            .store
                            .update(&id, change, &actor, "unused for too long", None)
                            .await
                            .is_ok()
                        {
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
        let (memories, next_cursor) = self
            .store
            .list(
                &Access::Everything,
                &filter,
                cursor.as_deref(),
                limit.unwrap_or(50),
            )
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
        let mut hits = search(&self.store, &Access::Everything, &query, &filter, limit)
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
            MemoryScopeInput::Machine => (MemoryScopeKind::Machine, self.host.as_str().to_owned()),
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
            MemoryScopeInput::Thread { thread_id } => {
                if self.manager.thread_meta(thread_id).await.is_none() {
                    return Err(MemoryError::Invalid(format!(
                        "thread {thread_id} does not exist"
                    )));
                }
                (MemoryScopeKind::Thread, thread_id.as_str().to_owned())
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
        self.resolver
            .resolve(&project.path)
            .await
            .map(|identity| identity.key)
            .ok_or_else(|| MemoryError::Store("could not resolve that project".into()))
    }

    /// Writes a memory as the person.
    pub async fn create(&self, draft: MemoryDraft) -> Result<Memory, ProtoError> {
        self.require_on()?;
        let (kind, scope_id) = self
            .resolve_scope_input(&draft.scope)
            .await
            .map_err(proto)?;
        rein_memory::model::check_category(draft.category, kind).map_err(proto)?;
        let clean = rein_memory::model::clean_content(&draft.title, &draft.body, &draft.tags)
            .map_err(proto)?;
        let importance =
            rein_memory::model::check_importance(draft.importance.unwrap_or(3)).map_err(proto)?;
        let memory = self
            .store
            .insert(
                NewMemory {
                    category: draft.category,
                    scope_kind: kind,
                    scope_id,
                    title: clean.title,
                    body: clean.body,
                    details: None,
                    tags: clean.tags,
                    origin: MemoryOrigin::UserAuthored,
                    status: MemoryStatus::Active,
                    verification: MemoryVerification::UserStated,
                    importance,
                    priority: 0,
                    pinned: draft.pinned,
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

    async fn patch_to_change(
        &self,
        current: &Memory,
        patch: &MemoryPatch,
    ) -> Result<Change, MemoryError> {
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
        if let Some(category) = patch.category {
            rein_memory::model::check_category(category, current.scope.kind)?;
            change.category = Some(category);
        }
        if let Some(importance) = patch.importance {
            change.importance = Some(rein_memory::model::check_importance(importance)?);
        }
        if let Some(priority) = patch.priority {
            change.priority = Some(rein_memory::model::check_priority(priority)?);
        }
        if let Some(verification) = patch.verification {
            change.verification = Some(verification);
        }
        Ok(change)
    }

    /// Edits a memory as the person.
    pub async fn update(
        &self,
        id: &MemoryId,
        patch: MemoryPatch,
        expected_revision: Option<u32>,
    ) -> Result<Memory, ProtoError> {
        self.require_on()?;
        let current = self.get_raw(id).await?;
        let change = self
            .patch_to_change(&current, &patch)
            .await
            .map_err(proto)?;
        let memory = self
            .store
            .update(
                id,
                change,
                &Actor::User,
                "edited in rein",
                expected_revision,
            )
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

    /// Pins or unpins.
    pub async fn set_pinned(&self, id: &MemoryId, pinned: bool) -> Result<Memory, ProtoError> {
        self.require_on()?;
        let current = self.get_raw(id).await?;
        if current.pinned == pinned {
            return Ok(self.decorate_one(current).await);
        }
        let change = Change {
            pinned: Some(pinned),
            ..Change::default()
        };
        let reason = if pinned { "pinned" } else { "unpinned" };
        let memory = self
            .store
            .update(id, change, &Actor::User, reason, None)
            .await
            .map_err(proto)?;
        self.emit(vec![memory.id.clone()], MemoryChangeReason::Updated, None);
        Ok(self.decorate_one(memory).await)
    }

    /// Archives or restores.
    pub async fn set_archived(&self, id: &MemoryId, archived: bool) -> Result<Memory, ProtoError> {
        self.require_on()?;
        let current = self.get_raw(id).await?;
        if current.status == MemoryStatus::Suggested {
            return Err(proto(MemoryError::Conflict(
                "a suggestion is accepted or rejected, not archived".into(),
            )));
        }
        let status = if archived {
            MemoryStatus::Archived
        } else {
            MemoryStatus::Active
        };
        if current.status == status {
            return Ok(self.decorate_one(current).await);
        }
        let change = Change {
            status: Some(status),
            ..Change::default()
        };
        let memory = self
            .store
            .update(
                id,
                change,
                &Actor::User,
                if archived { "archived" } else { "restored" },
                None,
            )
            .await
            .map_err(proto)?;
        self.emit(
            vec![memory.id.clone()],
            if archived {
                MemoryChangeReason::Archived
            } else {
                MemoryChangeReason::Restored
            },
            None,
        );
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

    /// Accepts, rejects or edits a suggestion.
    pub async fn review(
        &self,
        id: &MemoryId,
        decision: MemoryReviewDecision,
    ) -> Result<Option<Memory>, ProtoError> {
        self.require_on()?;
        let mut suggestion = self.get_raw(id).await?;
        if suggestion.status != MemoryStatus::Suggested {
            return Err(proto(MemoryError::Conflict(
                "that memory is not waiting for review".into(),
            )));
        }
        let accept = match decision {
            MemoryReviewDecision::Reject => {
                // The same text is not proposed again in this scope.
                self.store
                    .discard(id, true, &Actor::User)
                    .await
                    .map_err(proto)?;
                self.emit(vec![id.clone()], MemoryChangeReason::Reviewed, None);
                return Ok(None);
            }
            MemoryReviewDecision::Accept => true,
            MemoryReviewDecision::Edit { patch } => {
                let change = self
                    .patch_to_change(&suggestion, &patch)
                    .await
                    .map_err(proto)?;
                suggestion = self
                    .store
                    .update(id, change, &Actor::User, "edited before accepting", None)
                    .await
                    .map_err(proto)?;
                true
            }
        };
        debug_assert!(accept);
        let agent = suggestion
            .source_harness
            .map(rein_memory::store::harness_label)
            .unwrap_or("an agent");
        let result = match suggestion.proposal.clone() {
            None | Some(MemoryProposal::Create) => {
                let change = Change {
                    status: Some(MemoryStatus::Active),
                    verification: Some(MemoryVerification::Verified),
                    proposal: Some(None),
                    ..Change::default()
                };
                let memory = self
                    .store
                    .update(id, change, &Actor::User, "accepted", None)
                    .await
                    .map_err(proto)?;
                Some(memory)
            }
            Some(MemoryProposal::Update { target, .. }) => {
                let change = Change {
                    title: Some(suggestion.title.clone()),
                    body: Some(suggestion.body.clone()),
                    ..Change::default()
                };
                let memory = self
                    .store
                    .update(
                        &target,
                        change,
                        &Actor::User,
                        &format!("accepted a change {agent} proposed"),
                        None,
                    )
                    .await
                    .map_err(proto)?;
                self.store
                    .discard(id, false, &Actor::User)
                    .await
                    .map_err(proto)?;
                Some(memory)
            }
            Some(MemoryProposal::Forget { target, .. }) => {
                match self.store.delete(&target, &Actor::User).await {
                    Ok(_) | Err(MemoryError::NotFound(_)) => {}
                    Err(error) => return Err(proto(error)),
                }
                self.store
                    .discard(id, false, &Actor::User)
                    .await
                    .map_err(proto)?;
                None
            }
        };
        self.emit(vec![id.clone()], MemoryChangeReason::Reviewed, None);
        match result {
            Some(memory) => Ok(Some(self.decorate_one(memory).await)),
            None => Ok(None),
        }
    }

    /// What memory did in one thread.
    pub async fn thread_view(&self, thread_id: &ThreadId) -> Result<MemoryThreadView, ProtoError> {
        self.require_on()?;
        let meta = self.manager.thread_meta(thread_id).await.ok_or_else(|| {
            ProtoError::plain(ProtoErrorCode::NotFound, format!("no thread {thread_id}"))
        })?;
        let disabled = self.store.thread_disabled(thread_id).await.map_err(proto)?;
        let project = match self
            .thread_project_key(thread_id, &meta.workspace_path)
            .await
        {
            Some(key) => self.project_view(&key).await,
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

    /// Settings and projects.
    pub async fn settings_view(&self, editable: bool) -> Result<MemorySettingsView, ProtoError> {
        let projects = self
            .store
            .projects()
            .await
            .map_err(proto)?
            .into_iter()
            .map(|(row, count)| MemoryProject {
                key: row.key,
                display_name: row.display_name,
                last_path: row.last_path,
                excluded: row.excluded,
                memory_count: count,
            })
            .collect();
        Ok(MemorySettingsView {
            settings: self.settings.get(),
            projects,
            editable,
        })
    }

    /// Changes settings.
    pub async fn set_settings(
        &self,
        update: MemorySettingsUpdate,
    ) -> Result<MemorySettingsView, ProtoError> {
        let was_on = self.enabled();
        self.settings
            .update(&update)
            .map_err(|message| ProtoError::plain(ProtoErrorCode::InvalidRequest, message))?;
        if !was_on && self.enabled() {
            // Warm what the first turns will need.
            for path in self.manager.workspace_paths().await {
                self.resolver.warm(&path);
            }
        }
        if was_on && !self.enabled() {
            self.sessions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clear();
        }
        self.emit(Vec::new(), MemoryChangeReason::Settings, None);
        self.settings_view(true).await
    }

    /// Turns memory off (or on) for one project.
    pub async fn set_project_excluded(
        &self,
        key: &str,
        excluded: bool,
    ) -> Result<MemorySettingsView, ProtoError> {
        if !self
            .store
            .set_project_excluded(key, excluded)
            .await
            .map_err(proto)?
        {
            return Err(ProtoError::plain(
                ProtoErrorCode::NotFound,
                "memory has not seen that project",
            ));
        }
        self.emit(Vec::new(), MemoryChangeReason::Settings, None);
        self.settings_view(true).await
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

    /// The project key a thread's memory uses: its root ancestor's workspace,
    /// so a subagent shares its parent's project.
    async fn thread_project_key(&self, thread_id: &ThreadId, workspace: &str) -> Option<String> {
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
        self.resolver
            .resolve(&root_workspace)
            .await
            .map(|identity| identity.key)
    }

    /// What a harness token bound to `thread_id` may reach, or `None` when
    /// memory is off for it (Labs off, thread off, project excluded).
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
        let project_key = self
            .thread_project_key(thread_id, &meta.workspace_path)
            .await;
        if let Some(key) = &project_key
            && self
                .store
                .project(key)
                .await?
                .is_some_and(|row| row.excluded)
        {
            return Ok(None);
        }
        // Own working memory, plus the ancestors' (read-only).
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
        Ok(Some(AgentContext {
            thread_id: thread_id.clone(),
            harness: meta.harness,
            access: Access::Scoped(ScopeSet {
                global: true,
                project: project_key.clone(),
                threads,
                machine: Some(self.host.as_str().to_owned()),
            }),
            project_key,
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
                if self
                    .store
                    .project(&key)
                    .await?
                    .is_some_and(|row| row.excluded)
                {
                    return Err(MemoryError::Forbidden(
                        "memory is turned off for that project".into(),
                    ));
                }
                Some(key)
            }
            None => None,
        };
        Ok(Some(OutsideContext {
            client: client.to_owned(),
            access: Access::Scoped(ScopeSet {
                global: true,
                project: project_key.clone(),
                threads: Vec::new(),
                machine: None,
            }),
            project_key,
        }))
    }

    // ----- agent operations (MCP) ------------------------------------------

    fn check_rate(&self, thread_id: &ThreadId) -> Result<(), MemoryError> {
        let mut rate = self
            .rate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = Instant::now();
        let hits = rate.entry(thread_id.clone()).or_default();
        while hits
            .front()
            .is_some_and(|at| now.duration_since(*at) >= AGENT_WRITE_WINDOW)
        {
            hits.pop_front();
        }
        if hits.len() >= AGENT_WRITES_PER_HOUR {
            return Err(MemoryError::Forbidden(format!(
                "this thread has written {AGENT_WRITES_PER_HOUR} memories in the last hour; wait before writing more"
            )));
        }
        hits.push_back(now);
        Ok(())
    }

    /// Maps a tool's `scope` word to the caller's own scope.
    fn agent_scope(
        &self,
        context: &AgentContext,
        scope: &str,
    ) -> Result<(MemoryScopeKind, String), MemoryError> {
        match scope {
            "personal" => Ok((MemoryScopeKind::Global, "global".into())),
            "project" => context
                .project_key
                .clone()
                .map(|key| (MemoryScopeKind::Project, key))
                .ok_or_else(|| MemoryError::Invalid("this thread has no project".into())),
            "thread" => Ok((
                MemoryScopeKind::Thread,
                context.thread_id.as_str().to_owned(),
            )),
            "machine" => Ok((MemoryScopeKind::Machine, self.host.as_str().to_owned())),
            other => Err(MemoryError::Invalid(format!(
                "scope is personal, project, thread or machine, not `{other}`"
            ))),
        }
    }

    /// A filter for a tool's optional `scope` and `category`.
    pub fn agent_filter(
        &self,
        context: &AgentContext,
        scope: Option<&str>,
        category: Option<MemoryCategory>,
        statuses: Vec<MemoryStatus>,
    ) -> Result<MemoryFilter, MemoryError> {
        let mut filter = MemoryFilter {
            categories: category.into_iter().collect(),
            statuses,
            ..MemoryFilter::default()
        };
        if let Some(scope) = scope {
            let (kind, id) = self.agent_scope(context, scope)?;
            filter.scopes = vec![kind];
            if kind == MemoryScopeKind::Project {
                filter.project_key = Some(id);
            }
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
        let hits = search(&self.store, access, query, filter, limit).await?;
        let ids: Vec<MemoryId> = hits.iter().map(|hit| hit.memory.id.clone()).collect();
        let _ = self.store.touch(&ids).await;
        Ok(hits)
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
        Ok((self.decorate(memories).await, next))
    }

    /// One memory inside an access set; outside it is "not found".
    pub async fn get_in(&self, access: &Access, id: &MemoryId) -> Result<Memory, MemoryError> {
        let memory = self
            .store
            .get(id, access)
            .await?
            .ok_or_else(|| MemoryError::NotFound(id.clone()))?;
        let _ = self.store.touch(std::slice::from_ref(id)).await;
        Ok(self.decorate_one(memory).await)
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
        let core = self.store.core_candidates(access, 50).await?;
        let relevant = match query {
            Some(query) => search(&self.store, access, query, &MemoryFilter::default(), 20).await?,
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

    #[allow(clippy::too_many_arguments)]
    async fn write_new(
        &self,
        kind: MemoryScopeKind,
        scope_id: String,
        category: MemoryCategory,
        title: &str,
        body: &str,
        tags: &[String],
        details: Option<serde_json::Value>,
        status: MemoryStatus,
        proposal: Option<MemoryProposal>,
        actor: &Actor,
        source: (Option<HarnessKind>, Option<ThreadId>, Option<TurnId>),
        reason: &str,
    ) -> Result<(Memory, WriteOutcome), MemoryError> {
        rein_memory::model::check_category(category, kind)?;
        let clean = rein_memory::model::clean_content(title, body, tags)?;
        if let Some(details) = &details {
            let text = details.to_string();
            if text.len() > 2048 {
                return Err(MemoryError::Invalid("details are at most 2 KiB".into()));
            }
            if let Some(kind) = rein_memory::secrets::detect(&text) {
                return Err(MemoryError::Secret(kind));
            }
        }
        let hash = rein_memory::model::content_hash(&clean.title, &clean.body);
        if self.store.is_tombstoned(&hash, kind, &scope_id).await? {
            return Err(MemoryError::Forbidden(
                "the person deleted this memory; it will not be saved again".into(),
            ));
        }
        if let Some(existing) = self.store.find_duplicate(&hash, kind, &scope_id).await? {
            return Ok((existing, WriteOutcome::Duplicate));
        }
        let outcome = if status == MemoryStatus::Suggested {
            WriteOutcome::Suggested
        } else {
            WriteOutcome::Saved
        };
        let memory = self
            .store
            .insert(
                NewMemory {
                    category,
                    scope_kind: kind,
                    scope_id,
                    title: clean.title,
                    body: clean.body,
                    details,
                    tags: clean.tags,
                    origin: MemoryOrigin::AgentProposed,
                    status,
                    verification: MemoryVerification::Unverified,
                    importance: 3,
                    priority: 0,
                    pinned: false,
                    proposal,
                    source_harness: source.0,
                    source_thread_id: source.1.clone(),
                    source_turn_id: source.2,
                    expires_at: None,
                },
                actor,
                reason,
            )
            .await?;
        self.emit(
            vec![memory.id.clone()],
            MemoryChangeReason::Created,
            source.1,
        );
        Ok((memory, outcome))
    }

    /// `memory_remember` from a harness session.
    #[allow(clippy::too_many_arguments)]
    pub async fn agent_remember(
        &self,
        context: &AgentContext,
        title: &str,
        body: &str,
        category: Option<MemoryCategory>,
        scope: &str,
        tags: &[String],
        details: Option<serde_json::Value>,
        turn_id: Option<TurnId>,
    ) -> Result<(Memory, WriteOutcome), MemoryError> {
        let (kind, scope_id) = self.agent_scope(context, scope)?;
        let category = category.unwrap_or(match kind {
            MemoryScopeKind::Global => MemoryCategory::Personal,
            MemoryScopeKind::Project => MemoryCategory::Project,
            MemoryScopeKind::Thread => MemoryCategory::Working,
            MemoryScopeKind::Machine => MemoryCategory::Experiential,
        });
        self.check_rate(&context.thread_id)?;
        // Personal memory is about the person: an agent only proposes it.
        let review = kind == MemoryScopeKind::Global
            || (kind == MemoryScopeKind::Project
                && self.settings.get().review_agent_project_memories);
        let (status, proposal) = if review {
            (MemoryStatus::Suggested, Some(MemoryProposal::Create))
        } else {
            (MemoryStatus::Active, None)
        };
        self.write_new(
            kind,
            scope_id,
            category,
            title,
            body,
            tags,
            details,
            status,
            proposal,
            &Actor::Agent {
                harness: context.harness,
                thread_id: context.thread_id.clone(),
            },
            (
                Some(context.harness),
                Some(context.thread_id.clone()),
                turn_id,
            ),
            "remembered by an agent",
        )
        .await
    }

    /// `memory_update` from a harness session. A memory the person wrote or
    /// pinned becomes a review item instead.
    pub async fn agent_update(
        &self,
        context: &AgentContext,
        id: &MemoryId,
        title: Option<&str>,
        body: Option<&str>,
        reason: &str,
    ) -> Result<(Memory, WriteOutcome), MemoryError> {
        let current = self
            .store
            .get(id, &context.access)
            .await?
            .ok_or_else(|| MemoryError::NotFound(id.clone()))?;
        if title.is_none() && body.is_none() {
            return Err(MemoryError::Invalid("give a new title or body".into()));
        }
        if current.status == MemoryStatus::Suggested {
            return Err(MemoryError::Conflict(
                "that memory is waiting for the person's review".into(),
            ));
        }
        self.check_rate(&context.thread_id)?;
        let actor = Actor::Agent {
            harness: context.harness,
            thread_id: context.thread_id.clone(),
        };
        let reason = truncate_chars(reason.trim(), 280);
        if is_protected(&current) {
            return self
                .write_new(
                    current.scope.kind,
                    current.scope.id.clone(),
                    current.category,
                    title.unwrap_or(&current.title),
                    body.unwrap_or(&current.body),
                    &current.tags,
                    None,
                    MemoryStatus::Suggested,
                    Some(MemoryProposal::Update {
                        target: current.id.clone(),
                        reason: reason.clone(),
                    }),
                    &actor,
                    (Some(context.harness), Some(context.thread_id.clone()), None),
                    &reason,
                )
                .await
                .map(|(memory, outcome)| {
                    (
                        memory,
                        if outcome == WriteOutcome::Duplicate {
                            WriteOutcome::Duplicate
                        } else {
                            WriteOutcome::Suggested
                        },
                    )
                });
        }
        let clean = rein_memory::model::clean_content(
            title.unwrap_or(&current.title),
            body.unwrap_or(&current.body),
            &current.tags,
        )?;
        let hash = rein_memory::model::content_hash(&clean.title, &clean.body);
        if self
            .store
            .is_tombstoned(&hash, current.scope.kind, &current.scope.id)
            .await?
        {
            return Err(MemoryError::Forbidden(
                "the person deleted a memory with that text; it will not be saved again".into(),
            ));
        }
        let memory = self
            .store
            .update(
                id,
                Change {
                    title: Some(clean.title),
                    body: Some(clean.body),
                    ..Change::default()
                },
                &actor,
                &reason,
                None,
            )
            .await?;
        self.emit(
            vec![memory.id.clone()],
            MemoryChangeReason::Updated,
            Some(context.thread_id.clone()),
        );
        Ok((memory, WriteOutcome::Saved))
    }

    /// `memory_forget` from a harness session. An agent may archive only what
    /// its own thread wrote; anything else becomes a review item.
    pub async fn agent_forget(
        &self,
        context: &AgentContext,
        id: &MemoryId,
        reason: &str,
    ) -> Result<(Memory, WriteOutcome), MemoryError> {
        let current = self
            .store
            .get(id, &context.access)
            .await?
            .ok_or_else(|| MemoryError::NotFound(id.clone()))?;
        self.check_rate(&context.thread_id)?;
        let actor = Actor::Agent {
            harness: context.harness,
            thread_id: context.thread_id.clone(),
        };
        let reason = truncate_chars(reason.trim(), 280);
        let own = current.source_thread_id.as_ref() == Some(&context.thread_id);
        if own && !is_protected(&current) && current.status != MemoryStatus::Suggested {
            let memory = self
                .store
                .update(
                    id,
                    Change {
                        status: Some(MemoryStatus::Archived),
                        ..Change::default()
                    },
                    &actor,
                    &reason,
                    None,
                )
                .await?;
            self.emit(
                vec![memory.id.clone()],
                MemoryChangeReason::Archived,
                Some(context.thread_id.clone()),
            );
            return Ok((memory, WriteOutcome::Archived));
        }
        let title = truncate_chars(&format!("Forget: {}", current.title), 120);
        self.write_new(
            current.scope.kind,
            current.scope.id.clone(),
            current.category,
            &title,
            &reason,
            &[],
            None,
            MemoryStatus::Suggested,
            Some(MemoryProposal::Forget {
                target: current.id.clone(),
                reason: reason.clone(),
            }),
            &actor,
            (Some(context.harness), Some(context.thread_id.clone()), None),
            &reason,
        )
        .await
        .map(|(memory, _)| (memory, WriteOutcome::Suggested))
    }

    /// `memory_feedback` from a harness session.
    pub async fn agent_feedback(
        &self,
        context: &AgentContext,
        id: &MemoryId,
        verdict: &str,
        note: Option<&str>,
    ) -> Result<Memory, MemoryError> {
        let current = self
            .store
            .get(id, &context.access)
            .await?
            .ok_or_else(|| MemoryError::NotFound(id.clone()))?;
        self.check_rate(&context.thread_id)?;
        let actor = Actor::Agent {
            harness: context.harness,
            thread_id: context.thread_id.clone(),
        };
        let note = note
            .map(|note| truncate_chars(note.trim(), 280))
            .unwrap_or_default();
        let change = match verdict {
            "useful" => Change {
                add_useful: 1,
                ..Change::default()
            },
            "not_useful" => Change {
                add_not_useful: 1,
                ..Change::default()
            },
            "incorrect" | "outdated" => Change {
                add_not_useful: 1,
                // The person's own memory is only counted; the agent cannot
                // demote it.
                verification: (!is_protected(&current)).then_some(MemoryVerification::Disputed),
                ..Change::default()
            },
            other => {
                return Err(MemoryError::Invalid(format!(
                    "verdict is useful, not_useful, incorrect or outdated, not `{other}`"
                )));
            }
        };
        let memory = self
            .store
            .update(
                id,
                change,
                &actor,
                &format!("feedback: {verdict}. {note}"),
                None,
            )
            .await?;
        self.emit(
            vec![memory.id.clone()],
            MemoryChangeReason::Updated,
            Some(context.thread_id.clone()),
        );
        Ok(memory)
    }

    /// `memory_remember` from an outside agent: always a suggestion.
    pub async fn outside_remember(
        &self,
        context: &OutsideContext,
        title: &str,
        body: &str,
        category: Option<MemoryCategory>,
        tags: &[String],
    ) -> Result<(Memory, WriteOutcome), MemoryError> {
        let (kind, scope_id) = match &context.project_key {
            Some(key) => (MemoryScopeKind::Project, key.clone()),
            None => (MemoryScopeKind::Global, "global".to_owned()),
        };
        let category = category.unwrap_or(match kind {
            MemoryScopeKind::Project => MemoryCategory::Project,
            _ => MemoryCategory::Personal,
        });
        self.write_new(
            kind,
            scope_id,
            category,
            title,
            body,
            tags,
            None,
            MemoryStatus::Suggested,
            Some(MemoryProposal::Create),
            &Actor::Outside {
                client: context.client.clone(),
            },
            (None, None, None),
            "proposed by an outside agent",
        )
        .await
        .map(|(memory, outcome)| {
            let outcome = if outcome == WriteOutcome::Duplicate {
                outcome
            } else {
                WriteOutcome::Suggested
            };
            (memory, outcome)
        })
    }

    // ----- injection --------------------------------------------------------

    fn already_sent(&self, thread_id: &ThreadId, session_key: &str) -> HashSet<(MemoryId, u32)> {
        let sessions = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match sessions.get(thread_id) {
            Some((key, sent)) if key == session_key => sent.clone(),
            _ => HashSet::new(),
        }
    }

    async fn prepare(
        &self,
        request: MemoryContextRequest,
        with_relevant: bool,
        delivery: MemoryDelivery,
    ) -> Result<Option<PreparedMemory>, MemoryError> {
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
        let already = self.already_sent(&request.thread_id, &request.session_key);
        let core_budget = rein_memory::budget::clamp_to_window(
            settings.core_budget_tokens,
            request.context_window,
        );
        let relevant_budget = rein_memory::budget::clamp_to_window(
            settings.relevant_budget_tokens,
            request.context_window,
        );
        let core = self.store.core_candidates(&context.access, 50).await?;
        let relevant = if with_relevant && !request.prompt.trim().is_empty() {
            search(
                &self.store,
                &context.access,
                &request.prompt,
                &MemoryFilter::default(),
                20,
            )
            .await?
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
        let Some(block) = assembly.block else {
            return Ok(None);
        };
        Ok(Some(PreparedMemory {
            thread_id: request.thread_id,
            session_key: request.session_key,
            generation: request.generation,
            block,
            delivery,
            entries: assembly
                .chosen
                .into_iter()
                .map(|item| PreparedEntry {
                    memory_id: item.memory.id,
                    revision: item.memory.revision,
                    tier: item.tier,
                    tokens: item.tokens,
                    reasons: item.reasons,
                })
                .collect(),
        }))
    }

    fn record_failure(&self, error: MemoryError) {
        self.counters.failures.fetch_add(1, Ordering::Relaxed);
        self.note_error(format!("retrieval failed: {error}"));
    }
}

#[async_trait::async_trait]
impl MemoryContextSource for MemoryService {
    fn warm(&self, workspace_path: &str) {
        if self.enabled() {
            self.resolver.warm(workspace_path);
        }
    }

    async fn session_context(&self, request: MemoryContextRequest) -> Option<PreparedMemory> {
        match self.prepare(request, false, MemoryDelivery::Session).await {
            Ok(prepared) => prepared,
            Err(error) => {
                self.record_failure(error);
                None
            }
        }
    }

    async fn prompt_context(&self, request: MemoryContextRequest) -> Option<PreparedMemory> {
        match self.prepare(request, true, MemoryDelivery::Prompt).await {
            Ok(prepared) => prepared,
            Err(error) => {
                self.record_failure(error);
                None
            }
        }
    }

    fn delivered(&self, prepared: PreparedMemory, turn_id: Option<TurnId>) {
        {
            let mut sessions = self
                .sessions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let entry = sessions
                .entry(prepared.thread_id.clone())
                .or_insert_with(|| (prepared.session_key.clone(), HashSet::new()));
            if entry.0 != prepared.session_key {
                *entry = (prepared.session_key.clone(), HashSet::new());
            }
            for item in &prepared.entries {
                entry.1.insert((item.memory_id.clone(), item.revision));
            }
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
        tokio::spawn(async move {
            if let Err(error) = store.record_injections(&records).await {
                tracing::warn!(%error, "memory could not record an injection");
            }
            let _ = events.send(MemoryEvent {
                ids,
                reason: MemoryChangeReason::Injected,
                thread_id: Some(thread_id),
            });
        });
    }

    fn note_timeout(&self) {
        self.counters.timeouts.fetch_add(1, Ordering::Relaxed);
        self.note_error("retrieval missed its 150 ms deadline; the turn went without memory");
    }
}
