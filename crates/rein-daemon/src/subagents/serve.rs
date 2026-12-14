//! The child's computer: running a subagent another computer asked for
//! (ADR-157).
//!
//! A peer daemon of the same account opens `/secure-mcp` with the subagent
//! handshake (see [`super::wire`]). Its identity is the machine its Noise key
//! is registered as, never anything it says. Everything that decides what the
//! child may do is decided here: the harness must be installed here, the
//! nesting depth and the budgets are this daemon's, the folder is one of this
//! computer's projects or a new folder, and the mode is capped. The child is an
//! ordinary thread on this computer, so its approvals ask on its own thread as
//! well as on the parent's card.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use rein_protocol::{
    AgentState, Event, NativeSubagent, RuntimeMode, SubagentCredential, SubagentId,
    SubagentIsolation, SubagentProgress, SubagentState, SubagentView, ThreadId,
};
use rein_transport::AppFrame;
use rein_transport::server::SessionSender;
use serde_json::Value;
use tokio::sync::{Mutex, broadcast, mpsc};

use super::wire::{
    self, Incoming, RemoteFollowUp, RemoteNested, RemoteRespond, RemoteSpawn, RemoteState,
    RemoteStopNested, RemoteWatch, RemoteWatched, RemoteWorkspace, SubagentRef, WireError,
};
use super::{
    Inner, Record, RemoteOrigin, SubagentError, SubagentEvent, SubagentManager, depth_allowed,
    reject_bare_acp, resolve_budget, short_id, validate_budget, worktree,
};
use crate::threads::NewThread;

/// How many requests one peer session runs at once.
const SESSION_CONCURRENCY: usize = 8;

/// Serves peer daemons' subagent sessions on this computer.
#[derive(Clone)]
pub struct PeerSubagents {
    manager: SubagentManager,
}

impl PeerSubagents {
    /// Serves sessions with this daemon's supervisor.
    pub fn new(manager: SubagentManager) -> Self {
        Self { manager }
    }

