//! The parent's computer: following subagents that run on other computers
//! (ADR-157).
//!
//! A parent thread delegates to another computer of the same account the way
//! T3 Code delegates to a linked environment: the child is an ordinary thread
//! there, and this daemon keeps a record of it like any other subagent. One
//! link per computer carries every request (`spawn`, `cancel`, `respond`) and
//! the pushed updates; it is opened when something needs it and kept while a
//! child there is unfinished or still owes a stop.
//!
//! When the link drops, the records say the computer is out of reach and keep
//! the last state it reported. The link retries with backoff, and on every
//! reconnect it asks for each followed child again (`watch`), so a restart of
//! either daemon or a dropped route ends in the same state as an unbroken link.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};

use chrono::Utc;
use rein_protocol::{
    AgentState, Event, HostId, Item, SpawnSubagentRequest, SubagentCredential, SubagentId,
    SubagentProgress, SubagentRemote, SubagentState, SubagentView, TurnId,
};
use rein_transport::AppFrame;
use rein_transport::client::{Client, ClientEvent};
use rein_transport::keys::DeviceIdentity;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use super::wire::{
    self, Incoming, RemoteApprovals, RemoteFollowUp, RemoteGrant, RemoteNested, RemoteRespond,
    RemoteSpawn, RemoteState, RemoteStopNested, RemoteWatch, RemoteWatched, RemoteWorkspace,
    SubagentRef, WireError,
};
use super::{Inner, Record, SubagentError, child_model, child_options, compose_prompt, short_id};
use crate::journal::ThreadMeta;
use crate::mcp_peers::{Peer, PeerDirectory};
use crate::remote::RelayDialer;
use crate::threads::{ManagerError, RemoteApprovalSink};

/// Why a link closed with nothing left to follow.
const IDLE: &str = "nothing left to follow";
/// How long a link waits for the other computer to accept the handshake.
const READY_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a spawn waits for the other computer to start the child.
const SPAWN_TIMEOUT: Duration = Duration::from_secs(90);
/// How long a stop or an answer waits.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a link rides out a dropped path before it gives the session up
/// and dials again. The transport's own default (two minutes) suits a phone;
/// a computer that restarted comes back on a new session anyway.
const RESUME_GRACE: Duration = Duration::from_secs(10);
/// How long opening a session may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// First and last delay before a dropped link is tried again.
const MIN_BACKOFF: Duration = Duration::from_millis(500);
const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// What this daemon needs to reach the account's other computers.
pub struct RemoteDial {
    /// The account's other daemons, from rein-connect.
    pub peers: Arc<PeerDirectory>,
    /// This daemon's own key, which the other computer checks.
    pub identity: DeviceIdentity,
    /// The relay socket, when rein-connect is configured.
    pub relay: Option<Arc<RelayDialer>>,
}

/// The links to other computers.
#[derive(Default)]
pub(super) struct Followers {
    dial: OnceLock<RemoteDial>,
    links: std::sync::Mutex<HashMap<HostId, Link>>,
    /// Spawns and follow-ups waiting for their answer. A `watch` must not ask for
    /// them: the other computer has no record yet and would report them missing,
    /// or still has the earlier run's.
    starting: std::sync::Mutex<std::collections::HashSet<SubagentId>>,
    /// Workflow steps running on each computer. They have no record here, but
    /// need the link as one does (ADR-152).
    workflow_steps: std::sync::Mutex<HashMap<HostId, usize>>,
}

struct Link {
    calls: mpsc::UnboundedSender<Call>,
    task: JoinHandle<()>,
}

impl Followers {
    /// Keeps the link to `host` up for a workflow step there.
    pub(super) fn hold_for_workflow(&self, host: &HostId) {
        *self.workflow_steps().entry(host.clone()).or_default() += 1;
    }

    /// Ends one [`Self::hold_for_workflow`].
    pub(super) fn release_from_workflow(&self, host: &HostId) {
        let mut steps = self.workflow_steps();
        if let Some(count) = steps.get_mut(host) {
            *count -= 1;
            if *count == 0 {
                steps.remove(host);
            }
        }
    }

    fn workflow_steps(&self) -> std::sync::MutexGuard<'_, HashMap<HostId, usize>> {
        self.workflow_steps
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Stops every link (daemon shutdown). The children keep running there.
    pub(super) fn stop(&self) {
        let links: Vec<Link> = self
            .links
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .drain()
            .map(|(_, link)| link)
            .collect();
        for link in links {
            link.task.abort();
        }
    }

    fn starting(&self) -> std::sync::MutexGuard<'_, std::collections::HashSet<SubagentId>> {
        self.starting
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(super) fn peers(&self) -> Vec<Peer> {
        self.dial
            .get()
            .map(|dial| dial.peers.peers())
            .unwrap_or_default()
    }
}

/// One request on a link.
struct Call {
    method: &'static str,
    params: Value,
    reply: oneshot::Sender<Result<Value, CallError>>,
}

/// Why a request on a link got no answer.
#[derive(Clone, Debug)]
pub(super) enum CallError {
    /// The other computer answered with a refusal.
    Refused(WireError),
    /// The request never left: the computer could not be reached.
    NotSent(String),
    /// The link dropped after the request was sent; it may have run there.
    Lost(String),
}

/// Answers a parent card's hand by sending it to the child's computer.
struct ApprovalLink(Weak<Inner>);

#[async_trait::async_trait]
impl RemoteApprovalSink for ApprovalLink {
    async fn respond(
        &self,
        subagent: &SubagentId,
        approval_id: &str,
        decision: rein_protocol::ApprovalDecision,
        option_id: Option<String>,
    ) -> Result<(), ManagerError> {
        let Some(inner) = self.0.upgrade() else {
            return Err(ManagerError::Internal("the daemon is stopping".into()));
        };
        let (host, name) = inner.remote_target(subagent).await.ok_or_else(|| {
            ManagerError::NotFound(format!("subagent {subagent} is not on another computer"))
        })?;
        let params = serde_json::to_value(RemoteRespond {
            subagent_id: subagent.clone(),
            approval_id: approval_id.to_owned(),
            decision,
            option_id,
        })
        .map_err(|error| ManagerError::Internal(error.to_string()))?;
        match inner.call(&host, "respond", params, CALL_TIMEOUT).await {
            Ok(_) => Ok(()),
            Err(CallError::Refused(error)) if error.kind == "not_found" => {
                Err(ManagerError::Refused {
                    message: format!("{name} no longer has this question: {}", error.message),
                    hint: Some("It was answered or withdrawn there.".into()),
                })
            }
            Err(CallError::Refused(error)) => Err(ManagerError::Refused {
                message: format!("{name}: {}", error.message),
                hint: None,
            }),
            Err(CallError::NotSent(reason) | CallError::Lost(reason)) => {
                Err(ManagerError::Refused {
                    message: format!("can't reach {name}: {reason}"),
                    hint: Some(format!(
                        "Answer again once {name} is back, or answer on {name} itself."
                    )),
                })
            }
        }
    }
}

impl super::SubagentManager {
    /// Lets this daemon run subagents on the account's other computers, and
    /// starts following the ones a previous run left there (ADR-157).
    pub fn attach_peers(&self, dial: RemoteDial) {
        if self.inner.followers.dial.set(dial).is_err() {
            return;
        }
        self.inner
            .threads
            .set_remote_approvals(Arc::new(ApprovalLink(Arc::downgrade(&self.inner))));
        let inner = Arc::clone(&self.inner);
        tokio::spawn(async move {
            inner.recover_moves().await;
            let hosts: Vec<HostId> = {
                let records = inner.records.lock().await;
                let mut hosts: Vec<HostId> = records
                    .values()
                    .filter(|record| needs_following(record))
                    .map(|record| record.view.host.clone())
                    .collect();
                hosts.sort();
                hosts.dedup();
                hosts
            };
            for host in hosts {
                inner.link(&host);
            }
        });
    }

    /// The account's other computers a subagent can be sent to, by name,
    /// host id and whether they are online.
    pub fn computers(&self) -> Vec<(String, HostId, bool)> {
        self.inner
            .followers
            .peers()
            .into_iter()
            .map(|peer| (peer.name, peer.host, peer.online))
            .collect()
    }
}

/// The grant identity a request to another computer carries: the client,
/// never the token family, which stays on this computer.
fn remote_grant(grant: Option<&rein_protocol::WorkGrant>) -> Option<RemoteGrant> {
    grant.map(|grant| RemoteGrant {
        client_id: grant.client_id.clone(),
        grant_ref: Some(super::wire::grant_ref(&grant.family)),
    })
}

/// Whether the link to a record's computer must stay up for it: the child
/// works, owes a stop, or a rein subagent it started there still runs (its
/// updates and approvals come over this link).
fn needs_following(record: &Record) -> bool {
    record.view.remote.is_some()
        && (!record.view.is_terminal() || record.stop_owed || descendants_active(&record.view))
}

/// Whether something the remote child started still runs: a rein subagent,
/// or one of its harness's own subagents. A background Agent keeps working
/// (and asking) after the child returned its answer, until it ends or the
/// child's session is torn down, which that computer reports as stopped.
fn descendants_active(view: &SubagentView) -> bool {
    view.remote.as_ref().is_some_and(|remote| {
        remote.subagents.iter().any(|nested| !nested.is_terminal())
            || remote
                .native_subagents
                .iter()
                .any(|native| !native.status.is_terminal())
    })
}

