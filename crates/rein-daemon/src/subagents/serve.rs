//! The child's computer: running a subagent another computer asked for
//! (ADR-157).
//!
//! A peer daemon of the same account opens `/secure-mcp` with the subagent
//! handshake (see [`super::wire`]). Its identity is the machine its Noise key
//! is registered as, never anything it says. Everything that decides what the
//! child may do is decided here: the harness must be installed here, the
//! nesting depth and the budgets are this daemon's, the folder is one of this
//! computer's projects or a new folder. The child runs in its parent's mode for
//! the turn that asked, on every run (a follow-up's too), held only to this
//! computer's own limit if one is set. A grant that turn ran under is vouched
//! for that run alone, and work under it is admitted only once the parent's
//! computer confirms the grant, over a live session, right before each prompt
//! write (`confirm_grant`). The child is an ordinary thread on this computer,
//! so its approvals ask on its own thread as well as on the parent's card.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use chrono::Utc;
use rein_protocol::{
    AgentState, Event, NativeSubagent, RuntimeMode, SubagentCredential, SubagentId,
    SubagentIsolation, SubagentProgress, SubagentState, SubagentView, ThreadId,
};
use rein_transport::AppFrame;
use rein_transport::server::SessionSender;
use serde_json::Value;
use tokio::sync::{Mutex, broadcast, mpsc, oneshot};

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
/// How long admitting work under a vouched grant waits for the parent's
/// computer to confirm it (ADR-157). No answer by then is a refusal.
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(5);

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
    /// stops being answered at once. `attached` says whether the session
    /// still has a live transport path: a grant is confirmed over it only
    /// while it does (ADR-157).
    pub async fn serve(
        &self,
        origin: RemoteOrigin,
        still_peer: Arc<dyn Fn() -> bool + Send + Sync>,
        attached: Arc<dyn Fn() -> bool + Send + Sync>,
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
        // The line this computer asks the parent's over, for as long as this
        // session lasts and has a path (ADR-157).
        let line = {
            let sender = sender.clone();
            let still_peer = Arc::clone(&still_peer);
            Arc::new(PeerChannel::new(
                Box::new(move |frame| sender.send(AppFrame::text(frame)).is_ok()),
                Arc::new(move || still_peer() && attached()),
            ))
        };
        manager.inner.open_channel(&origin.machine, &line);
        let mut calls = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                frame = frames.recv() => {
                    let Some(frame) = frame else { break };
                    let (id, method, params) = match frame.as_text().and_then(wire::parse) {
                        Some(Incoming::Request { id, method, params }) => (id, method, params),
                        // The parent's answer to this computer's own question.
                        Some(Incoming::Response { id, outcome }) => {
                            line.answer(id, outcome);
                            continue;
                        }
                        _ => continue,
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
        // Nothing more is confirmed over this session; a question still
        // waiting is refused now rather than at its timeout.
        line.close();
        tracing::info!(peer = %origin.machine, "closed a subagent session");
    }
}

/// What a grant family vouched for another computer's run is confirmed
/// against (ADR-157): the computer that vouched, its child, and the grant's
/// opaque reference.
#[derive(Clone, Debug)]
pub(super) struct PeerVouch {
    origin: rein_protocol::HostId,
    subagent: SubagentId,
    grant_ref: Option<String>,
}

/// Where the answer to one question goes.
type Answer = oneshot::Sender<Result<Value, WireError>>;

/// One session a computer of the account opened to this one, as the line
/// this computer asks that one over (ADR-157). Only `confirm_grant` travels
/// this way.
pub(super) struct PeerChannel {
    send: Box<dyn Fn(String) -> bool + Send + Sync>,
    /// The session has a live transport path and its computer is still one
    /// of the account's.
    live: Arc<dyn Fn() -> bool + Send + Sync>,
    next_id: AtomicU64,
    /// Questions waiting for their answer; `None` once the session ended.
    pending: std::sync::Mutex<Option<HashMap<u64, Answer>>>,
}

impl PeerChannel {
    pub(super) fn new(
        send: Box<dyn Fn(String) -> bool + Send + Sync>,
        live: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Self {
        Self {
            send,
            live,
            next_id: AtomicU64::new(1),
            pending: std::sync::Mutex::new(Some(HashMap::new())),
        }
    }

    fn live(&self) -> bool {
        (self.live)()
            && self
                .pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .is_some()
    }

    /// Asks the other computer `method` and waits up to `timeout`.
    async fn ask(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        if !(self.live)() {
            return Err("the session has no live path".into());
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (reply, answer) = oneshot::channel();
        match self
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_mut()
        {
            Some(pending) => pending.insert(id, reply),
            None => return Err("the session closed".into()),
        };
        if !(self.send)(wire::request(id, method, params)) {
            self.forget(id);
            return Err("the session closed".into());
        }
        let outcome = tokio::time::timeout(timeout, answer).await;
        self.forget(id);
        match outcome {
            Ok(Ok(Ok(value))) => Ok(value),
            Ok(Ok(Err(error))) => Err(error.message),
            Ok(Err(_)) => Err("the session closed".into()),
            Err(_) => Err(format!("no answer within {}s", timeout.as_secs())),
        }
    }

    fn forget(&self, id: u64) {
        if let Some(pending) = self
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_mut()
        {
            pending.remove(&id);
        }
    }

    /// The other computer answered question `id`.
    pub(super) fn answer(&self, id: u64, outcome: Result<Value, WireError>) {
        let waiting = self
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_mut()
            .and_then(|pending| pending.remove(&id));
        if let Some(reply) = waiting {
            let _ = reply.send(outcome);
        }
    }

    /// The session ended: every question still waiting fails now.
    pub(super) fn close(&self) {
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
    }
}

/// Confirms vouched grants with the computers that vouched for them
/// (ADR-157); installed on the thread manager by the supervisor.
pub(super) struct GrantConfirm(Weak<Inner>);

impl GrantConfirm {
    pub(super) fn new(inner: &Arc<Inner>) -> Self {
        Self(Arc::downgrade(inner))
    }
}

#[async_trait::async_trait]
impl crate::threads::PeerGrantConfirmer for GrantConfirm {
    async fn confirm(&self, family: &str) -> bool {
        match self.0.upgrade() {
            Some(inner) => inner.confirm_peer_grant(family).await,
            None => false,
        }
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
        "thread_move" => return manager.inner.answer_move(origin, params).await,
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
                runtime_mode,
                grant,
            } = decode(params)?;
            manager.inner.ensure_owned(origin, &subagent_id).await?;
            let message = super::followup::follow_up_text(&message)?;
            // The new run takes the calling turn's mode, held to this
            // computer's limit, on this run as on the first.
            let mode = peer_mode(runtime_mode, manager.inner.options.peer_mode_ceiling);
            let grant = manager
                .inner
                .vouch(origin, &subagent_id, grant.as_ref(), mode);
            let family = grant.as_ref().map(|grant| grant.family.clone());
            let authority = super::followup::RunAuthority {
                mode,
                grant,
                owns_grant: true,
                replaces_binding: true,
            };
            let followed = manager
                .inner
                .follow_up_here(&subagent_id, message, authority)
                .await;
            let view = match followed {
                Ok(view) => view,
                Err(error) => {
                    if let Some(family) = family {
                        manager.inner.close_vouched(&family);
                    }
                    return Err(error);
                }
            };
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

/// A peer child's folder, branch, repository and checkout.
type PeerSetup = (String, Option<String>, Option<PathBuf>, Option<PathBuf>);

/// Where a peer's child runs on this computer.
#[derive(Debug, PartialEq, Eq)]
enum Folder {
    /// A registered project's folder.
    Project(PathBuf),
    /// A new folder under the chats folder, made when the thread starts.
    Chat,
}

impl Inner {
    /// Opens a grant family for one run `origin` vouched for: the grant its
    /// turn ran under, which only `origin` can check (ADR-157). Work under it
    /// is admitted only after `origin` confirms the grant over a live session
    /// right then ([`Self::confirm_peer_grant`]), and only until the run's
    /// turn ends; nothing later (a resume, a restart's continuation) runs
    /// under it here.
    fn vouch(
        &self,
        origin: &RemoteOrigin,
        subagent: &SubagentId,
        grant: Option<&wire::RemoteGrant>,
        mode: RuntimeMode,
    ) -> Option<rein_protocol::WorkGrant> {
        let grant = grant?;
        let family = super::peer_grant_family(origin, subagent);
        self.threads.open_peer_grant(&family);
        {
            let mut vouches = self
                .peer_vouches
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            // Families that already closed (their run ended) are forgotten.
            vouches.retain(|family, _| self.threads.peer_grant_is_open(family));
            vouches.insert(
                family.clone(),
                PeerVouch {
                    origin: origin.machine.clone(),
                    subagent: subagent.clone(),
                    grant_ref: grant.grant_ref.clone(),
                },
            );
        }
        Some(rein_protocol::WorkGrant {
            client_id: grant.client_id.clone(),
            family,
            ceiling: Some(mode),
        })
    }

    /// Closes a family [`Self::vouch`] opened.
    pub(super) fn close_vouched(&self, family: &str) {
        self.threads.close_peer_grant(family);
        self.peer_vouches
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(family);
    }

    /// Keeps `channel` as a line to `origin` while it lives.
    pub(super) fn open_channel(&self, origin: &rein_protocol::HostId, channel: &Arc<PeerChannel>) {
        let mut channels = self
            .peer_channels
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for lines in channels.values_mut() {
            lines.retain(|line| line.strong_count() > 0);
        }
        channels.retain(|_, lines| !lines.is_empty());
        channels
            .entry(origin.clone())
            .or_default()
            .push(Arc::downgrade(channel));
    }

    /// `origin`'s sessions that can carry a question now, newest first.
    fn live_channels(&self, origin: &rein_protocol::HostId) -> Vec<Arc<PeerChannel>> {
        let channels = self
            .peer_channels
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        channels
            .get(origin)
            .map(|lines| {
                lines
                    .iter()
                    .rev()
                    .filter_map(Weak::upgrade)
                    .filter(|line| line.live())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Whether the computer that vouched for `family` confirms, now, that
    /// the grant behind it still stands (ADR-157). It is asked over one of
    /// its sessions with a live path; a computer with none, an answer that
    /// does not come within [`CONFIRM_TIMEOUT`] (one budget across all its
    /// sessions), an older computer that sent
    /// no grant reference, or any error is a refusal.
    pub(super) async fn confirm_peer_grant(&self, family: &str) -> bool {
        let vouch = self
            .peer_vouches
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(family)
            .cloned();
        let Some(vouch) = vouch else {
            return false;
        };
        let Some(grant_ref) = vouch.grant_ref else {
            tracing::info!(
                peer = %vouch.origin,
                "refused work under another computer's grant it cannot confirm; update rein there"
            );
            return false;
        };
        let params = serde_json::to_value(wire::RemoteConfirm {
            subagent_id: vouch.subagent.clone(),
            grant_ref,
        })
        .unwrap_or(Value::Null);
        // One timeout for the whole answer, however many sessions are tried:
        // a write waits at most this long, never this long per session.
        let deadline = tokio::time::Instant::now() + CONFIRM_TIMEOUT;
        for line in self.live_channels(&vouch.origin) {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if left.is_zero() {
                break;
            }
            match line.ask("confirm_grant", params.clone(), left).await {
                Ok(answer) => {
                    let allowed = answer.get("allowed").and_then(Value::as_bool) == Some(true);
                    if !allowed {
                        tracing::info!(peer = %vouch.origin, "another computer did not confirm its grant");
                    }
                    return allowed;
                }
                Err(reason) => {
                    tracing::debug!(peer = %vouch.origin, %reason, "a grant confirmation got no answer");
                }
            }
        }
        tracing::info!(peer = %vouch.origin, "refused work under a grant: no live session to confirm it");
        false
    }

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

    /// Where a peer's child runs: its folder and, for a worktree, the branch,
    /// repository and checkout made for it.
    async fn peer_setup(
        &self,
        folder: &Folder,
        isolation: SubagentIsolation,
        subagent_id: &SubagentId,
    ) -> Result<PeerSetup, SubagentError> {
        Ok(match (folder, isolation) {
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
                let dest = worktree::worktree_path(&self.data_dir, subagent_id.as_str())
                    .map_err(SubagentError::Invalid)?;
                let (create_branch, create_dest) = (branch.clone(), dest.clone());
                let foreign = self.threads.holds_foreign_code(&workspace).await;
                let repo = tokio::task::spawn_blocking(move || {
                    if !worktree::is_git_repo(&workspace) {
                        return Err(SubagentError::Invalid(format!(
                            "worktree isolation needs a git repository; {} is not one",
                            workspace.display()
                        )));
                    }
                    let repo = crate::worktrees::git::repo_of(&workspace)
                        .unwrap_or_else(|| workspace.clone());
                    worktree::create(&workspace, &create_dest, &create_branch, foreign)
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
        })
    }

    /// Starts a child for another computer's thread.
    pub(super) async fn spawn_for_peer(
        self: &Arc<Self>,
        origin: &RemoteOrigin,
        spawn: RemoteSpawn,
    ) -> Result<RemoteState, SubagentError> {
        // The id names this computer's records and folders: only a canonical
        // one is taken from another computer.
        worktree::canonical_id(spawn.subagent_id.as_str()).map_err(SubagentError::Invalid)?;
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
        // The parent's mode for the turn that asked, held to this computer's
        // limit when its owner set one.
        let runtime_mode = peer_mode(spawn.runtime_mode, self.options.peer_mode_ceiling);
        let subagent_id = spawn.subagent_id.clone();
        let child_thread_id = ThreadId::new_uuid_v7();
        let host = self.threads.local_host();
        let grant = self.vouch(origin, &subagent_id, spawn.grant.as_ref(), runtime_mode);
        let family = grant.as_ref().map(|grant| grant.family.clone());
        let setup = self
            .peer_setup(&folder, spawn.isolation, &subagent_id)
            .await;
        let (workspace_path, branch, repo, worktree_dir) = match setup {
            Ok(setup) => setup,
            Err(error) => {
                if let Some(family) = &family {
                    self.close_vouched(family);
                }
                return Err(error);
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
            nested: None,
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
                    run_grant: family.clone(),
                    sent_family: None,
                    replaced_run: None,
                    followed_up: None,
                    run_from: None,
                    wake_owed: false,
                    continuing_until: None,
                    waiting: false,
                    unowed_since: None,
                    answered: false,
                    wake_grant: None,
                    grant_recorded: true,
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
                grant,
            )
            .await;
        let created = match created {
            Ok(created) => created,
            Err(error) => {
                if let Some(family) = &family {
                    self.close_vouched(family);
                }
                let record = self.records.lock().await.remove(subagent_id.as_str());
                let _ = self.store.remove(subagent_id.as_str()).await;
                if let Some(record) = record
                    && let (Some(repo), Some(worktree)) = (record.repo, record.worktree)
                    && let Some(branch) = record.view.branch
                {
                    let data_dir = self.data_dir.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        worktree::abandon(&data_dir, &repo, &worktree, &branch, true);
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
            let _ = self.threads.stop_for_rein(&created.thread_id).await;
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
            // An exact id or path first; a name only when one project has it.
            let expanded = crate::threads::expand_home(requested);
            let found = listed
                .iter()
                .find(|project| project.id == requested)
                .or_else(|| {
                    listed
                        .iter()
                        .find(|project| same_path(Path::new(&project.path), Path::new(&expanded)))
                });
            if let Some(project) = found {
                return Ok(Folder::Project(PathBuf::from(&project.path)));
            }
            let named: Vec<&rein_protocol::Project> = listed
                .iter()
                .filter(|project| project.name.eq_ignore_ascii_case(requested))
                .collect();
            return match named.as_slice() {
                [only] => Ok(Folder::Project(PathBuf::from(&only.path))),
                [] => Err(SubagentError::Invalid(format!(
                    "{requested} is not a project on this computer; projects: {}",
                    names(&listed)
                ))),
                several => Err(SubagentError::Invalid(format!(
                    "several projects on this computer are named {requested}: {}; name one by \
                     its id or path",
                    several
                        .iter()
                        .map(|project| format!("{} ({})", project.id, project.path))
                        .collect::<Vec<_>>()
                        .join(", ")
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
        // Plain folder names only: a part that is `..`, a drive or holds a
        // separator of either platform is not followed at all.
        let plain = |part: &str| {
            !matches!(part, "." | "..") && !part.contains(['\\', ':']) && !part.is_empty()
        };
        if let Some(relative) = workspace.home_relative.as_deref().filter(|relative| {
            relative
                .split('/')
                .filter(|part| !part.is_empty())
                .all(plain)
        }) {
            let here = relative
                .split('/')
                .filter(|part| !part.is_empty())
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
        manager_with(
            data,
            home,
            crate::harnesses::StaticHarnessCatalog::new(),
            super::super::SubagentOptions::default(),
        )
        .await
    }

    /// A supervisor that runs `catalog`'s harnesses, with `options`.
    async fn manager_with(
        data: &Path,
        home: &Path,
        catalog: crate::harnesses::StaticHarnessCatalog,
        options: super::super::SubagentOptions,
    ) -> (SubagentManager, Arc<crate::projects::ProjectService>) {
        let catalog: Arc<dyn HarnessCatalog> = Arc::new(catalog);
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
        let manager = SubagentManager::in_memory(threads, catalog, data.to_path_buf(), options)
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
        // Two projects with one name: the name alone is refused, with their
        // ids; an id picks one.
        let other_api = home.path().join("other").join("API");
        std::fs::create_dir_all(&other_api).expect("other api");
        let named = projects
            .add(
                rein_protocol::ProjectSource::Existing {
                    path: other_api.display().to_string(),
                },
                Some("api".into()),
            )
            .await
            .expect("add the second api");
        let error = folder(RemoteWorkspace {
            requested: Some("API".into()),
            ..RemoteWorkspace::default()
        })
        .await
        .expect_err("ambiguous");
        assert!(error.to_string().contains(&named.id), "{error}");
        assert!(error.to_string().contains("several projects"), "{error}");
        assert!(is(
            folder(RemoteWorkspace {
                requested: Some(named.id.clone()),
                ..RemoteWorkspace::default()
            })
            .await,
            &other_api
        ));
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
                    nested: None,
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
                run_grant: None,
                sent_family: None,
                replaced_run: None,
                followed_up: None,
                run_from: None,
                wake_owed: false,
                continuing_until: None,
                waiting: false,
                unowed_since: None,
                answered: false,
                wake_grant: None,
                grant_recorded: true,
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

    fn laptop() -> RemoteOrigin {
        RemoteOrigin {
            machine: rein_protocol::HostId::new("host_laptop"),
            machine_name: "Laptop".into(),
        }
    }

    /// A peer's request for a Claude child in the project `workspace`.
    fn peer_spawn(workspace: &str, isolation: SubagentIsolation) -> RemoteSpawn {
        RemoteSpawn {
            subagent_id: SubagentId::new_uuid_v7(),
            parent_thread_id: ThreadId::new("th_parent_on_laptop"),
            task: "reply".into(),
            prompt: "reply".into(),
            harness: rein_protocol::HarnessKind::ClaudeCode,
            model: "default".into(),
            isolation,
            context: Default::default(),
            budget: Default::default(),
            runtime_mode: RuntimeMode::FullAccess,
            grant: None,
            reasoning_effort: None,
            fast: false,
            chosen: Default::default(),
            parent_depth: 0,
            workspace: RemoteWorkspace {
                requested: Some(workspace.into()),
                ..RemoteWorkspace::default()
            },
        }
    }

    /// A supervisor running a fake Claude, with one project, `api`, in a
    /// fresh home.
    async fn peer_host(
        options: super::super::SubagentOptions,
    ) -> (
        SubagentManager,
        tempfile::TempDir,
        tempfile::TempDir,
        PathBuf,
    ) {
        peer_host_with(options, rein_harness::FakeHarness::new()).await
    }

    /// [`peer_host`] with its own fake Claude.
    async fn peer_host_with(
        options: super::super::SubagentOptions,
        claude: rein_harness::FakeHarness,
    ) -> (
        SubagentManager,
        tempfile::TempDir,
        tempfile::TempDir,
        PathBuf,
    ) {
        let data = tempfile::tempdir().expect("data");
        let home = tempfile::tempdir().expect("home");
        let project = home.path().join("api");
        std::fs::create_dir_all(&project).expect("project");
        let mut catalog = crate::harnesses::StaticHarnessCatalog::new();
        catalog.register(Arc::new(claude));
        let (manager, projects) = manager_with(data.path(), home.path(), catalog, options).await;
        projects
            .add(
                rein_protocol::ProjectSource::Existing {
                    path: project.display().to_string(),
                },
                Some("api".into()),
            )
            .await
            .expect("add project");
        manager.start();
        (manager, data, home, project)
    }

    /// The parent's computer as this one's line to it sees it (ADR-157): it
    /// answers every `confirm_grant` with `allowed`, while `live` says the
    /// session has a path, and keeps what it was asked.
    struct Origin {
        line: Arc<PeerChannel>,
        allowed: Arc<std::sync::atomic::AtomicBool>,
        live: Arc<std::sync::atomic::AtomicBool>,
        asked: Arc<std::sync::Mutex<Vec<Value>>>,
    }

    impl Origin {
        fn asked(&self) -> Vec<Value> {
            self.asked.lock().expect("asked").clone()
        }
    }

    /// Opens a line from `manager`'s computer to the laptop.
    fn origin_line(manager: &SubagentManager, allowed: bool) -> Origin {
        use std::sync::atomic::AtomicBool;
        let allowed = Arc::new(AtomicBool::new(allowed));
        let live = Arc::new(AtomicBool::new(true));
        let asked: Arc<std::sync::Mutex<Vec<Value>>> = Arc::default();
        let slot: Arc<std::sync::OnceLock<Weak<PeerChannel>>> = Arc::default();
        let line = {
            let (allowed, asked, slot) =
                (Arc::clone(&allowed), Arc::clone(&asked), Arc::clone(&slot));
            let live = Arc::clone(&live);
            Arc::new(PeerChannel::new(
                Box::new(move |frame| {
                    let Some(Incoming::Request { id, method, params }) = wire::parse(&frame) else {
                        return false;
                    };
                    assert_eq!(method, "confirm_grant");
                    asked.lock().expect("asked").push(params);
                    if let Some(line) = slot.get().and_then(Weak::upgrade) {
                        let answer = allowed.load(Ordering::SeqCst);
                        line.answer(id, Ok(serde_json::json!({ "allowed": answer })));
                    }
                    true
                }),
                Arc::new(move || live.load(Ordering::SeqCst)),
            ))
        };
        let _ = slot.set(Arc::downgrade(&line));
        manager.inner.open_channel(&laptop().machine, &line);
        Origin {
            line,
            allowed,
            live,
            asked,
        }
    }

    /// A grant the parent's turn ran under is honoured for the run it sent,
    /// once the parent's computer confirms it, and closed when that run's
    /// turn ends: nothing later (a resume, a restart's continuation) runs
    /// under it.
    #[tokio::test]
    async fn a_vouched_grant_lasts_only_for_the_run_it_was_sent_with() {
        let (manager, _data, _home, _project) =
            peer_host(super::super::SubagentOptions::default()).await;
        let origin = origin_line(&manager, true);
        let mut spawn = peer_spawn("api", SubagentIsolation::Shared);
        spawn.grant = Some(wire::RemoteGrant {
            client_id: "client".into(),
            grant_ref: Some("ref-0".into()),
        });
        let id = spawn.subagent_id.clone();
        let state = manager
            .inner
            .spawn_for_peer(&laptop(), spawn)
            .await
            .expect("spawn");
        let family = manager
            .inner
            .records
            .lock()
            .await
            .get(id.as_str())
            .and_then(|record| record.run_grant.clone());
        let view = manager
            .wait(&id, Duration::from_secs(10))
            .await
            .expect("wait");
        // The run itself was let through under the vouched grant, after the
        // laptop confirmed it, naming the child and the grant.
        assert_eq!(view.state, SubagentState::Completed, "{view:?}");
        assert!(state.view.child_thread_id.is_some());
        let asked = origin.asked();
        assert_eq!(asked.len(), 1, "{asked:?}");
        assert_eq!(asked[0]["subagent_id"], id.as_str());
        assert_eq!(asked[0]["grant_ref"], "ref-0");
        let grant = rein_protocol::WorkGrant {
            client_id: "client".into(),
            family: family.expect("the run held a grant family"),
            ceiling: None,
        };
        assert!(crate::threads::is_peer_grant_family(&grant.family));
        assert!(
            !manager.inner.threads.grant_allows(Some(&grant)),
            "the family closed with the run"
        );
    }

    /// A spawn under `grant_ref` whose harness has not started yet, so its
    /// prompt is not written; returns its id once its grant is vouched.
    async fn held_spawn(manager: &SubagentManager, grant_ref: Option<&str>) -> SubagentId {
        let mut spawn = peer_spawn("api", SubagentIsolation::Shared);
        spawn.grant = Some(wire::RemoteGrant {
            client_id: "client".into(),
            grant_ref: grant_ref.map(str::to_owned),
        });
        let id = spawn.subagent_id.clone();
        let spawning = manager.clone();
        tokio::spawn(async move {
            let _ = spawning.inner.spawn_for_peer(&laptop(), spawn).await;
        });
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while manager
            .inner
            .peer_vouches
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_empty()
        {
            assert!(tokio::time::Instant::now() < deadline, "never vouched");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        id
    }

    /// The run ended without its prompt reaching the harness, and says why.
    async fn refused_before_writing(manager: &SubagentManager, id: &SubagentId) {
        let view = manager
            .wait(id, Duration::from_secs(10))
            .await
            .expect("wait");
        assert!(view.is_terminal(), "{view:?}");
        assert_ne!(view.state, SubagentState::Completed, "{view:?}");
        let result = view.result.clone().unwrap_or_default();
        assert!(
            !result.text.contains("echo"),
            "the prompt reached the harness: {}",
            result.text
        );
        let error = result.error.unwrap_or_default();
        assert!(error.contains("did not confirm"), "{error}");
    }

    /// The parent's computer revokes the grant after the run was sent but
    /// before its prompt was written: the confirmation right before the write
    /// says no, and the write is refused.
    #[tokio::test]
    async fn a_revoke_after_dispatch_is_refused_at_the_confirm() {
        let (claude, gate) = rein_harness::FakeHarness::new().with_start_gate();
        let (manager, _data, _home, _project) =
            peer_host_with(super::super::SubagentOptions::default(), claude).await;
        let origin = origin_line(&manager, true);
        let id = held_spawn(&manager, Some("ref-1")).await;
        // Revoked on the laptop while the first write is held.
        origin.allowed.store(false, Ordering::SeqCst);
        gate.release();
        refused_before_writing(&manager, &id).await;
        assert_eq!(origin.asked().len(), 1, "asked once, at the write");
    }

    /// The session's transport path is gone (it may still resume, so the
    /// session itself is not closed): nothing can be confirmed over it, so the
    /// write is refused without asking.
    #[tokio::test]
    async fn a_detached_transport_refuses_the_write() {
        let (claude, gate) = rein_harness::FakeHarness::new().with_start_gate();
        let (manager, _data, _home, _project) =
            peer_host_with(super::super::SubagentOptions::default(), claude).await;
        let origin = origin_line(&manager, true);
        let id = held_spawn(&manager, Some("ref-2")).await;
        origin.live.store(false, Ordering::SeqCst);
        gate.release();
        refused_before_writing(&manager, &id).await;
        assert!(origin.asked().is_empty(), "nothing travels a dead path");
    }

    /// An older computer that sends no grant reference cannot be asked, so
    /// work under its grant is refused.
    #[tokio::test]
    async fn a_grant_without_a_reference_is_refused() {
        let (claude, gate) = rein_harness::FakeHarness::new().with_start_gate();
        let (manager, _data, _home, _project) =
            peer_host_with(super::super::SubagentOptions::default(), claude).await;
        let origin = origin_line(&manager, true);
        let id = held_spawn(&manager, None).await;
        gate.release();
        refused_before_writing(&manager, &id).await;
        assert!(origin.asked().is_empty());
    }

    /// Every admission asks afresh: a session that lost its path confirms
    /// nothing, the session the laptop reconnects with is asked anew, and an
    /// earlier yes is never reused.
    #[tokio::test]
    async fn a_reconnect_needs_a_fresh_confirm() {
        let (manager, _data, _home, _project) =
            peer_host(super::super::SubagentOptions::default()).await;
        let grant = manager
            .inner
            .vouch(
                &laptop(),
                &SubagentId::new_uuid_v7(),
                Some(&wire::RemoteGrant {
                    client_id: "client".into(),
                    grant_ref: Some("ref-3".into()),
                }),
                RuntimeMode::FullAccess,
            )
            .expect("vouched");
        let first = origin_line(&manager, true);
        assert!(manager.inner.confirm_peer_grant(&grant.family).await);
        assert_eq!(first.asked().len(), 1);
        // The path drops: nothing is confirmed, and the first line is not
        // asked again.
        first.live.store(false, Ordering::SeqCst);
        assert!(!manager.inner.confirm_peer_grant(&grant.family).await);
        assert_eq!(first.asked().len(), 1);
        // The laptop comes back on a new session, which is asked afresh.
        let second = origin_line(&manager, true);
        assert!(manager.inner.confirm_peer_grant(&grant.family).await);
        assert_eq!(second.asked().len(), 1);
        // It is asked every time, so a revoke there is heard at once.
        second.allowed.store(false, Ordering::SeqCst);
        assert!(!manager.inner.confirm_peer_grant(&grant.family).await);
        assert_eq!(second.asked().len(), 2);
        // A session that ended fails a question at once.
        second.line.close();
        assert!(!manager.inner.confirm_peer_grant(&grant.family).await);
        assert_eq!(second.asked().len(), 2);
    }

    /// Opus P2 r4: a computer whose sessions all look alive but never
    /// answer is given one [`CONFIRM_TIMEOUT`] in all, not one per session.
    #[tokio::test]
    async fn a_confirmation_waits_one_timeout_across_every_session() {
        let (manager, _data, _home, _project) =
            peer_host(super::super::SubagentOptions::default()).await;
        let grant = vouched_for(&manager, &SubagentId::new_uuid_v7());
        let silent: Vec<Arc<PeerChannel>> = (0..3)
            .map(|_| {
                let line = Arc::new(PeerChannel::new(Box::new(|_| true), Arc::new(|| true)));
                manager.inner.open_channel(&laptop().machine, &line);
                line
            })
            .collect();
        tokio::time::pause();
        let started = tokio::time::Instant::now();
        assert!(!manager.inner.confirm_peer_grant(&grant.family).await);
        let waited = started.elapsed();
        assert!(
            waited >= CONFIRM_TIMEOUT && waited < CONFIRM_TIMEOUT + Duration::from_secs(1),
            "one budget in all, not one per session: {waited:?}"
        );
        drop(silent);
    }

    /// A computer serving peers whose journal, ledger and records live in
    /// `data`, so it can stop and start again, running `claude`.
    async fn lasting_host(
        data: &Path,
        home: &Path,
        claude: rein_harness::FakeHarness,
    ) -> SubagentManager {
        let mut catalog = crate::harnesses::StaticHarnessCatalog::new();
        catalog.register(Arc::new(claude));
        let catalog: Arc<dyn HarnessCatalog> = Arc::new(catalog);
        let threads = Arc::new(
            crate::threads::ThreadManager::open(
                Arc::new(
                    crate::journal::SqliteJournal::connect(data.join("journal.sqlite"))
                        .await
                        .expect("journal"),
                ),
                Arc::clone(&catalog),
                rein_protocol::HostId::new("host_studio"),
                crate::threads::ThreadManagerOptions {
                    tick_interval: Duration::from_millis(50),
                    ..crate::threads::ThreadManagerOptions::default()
                },
                None,
            )
            .await
            .expect("threads"),
        );
        let meter = Arc::new(
            rein_meter::MeterHub::open(data.join("meter.sqlite"))
                .await
                .expect("meter"),
        );
        threads.set_meter(meter);
        threads.set_auto_resume_policy(rein_protocol::AutoResumePolicy {
            jitter_ms: 0,
            ..rein_protocol::AutoResumePolicy::default()
        });
        // As the daemon starts: the ledger is read before the supervisor
        // restores its records, and the ticker runs after.
        threads.resync_meter_state().await;
        let manager = SubagentManager::open(
            Arc::clone(&threads),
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
        let project = home.join("api");
        if !project.exists() {
            std::fs::create_dir_all(&project).expect("project");
            projects
                .add(
                    rein_protocol::ProjectSource::Existing {
                        path: project.display().to_string(),
                    },
                    Some("api".into()),
                )
                .await
                .expect("add project");
        }
        manager.set_projects(projects);
        manager.start();
        threads.start_ticker();
        manager
    }

    /// A child the laptop asked for, with no outside grant, whose follow-up
    /// hit a usage limit resetting at `reset_at` as its write failed: the
    /// prompt is parked behind an armed schedule.
    async fn parked_peer_child(
        data: &Path,
        home: &Path,
        reset_at: chrono::DateTime<chrono::Utc>,
    ) -> (SubagentManager, SubagentId, ThreadId) {
        let (claude, gate) = rein_harness::FakeHarness::new().with_send_gate();
        let claude = claude.with_limit_failure_after(1, "usage limit reached", Some(reset_at));
        let (claude, sends) = claude.with_send_count();
        let manager = lasting_host(data, home, claude).await;
        let spawn = peer_spawn("api", SubagentIsolation::Shared);
        let id = spawn.subagent_id.clone();
        let state = manager
            .inner
            .spawn_for_peer(&laptop(), spawn)
            .await
            .expect("spawn");
        let child = state.view.child_thread_id.expect("child thread");
        let first = manager
            .wait(&id, Duration::from_secs(10))
            .await
            .expect("first run");
        assert_eq!(first.state, SubagentState::Completed, "{first:?}");
        // The laptop follows up; its prompt is on the wire when the session
        // goes, and the write fails on the usage limit.
        manager
            .inner
            .follow_up_here(
                &id,
                "carry on".into(),
                super::super::followup::RunAuthority {
                    mode: RuntimeMode::FullAccess,
                    grant: None,
                    owns_grant: true,
                    replaces_binding: true,
                },
            )
            .await
            .expect("follow up");
        sends.wait_for(2).await;
        assert!(manager.inner.threads.detach_session_for_test(&child).await);
        gate.release();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let meta = manager.inner.threads.thread_meta(&child).await;
            if meta.is_some_and(|meta| meta.parked.is_some()) {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "never parked");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        (manager, id, child)
    }

    /// Starts the computer again on `data` and lets the reset pass: nothing
    /// the laptop's run left is written, and no schedule is left for it.
    async fn nothing_runs_after_a_restart(
        data: &Path,
        home: &Path,
        id: &SubagentId,
        child: &ThreadId,
        reset_at: chrono::DateTime<chrono::Utc>,
    ) {
        let (claude, sends) = rein_harness::FakeHarness::new().with_send_count();
        let manager = lasting_host(data, home, claude).await;
        let view = manager.get(id).await.expect("the record");
        assert!(view.is_terminal(), "{view:?}");
        let threads = &manager.inner.threads;
        let schedules = threads
            .meter()
            .expect("meter")
            .schedules()
            .await
            .expect("schedules");
        assert!(
            !schedules.iter().any(|schedule| &schedule.thread_id == child
                && matches!(
                    schedule.state,
                    rein_protocol::ResumeState::Scheduled | rein_protocol::ResumeState::Waiting
                )),
            "a schedule is left armed: {schedules:?}"
        );
        let meta = threads.thread_meta(child).await.expect("child");
        assert!(meta.parked.is_none(), "a prompt is still parked");
        // Through the reset: the ticker fires anything due.
        let wait = (reset_at - chrono::Utc::now()).to_std().unwrap_or_default()
            + Duration::from_millis(800);
        tokio::time::sleep(wait).await;
        assert_eq!(
            sends.get(),
            0,
            "the laptop's run was written after the restart"
        );
        assert!(threads.resume_now(child).await.is_err(), "nothing to fire");
        assert_eq!(sends.get(), 0);
        threads.shutdown().await;
    }

    /// GPT P0 r4: a peer child's prompt parked by a usage limit, with no
    /// outside grant, is never delivered after a restart: neither at once
    /// (as the person's cancel would release it) nor at the reset.
    #[tokio::test]
    async fn a_parked_peer_child_runs_nothing_after_a_restart() {
        let data = tempfile::tempdir().expect("data");
        let home = tempfile::tempdir().expect("home");
        let reset_at = chrono::Utc::now() + chrono::Duration::seconds(3);
        let (manager, id, child) = parked_peer_child(data.path(), home.path(), reset_at).await;
        manager.inner.threads.shutdown().await;
        drop(manager);
        nothing_runs_after_a_restart(data.path(), home.path(), &id, &child, reset_at).await;
    }

    /// GPT P0 r4: the laptop stops its child while a usage limit has it
    /// waiting for the reset (no prompt parked: the schedule would send the
    /// resume prompt). The stop disarms the pause, so nothing runs at the
    /// reset, across a restart too.
    #[tokio::test]
    async fn a_stop_during_a_usage_pause_disarms_it() {
        let data = tempfile::tempdir().expect("data");
        let home = tempfile::tempdir().expect("home");
        let reset_at = chrono::Utc::now() + chrono::Duration::seconds(3);
        let claude = rein_harness::FakeHarness::with_events(vec![
            rein_harness::HarnessEvent::LimitHit {
                reset_at: Some(reset_at),
                auto_resume: true,
            },
            rein_harness::HarnessEvent::TurnCompleted {
                status: rein_protocol::TurnStatus::Failed,
                usage: rein_protocol::Usage::default(),
            },
        ]);
        let manager = lasting_host(data.path(), home.path(), claude).await;
        let spawn = peer_spawn("api", SubagentIsolation::Shared);
        let id = spawn.subagent_id.clone();
        let state = manager
            .inner
            .spawn_for_peer(&laptop(), spawn)
            .await
            .expect("spawn");
        let child = state.view.child_thread_id.expect("child thread");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while manager
            .get(&id)
            .await
            .is_none_or(|view| view.state != SubagentState::Scheduled)
        {
            assert!(tokio::time::Instant::now() < deadline, "never paused");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let stopped = manager.cancel(&id).await.expect("stop");
        assert!(stopped.is_terminal(), "{stopped:?}");
        // The stop itself disarmed the pause, before any restart.
        let schedules = manager
            .inner
            .threads
            .meter()
            .expect("meter")
            .schedules()
            .await
            .expect("schedules");
        assert!(
            !schedules.iter().any(|schedule| schedule.thread_id == child
                && matches!(
                    schedule.state,
                    rein_protocol::ResumeState::Scheduled | rein_protocol::ResumeState::Waiting
                )),
            "the stop left the schedule armed: {schedules:?}"
        );
        manager.inner.threads.shutdown().await;
        drop(manager);
        nothing_runs_after_a_restart(data.path(), home.path(), &id, &child, reset_at).await;
    }

    /// A parent thread on this computer, for helpers a peer's child starts.
    async fn local_parent(manager: &SubagentManager, project: &Path) -> ThreadId {
        manager
            .inner
            .threads
            .create_thread(NewThread {
                thread_id: None,
                parent_thread_id: None,
                subagent_id: None,
                host: manager.inner.threads.local_host(),
                harness: rein_protocol::HarnessKind::ClaudeCode,
                agent_id: None,
                workspace_path: project.display().to_string(),
                model: "default".into(),
                prompt: "the peer's child".into(),
                attachments: Vec::new(),
                runtime_mode: RuntimeMode::FullAccess,
                reasoning_effort: None,
                fast: false,
                worktree: None,
                start_from_origin: false,
                chat: false,
                start_id: None,
            })
            .await
            .expect("parent")
            .thread_id
    }

    fn helper_request(
        parent: &ThreadId,
        host: Option<&str>,
    ) -> rein_protocol::SpawnSubagentRequest {
        rein_protocol::SpawnSubagentRequest {
            parent_thread: parent.clone(),
            task: "help".into(),
            harness: Some(rein_protocol::HarnessKind::ClaudeCode),
            host: host.map(rein_protocol::HostId::new),
            workspace: None,
            model: None,
            reasoning_effort: None,
            fast: None,
            isolation: SubagentIsolation::Shared,
            context: Default::default(),
            budget: Default::default(),
        }
    }

    /// A grant this computer vouched for the laptop's child `child`.
    fn vouched_for(manager: &SubagentManager, child: &SubagentId) -> rein_protocol::WorkGrant {
        manager
            .inner
            .vouch(
                &laptop(),
                child,
                Some(&wire::RemoteGrant {
                    client_id: "client".into(),
                    grant_ref: Some("ref-c".into()),
                }),
                RuntimeMode::FullAccess,
            )
            .expect("vouched")
    }

    /// No chains: a child running here under the laptop's grant cannot send
    /// work on to a third computer, but may still start helpers here.
    #[tokio::test]
    async fn a_peer_child_cannot_delegate_to_another_computer() {
        let (manager, _data, _home, project) =
            peer_host(super::super::SubagentOptions::default()).await;
        let _origin = origin_line(&manager, true);
        let parent = local_parent(&manager, &project).await;
        let grant = vouched_for(&manager, &SubagentId::new_uuid_v7());
        let admission = |grant: &rein_protocol::WorkGrant| rein_mcp::provider::ToolAdmission {
            turn_id: None,
            grant: Some(grant.clone()),
        };
        let error = manager
            .spawn_admitted(helper_request(&parent, Some("host_nas")), admission(&grant))
            .await
            .expect_err("no chains");
        assert!(error.to_string().contains("cannot send work on"), "{error}");
        let helper = manager
            .spawn_admitted(helper_request(&parent, None), admission(&grant))
            .await
            .expect("a helper here");
        let done = manager
            .wait(&helper.subagent_id, Duration::from_secs(10))
            .await
            .expect("wait");
        assert_eq!(done.state, SubagentState::Completed, "{done:?}");
    }

    /// A peer's child that follows up its local helper twice in one turn
    /// keeps its own grant: the helper inherits it but never owns it, so the
    /// helper's run ending leaves it open, and the child can still delegate.
    #[tokio::test]
    async fn helper_follow_ups_leave_the_peer_childs_grant_open() {
        let (manager, _data, _home, project) =
            peer_host(super::super::SubagentOptions::default()).await;
        let _origin = origin_line(&manager, true);
        let parent = local_parent(&manager, &project).await;
        let grant = vouched_for(&manager, &SubagentId::new_uuid_v7());
        let admission = || rein_mcp::provider::ToolAdmission {
            turn_id: None,
            grant: Some(grant.clone()),
        };
        let helper = manager
            .spawn_admitted(helper_request(&parent, None), admission())
            .await
            .expect("a helper");
        let id = helper.subagent_id.clone();
        manager
            .wait(&id, Duration::from_secs(10))
            .await
            .expect("first run");
        for round in ["again", "once more"] {
            manager
                .follow_up(&id, round, Some(admission()))
                .await
                .unwrap_or_else(|error| panic!("follow-up {round}: {error}"));
            let done = manager
                .wait(&id, Duration::from_secs(10))
                .await
                .expect("wait");
            assert_eq!(done.state, SubagentState::Completed, "{round}: {done:?}");
        }
        assert!(
            manager.inner.threads.grant_allows(Some(&grant)),
            "the peer child's grant is still open"
        );
        manager
            .spawn_admitted(helper_request(&parent, None), admission())
            .await
            .expect("the child can still delegate");
    }

    /// A peer's id names folders here, so a malformed one is refused before
    /// anything is made.
    #[tokio::test]
    async fn a_peer_id_that_is_not_canonical_is_refused() {
        let (manager, data, _home, _project) =
            peer_host(super::super::SubagentOptions::default()).await;
        for id in ["../../escape", "sa_../../escape", "sa_1", "sa_C:\\x"] {
            let mut spawn = peer_spawn("api", SubagentIsolation::Worktree);
            spawn.subagent_id = SubagentId::new(id);
            let error = manager
                .inner
                .spawn_for_peer(&laptop(), spawn)
                .await
                .expect_err("refused");
            assert!(matches!(error, SubagentError::Invalid(_)), "{id}: {error}");
        }
        assert!(manager.list(None, true).await.is_empty());
        assert!(!data.path().join("subagents").exists());
        assert!(!data.path().join("escape").exists());
    }

    /// Two isolated children started together in one repository each get a
    /// branch of their own.
    #[tokio::test]
    async fn two_remote_worktree_children_start_together_in_one_repository() {
        let (manager, _data, _home, project) =
            peer_host(super::super::SubagentOptions::default()).await;
        git(&project, &["init", "-q"]);
        git(&project, &["config", "user.email", "t@rein.invalid"]);
        git(&project, &["config", "user.name", "t"]);
        std::fs::write(project.join("README.md"), "x\n").expect("readme");
        git(&project, &["add", "README.md"]);
        git(&project, &["commit", "-q", "-m", "init"]);
        let origin = laptop();
        let (first, second) = tokio::join!(
            manager
                .inner
                .spawn_for_peer(&origin, peer_spawn("api", SubagentIsolation::Worktree)),
            manager
                .inner
                .spawn_for_peer(&origin, peer_spawn("api", SubagentIsolation::Worktree)),
        );
        let (first, second) = (first.expect("first"), second.expect("second"));
        assert_ne!(first.view.branch, second.view.branch);
        assert_ne!(first.view.workspace_path, second.view.workspace_path);
    }

    #[tokio::test]
    async fn a_peer_child_is_held_to_this_computers_limit() {
        let (manager, _data, _home, _project) = peer_host(super::super::SubagentOptions {
            peer_mode_ceiling: Some(RuntimeMode::AutoAcceptEdits),
            ..super::super::SubagentOptions::default()
        })
        .await;
        let state = manager
            .inner
            .spawn_for_peer(&laptop(), peer_spawn("api", SubagentIsolation::Shared))
            .await
            .expect("spawn");
        let child = state.view.child_thread_id.expect("child");
        let meta = manager
            .inner
            .threads
            .thread_meta(&child)
            .await
            .expect("child");
        assert_eq!(meta.runtime_mode, RuntimeMode::AutoAcceptEdits);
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