    /// Serves one session from `origin` until it closes. `still_peer` is
    /// asked before every request, so a computer removed from the account
    /// stops being answered at once.
    pub async fn serve(
        &self,
        origin: RemoteOrigin,
        still_peer: Arc<dyn Fn() -> bool + Send + Sync>,
        sender: SessionSender,
        mut frames: mpsc::Receiver<AppFrame>,
    ) {
        tracing::info!(peer = %origin.machine, "opened a subagent session");
        let ready = serde_json::json!({ "ready": wire::HANDSHAKE }).to_string();
        if sender.send(AppFrame::text(ready)).is_err() {
            return;
        }
        let manager = self.manager.clone();
        let watched: Arc<Mutex<Watched>> = Arc::default();
        let mut views = manager.subscribe();
        let mut threads = manager.inner.threads.subscribe();
        let permits = Arc::new(tokio::sync::Semaphore::new(SESSION_CONCURRENCY));
        let mut calls = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                frame = frames.recv() => {
                    let Some(frame) = frame else { break };
                    let Some(Incoming::Request { id, method, params }) =
                        frame.as_text().and_then(wire::parse)
                    else {
                        continue;
                    };
                    if !still_peer() {
                        tracing::warn!(peer = %origin.machine, "closing a subagent session: the computer left the account");
                        sender.close();
                        break;
                    }
                    let (manager, origin, sender, watched, permits) = (
                        manager.clone(),
                        origin.clone(),
                        sender.clone(),
                        Arc::clone(&watched),
                        Arc::clone(&permits),
                    );
                    calls.spawn(async move {
                        let _permit = permits
                            .acquire_owned()
                            .await
                            .expect("the session semaphore is never closed");
                        let outcome = answer(&manager, &origin, &watched, &method, params)
                            .await
                            .map_err(|error| WireError::from(&error));
                        // A new child's hands follow its answer, in order: one
                        // raised before this session followed it is not lost.
                        let started = match (&outcome, method.as_str()) {
                            (Ok(value), "spawn" | "follow_up") => serde_json::from_value::<RemoteState>(value.clone())
                                .ok()
                                .and_then(|state| {
                                    state.view.child_thread_id.map(|child| (state.view.subagent_id, child))
                                }),
                            _ => None,
                        };
                        let _ = sender.send(AppFrame::text(wire::response(id, outcome)));
                        if let Some((subagent, child)) = started {
                            // So is any change made before this session
                            // followed it (a child that finished at once).
                            if let Some(view) = manager.get(&subagent).await {
                                push_view(&manager, &origin, &watched, &sender, view).await;
                            }
                            push_approvals(&manager, &subagent, &child, &sender).await;
                        }
                    });
                }
                event = views.recv() => match event {
                    Ok(SubagentEvent::Updated(view)) => {
                        // A subagent the followed child started itself is
                        // pushed as part of that child (nested in it).
                        let holder = watched.lock().await.by_child.get(&view.parent_thread_id).cloned();
                        push_view(&manager, &origin, &watched, &sender, view).await;
                        if let Some(holder) = holder
                            && let Some(view) = manager.get(&holder).await
                        {
                            push_view(&manager, &origin, &watched, &sender, view).await;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        resend_all(&manager, &origin, &watched, &sender).await;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                },
                event = threads.recv() => match event {
                    Ok(wire_event) => {
                        if let Event::NativeSubagentUpdated { thread_id, subagent, .. } = &wire_event.event {
                            let holder = {
                                let mut watched = watched.lock().await;
                                let holder = watched.by_child.get(thread_id).cloned();
                                if holder.is_some() {
                                    watched.note_native(thread_id, subagent);
                                }
                                holder
                            };
                            if let Some(holder) = holder
                                && let Some(view) = manager.get(&holder).await
                            {
                                push_view(&manager, &origin, &watched, &sender, view).await;
                            }
                            continue;
                        }
                        let thread = match &wire_event.event {
                            Event::ApprovalRequested { thread_id, .. }
                            | Event::ApprovalResolved { thread_id, .. } => thread_id.clone(),
                            _ => continue,
                        };
                        let id = watched.lock().await.by_child.get(&thread).cloned();
                        if let Some(id) = id {
                            push_approvals(&manager, &id, &thread, &sender).await;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        resend_all(&manager, &origin, &watched, &sender).await;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                },
                Some(_) = calls.join_next(), if !calls.is_empty() => {}
            }
        }
        calls.shutdown().await;
        tracing::info!(peer = %origin.machine, "closed a subagent session");
    }
}

/// What one session follows, and what it last sent.
#[derive(Default)]
struct Watched {
    ids: HashSet<String>,
    by_child: HashMap<ThreadId, SubagentId>,
    /// The last view and nested subagents pushed per subagent, without
    /// clocks, so a tick that changed only elapsed times sends nothing.
    sent: HashMap<String, (SubagentView, RemoteNested)>,
    /// Each followed child's own harness subagents, read from its journal
    /// once and then kept current from the thread's events.
    natives: HashMap<ThreadId, Vec<NativeSubagent>>,
}

impl Watched {
    fn follow(&mut self, view: &SubagentView) {
        self.ids.insert(view.subagent_id.as_str().to_owned());
        if let Some(child) = &view.child_thread_id {
            self.by_child
                .insert(child.clone(), view.subagent_id.clone());
        }
    }

    /// Folds one harness subagent's new record into a child's list, once
    /// that list was read.
    fn note_native(&mut self, child: &ThreadId, subagent: &NativeSubagent) {
        let Some(list) = self.natives.get_mut(child) else {
            return;
        };
        match list
            .iter_mut()
            .find(|known| known.task_id == subagent.task_id)
        {
            Some(known) => *known = subagent.clone(),
            None => list.push(subagent.clone()),
        }
    }
}

fn without_clock(view: &SubagentView) -> SubagentView {
    let mut view = view.clone();
    view.progress.elapsed_ms = 0;
    view
}

fn nested_without_clock(nested: &RemoteNested) -> RemoteNested {
    RemoteNested {
        native_subagents: nested.native_subagents.clone(),
        subagents: nested.subagents.iter().map(without_clock).collect(),
    }
}

/// A followed child's own subagents, with its harness's list from the
/// session's cache.
async fn nested_of(
    manager: &SubagentManager,
    watched: &Arc<Mutex<Watched>>,
    view: &SubagentView,
) -> RemoteNested {
    let Some(child) = &view.child_thread_id else {
        return RemoteNested::default();
    };
    let cached = watched.lock().await.natives.get(child).cloned();
    let native_subagents = match cached {
        Some(natives) => natives,
        None => {
            let natives = manager
                .inner
                .threads
                .native_subagents(child)
                .await
                .unwrap_or_default();
            watched
                .lock()
                .await
                .natives
                .entry(child.clone())
                .or_insert(natives)
                .clone()
        }
    };
    RemoteNested {
        native_subagents,
        subagents: manager.list(Some(child), true).await,
    }
}

async fn push_view(
    manager: &SubagentManager,
    origin: &RemoteOrigin,
    watched: &Arc<Mutex<Watched>>,
    sender: &SessionSender,
    view: SubagentView,
) {
    if !watched.lock().await.ids.contains(view.subagent_id.as_str()) {
        return;
    }
    let nested = nested_of(manager, watched, &view).await;
    {
        let mut watched = watched.lock().await;
        let bare = (without_clock(&view), nested_without_clock(&nested));
        if watched.sent.get(view.subagent_id.as_str()) == Some(&bare) {
            return;
        }
        watched.follow(&view);
        watched
            .sent
            .insert(view.subagent_id.as_str().to_owned(), bare);
    }
    if !manager.inner.owned_by(&view.subagent_id, origin).await {
        return;
    }
    let params = serde_json::json!({ "view": view, "nested": nested });
    let _ = sender.send(AppFrame::text(wire::notification("updated", params)));
}

async fn push_approvals(
    manager: &SubagentManager,
    id: &SubagentId,
    child: &ThreadId,
    sender: &SessionSender,
) {
    let approvals = manager
        .inner
        .threads
        .pending_approval_cues(child)
        .await
        .unwrap_or_default();
    let params = serde_json::to_value(wire::RemoteApprovals {
        subagent_id: id.clone(),
        approvals,
    })
    .unwrap_or(Value::Null);
    let _ = sender.send(AppFrame::text(wire::notification("approvals", params)));
}

/// After a lagged event stream, every followed subagent is sent again.
async fn resend_all(
    manager: &SubagentManager,
    origin: &RemoteOrigin,
    watched: &Arc<Mutex<Watched>>,
    sender: &SessionSender,
) {
    let ids: Vec<String> = {
        let mut watched = watched.lock().await;
        watched.sent.clear();
        watched.ids.iter().cloned().collect()
    };
    for id in ids {
        let id = SubagentId::new(id);
        if let Some(view) = manager.get(&id).await {
            let child = view.child_thread_id.clone();
            push_view(manager, origin, watched, sender, view).await;
            if let Some(child) = child {
                push_approvals(manager, &id, &child, sender).await;
            }
        }
    }
}

async fn answer(
    manager: &SubagentManager,
    origin: &RemoteOrigin,
    watched: &Arc<Mutex<Watched>>,
    method: &str,
    params: Value,
) -> Result<Value, SubagentError> {
    let state = match method {
        "spawn" => {
            let spawn: RemoteSpawn = decode(params)?;
            let state = manager.inner.spawn_for_peer(origin, spawn).await?;
            watched.lock().await.follow(&state.view);
            to_value(&state)?
        }
        "get" => {
            let SubagentRef { subagent_id } = decode(params)?;
            to_value(&manager.inner.state_for_peer(origin, &subagent_id).await?)?
        }
        "cancel" => {
            let SubagentRef { subagent_id } = decode(params)?;
            manager.inner.ensure_owned(origin, &subagent_id).await?;
            manager.cancel(&subagent_id).await?;
            to_value(&manager.inner.state_for_peer(origin, &subagent_id).await?)?
        }
        "respond" => {
            let respond: RemoteRespond = decode(params)?;
            manager.inner.respond_for_peer(origin, respond).await?;
            Value::Null
        }
        "follow_up" => {
            let RemoteFollowUp {
                subagent_id,
                message,
            } = decode(params)?;
            manager.inner.ensure_owned(origin, &subagent_id).await?;
            let message = super::followup::follow_up_text(&message)?;
            let view = manager
                .inner
                .follow_up_here(&subagent_id, message, None)
                .await?;
            watched.lock().await.follow(&view);
            to_value(&manager.inner.state_for_peer(origin, &subagent_id).await?)?
        }
        "stop_nested" => {
            let RemoteStopNested {
                subagent_id,
                nested_id,
            } = decode(params)?;
            manager.inner.ensure_owned(origin, &subagent_id).await?;
            let child = manager
                .get(&subagent_id)
                .await
                .and_then(|view| view.child_thread_id)
                .ok_or_else(|| SubagentError::NotFound("the subagent has no thread yet".into()))?;
            manager.stop_nested_in(&child, &nested_id).await?;
            Value::Null
        }
        "capabilities" => to_value(&manager.inner.local_capabilities().await)?,
        "watch" => {
            let RemoteWatch { subagent_ids } = decode(params)?;
            let mut answer = RemoteWatched::default();
            for id in subagent_ids {
                match manager.inner.state_for_peer(origin, &id).await {
                    Ok(state) => {
                        watched.lock().await.follow(&state.view);
                        answer.subagents.push(state);
                    }
                    Err(SubagentError::NotFound(_)) => answer.missing.push(id),
                    Err(error) => return Err(error),
                }
            }
            to_value(&answer)?
        }
        other => {
            return Err(SubagentError::Unsupported(format!(
                "this computer does not know the subagent request \"{other}\"; update rein here"
            )));
        }
    };
    Ok(state)
}

fn decode<T: serde::de::DeserializeOwned>(params: Value) -> Result<T, SubagentError> {
    serde_json::from_value(params)
        .map_err(|error| SubagentError::Invalid(format!("a malformed subagent request: {error}")))
}

fn to_value<T: serde::Serialize>(value: &T) -> Result<Value, SubagentError> {
    serde_json::to_value(value).map_err(|error| SubagentError::Internal(error.to_string()))
}

/// The mode a child started for another computer runs in: its parent's, as
/// every child's (the request comes from one of the account's own daemons,
/// by its key), held to this computer's own limit when its owner set one.
pub(super) fn peer_mode(requested: RuntimeMode, ceiling: Option<RuntimeMode>) -> RuntimeMode {
    match ceiling {
        Some(ceiling) => requested.clamped_to(ceiling),
        None => requested,
    }
}

/// Where a peer's child runs on this computer.
#[derive(Debug, PartialEq, Eq)]
enum Folder {
    /// A registered project's folder.
    Project(PathBuf),
    /// A new folder under the chats folder, made when the thread starts.
    Chat,
}

impl Inner {
    /// Whether the record `id` is a child `origin` asked for.
    pub(super) async fn owned_by(&self, id: &SubagentId, origin: &RemoteOrigin) -> bool {
        let records = self.records.lock().await;
        records
            .get(id.as_str())
            .and_then(|record| record.origin.as_ref())
            .is_some_and(|owner| owner.machine == origin.machine)
    }

    /// Refuses a subagent `origin` did not ask for, as if it did not exist:
    /// a computer never learns of another computer's children.
    pub(super) async fn ensure_owned(
        &self,
        origin: &RemoteOrigin,
        id: &SubagentId,
    ) -> Result<(), SubagentError> {
        if self.owned_by(id, origin).await {
            Ok(())
        } else {
            Err(SubagentError::NotFound(format!(
                "subagent {id} does not exist here"
            )))
        }
    }

    /// The child's view and its waiting hands, for the computer that asked.
    pub(super) async fn state_for_peer(
        &self,
        origin: &RemoteOrigin,
        id: &SubagentId,
    ) -> Result<RemoteState, SubagentError> {
        self.ensure_owned(origin, id).await?;
        let view = {
            let records = self.records.lock().await;
            let record = records
                .get(id.as_str())
                .ok_or_else(|| SubagentError::NotFound(format!("subagent {id} does not exist")))?;
            let mut view = record.view.clone();
            view.progress.elapsed_ms = record.elapsed(Instant::now()).as_millis() as u64;
            view
        };
        let (approvals, nested) = match &view.child_thread_id {
            Some(child) => (
                self.threads
                    .pending_approval_cues(child)
                    .await
                    .unwrap_or_default(),
                Some(self.nested_for(child).await),
            ),
            None => (Vec::new(), None),
        };
        Ok(RemoteState {
            view,
            approvals,
            nested,
        })
    }

    /// The subagents the child thread `child` runs itself, read afresh.
    async fn nested_for(&self, child: &ThreadId) -> RemoteNested {
        let native_subagents = self
            .threads
            .native_subagents(child)
            .await
            .unwrap_or_default();
        let now = Instant::now();
        let mut subagents: Vec<SubagentView> = {
            let records = self.records.lock().await;
            records
                .values()
                .filter(|record| &record.view.parent_thread_id == child)
                .map(|record| {
                    let mut view = record.view.clone();
                    view.progress.elapsed_ms = record.elapsed(now).as_millis() as u64;
                    view
                })
                .collect()
        };
        subagents.sort_by_key(|view| std::cmp::Reverse(view.created_at));
        RemoteNested {
            native_subagents,
            subagents,
        }
    }

    /// Answers one of the child's hands for the computer that asked.
    pub(super) async fn respond_for_peer(
        &self,
        origin: &RemoteOrigin,
        respond: RemoteRespond,
    ) -> Result<(), SubagentError> {
        self.ensure_owned(origin, &respond.subagent_id).await?;
        let child = {
            let records = self.records.lock().await;
            records
                .get(respond.subagent_id.as_str())
                .and_then(|record| record.view.child_thread_id.clone())
        }
        .ok_or_else(|| SubagentError::NotFound("the subagent has no thread yet".into()))?;
        self.threads
            .respond_approval(
                &child,
                &respond.approval_id,
                respond.decision,
                respond.option_id,
                None,
            )
            .await
            .map_err(SubagentError::from)
    }

    /// Starts a child for another computer's thread.
    pub(super) async fn spawn_for_peer(
        self: &Arc<Self>,
        origin: &RemoteOrigin,
        spawn: RemoteSpawn,
    ) -> Result<RemoteState, SubagentError> {
        // The same request again (a reply lost on a dropped link) answers
        // with the child it already started.
        let existing = {
            let records = self.records.lock().await;
            records
                .get(spawn.subagent_id.as_str())
                .map(|record| record.origin.as_ref().map(|owner| owner.machine.clone()))
        };
        match existing {
            Some(Some(owner)) if owner == origin.machine => {
                return self.state_for_peer(origin, &spawn.subagent_id).await;
            }
            Some(_) => {
                return Err(SubagentError::Conflict(format!(
                    "subagent {} already exists here",
                    spawn.subagent_id
                )));
            }
            None => {}
        }
        let task = spawn.task.trim().to_owned();
        if task.is_empty() || spawn.prompt.trim().is_empty() {
            return Err(SubagentError::Invalid(
                "a subagent needs a non-empty task".into(),
            ));
        }
        validate_budget(&spawn.budget)?;
        let depth = spawn.parent_depth.saturating_add(1);
        if !depth_allowed(depth, self.options.max_depth) {
            return Err(SubagentError::Conflict(format!(
                "nested subagents are limited to depth {} on this computer; this child would be depth {depth}",
                self.options.max_depth
            )));
        }
        let harness = spawn.harness;
        reject_bare_acp(harness)?;
        if self.catalog.get(harness).is_none() {
            let available: Vec<&str> = self
                .catalog
                .available()
                .iter()
                .map(|kind| kind.slug())
                .collect();
            return Err(SubagentError::Unsupported(format!(
                "{} is not installed on this computer; installed: {}",
                harness.slug(),
                if available.is_empty() {
                    "none".to_owned()
                } else {
                    available.join(", ")
                }
            )));
        }
        // The parent chose the target; it must be one this computer runs.
        self.check_target(
            harness,
            &spawn.model,
            spawn.chosen,
            spawn.reasoning_effort.as_deref(),
            spawn.fast,
        )
        .await?;
        let folder = self.peer_folder(&spawn.workspace).await?;
        let budget = resolve_budget(&spawn.budget, &self.options.default_budget);
        let runtime_mode = peer_mode(spawn.runtime_mode, self.options.peer_mode_ceiling);
        let subagent_id = spawn.subagent_id.clone();
        let child_thread_id = ThreadId::new_uuid_v7();
        let host = self.threads.local_host();

        let (workspace_path, branch, repo, worktree_dir) = match (&folder, spawn.isolation) {
            (Folder::Chat, SubagentIsolation::Worktree) => {
                return Err(SubagentError::Invalid(
                    "worktree isolation needs a checkout of this thread's repository on that \
                     computer, and it has none; add the project there, name one with \
                     `workspace`, or use isolation \"shared\""
                        .into(),
                ));
            }
            (Folder::Chat, SubagentIsolation::Shared) => (String::new(), None, None, None),
            (Folder::Project(path), SubagentIsolation::Shared) => {
                (path.display().to_string(), None, None, None)
            }
            (Folder::Project(path), SubagentIsolation::Worktree) => {
                let workspace = path.clone();
                let branch = format!("rein/sa-{}", short_id(subagent_id.as_str()));
                let dest = worktree::worktree_path(&self.data_dir, subagent_id.as_str());
                let (create_branch, create_dest) = (branch.clone(), dest.clone());
                let repo = tokio::task::spawn_blocking(move || {
                    if !worktree::is_git_repo(&workspace) {
                        return Err(SubagentError::Invalid(format!(
                            "worktree isolation needs a git repository; {} is not one",
                            workspace.display()
                        )));
                    }
                    let repo = crate::worktrees::git::repo_of(&workspace)
                        .unwrap_or_else(|| workspace.clone());
                    worktree::create(&workspace, &create_dest, &create_branch)
                        .map_err(SubagentError::Internal)?;
                    Ok(repo)
                })
                .await
                .map_err(|error| {
                    SubagentError::Internal(format!("the worktree setup task failed: {error}"))
                })??;
                (
                    dest.display().to_string(),
                    Some(branch),
                    Some(repo),
                    Some(dest),
                )
            }
        };

        let credential = match self.threads.proxy_credential_label(harness) {
            Some(label) => SubagentCredential {
                label,
                shared_with_parent: false,
            },
            None => SubagentCredential {
                label: "this computer's sign-in".into(),
                shared_with_parent: false,
            },
        };
        let view = SubagentView {
            subagent_id: subagent_id.clone(),
            parent_thread_id: spawn.parent_thread_id.clone(),
            child_thread_id: Some(child_thread_id.clone()),
            task: task.clone(),
            harness,
            host: host.clone(),
            model: spawn.model.clone(),
            isolation: spawn.isolation,
            workspace_path: workspace_path.clone(),
            branch: branch.clone(),
            depth,
            state: SubagentState::Starting,
            agent_state: AgentState::Queued,
            progress: SubagentProgress::default(),
            budget,
            context: spawn.context.clone(),
            credential,
            created_at: Utc::now(),
            started_at: None,
            finished_at: None,
            result: None,
            remote: None,
        };
        {
            let mut records = self.records.lock().await;
            records.insert(
                subagent_id.as_str().to_owned(),
                Record {
                    view,
                    created: Instant::now(),
                    turns_started: 0,
                    turns_completed: 0,
                    cancel_requested: false,
                    budget_error: None,
                    last_error: None,
                    finalizing: false,
                    repo,
                    worktree: worktree_dir,
                    paused: Duration::ZERO,
                    paused_since: None,
                    origin: Some(origin.clone()),
                    stop_owed: false,
                    token_base: 0,
                    run_since: None,
                },
            );
        }
        self.persist_id(subagent_id.as_str()).await;
        tracing::info!(
            peer = %origin.machine,
            subagent = %subagent_id,
            harness = harness.slug(),
            "starting a subagent for another computer"
        );

        let created = self
            .threads
            .create_thread_for_work(
                NewThread {
                    thread_id: Some(child_thread_id.clone()),
                    // The parent lives on the other computer: here the child
                    // is a thread of its own, listed like any other.
                    parent_thread_id: None,
                    subagent_id: Some(subagent_id.clone()),
                    host,
                    harness,
                    agent_id: None,
                    workspace_path,
                    model: spawn.model,
                    prompt: spawn.prompt,
                    attachments: Vec::new(),
                    runtime_mode,
                    reasoning_effort: spawn.reasoning_effort,
                    fast: spawn.fast,
                    worktree: None,
                    start_from_origin: false,
                    chat: folder == Folder::Chat,
                    start_id: None,
                },
                Some(runtime_mode),
                None,
            )
            .await;
        let created = match created {
            Ok(created) => created,
            Err(error) => {
                let record = self.records.lock().await.remove(subagent_id.as_str());
                let _ = self.store.remove(subagent_id.as_str()).await;
                if let Some(record) = record
                    && let (Some(repo), Some(worktree)) = (record.repo, record.worktree)
                {
                    let branch = record.view.branch;
                    let _ = tokio::task::spawn_blocking(move || {
                        worktree::remove(&repo, &worktree, branch.as_deref());
                    })
                    .await;
                }
                return Err(error.into());
            }
        };
        let (view, cancelled) = {
            let mut records = self.records.lock().await;
            let record = records
                .get_mut(subagent_id.as_str())
                .expect("the record was inserted before the thread");
            if record.view.workspace_path.is_empty() {
                record.view.workspace_path = created.summary.workspace_path.clone();
            }
            if !record.view.is_terminal() {
                record.view.state = SubagentState::Running;
                record.view.agent_state = AgentState::Thinking;
                record.view.started_at = Some(Utc::now());
                record.view.progress.current = Some("working".into());
            }
            (record.view.clone(), record.cancel_requested)
        };
        self.persist_id(subagent_id.as_str()).await;
        self.broadcast(view.clone());
        if cancelled {
            let _ = self.threads.interrupt(&created.thread_id).await;
        }
        let approvals = self
            .threads
            .pending_approval_cues(&created.thread_id)
            .await
            .unwrap_or_default();
        Ok(RemoteState {
            view,
            approvals,
            nested: None,
        })
    }

    /// The folder a peer's child runs in here, the way T3 Code picks one: the
    /// project the caller named (or a new folder when it asked for one), else
    /// this computer's checkout of the parent's repository, else the project
    /// at the same place under home, else a new folder. Only a registered
    /// project is ever used; a path the peer names that is not one is refused
    /// rather than opened.
    async fn peer_folder(&self, workspace: &RemoteWorkspace) -> Result<Folder, SubagentError> {
        if workspace.requested.as_deref().map(str::trim)
            == Some(rein_protocol::NEW_FOLDER_WORKSPACE)
        {
            return Ok(Folder::Chat);
        }
        let Some(projects) = self.projects.get() else {
            return match &workspace.requested {
                Some(requested) => Err(SubagentError::Invalid(format!(
                    "no project named {requested} on this computer"
                ))),
                None => Ok(Folder::Chat),
            };
        };
        let listed = projects.list().await;
        if let Some(requested) = workspace
            .requested
            .as_deref()
            .map(str::trim)
            .filter(|requested| !requested.is_empty())
        {
            let expanded = crate::threads::expand_home(requested);
            let found = listed.iter().find(|project| {
                project.id == requested
                    || project.name.eq_ignore_ascii_case(requested)
                    || same_path(Path::new(&project.path), Path::new(&expanded))
            });
            return match found {
                Some(project) => Ok(Folder::Project(PathBuf::from(&project.path))),
                None => Err(SubagentError::Invalid(format!(
                    "{requested} is not a project on this computer; projects: {}",
                    names(&listed)
                ))),
            };
        }
        if let Some(repo) = workspace.repo.as_deref() {
            let repos: Vec<(PathBuf, Option<String>)> = {
                let paths: Vec<PathBuf> = listed
                    .iter()
                    .filter(|project| project.git)
                    .map(|project| PathBuf::from(&project.path))
                    .collect();
                tokio::task::spawn_blocking(move || {
                    paths
                        .into_iter()
                        .map(|path| {
                            let key = crate::projects::repo::repo_key(&path);
                            (path, key)
                        })
                        .collect()
                })
                .await
                .unwrap_or_default()
            };
            let matching: Vec<&PathBuf> = repos
                .iter()
                .filter(|(_, key)| key.as_deref() == Some(repo))
                .map(|(path, _)| path)
                .collect();
            match matching.as_slice() {
                [only] => return Ok(Folder::Project((*only).clone())),
                [] => {}
                several => {
                    return Err(SubagentError::Invalid(format!(
                        "several projects on this computer are checkouts of {repo}: {}; name one with `workspace`",
                        several
                            .iter()
                            .map(|path| path.display().to_string())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )));
                }
            }
        }
        if let Some(relative) = workspace.home_relative.as_deref() {
            let here = relative
                .split('/')
                .filter(|part| !part.is_empty() && *part != "." && *part != "..")
                .fold(projects.home().to_path_buf(), |path, part| path.join(part));
            if let Some(project) = listed
                .iter()
                .find(|project| same_path(Path::new(&project.path), &here))
            {
                return Ok(Folder::Project(PathBuf::from(&project.path)));
            }
        }
        Ok(Folder::Chat)
    }
}

fn same_path(left: &Path, right: &Path) -> bool {
    let canonical = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    canonical(left) == canonical(right)
}

fn names(projects: &[rein_protocol::Project]) -> String {
    if projects.is_empty() {
        return "none".into();
    }
    projects
        .iter()
        .map(|project| project.name.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harnesses::HarnessCatalog;

    async fn manager_with_projects(
        data: &Path,
        home: &Path,
    ) -> (SubagentManager, Arc<crate::projects::ProjectService>) {
        let catalog: Arc<dyn HarnessCatalog> =
            Arc::new(crate::harnesses::StaticHarnessCatalog::new());
        let threads = Arc::new(
            crate::threads::ThreadManager::open(
                Arc::new(
                    crate::journal::SqliteJournal::in_memory()
                        .await
                        .expect("journal"),
                ),
                Arc::clone(&catalog),
                rein_protocol::HostId::new("host_studio"),
                crate::threads::ThreadManagerOptions::default(),
                None,
            )
            .await
            .expect("threads"),
        );
        let manager = SubagentManager::in_memory(
            threads,
            catalog,
            data.to_path_buf(),
            super::super::SubagentOptions::default(),
        )
        .await
        .expect("subagents");
        let projects = Arc::new(
            crate::projects::ProjectService::open_with_home(
                data,
                rein_protocol::HostId::new("host_studio"),
                home.to_path_buf(),
            )
            .expect("projects"),
        );
        manager.set_projects(Arc::clone(&projects));
        (manager, projects)
    }

    fn git(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .status()
            .expect("git");
        assert!(status.success(), "git {args:?}");
    }

    #[tokio::test]
    async fn a_peers_child_runs_in_this_computers_checkout_of_the_repository() {
        let data = tempfile::tempdir().expect("data");
        let home = tempfile::tempdir().expect("home");
        let checkout = home.path().join("work").join("api");
        let notes = home.path().join("code").join("notes");
        std::fs::create_dir_all(&checkout).expect("checkout");
        std::fs::create_dir_all(&notes).expect("notes");
        git(&checkout, &["init", "-q"]);
        git(
            &checkout,
            &["remote", "add", "origin", "https://github.com/Acme/API.git"],
        );
        let (manager, projects) = manager_with_projects(data.path(), home.path()).await;
        for folder in [&checkout, &notes] {
            projects
                .add(
                    rein_protocol::ProjectSource::Existing {
                        path: folder.display().to_string(),
                    },
                    None,
                )
                .await
                .expect("add project");
        }
        let folder = |workspace: RemoteWorkspace| {
            let inner = Arc::clone(&manager.inner);
            async move { inner.peer_folder(&workspace).await }
        };
        let is = |folder: Result<Folder, SubagentError>, path: &Path| match folder {
            Ok(Folder::Project(found)) => same_path(&found, path),
            _ => false,
        };

        // The same repository, wherever it is checked out here.
        assert!(is(
            folder(RemoteWorkspace {
                repo: Some("github.com/acme/api".into()),
                home_relative: Some("src/api".into()),
                ..RemoteWorkspace::default()
            })
            .await,
            &checkout
        ));
        // No remote: the project at the same place under home.
        assert!(is(
            folder(RemoteWorkspace {
                home_relative: Some("code/notes".into()),
                ..RemoteWorkspace::default()
            })
            .await,
            &notes
        ));
        // A project named by the caller.
        assert!(is(
            folder(RemoteWorkspace {
                requested: Some("notes".into()),
                repo: Some("github.com/acme/api".into()),
                ..RemoteWorkspace::default()
            })
            .await,
            &notes
        ));
        // Nothing matches: a new folder, never a guess.
        assert_eq!(
            folder(RemoteWorkspace {
                repo: Some("github.com/acme/other".into()),
                home_relative: Some("../../etc".into()),
                ..RemoteWorkspace::default()
            })
            .await
            .expect("a new folder"),
            Folder::Chat
        );
        // A new folder when the caller asked for one, even with a checkout.
        assert_eq!(
            folder(RemoteWorkspace {
                requested: Some(rein_protocol::NEW_FOLDER_WORKSPACE.into()),
                repo: Some("github.com/acme/api".into()),
                ..RemoteWorkspace::default()
            })
            .await
            .expect("a new folder"),
            Folder::Chat
        );
        // A folder that is not a project here is refused, not opened.
        let error = folder(RemoteWorkspace {
            requested: Some("/etc".into()),
            ..RemoteWorkspace::default()
        })
        .await
        .expect_err("not a project");
        assert!(error.to_string().contains("not a project"), "{error}");
    }

    #[tokio::test]
    async fn a_peer_only_reaches_the_children_it_started() {
        let data = tempfile::tempdir().expect("data");
        let (manager, _projects) = manager_with_projects(data.path(), data.path()).await;
        let studio = RemoteOrigin {
            machine: rein_protocol::HostId::new("host_laptop"),
            machine_name: "Laptop".into(),
        };
        let stranger = RemoteOrigin {
            machine: rein_protocol::HostId::new("host_other"),
            machine_name: "Other".into(),
        };
        let id = SubagentId::new("sa_owned");
        manager.inner.records.lock().await.insert(
            id.as_str().to_owned(),
            Record {
                view: SubagentView {
                    subagent_id: id.clone(),
                    parent_thread_id: ThreadId::new("th_parent_elsewhere"),
                    child_thread_id: None,
                    task: "x".into(),
                    harness: rein_protocol::HarnessKind::Codex,
                    host: rein_protocol::HostId::new("host_studio"),
                    model: "default".into(),
                    isolation: SubagentIsolation::Shared,
                    workspace_path: String::new(),
                    branch: None,
                    depth: 1,
                    state: SubagentState::Running,
                    agent_state: AgentState::Thinking,
                    progress: SubagentProgress::default(),
                    budget: Default::default(),
                    context: Default::default(),
                    credential: SubagentCredential {
                        label: "x".into(),
                        shared_with_parent: false,
                    },
                    created_at: Utc::now(),
                    started_at: None,
                    finished_at: None,
                    result: None,
                    remote: None,
                },
                created: Instant::now(),
                turns_started: 0,
                turns_completed: 0,
                cancel_requested: false,
                budget_error: None,
                last_error: None,
                finalizing: false,
                repo: None,
                worktree: None,
                paused: Duration::ZERO,
                paused_since: None,
                origin: Some(studio.clone()),
                stop_owed: false,
                token_base: 0,
                run_since: None,
            },
        );
        assert!(manager.inner.state_for_peer(&studio, &id).await.is_ok());
        assert!(matches!(
            manager.inner.state_for_peer(&stranger, &id).await,
            Err(SubagentError::NotFound(_))
        ));
        assert!(matches!(
            manager
                .inner
                .respond_for_peer(
                    &stranger,
                    RemoteRespond {
                        subagent_id: id.clone(),
                        approval_id: "cue".into(),
                        decision: rein_protocol::ApprovalDecision::Approve,
                        option_id: None,
                    },
                )
                .await,
            Err(SubagentError::NotFound(_))
        ));
    }

    #[test]
    fn a_peer_child_runs_in_its_parents_mode_under_this_computers_limit() {
        // No limit set here: the parent's mode, full access included.
        for mode in [
            RuntimeMode::FullAccess,
            RuntimeMode::AutoAcceptEdits,
            RuntimeMode::ApprovalRequired,
            RuntimeMode::Plan,
        ] {
            assert_eq!(peer_mode(mode, None), mode);
        }
        // The owner's limit here still holds.
        let limit = Some(RuntimeMode::AutoAcceptEdits);
        assert_eq!(
            peer_mode(RuntimeMode::FullAccess, limit),
            RuntimeMode::AutoAcceptEdits
        );
        assert_eq!(
            peer_mode(RuntimeMode::ApprovalRequired, limit),
            RuntimeMode::ApprovalRequired
        );
    }
}