impl Record {
    /// Starts this record over for a follow-up on the child's computer:
    /// working again while the request is out, so the link stays up for it;
    /// the answer fills in the rest. A `watch` must not ask for it meanwhile:
    /// that computer may still report the earlier finish.
    fn replace_remote_run(&mut self, grant: Option<&rein_protocol::WorkGrant>) {
        self.replaced_run = self.view.started_at;
        self.followed_up = Some(Instant::now());
        self.view.state = SubagentState::Starting;
        self.view.agent_state = AgentState::Queued;
        self.view.finished_at = None;
        // Its result and counters are not this run's.
        self.view.result = None;
        self.view.progress = SubagentProgress::default();
        self.wake_owed = false;
        // A stop asked for the earlier run (perhaps while that computer was
        // offline) belongs to that run: the new one starts unstopped, or its
        // computer's confirmation of the grant would be refused.
        self.cancel_requested = false;
        self.sent_family = grant.map(|grant| grant.family.clone());
        self.wake_grant = grant.cloned();
        self.grant_recorded = true;
    }

    /// Whether an answer to what was `asked` then can say how the child is doing:
    /// not one that was asked before the follow-up, which is about the run it
    /// replaced. A later question is only asked on a new link, after the follow-up's
    /// ended. Its answer is that computer's word, also when it names the earlier run:
    /// the follow-up never started there.
    fn hears(&mut self, asked: Instant) -> bool {
        if self.followed_up.is_some_and(|sent| asked < sent) {
            return false;
        }
        self.replaced_run = None;
        true
    }

    /// Whether `reported` is late news of the run a follow-up replaced. After
    /// a path came back an ending is told twice, pushed and as the answer to
    /// `watch`, and a follow-up sent after the first meets the second. Each
    /// run has its own start on the child's computer.
    fn is_replaced_run(&self, reported: &SubagentView) -> bool {
        self.replaced_run.is_some() && self.replaced_run == reported.started_at
    }
}

impl Inner {
    /// The computer `host` names: by host id, machine id or name.
    pub(super) fn resolve_peer(&self, wanted: &HostId) -> Result<Peer, SubagentError> {
        let Some(dial) = self.followers.dial.get() else {
            return Err(SubagentError::Unsupported(
                "this daemon is not linked to other computers; sign in to rein-connect on both \
                 computers to delegate between them"
                    .into(),
            ));
        };
        let peers = dial.peers.peers();
        let wanted = wanted.as_str().trim();
        // An exact host or machine id first; a name only when one computer
        // has it.
        let exact = peers.iter().find(|peer| {
            peer.host.as_str() == wanted || peer.machine_id.as_deref() == Some(wanted)
        });
        let named: Vec<&Peer> = peers
            .iter()
            .filter(|peer| peer.name.eq_ignore_ascii_case(wanted))
            .collect();
        let found = match (exact, named.as_slice()) {
            (Some(peer), _) => Some(peer),
            (None, [peer]) => Some(*peer),
            (None, []) => None,
            (None, several) => {
                return Err(SubagentError::Invalid(format!(
                    "several computers on this account are named {wanted}: {}; name one by its \
                     host id",
                    several
                        .iter()
                        .map(|peer| peer.host.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )));
            }
        };
        match found {
            Some(peer) => Ok(peer.clone()),
            None => Err(SubagentError::Invalid(format!(
                "no computer named {wanted} on this account; computers: {}",
                if peers.is_empty() {
                    "none".to_owned()
                } else {
                    peers
                        .iter()
                        .map(|peer| format!("{} ({})", peer.name, peer.host))
                        .collect::<Vec<_>>()
                        .join(", ")
                }
            ))),
        }
    }

    /// The host and name of the computer a remote record's child runs on.
    async fn remote_target(&self, id: &SubagentId) -> Option<(HostId, String)> {
        let records = self.records.lock().await;
        let record = records.get(id.as_str())?;
        let remote = record.view.remote.as_ref()?;
        Some((record.view.host.clone(), remote.machine_name.clone()))
    }

    /// The link to `host`, started on first use.
    fn link(self: &Arc<Self>, host: &HostId) -> mpsc::UnboundedSender<Call> {
        let mut links = self
            .followers
            .links
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(link) = links.get(host)
            && !link.calls.is_closed()
        {
            return link.calls.clone();
        }
        let (calls, receiver) = mpsc::unbounded_channel();
        let task = tokio::spawn(run_link(Arc::downgrade(self), host.clone(), receiver));
        links.insert(
            host.clone(),
            Link {
                calls: calls.clone(),
                task,
            },
        );
        calls
    }

    /// Sends one request to `host` and waits up to `timeout` for its answer.
    pub(super) async fn call(
        self: &Arc<Self>,
        host: &HostId,
        method: &'static str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, CallError> {
        let (reply, answer) = oneshot::channel();
        if self
            .link(host)
            .send(Call {
                method,
                params,
                reply,
            })
            .is_err()
        {
            return Err(CallError::NotSent("the link stopped".into()));
        }
        match tokio::time::timeout(timeout, answer).await {
            Ok(Ok(outcome)) => outcome,
            Ok(Err(_)) => Err(CallError::Lost("the link stopped".into())),
            Err(_) => Err(CallError::Lost(format!(
                "no answer within {}s",
                timeout.as_secs()
            ))),
        }
    }

    /// Whether anything on `host` needs the link: a child to follow, a stop
    /// it owes, or a spawn waiting for its answer.
    async fn needs_link(&self, host: &HostId) -> bool {
        if self.followers.workflow_steps().contains_key(host) {
            return true;
        }
        let records = self.records.lock().await;
        records
            .values()
            .any(|record| &record.view.host == host && needs_following(record))
    }

    /// Every subagent on `host` to follow, and those owing a stop there.
    async fn follow_ids(&self, host: &HostId) -> (Vec<SubagentId>, Vec<SubagentId>) {
        let records = self.records.lock().await;
        let mut watch = Vec::new();
        let mut owed = Vec::new();
        let starting = self.followers.starting().clone();
        for record in records.values() {
            if &record.view.host != host
                || !needs_following(record)
                || starting.contains(&record.view.subagent_id)
            {
                continue;
            }
            if record.stop_owed {
                owed.push(record.view.subagent_id.clone());
            } else {
                watch.push(record.view.subagent_id.clone());
            }
        }
        (watch, owed)
    }

    /// Marks every child on `host` as in or out of reach.
    async fn set_reachable(&self, host: &HostId, reachable: bool) {
        let changed: Vec<SubagentView> = {
            let mut records = self.records.lock().await;
            let ids: Vec<_> = records
                .iter()
                .filter(|(_, record)| {
                    &record.view.host == host
                        && record
                            .view
                            .remote
                            .as_ref()
                            .is_some_and(|remote| remote.reachable != reachable)
                })
                .map(|(id, _)| id.clone())
                .collect();
            ids.iter()
                .filter_map(|id| {
                    let record = records.get_mut(id)?;
                    let remote = record.view.remote.as_mut()?;
                    remote.reachable = reachable;
                    if reachable {
                        remote.last_seen = Some(Utc::now());
                    }
                    Some(record.view.clone())
                })
                .collect()
        };
        for view in changed {
            self.broadcast(view);
        }
    }

    /// Starts a child on another computer for `request`.
    pub(super) async fn spawn_remote(
        self: &Arc<Self>,
        request: SpawnSubagentRequest,
        parent: ThreadMeta,
        depth: u32,
        settled: super::agents::Settled,
        admission: rein_mcp::provider::ToolAdmission,
    ) -> Result<SubagentView, SubagentError> {
        let wanted = request.host.clone().expect("a remote spawn names its host");
        let peer = self.resolve_peer(&wanted)?;
        if !peer.online {
            return Err(SubagentError::Conflict(format!(
                "{} is offline; start it, or run the subagent on another computer",
                peer.name
            )));
        }
        let super::agents::Settled {
            target,
            runtime_mode,
            request_hash,
        } = settled;
        let harness = target.harness;
        let task = request.task.trim().to_owned();
        let same_harness = target.same_as_parent;
        let chosen = super::capabilities::Chosen::of(&request);
        // No model named means that computer's own default (`default`), never
        // the parent's: the same harness there may offer other models, and
        // its catalogue is the one that decides. The `default` sentinel the
        // untouched delegate dialog sends names no model either.
        let model_chosen = super::names_a_model(request.model.as_deref());
        let model = child_model(request.model, &parent.model, false);
        // The other computer checks what was chosen against its own model
        // lists. With no model chosen the child runs that computer's default
        // model, so it takes that computer's own effort and speed too: the
        // parent's were picked for the parent's model, which the default
        // there may not offer.
        let (reasoning_effort, fast) = child_options(
            request.reasoning_effort.clone(),
            request.fast,
            (&parent.reasoning_effort, parent.fast),
            same_harness && model_chosen,
        );
        // The files a files context names are read here, from the parent's
        // workspace, and travel as text: the other computer never opens a
        // path from this one.
        let prompt = super::launch::with_role(
            compose_prompt(&task, &request.context, &parent.workspace_path)?,
            &request.launch,
        );
        // The child inherits this turn's mode, or the stricter one its
        // caller chose. The other computer cannot
        // check this computer's sign-ins: a grant is checked here before it
        // is sent, only its client and an opaque reference travel, and that
        // computer asks this one to confirm it before admitting work under it
        // (ADR-157).
        if !self.threads.grant_allows(admission.grant.as_ref()) {
            return Err(SubagentError::Conflict(super::REVOKED_GRANT.into()));
        }
        let grant = remote_grant(admission.grant.as_ref());
        let workspace = self
            .workspace_hints(&parent.workspace_path, request.workspace.clone())
            .await;
        let subagent_id = SubagentId::new_uuid_v7();
        let now = Utc::now();
        let view = SubagentView {
            subagent_id: subagent_id.clone(),
            parent_thread_id: request.parent_thread.clone(),
            child_thread_id: None,
            task: task.clone(),
            harness,
            host: peer.host.clone(),
            model: model.clone(),
            isolation: request.isolation,
            workspace_path: String::new(),
            branch: None,
            depth,
            state: SubagentState::Starting,
            agent_state: AgentState::Queued,
            progress: SubagentProgress::default(),
            budget: request.budget.clone(),
            context: request.context.clone(),
            credential: SubagentCredential {
                label: format!("{}'s sign-in", peer.name),
                shared_with_parent: false,
            },
            created_at: now,
            started_at: None,
            finished_at: None,
            result: None,
            remote: Some(SubagentRemote {
                machine_id: peer.machine_id.clone(),
                machine_name: peer.name.clone(),
                reachable: false,
                last_seen: None,
                native_subagents: Vec::new(),
                subagents: Vec::new(),
            }),
            nested: None,
            launch: request.launch.clone(),
        };
        let limit = self.active_limit().await;
        {
            let mut records = self.records.lock().await;
            // This computer decides how many its threads run at once, wherever
            // they run (ADR-273). The record takes the place under this lock.
            self.check_place(&records, &request.parent_thread, limit)?;
            records.insert(
                subagent_id.as_str().to_owned(),
                Record {
                    view,
                    created: std::time::Instant::now(),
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
                    origin: None,
                    stop_owed: false,
                    token_base: 0,
                    run_since: None,
                    run_grant: None,
                    sent_family: admission.grant.as_ref().map(|grant| grant.family.clone()),
                    replaced_run: None,
                    followed_up: None,
                    run_from: None,
                    wake_owed: false,
                    continuing_until: None,
                    waiting: false,
                    unowed_since: None,
                    answered: false,
                    wake_grant: admission.grant.clone(),
                    grant_recorded: true,
                    request_hash,
                },
            );
        }
        self.persist_id(subagent_id.as_str()).await;
        // Checked again now that the record names the grant: a revoke that
        // landed in between is seen here; one after it is seen when that
        // computer asks this one to confirm the grant (ADR-157).
        if !self.threads.grant_allows(admission.grant.as_ref()) {
            self.forget(&subagent_id).await;
            return Err(SubagentError::Conflict(super::REVOKED_GRANT.into()));
        }

        let spawn = RemoteSpawn {
            subagent_id: subagent_id.clone(),
            parent_thread_id: request.parent_thread.clone(),
            task,
            prompt,
            harness,
            model,
            isolation: request.isolation,
            context: request.context,
            budget: request.budget,
            runtime_mode,
            grant,
            reasoning_effort,
            fast,
            chosen,
            launch: request.launch,
            parent_depth: depth.saturating_sub(1),
            workspace,
        };
        let params = serde_json::to_value(&spawn)
            .map_err(|error| SubagentError::Internal(error.to_string()))?;
        self.followers.starting().insert(subagent_id.clone());
        let outcome = self.call(&peer.host, "spawn", params, SPAWN_TIMEOUT).await;
        self.followers.starting().remove(&subagent_id);
        match outcome {
            Ok(value) => {
                let state: RemoteState = serde_json::from_value(value).map_err(|error| {
                    SubagentError::Internal(format!(
                        "{} answered the spawn with something unreadable: {error}",
                        peer.name
                    ))
                })?;
                // The link may have applied newer pushes already (they are
                // read in order there); the answer only fills a record
                // that is still waiting for it. Its hands arrive as a push.
                let fresh = {
                    let records = self.records.lock().await;
                    records
                        .get(subagent_id.as_str())
                        .is_some_and(|record| record.view.child_thread_id.is_none())
                };
                if fresh {
                    self.apply_remote_view(state.view, state.nested).await;
                }
                let view = self.announce_remote_spawn(&subagent_id, &admission).await;
                view.ok_or_else(|| {
                    SubagentError::Internal("the subagent record went missing".into())
                })
            }
            Err(CallError::Refused(error)) => {
                self.forget(&subagent_id).await;
                Err(error.into_error(&peer.name))
            }
            Err(CallError::NotSent(reason)) => {
                self.forget(&subagent_id).await;
                Err(SubagentError::Conflict(format!(
                    "can't reach {}: {reason}",
                    peer.name
                )))
            }
            Err(CallError::Lost(reason)) => {
                // The request may have started the child there. The record
                // stays, and the next `watch` on that link says whether it did.
                self.announce_remote_spawn(&subagent_id, &admission).await;
                Err(SubagentError::Conflict(format!(
                    "lost the link to {} while it started the subagent ({reason}); it is tracked \
                     as {subagent_id}, and get_subagent_status says whether it started",
                    peer.name
                )))
            }
        }
    }

    /// Drops a record that never started.
    async fn forget(&self, id: &SubagentId) {
        self.records.lock().await.remove(id.as_str());
        let _ = self.store.remove(id.as_str()).await;
    }

    /// Delivers the delegation row to the parent, as a local spawn does.
    async fn announce_remote_spawn(
        &self,
        id: &SubagentId,
        admission: &rein_mcp::provider::ToolAdmission,
    ) -> Option<SubagentView> {
        let view = {
            let records = self.records.lock().await;
            records.get(id.as_str())?.view.clone()
        };
        let parent_turn = admission
            .turn_id
            .clone()
            .unwrap_or_else(TurnId::new_uuid_v7);
        let wire = vec![
            Event::ItemCompleted {
                thread_id: view.parent_thread_id.clone(),
                turn_id: parent_turn,
                item: Item::Delegated {
                    item_id: format!("item_delegated_{}", short_id(id.as_str())),
                    subagent_id: id.clone(),
                    thread_id: view.child_thread_id.clone(),
                    task: view.task.clone(),
                    harness: view.harness,
                    host: view.host.clone(),
                    model: view.model.clone(),
                    state: view.state,
                    agent_state: view.agent_state,
                },
                at: None,
            },
            Event::SubagentSpawned {
                parent_thread_id: view.parent_thread_id.clone(),
                subagent: view.clone(),
            },
        ];
        if let Err(error) = self
            .threads
            .append_wire_only(&view.parent_thread_id, wire)
            .await
        {
            tracing::warn!(%error, "could not append the remote subagent spawn row");
        }
        self.broadcast(view.clone());
        Some(view)
    }

    /// What the other computer needs to pick the child's folder.
    async fn workspace_hints(
        &self,
        parent_workspace: &str,
        requested: Option<String>,
    ) -> RemoteWorkspace {
        let workspace = std::path::PathBuf::from(parent_workspace);
        let home = match self.projects.get() {
            Some(projects) => Some(projects.home().to_path_buf()),
            None => dirs::home_dir(),
        };
        let (repo, home_relative) = tokio::task::spawn_blocking(move || {
            let repo = crate::projects::repo::repo_key(&workspace);
            let canonical = std::fs::canonicalize(&workspace).unwrap_or(workspace);
            let home_relative = home
                .map(|home| std::fs::canonicalize(&home).unwrap_or(home))
                .and_then(|home| {
                    canonical
                        .strip_prefix(home)
                        .ok()
                        .map(|path| path.to_owned())
                })
                .filter(|relative| !relative.as_os_str().is_empty())
                .map(|relative| {
                    relative
                        .components()
                        .map(|part| part.as_os_str().to_string_lossy().into_owned())
                        .collect::<Vec<_>>()
                        .join("/")
                });
            (repo, home_relative)
        })
        .await
        .unwrap_or_default();
        RemoteWorkspace {
            requested: requested
                .map(|requested| requested.trim().to_owned())
                .filter(|requested| !requested.is_empty()),
            repo,
            home_relative,
        }
    }

    /// Hands a finished child on another computer a follow-up message there.
    pub(super) async fn follow_up_remote(
        self: &Arc<Self>,
        id: &SubagentId,
        message: String,
        authority: super::followup::RunAuthority,
    ) -> Result<SubagentView, SubagentError> {
        let limit = self.active_limit().await;
        let (host, name, previous) = {
            let mut records = self.records.lock().await;
            let record = records
                .get(id.as_str())
                .ok_or_else(|| SubagentError::NotFound(format!("subagent {id} does not exist")))?;
            let name = record
                .view
                .remote
                .as_ref()
                .map(|remote| remote.machine_name.clone())
                .unwrap_or_default();
            if !record.view.is_terminal() {
                return Err(SubagentError::Conflict(format!(
                    "subagent {id} is still working; wait for it to finish or cancel it before \
                     following up"
                )));
            }
            if record.stop_owed {
                return Err(SubagentError::Conflict(format!(
                    "{name} has not confirmed this subagent's stop yet; follow up once {name} is \
                     back"
                )));
            }
            // The new run takes its place under this lock (ADR-273); a rollback
            // below gives it back with the earlier record.
            self.check_place(&records, &record.view.parent_thread_id, limit)?;
            let previous = record.clone();
            let record = records.get_mut(id.as_str()).expect("read above");
            // A rollback below puts the earlier record back, flags and all.
            record.replace_remote_run(authority.grant.as_ref());
            self.followers.starting().insert(id.clone());
            (record.view.host.clone(), name, previous)
        };
        // As for a spawn: a revoke now is seen here, or when that computer
        // asks this one to confirm the grant.
        if !self.threads.grant_allows(authority.grant.as_ref()) {
            self.records
                .lock()
                .await
                .insert(id.as_str().to_owned(), previous);
            self.followers.starting().remove(id);
            return Err(SubagentError::Conflict(super::REVOKED_GRANT.into()));
        }
        let params = serde_json::to_value(RemoteFollowUp {
            subagent_id: id.clone(),
            message,
            runtime_mode: authority.mode,
            grant: remote_grant(authority.grant.as_ref()),
        })
        .map_err(|error| SubagentError::Internal(error.to_string()))?;
        // The answer counts however late it comes, until the link ends: the child's
        // worktree may have to be checked out again first.
        let (inner, child, computer) = (Arc::clone(self), id.clone(), name.clone());
        let (tell, told) = oneshot::channel();
        tokio::spawn(async move {
            let outcome = inner.call(&host, "follow_up", params, Duration::MAX).await;
            let late = tell.is_closed();
            let taken = inner.followed_up(&child, &computer, outcome, previous, late);
            let _ = tell.send(taken.await);
        });
        match tokio::time::timeout(CALL_TIMEOUT, told).await {
            Ok(taken) => taken.unwrap_or_else(|_| {
                Err(SubagentError::Internal("the follow-up was dropped".into()))
            }),
            Err(_) => {
                self.persist_id(id.as_str()).await;
                Err(SubagentError::Conflict(format!(
                    "{name} has not answered the follow-up yet; get_subagent_status says whether \
                     it continued"
                )))
            }
        }
    }

    /// Takes the answer to a follow-up. `late` says that nobody waits for it any
    /// more, so a follow-up that never started ends the record with the reason.
    async fn followed_up(
        &self,
        id: &SubagentId,
        name: &str,
        outcome: Result<Value, CallError>,
        previous: Record,
        late: bool,
    ) -> Result<SubagentView, SubagentError> {
        self.followers.starting().remove(id);
        let refused = match outcome {
            Ok(value) => {
                let state: RemoteState = serde_json::from_value(value).map_err(|error| {
                    SubagentError::Internal(format!(
                        "{name} answered the follow-up with something unreadable: {error}"
                    ))
                })?;
                self.apply_remote_state(state).await;
                let view = {
                    let records = self.records.lock().await;
                    records.get(id.as_str()).map(|record| record.view.clone())
                }
                .ok_or_else(|| {
                    SubagentError::Internal("the subagent record went missing".into())
                })?;
                // The parent's line reads as working again, durably.
                if let Err(error) = self
                    .threads
                    .append_wire_only(
                        &view.parent_thread_id,
                        vec![Event::SubagentSpawned {
                            parent_thread_id: view.parent_thread_id.clone(),
                            subagent: view.clone(),
                        }],
                    )
                    .await
                {
                    tracing::warn!(%error, "could not record the remote follow-up on its parent");
                }
                return Ok(view);
            }
            Err(CallError::Refused(error)) => error.into_error(name),
            Err(CallError::NotSent(reason)) => {
                SubagentError::Conflict(format!("can't reach {name}: {reason}"))
            }
            Err(CallError::Lost(reason)) => {
                // It may have reached that computer; the next `watch` says.
                self.persist_id(id.as_str()).await;
                return Err(SubagentError::Conflict(format!(
                    "lost the link to {name} while it took the follow-up ({reason}); \
                     get_subagent_status says whether it continued"
                )));
            }
        };
        if late {
            let reason = format!("the follow-up did not start: {refused}");
            self.end_here(id, SubagentState::Failed, reason, false)
                .await;
        } else {
            self.records
                .lock()
                .await
                .insert(id.as_str().to_owned(), previous);
            self.persist_id(id.as_str()).await;
        }
        Err(refused)
    }

    /// Takes the answer to a `watch` that was `asked` then.
    async fn apply_watched(&self, answer: Value, asked: Instant) {
        let Ok(watched) = serde_json::from_value::<RemoteWatched>(answer) else {
            return;
        };
        for state in watched.subagents {
            if self.hears(&state.view.subagent_id, asked).await {
                self.apply_remote_state(state).await;
            }
        }
        for id in watched.missing {
            if self.hears(&id, asked).await {
                self.missing_there(&id).await;
            }
        }
    }

    /// [`Record::hears`] of the record `id`.
    async fn hears(&self, id: &SubagentId, asked: Instant) -> bool {
        let mut records = self.records.lock().await;
        records
            .get_mut(id.as_str())
            .is_some_and(|record| record.hears(asked))
    }

    /// Stops a subagent nested in a child on another computer, there.
    pub(super) async fn stop_nested_remote(
        self: &Arc<Self>,
        id: &SubagentId,
        nested_id: &str,
    ) -> Result<(), SubagentError> {
        let (host, name) = self.remote_target(id).await.ok_or_else(|| {
            SubagentError::NotFound(format!("subagent {id} is not on another computer"))
        })?;
        let params = serde_json::to_value(RemoteStopNested {
            subagent_id: id.clone(),
            nested_id: nested_id.to_owned(),
        })
        .map_err(|error| SubagentError::Internal(error.to_string()))?;
        match self.call(&host, "stop_nested", params, CALL_TIMEOUT).await {
            Ok(_) => Ok(()),
            Err(CallError::Refused(error)) => Err(error.into_error(&name)),
            Err(CallError::NotSent(reason) | CallError::Lost(reason)) => Err(
                SubagentError::Conflict(format!("can't reach {name}: {reason}")),
            ),
        }
    }

    /// Stops a child on another computer.
    pub(super) async fn cancel_remote(
        self: &Arc<Self>,
        id: &SubagentId,
    ) -> Result<SubagentView, SubagentError> {
        let (host, name, terminal) = {
            let records = self.records.lock().await;
            let record = records
                .get(id.as_str())
                .ok_or_else(|| SubagentError::NotFound(format!("subagent {id} does not exist")))?;
            let remote = record.view.remote.as_ref().expect("a remote record");
            (
                record.view.host.clone(),
                remote.machine_name.clone(),
                record.view.is_terminal(),
            )
        };
        if !terminal {
            let params = serde_json::to_value(SubagentRef {
                subagent_id: id.clone(),
            })
            .map_err(|error| SubagentError::Internal(error.to_string()))?;
            match self.call(&host, "cancel", params, CALL_TIMEOUT).await {
                Ok(value) => {
                    if let Ok(state) = serde_json::from_value::<RemoteState>(value) {
                        self.apply_remote_state(state).await;
                    }
                }
                Err(CallError::Refused(error)) if error.kind == "not_found" => {
                    self.end_here(
                        id,
                        SubagentState::Cancelled,
                        format!("{name} has no record of this subagent"),
                        false,
                    )
                    .await;
                }
                Err(CallError::Refused(error)) => return Err(error.into_error(&name)),
                Err(CallError::NotSent(reason) | CallError::Lost(reason)) => {
                    // Stopped here at once; the stop reaches that computer as
                    // soon as the link is back (T3 Code's owed stop).
                    self.end_here(
                        id,
                        SubagentState::Cancelled,
                        format!(
                            "stopped here while {name} was out of reach ({reason}); it is \
                             stopped there once {name} answers"
                        ),
                        true,
                    )
                    .await;
                }
            }
        }
        let records = self.records.lock().await;
        records
            .get(id.as_str())
            .map(|record| record.view.clone())
            .ok_or_else(|| SubagentError::NotFound(format!("subagent {id} does not exist")))
    }

    /// Ends a remote record on this side without its computer's word.
    async fn end_here(&self, id: &SubagentId, state: SubagentState, reason: String, owed: bool) {
        let ended = {
            let mut records = self.records.lock().await;
            let Some(record) = records.get_mut(id.as_str()) else {
                return;
            };
            if record.view.is_terminal() {
                false
            } else {
                record.view.state = state;
                record.view.agent_state = match state {
                    SubagentState::Failed => AgentState::Error,
                    _ => AgentState::Idle,
                };
                record.view.finished_at = Some(Utc::now());
                record.view.progress.current = None;
                let mut result = record.view.result.clone().unwrap_or_default();
                result.error = Some(reason);
                record.view.result = Some(result);
                record.cancel_requested = state == SubagentState::Cancelled;
                record.stop_owed = owed;
                // Owed with the terminal state, as in `apply_remote_view`.
                record.wake_owed = record.origin.is_none() && super::owes_wake(state);
                true
            }
        };
        self.persist_id(id.as_str()).await;
        if ended {
            self.finish_remote(id).await;
        }
    }

    /// Takes a state the child's computer reported.
    async fn apply_remote_state(&self, state: RemoteState) {
        let id = state.view.subagent_id.clone();
        if !self.apply_remote_view(state.view, state.nested).await {
            return;
        }
        self.apply_remote_approvals(RemoteApprovals {
            subagent_id: id,
            approvals: state.approvals,
        })
        .await;
    }

    /// Folds the child's record on its computer into this one, with the
    /// subagents it runs itself when that computer reported them. `false` for
    /// one that says nothing about the current run.
    async fn apply_remote_view(
        &self,
        reported: SubagentView,
        nested: Option<RemoteNested>,
    ) -> bool {
        let id = reported.subagent_id.clone();
        let (view, finished, settled_after) = {
            let mut records = self.records.lock().await;
            let Some(record) = records.get_mut(id.as_str()) else {
                return false;
            };
            if record.is_replaced_run(&reported) {
                return false;
            }
            let was_terminal = record.view.is_terminal();
            let Some(remote) = record.view.remote.as_mut() else {
                return false;
            };
            remote.reachable = true;
            remote.last_seen = Some(Utc::now());
            if let Some(nested) = nested {
                remote.native_subagents = nested.native_subagents;
                remote.subagents = nested.subagents;
            }
            if record.view.is_terminal() {
                // Ended here first (a stop while out of reach): that is the
                // outcome the parent saw. The computer's terminal word only
                // settles the stop it owed.
                if reported.is_terminal() {
                    record.stop_owed = false;
                    // Which run that was, for a follow-up to it.
                    record.view.started_at = reported.started_at.or(record.view.started_at);
                }
                // Its own subagents may still be running and asking; once
                // the last one ends, their cards come down.
                (
                    record.view.clone(),
                    false,
                    was_terminal && !descendants_active(&record.view),
                )
            } else {
                let elapsed = record.view.progress.elapsed_ms;
                let view = &mut record.view;
                view.child_thread_id = reported.child_thread_id;
                view.state = reported.state;
                view.agent_state = reported.agent_state;
                view.progress = SubagentProgress {
                    elapsed_ms: elapsed.max(reported.progress.elapsed_ms),
                    ..reported.progress
                };
                view.model = reported.model;
                view.workspace_path = reported.workspace_path;
                view.branch = reported.branch;
                view.budget = reported.budget;
                view.credential = reported.credential;
                view.started_at = reported.started_at;
                view.finished_at = reported.finished_at;
                view.result = reported.result;
                let finished = view.is_terminal();
                if finished {
                    // Stamped by this computer's clock: the wake's settle
                    // must not wait out the other computer's skew.
                    view.finished_at = Some(Utc::now());
                    // Owed under the same lock that makes it terminal, so a
                    // result read and the wake never both deliver (ADR-225).
                    record.wake_owed =
                        record.origin.is_none() && super::owes_wake(record.view.state);
                }
                (record.view.clone(), finished, false)
            }
        };
        self.persist_id(id.as_str()).await;
        let parent = view.parent_thread_id.clone();
        self.broadcast(view);
        if finished {
            self.finish_remote(&id).await;
        } else if settled_after {
            let _ = self.threads.sync_remote_approvals(&parent, &id, &[]).await;
        }
        true
    }

    /// Shows the child's waiting hands on the parent's card.
    async fn apply_remote_approvals(&self, approvals: RemoteApprovals) {
        let (parent, settled) = {
            let records = self.records.lock().await;
            let Some(record) = records.get(approvals.subagent_id.as_str()) else {
                return;
            };
            if record.view.remote.is_none() {
                return;
            }
            (
                record.view.parent_thread_id.clone(),
                record.view.is_terminal() && !descendants_active(&record.view),
            )
        };
        // A finished child's own hands came down there; what remains are its
        // still-running subagents', which keep asking on the parent's card.
        let cues = if settled {
            Vec::new()
        } else {
            approvals.approvals
        };
        if let Err(error) = self
            .threads
            .sync_remote_approvals(&parent, &approvals.subagent_id, &cues)
            .await
        {
            tracing::debug!(%error, "could not show a remote subagent's approvals");
        }
    }

    /// The child reached its end: the parent's journal hears it once, and
    /// its hands come down.
    async fn finish_remote(&self, id: &SubagentId) {
        let view = {
            let records = self.records.lock().await;
            let Some(record) = records.get(id.as_str()) else {
                return;
            };
            record.view.clone()
        };
        let parent = view.parent_thread_id.clone();
        if !descendants_active(&view) {
            let _ = self.threads.sync_remote_approvals(&parent, id, &[]).await;
        }
        if let Err(error) = self
            .threads
            .append_wire_only(
                &parent,
                vec![Event::SubagentFinished {
                    parent_thread_id: parent.clone(),
                    subagent: view,
                }],
            )
            .await
        {
            tracing::warn!(%error, "could not append the remote subagent finish row");
        }
    }

    /// A followed child its computer has no record of.
    async fn missing_there(&self, id: &SubagentId) {
        let (name, owed) = {
            let mut records = self.records.lock().await;
            let Some(record) = records.get_mut(id.as_str()) else {
                return;
            };
            let name = record
                .view
                .remote
                .as_ref()
                .map(|remote| remote.machine_name.clone())
                .unwrap_or_default();
            let owed = record.stop_owed;
            record.stop_owed = false;
            (name, owed)
        };
        if owed {
            self.persist_id(id.as_str()).await;
            return;
        }
        self.end_here(
            id,
            SubagentState::Failed,
            format!("{name} has no record of this subagent; it never started there"),
            false,
        )
        .await;
    }
}

/// Follows one computer: connects when something needs it, resyncs, serves
/// requests, and retries with backoff when the link drops.
async fn run_link(inner: Weak<Inner>, host: HostId, mut calls: mpsc::UnboundedReceiver<Call>) {
    let mut queued: Vec<Call> = Vec::new();
    let mut backoff = MIN_BACKOFF;
    loop {
        let Some(this) = inner.upgrade() else {
            return;
        };
        if this.closed.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let Some(dial) = this.followers.dial.get() else {
            return;
        };
        if !this.needs_link(&host).await && queued.is_empty() {
            drop(this);
            match calls.recv().await {
                Some(call) => {
                    queued.push(call);
                    continue;
                }
                None => return,
            }
        }
        let mut peers_changed = dial.peers.subscribe();
        peers_changed.borrow_and_update();
        let peer = dial
            .peers
            .peers()
            .into_iter()
            .find(|peer| peer.host == host);
        let connected = match &peer {
            None => Err("it is no longer one of this account's computers".to_owned()),
            Some(peer) if !peer.online => Err("it is offline".to_owned()),
            Some(peer) => connect(peer, dial).await,
        };
        let reason = match connected {
            Ok(mut client) => {
                backoff = MIN_BACKOFF;
                drop(this);
                let peer = peer.clone().expect("connected to a known peer");
                let reason = session(
                    &inner,
                    &host,
                    &peer,
                    &mut peers_changed,
                    &mut client,
                    &mut calls,
                    &mut queued,
                )
                .await;
                client.close().await;
                reason
            }
            Err(reason) => {
                drop(this);
                reason
            }
        };
        tracing::debug!(peer = %host, %reason, "a subagent link is down");
        for call in queued.drain(..) {
            let _ = call.reply.send(Err(CallError::NotSent(reason.clone())));
        }
        let Some(this) = inner.upgrade() else {
            return;
        };
        if reason == IDLE {
            continue;
        }
        this.set_reachable(&host, false).await;
        drop(this);
        tokio::select! {
            _ = tokio::time::sleep(backoff) => {}
            _ = peers_changed.changed() => {}
            call = calls.recv() => match call {
                Some(call) => queued.push(call),
                None => return,
            },
        }
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
}

/// Opens a session to `peer` and waits for it to accept the conversation.
async fn connect(peer: &Peer, dial: &RemoteDial) -> Result<Client, String> {
    let paths = crate::mcp_peers::peer_paths(peer, dial.relay.as_ref());
    if paths.is_empty() {
        return Err("it has no address this computer can reach".into());
    }
    let session_id: [u8; rein_transport::wire::SESSION_ID_LEN] = rand::random();
    let mut engine = rein_transport::engine::EngineConfig::new(
        session_id,
        dial.identity.clone(),
        peer.noise_public,
    );
    engine.resume_grace_ms = RESUME_GRACE.as_millis() as u64;
    let mut client = Client::connect(rein_transport::client::ClientConfig::new(engine, paths))
        .map_err(|error| error.to_string())?;
    let established = tokio::time::timeout(CONNECT_TIMEOUT, async {
        loop {
            match client.recv().await {
                Some(ClientEvent::Established(_)) => return Ok(()),
                Some(ClientEvent::Closed { reason }) => return Err(reason),
                Some(_) => {}
                None => return Err("the link stopped while connecting".to_owned()),
            }
        }
    })
    .await;
    match established {
        Ok(Ok(())) => {}
        Ok(Err(reason)) => return Err(reason),
        Err(_) => {
            client.close().await;
            return Err("timed out connecting".into());
        }
    }
    client
        .send(AppFrame::text(wire::handshake()))
        .await
        .map_err(|error| error.to_string())?;
    let ready = tokio::time::timeout(READY_TIMEOUT, async {
        loop {
            match client.recv().await {
                Some(ClientEvent::Frame(frame)) => {
                    let Some(value) = frame
                        .as_text()
                        .and_then(|text| serde_json::from_str::<Value>(text).ok())
                    else {
                        continue;
                    };
                    if value.get("ready").and_then(Value::as_str) == Some(wire::HANDSHAKE) {
                        return Ok(());
                    }
                    if let Some(error) = value.get("error") {
                        let message = error
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("it refused this computer");
                        return Err(message.to_owned());
                    }
                }
                Some(ClientEvent::Closed { .. }) | None => {
                    return Err(
                        "it runs a rein that cannot run subagents for other computers; update it"
                            .to_owned(),
                    );
                }
                Some(_) => {}
            }
        }
    })
    .await;
    match ready {
        Ok(Ok(())) => Ok(client),
        Ok(Err(reason)) => {
            client.close().await;
            Err(reason)
        }
        Err(_) => {
            client.close().await;
            Err("it did not answer".into())
        }
    }
}

/// What an answer on the link is for.
enum Waiter {
    Call(oneshot::Sender<Result<Value, CallError>>),
    /// When it was asked.
    Watch(Instant),
    OwedStop(SubagentId),
}

/// Asks for every followed child again, and sends every owed stop: the
/// first thing a link does, and again after a path came back.
async fn resync(
    inner: &Weak<Inner>,
    host: &HostId,
    client: &Client,
    next_id: &mut u64,
    waiting: &mut HashMap<u64, Waiter>,
) -> Result<(), String> {
    let Some(this) = inner.upgrade() else {
        return Err("the daemon is stopping".into());
    };
    this.set_reachable(host, true).await;
    // Before the records are read: a follow-up can come in between.
    let asked = Instant::now();
    let (watch, owed) = this.follow_ids(host).await;
    drop(this);
    let mut first: Vec<(&'static str, Value, Waiter)> = Vec::new();
    if !watch.is_empty() {
        let params = serde_json::to_value(RemoteWatch {
            subagent_ids: watch,
        })
        .unwrap_or(Value::Null);
        first.push(("watch", params, Waiter::Watch(asked)));
    }
    for id in owed {
        first.push(("cancel", json!({ "subagent_id": id }), Waiter::OwedStop(id)));
    }
    for (method, params, waiter) in first {
        if client
            .send(AppFrame::text(wire::request(*next_id, method, params)))
            .await
            .is_err()
        {
            return Err("the link closed".into());
        }
        waiting.insert(*next_id, waiter);
        *next_id += 1;
    }
    Ok(())
}

/// Serves one connected link until it drops; returns why it did.
async fn session(
    inner: &Weak<Inner>,
    host: &HostId,
    peer: &Peer,
    peers_changed: &mut tokio::sync::watch::Receiver<u64>,
    client: &mut Client,
    calls: &mut mpsc::UnboundedReceiver<Call>,
    queued: &mut Vec<Call>,
) -> String {
    let mut next_id = 1u64;
    let mut waiting: HashMap<u64, Waiter> = HashMap::new();
    if let Err(reason) = resync(inner, host, client, &mut next_id, &mut waiting).await {
        return reason;
    }
    let mut online = true;
    for call in queued.drain(..) {
        if call.method == "thread_move"
            && call.params["computer"].as_str() != peer.machine_id.as_deref()
        {
            let _ = call
                .reply
                .send(Err(CallError::NotSent("the computer changed".into())));
            continue;
        }
        if client
            .send(AppFrame::text(wire::request(
                next_id,
                call.method,
                call.params,
            )))
            .await
            .is_err()
        {
            let _ = call
                .reply
                .send(Err(CallError::NotSent("the link closed".into())));
            continue;
        }
        waiting.insert(next_id, Waiter::Call(call.reply));
        next_id += 1;
    }
    let reason = loop {
        tokio::select! {
            call = calls.recv() => {
                let Some(call) = call else { break "the daemon is stopping".to_owned() };
                if call.method == "thread_move" && call.params["computer"].as_str() != peer.machine_id.as_deref() {
                    let _ = call.reply.send(Err(CallError::NotSent("the computer changed".into())));
                    continue;
                }
                let frame = wire::request(next_id, call.method, call.params);
                if client.send(AppFrame::text(frame)).await.is_err() {
                    let _ = call.reply.send(Err(CallError::NotSent("the link closed".into())));
                    break "the link closed".to_owned();
                }
                waiting.insert(next_id, Waiter::Call(call.reply));
                next_id += 1;
            }
            event = client.recv() => match event {
                Some(ClientEvent::Frame(frame)) => {
                    let Some(this) = inner.upgrade() else { break "the daemon is stopping".to_owned() };
                    let Some(incoming) = frame.as_text().and_then(wire::parse) else { continue };
                    if let Some(reply) = handle(&this, host, &mut waiting, incoming).await
                        && client.send(AppFrame::text(reply)).await.is_err()
                    {
                        break "the link closed".to_owned();
                    }
                    // Every child there finished and nothing is asked: the
                    // link closes until something needs it again.
                    if waiting.is_empty() && calls.is_empty() && !this.needs_link(host).await {
                        break IDLE.to_owned();
                    }
                }
                Some(ClientEvent::Closed { reason }) => break reason,
                Some(ClientEvent::Status(status)) => {
                    let now_online = status.state == rein_protocol::TransportSessionState::Online;
                    if now_online == online {
                        continue;
                    }
                    online = now_online;
                    if online {
                        // A path came back: what happened meanwhile is asked
                        // for again rather than trusted to have arrived.
                        if let Err(reason) =
                            resync(inner, host, client, &mut next_id, &mut waiting).await
                        {
                            break reason;
                        }
                    } else if let Some(this) = inner.upgrade() {
                        this.set_reachable(host, false).await;
                    }
                }
                Some(_) => {}
                None => break "the link stopped".to_owned(),
            },
            changed = peers_changed.changed() => {
                if changed.is_err() {
                    break "the daemon is stopping".to_owned();
                }
                let Some(this) = inner.upgrade() else { break "the daemon is stopping".to_owned() };
                let now = this
                    .followers
                    .peers()
                    .into_iter()
                    .find(|candidate| &candidate.host == host);
                // A computer that moved (a new address, a new key) or left
                // the account is dialled again from scratch.
                if now.as_ref() != Some(peer) {
                    break "the computer's details changed".to_owned();
                }
            }
        }
    };
    for (_, waiter) in waiting.drain() {
        if let Waiter::Call(reply) = waiter {
            let _ = reply.send(Err(CallError::Lost(reason.clone())));
        }
    }
    reason
}

/// Takes one frame from the child's computer; returns the answer to send
/// when it asked this computer something.
async fn handle(
    this: &Arc<Inner>,
    host: &HostId,
    waiting: &mut HashMap<u64, Waiter>,
    incoming: Incoming,
) -> Option<String> {
    match incoming {
        Incoming::Response { id, outcome } => match waiting.remove(&id) {
            Some(Waiter::Call(reply)) => {
                let _ = reply.send(outcome.map_err(CallError::Refused));
            }
            Some(Waiter::Watch(asked)) => {
                if let Ok(answer) = outcome {
                    this.apply_watched(answer, asked).await;
                }
            }
            Some(Waiter::OwedStop(subagent)) => match outcome {
                Ok(value) => {
                    if let Ok(state) = serde_json::from_value::<RemoteState>(value) {
                        this.apply_remote_state(state).await;
                    }
                    this.settle_owed(&subagent).await;
                }
                Err(error) if error.kind == "not_found" => this.settle_owed(&subagent).await,
                Err(error) => {
                    tracing::debug!(subagent = %subagent, message = %error.message, "an owed stop was refused");
                }
            },
            None => {}
        },
        Incoming::Notification { method, params } => match method.as_str() {
            "updated" => {
                if let Some(view) = params
                    .get("view")
                    .cloned()
                    .and_then(|view| serde_json::from_value::<SubagentView>(view).ok())
                {
                    let nested = params
                        .get("nested")
                        .cloned()
                        .and_then(|nested| serde_json::from_value::<RemoteNested>(nested).ok());
                    this.apply_remote_view(view, nested).await;
                }
            }
            "approvals" => {
                if let Ok(approvals) = serde_json::from_value::<RemoteApprovals>(params) {
                    this.apply_remote_approvals(approvals).await;
                }
            }
            _ => {}
        },
        Incoming::Request { id, method, params } => {
            let outcome = match method.as_str() {
                "confirm_grant" => {
                    match serde_json::from_value::<super::wire::RemoteConfirm>(params) {
                        Ok(asked) => {
                            let allowed = this.confirm_for_peer(host, &asked).await;
                            Ok(json!({ "allowed": allowed }))
                        }
                        Err(error) => Err(WireError {
                            kind: "invalid".into(),
                            message: format!("a malformed confirmation request: {error}"),
                        }),
                    }
                }
                other => Err(WireError {
                    kind: "unsupported".into(),
                    message: format!("this computer does not know the request \"{other}\""),
                }),
            };
            return Some(wire::response(id, outcome));
        }
    }
    None
}

impl Inner {
    /// Whether the run `host` asks about still stands under the grant this
    /// computer sent it with (ADR-157): the child is one this computer sent
    /// to `host`, it has not ended or been stopped here, its current run was
    /// sent under exactly the grant `asked` names, and that grant is live in
    /// this computer's own store right now.
    pub(super) async fn confirm_for_peer(
        &self,
        host: &HostId,
        asked: &super::wire::RemoteConfirm,
    ) -> bool {
        let family = {
            let records = self.records.lock().await;
            let Some(record) = records.get(asked.subagent_id.as_str()) else {
                return false;
            };
            if &record.view.host != host
                || record.view.remote.is_none()
                || record.view.is_terminal()
                || record.cancel_requested
            {
                return false;
            }
            match &record.sent_family {
                Some(family) if super::wire::grant_ref(family) == asked.grant_ref => family.clone(),
                _ => return false,
            }
        };
        self.threads.grant_family_allows(&family)
    }
}

impl Inner {
    /// The child's computer confirmed an owed stop.
    async fn settle_owed(&self, id: &SubagentId) {
        {
            let mut records = self.records.lock().await;
            if let Some(record) = records.get_mut(id.as_str()) {
                record.stop_owed = false;
            }
        }
        self.persist_id(id.as_str()).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harnesses::HarnessCatalog;

    /// This computer's own sign-ins, live until revoked.
    #[derive(Default)]
    struct Grants(std::sync::Mutex<std::collections::HashSet<String>>);

    impl Grants {
        fn allow(&self, family: &str) {
            self.0.lock().expect("grants").insert(family.to_owned());
        }

        fn revoke(&self, family: &str) {
            self.0.lock().expect("grants").remove(family);
        }
    }

    impl crate::threads::GrantAuthority for Grants {
        fn family_is_live(&self, family: &str) -> bool {
            self.0.lock().expect("grants").contains(family)
        }
    }

    fn studio() -> HostId {
        HostId::new("host_studio")
    }

    /// The parent's computer, with its own sign-ins behind `grants`.
    async fn parent_computer(grants: &Arc<Grants>) -> super::super::SubagentManager {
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
                HostId::new("host_laptop"),
                crate::threads::ThreadManagerOptions::default(),
                None,
            )
            .await
            .expect("threads"),
        );
        threads.set_grant_authority(Arc::clone(grants) as Arc<dyn crate::threads::GrantAuthority>);
        let data = std::env::temp_dir();
        super::super::SubagentManager::in_memory(
            threads,
            catalog,
            data,
            super::super::SubagentOptions::default(),
        )
        .await
        .expect("subagents")
    }

    /// A child this computer sent to Studio under `family`, running there.
    async fn sent(manager: &super::super::SubagentManager, family: &str) -> SubagentId {
        let id = SubagentId::new_uuid_v7();
        let view = SubagentView {
            subagent_id: id.clone(),
            parent_thread_id: rein_protocol::ThreadId::new("th_parent"),
            child_thread_id: None,
            task: "reply".into(),
            harness: rein_protocol::HarnessKind::ClaudeCode,
            host: studio(),
            model: "default".into(),
            isolation: rein_protocol::SubagentIsolation::Shared,
            workspace_path: String::new(),
            branch: None,
            depth: 1,
            state: SubagentState::Running,
            agent_state: AgentState::Thinking,
            progress: SubagentProgress::default(),
            budget: Default::default(),
            context: Default::default(),
            credential: SubagentCredential {
                label: "Studio's sign-in".into(),
                shared_with_parent: false,
            },
            created_at: Utc::now(),
            started_at: None,
            finished_at: None,
            result: None,
            remote: Some(SubagentRemote {
                machine_id: None,
                machine_name: "Studio".into(),
                reachable: true,
                last_seen: None,
                native_subagents: Vec::new(),
                subagents: Vec::new(),
            }),
            nested: None,
            launch: Default::default(),
        };
        manager.inner.records.lock().await.insert(
            id.as_str().to_owned(),
            Record {
                view,
                created: std::time::Instant::now(),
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
                origin: None,
                stop_owed: false,
                token_base: 0,
                run_since: None,
                run_grant: None,
                sent_family: Some(family.to_owned()),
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
                request_hash: None,
            },
        );
        id
    }

    fn asked(id: &SubagentId, family: &str) -> super::super::wire::RemoteConfirm {
        super::super::wire::RemoteConfirm {
            subagent_id: id.clone(),
            grant_ref: super::super::wire::grant_ref(family),
        }
    }

    async fn edit(
        manager: &super::super::SubagentManager,
        id: &SubagentId,
        change: impl FnOnce(&mut Record),
    ) {
        let mut records = manager.inner.records.lock().await;
        change(records.get_mut(id.as_str()).expect("record"));
    }

    /// Opus P1 r4: the parent's computer answers yes only for its own child
    /// on that computer, still running, under exactly the grant asked about,
    /// which its own store holds live right now.
    #[tokio::test]
    async fn the_parents_computer_confirms_only_a_live_run_under_its_grant() {
        let grants = Arc::new(Grants::default());
        grants.allow("family-a");
        let manager = parent_computer(&grants).await;
        let inner = &manager.inner;
        let id = sent(&manager, "family-a").await;

        // Yes: Studio, this child, its grant, live here.
        assert!(
            inner
                .confirm_for_peer(&studio(), &asked(&id, "family-a"))
                .await
        );
        // Another computer asking about it.
        assert!(
            !inner
                .confirm_for_peer(&HostId::new("host_nas"), &asked(&id, "family-a"))
                .await
        );
        // A grant it was not sent under, and a child it never sent.
        assert!(
            !inner
                .confirm_for_peer(&studio(), &asked(&id, "family-b"))
                .await
        );
        assert!(
            !inner
                .confirm_for_peer(&studio(), &asked(&SubagentId::new_uuid_v7(), "family-a"))
                .await
        );
        // Stopped here (even before Studio heard).
        edit(&manager, &id, |record| record.cancel_requested = true).await;
        assert!(
            !inner
                .confirm_for_peer(&studio(), &asked(&id, "family-a"))
                .await
        );
        edit(&manager, &id, |record| record.cancel_requested = false).await;
        // Its run ended.
        edit(&manager, &id, |record| {
            record.view.state = SubagentState::Completed;
        })
        .await;
        assert!(
            !inner
                .confirm_for_peer(&studio(), &asked(&id, "family-a"))
                .await
        );
        edit(&manager, &id, |record| {
            record.view.state = SubagentState::Running;
        })
        .await;
        assert!(
            inner
                .confirm_for_peer(&studio(), &asked(&id, "family-a"))
                .await
        );
        // A follow-up re-sent it under another grant: the old one's reference
        // no longer confirms anything, the new one does.
        grants.allow("family-c");
        edit(&manager, &id, |record| {
            record.sent_family = Some("family-c".into());
        })
        .await;
        assert!(
            !inner
                .confirm_for_peer(&studio(), &asked(&id, "family-a"))
                .await
        );
        assert!(
            inner
                .confirm_for_peer(&studio(), &asked(&id, "family-c"))
                .await
        );
        // Revoked here: no, asked afresh every time.
        grants.revoke("family-c");
        assert!(
            !inner
                .confirm_for_peer(&studio(), &asked(&id, "family-c"))
                .await
        );
    }

    /// After a path came back Studio tells a run's end twice. The second
    /// telling, met by a follow-up, is not the follow-up's end: it stays the
    /// parent's running child, its grant is confirmed, and its own result is
    /// the one the parent gets.
    #[tokio::test]
    async fn a_late_report_of_the_replaced_run_does_not_end_the_follow_up() {
        let grants = Arc::new(Grants::default());
        grants.allow("family-a");
        let manager = parent_computer(&grants).await;
        let inner = &manager.inner;
        let id = sent(&manager, "family-a").await;
        let grant = rein_protocol::WorkGrant {
            client_id: "client".into(),
            family: "family-a".into(),
            ceiling: None,
        };
        let running = manager.get(&id).await.expect("view");
        let first = Utc::now();
        let report = |started_at, state, error: Option<&str>| RemoteState {
            view: SubagentView {
                started_at: Some(started_at),
                state,
                result: error.map(|error| rein_protocol::SubagentResult {
                    error: Some(error.into()),
                    ..Default::default()
                }),
                ..running.clone()
            },
            approvals: Vec::new(),
            nested: None,
        };
        let refused = || report(first, SubagentState::Failed, Some("the link dropped"));
        inner.apply_remote_state(refused()).await;
        assert_eq!(manager.get(&id).await.unwrap().state, SubagentState::Failed);

        edit(&manager, &id, |record| {
            record.replace_remote_run(Some(&grant))
        })
        .await;
        // Before Studio's answer to the follow-up, and after it.
        inner.apply_remote_state(refused()).await;
        let view = manager.get(&id).await.unwrap();
        assert_eq!(view.state, SubagentState::Starting, "{view:?}");
        let second = first + chrono::Duration::seconds(1);
        inner
            .apply_remote_state(report(second, SubagentState::Running, None))
            .await;
        inner.apply_remote_state(refused()).await;
        let view = manager.get(&id).await.unwrap();
        assert_eq!(view.state, SubagentState::Running, "{view:?}");
        assert!(
            inner
                .confirm_for_peer(&studio(), &asked(&id, "family-a"))
                .await,
            "Studio may run the follow-up"
        );

        inner
            .apply_remote_state(report(second, SubagentState::Completed, None))
            .await;
        inner.apply_remote_state(refused()).await;
        let view = manager.get(&id).await.unwrap();
        assert_eq!(view.state, SubagentState::Completed, "{view:?}");
        assert!(view.result.is_none(), "{view:?}");
    }

    /// The answer to a question from before the follow-up is about the run it
    /// replaced, however late it comes: it ends nothing, also once nobody knows
    /// whether the follow-up arrived. The answer to a later question is Studio's
    /// word: without the new run, the follow-up never got there.
    #[tokio::test]
    async fn an_answer_asked_for_before_the_follow_up_never_ends_it() {
        for arrived in [true, false] {
            let grants = Arc::new(Grants::default());
            grants.allow("family-a");
            let manager = parent_computer(&grants).await;
            let inner = &manager.inner;
            let id = sent(&manager, "family-a").await;
            let running = manager.get(&id).await.expect("view");
            let first = Utc::now();
            let report = |started_at, state| RemoteState {
                view: SubagentView {
                    started_at: Some(started_at),
                    state,
                    ..running.clone()
                },
                approvals: Vec::new(),
                nested: None,
            };
            let answer = |state| {
                json!(RemoteWatched {
                    subagents: vec![state],
                    missing: Vec::new()
                })
            };
            let ended = || report(first, SubagentState::Failed);
            let state = async || manager.get(&id).await.expect("view").state;
            inner.apply_remote_state(ended()).await;
            let before = Instant::now();
            edit(&manager, &id, |record| record.replace_remote_run(None)).await;

            // The call timed out, and only then do the late answers come.
            inner.apply_watched(answer(ended()), before).await;
            let gone = json!(RemoteWatched {
                subagents: Vec::new(),
                missing: vec![id.clone()]
            });
            inner.apply_watched(gone, before).await;
            inner.apply_remote_state(ended()).await;
            assert_eq!(state().await, SubagentState::Starting);
            let second = first + chrono::Duration::seconds(1);
            if arrived {
                let news = || report(second, SubagentState::Running);
                inner.apply_remote_state(news()).await;
                inner.apply_watched(answer(ended()), before).await;
                inner.apply_watched(answer(news()), Instant::now()).await;
                assert_eq!(state().await, SubagentState::Running);
            } else {
                inner.apply_watched(answer(ended()), Instant::now()).await;
                assert_eq!(state().await, SubagentState::Failed);
            }
        }
    }

    /// Studio may have to check the child's worktree out before it takes a follow-up,
    /// for longer than anybody waits. The call stays open on the live link: nothing
    /// asks for the child beside it, no report of the earlier run ends it, and what it
    /// brings at last counts. Only the link's own end leaves that to a new question.
    #[tokio::test]
    async fn a_follow_up_whose_answer_is_slow_is_neither_lost_nor_ended() {
        for answer in ["took it", "refused it", "the link ended"] {
            let manager = parent_computer(&Arc::new(Grants::default())).await;
            let inner = &manager.inner;
            let (calls, mut link) = mpsc::unbounded_channel();
            let task = tokio::spawn(std::future::pending());
            let studios = Link { calls, task };
            inner
                .followers
                .links
                .lock()
                .expect("links")
                .insert(studio(), studios);
            let id = sent(&manager, "family-a").await;
            let running = manager.get(&id).await.expect("view");
            let first = Utc::now();
            let report = |started_at, state, output: &str| RemoteState {
                view: SubagentView {
                    started_at: Some(started_at),
                    state,
                    result: Some(rein_protocol::SubagentResult {
                        text: output.into(),
                        ..Default::default()
                    }),
                    progress: SubagentProgress {
                        turns_started: 3,
                        ..Default::default()
                    },
                    ..running.clone()
                },
                approvals: Vec::new(),
                nested: None,
            };
            let earlier = || report(first, SubagentState::Completed, "old");
            inner.apply_remote_state(earlier()).await;
            edit(&manager, &id, |record| record.wake_owed = false).await;

            // Nobody answers within the time the caller waits.
            tokio::time::pause();
            let asked = tokio::spawn({
                let (inner, id) = (Arc::clone(inner), id.clone());
                async move {
                    let authority = super::super::followup::RunAuthority {
                        mode: rein_protocol::RuntimeMode::ApprovalRequired,
                        grant: None,
                        owns_grant: false,
                        replaces_binding: false,
                    };
                    inner.follow_up_remote(&id, "go on".into(), authority).await
                }
            });
            let call = link.recv().await.expect("the follow-up");
            assert_eq!(call.method, "follow_up");
            tokio::time::advance(CALL_TIMEOUT + Duration::from_secs(1)).await;
            tokio::time::resume();
            let error = asked.await.expect("task").expect_err("too slow");
            assert!(error.to_string().contains("not answered"), "{error}");

            // A path that comes back asks for every other child, not for this one.
            assert!(link.try_recv().is_err(), "nothing else is asked");
            assert!(inner.follow_ids(&studio()).await.0.is_empty());
            inner.apply_remote_state(earlier()).await;
            let view = manager.get(&id).await.expect("view");
            assert_eq!(view.state, SubagentState::Starting, "{answer}");
            assert_eq!(view.result, None, "not the earlier run's");
            assert_eq!(view.progress.turns_started, 0);
            let stored = inner.store.load().await.expect("stored");
            let stored = stored.iter().find(|row| row.view.subagent_id == id);
            let stored = stored.expect("row").view.state;
            assert_eq!(stored, SubagentState::Starting, "a restart asks for it");

            let second = first + chrono::Duration::seconds(60);
            let outcome = match answer {
                "took it" => {
                    let state = report(second, SubagentState::Running, "");
                    Ok(serde_json::to_value(state).expect("state"))
                }
                "refused it" => Err(CallError::Refused(WireError {
                    kind: "conflict".into(),
                    message: "the hook failed".into(),
                })),
                _ => Err(CallError::Lost("the link closed".into())),
            };
            call.reply.send(outcome).expect("still wanted");
            for _ in 0..500 {
                let waits = inner.followers.starting().contains(&id);
                let state = manager.get(&id).await.expect("view").state;
                if !waits && (answer == "the link ended" || state != SubagentState::Starting) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let owed = async || {
                let records = inner.records.lock().await;
                records.get(id.as_str()).expect("record").wake_owed
            };
            let view = manager.get(&id).await.expect("view");
            match answer {
                "took it" => {
                    assert_eq!(view.state, SubagentState::Running);
                    inner.apply_remote_state(earlier()).await;
                    assert!(!owed().await, "the old answer wakes nobody");
                    let done = report(second, SubagentState::Completed, "new");
                    inner.apply_remote_state(done).await;
                    let view = manager.get(&id).await.expect("view");
                    assert_eq!(view.state, SubagentState::Completed);
                    assert_eq!(view.result.expect("result").text, "new");
                }
                "refused it" => {
                    assert_eq!(view.state, SubagentState::Failed);
                    let result = view.result.expect("why");
                    assert!(result.error.expect("why").contains("the hook failed"));
                    assert_eq!(result.text, "", "not the earlier run's");
                    assert_eq!(view.progress.turns_started, 0);
                }
                _ => {
                    assert_eq!(view.state, SubagentState::Starting);
                    let (watch, _) = inner.follow_ids(&studio()).await;
                    assert_eq!(watch, std::slice::from_ref(&id), "the next link asks");
                    let answer = json!(RemoteWatched {
                        subagents: vec![earlier()],
                        missing: Vec::new()
                    });
                    inner.apply_watched(answer, Instant::now()).await;
                    let view = manager.get(&id).await.expect("view");
                    assert_eq!(view.state, SubagentState::Completed, "it never started");
                }
            }
            assert!(owed().await, "{answer}: the parent hears it");
        }
    }

    /// The `confirm_grant` request, as Studio sends it over the link, is
    /// answered with the same decision.
    #[tokio::test]
    async fn a_confirm_grant_frame_is_answered_with_the_decision() {
        let grants = Arc::new(Grants::default());
        grants.allow("family-a");
        let manager = parent_computer(&grants).await;
        let id = sent(&manager, "family-a").await;
        let ask = |grant: &str| {
            wire::parse(&wire::request(
                7,
                "confirm_grant",
                serde_json::to_value(asked(&id, grant)).expect("params"),
            ))
            .expect("a request")
        };
        let answer = |reply: Option<String>| -> Value {
            match wire::parse(&reply.expect("an answer")).expect("a frame") {
                Incoming::Response { id, outcome } => {
                    assert_eq!(id, 7);
                    outcome.expect("answered")
                }
                other => panic!("{other:?}"),
            }
        };
        let mut waiting = HashMap::new();
        let yes = handle(&manager.inner, &studio(), &mut waiting, ask("family-a")).await;
        assert_eq!(answer(yes), json!({ "allowed": true }));
        grants.revoke("family-a");
        let no = handle(&manager.inner, &studio(), &mut waiting, ask("family-a")).await;
        assert_eq!(answer(no), json!({ "allowed": false }));
    }
}
