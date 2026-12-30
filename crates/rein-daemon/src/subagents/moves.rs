//! Thread moves use the authenticated peer request channel (ADR-157).
//! Uploads are inert, bounded and volatile. Publishing consumes an upload
//! exactly once. Resolve takes the same lock and consumes it too, so even a
//! delayed Publish cannot land after a negative Resolve.
use super::{Inner, RemoteOrigin, SubagentError, SubagentManager, follow::CallError};
use crate::{
    thread_move_git as git,
    threads::{
        ManagerError,
        moves::{Conversation, carried::MAX_WORK_BYTES},
    },
};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures::{StreamExt, stream};
use rein_protocol::{
    ComputerMove, HostId, MoveFailure as Failure, MovePhase, MoveProject, MoveTarget, ThreadId,
    ThreadSummary,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use tokio::{sync::Mutex, time::Instant};

pub(super) mod work;

// Safely below the 512 KiB transport frame after base64 and JSON framing.
const CHUNK: usize = 256 * 1024;
const MAX_UPLOADS: usize = 4;
const METHOD: &str = "thread_move";
/// Kept free for the note about the thread's subagents, as JSON.
const NOTE_ROOM: usize = 16 * 1024;
const TTL: Duration = Duration::from_secs(180);

#[derive(Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum Request {
    Options {
        repo: String,
        #[serde(default)]
        harness: Option<rein_protocol::HarnessKind>,
        /// The code is a stranger's (ADR-266). Answered with
        /// [`Answer::ForeignProjects`], so an older computer, which would run
        /// its setup there, shows itself.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        foreign: bool,
    },
    Chunk {
        id: String,
        offset: usize,
        data: String,
    },
    Publish {
        id: String,
        length: usize,
    },
    Resolve {
        id: String,
    },
}

#[derive(Serialize, Deserialize)]
enum Answer {
    Projects(Vec<MoveProject>),
    /// The same, from a computer that runs nothing of a stranger's code.
    ForeignProjects(Vec<MoveProject>),
    Received,
    Published(ThreadId),
    Refused(Failure),
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    repo: String,
    project: String,
    branch: String,
    conversation: Conversation,
    /// The thread's finished subagents (ADR-279). An older rein sends none
    /// and ignores these. Kept loose, so a record from a newer rein that this
    /// one cannot read is left out instead of failing the move.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    subagents: Option<Value>,
}

/// The projects a computer offers a thread whose code is `foreign`, or not.
fn projects_for(foreign: bool, answer: Answer) -> Result<Vec<MoveProject>, Failure> {
    match (foreign, answer) {
        (false, Answer::Projects(projects)) | (true, Answer::ForeignProjects(projects)) => {
            Ok(projects)
        }
        // None there: whether it is too old does not matter.
        (true, Answer::Projects(projects)) if projects.is_empty() => Ok(projects),
        (true, Answer::Projects(_)) => Err(Failure::Update),
        (_, Answer::Refused(reason)) => Err(reason),
        _ => Err(Failure::Repository),
    }
}

struct Upload {
    bytes: Vec<u8>,
    expires: Instant,
}

#[derive(Default)]
pub(super) struct IncomingMoves {
    uploads: Mutex<HashMap<String, Upload>>,
    // Survives a connection closing. Publication is detached from the
    // connection and owns this guard through commit or rollback.
    publication: Mutex<()>,
    /// What threads that moved here brought.
    carried: work::Cache,
}

impl SubagentManager {
    /// Probe only daemons enrolled on this account. Projects are resolved
    /// there, from the actual remote, then resolved again at import.
    pub async fn thread_move_options(&self, id: &ThreadId) -> Result<Vec<MoveTarget>, Failure> {
        if !self.inner.threads.thread_moves_enabled().await {
            return Err(Failure::SourceDisabled);
        }
        let meta = self
            .inner
            .threads
            .thread_meta(id)
            .await
            .ok_or(Failure::Interrupted)?;
        if meta.agent_id.is_some() {
            return Err(Failure::Harness);
        }
        let harness = meta.harness;
        let foreign = meta.has_foreign_code();
        let repo =
            tokio::task::spawn_blocking(move || git::repository(Path::new(&meta.workspace_path)))
                .await
                .map_err(|_| Failure::Git)??;
        let peers = self
            .inner
            .followers
            .peers()
            .into_iter()
            .filter(|p| p.online)
            .filter_map(|p| Some((HostId::new(p.machine_id?), p.name)));
        let mut options = stream::iter(peers)
            .map(|(computer, name)| {
                let repo = repo.clone();
                async move {
                    let (projects, reason) = match self
                        .inner
                        .move_call(
                            &computer,
                            Request::Options {
                                repo,
                                harness: Some(harness),
                                foreign,
                            },
                        )
                        .await
                        .and_then(|answer| projects_for(foreign, answer))
                    {
                        Ok(projects) if projects.is_empty() => return None,
                        Ok(projects) => (projects, None),
                        Err(reason) => (vec![], Some(reason)),
                    };
                    Some(MoveTarget {
                        computer,
                        name,
                        projects,
                        reason,
                    })
                }
            })
            .buffer_unordered(6)
            .filter_map(|option| async move { option })
            .collect::<Vec<_>>()
            .await;
        options.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(options)
    }

    /// Start a move on the source. No link or client needs to stay open.
    pub async fn move_thread_to_computer(
        &self,
        id: ThreadId,
        computer: HostId,
        project_id: String,
    ) -> Result<ThreadSummary, ManagerError> {
        if self.inner.threads.owns_damaged_descendant(&id) {
            return Err(ManagerError::Conflict("A child thread could not be read. Repair its saved data before moving this thread.".into()));
        }
        let peer = self
            .inner
            .followers
            .peers()
            .into_iter()
            .find(|p| p.machine_id.as_deref() == Some(computer.as_str()) && p.online)
            .ok_or_else(|| {
                ManagerError::Conflict("This computer is no longer connected.".into())
            })?;
        let attempt = ComputerMove {
            id: uuid::Uuid::now_v7().to_string(),
            computer,
            name: peer.name,
            project_id,
            phase: MovePhase::Pending,
        };
        let summary = self.inner.threads.begin_move(&id, attempt.clone()).await?;
        let inner = self.inner.clone();
        tokio::spawn(async move {
            if inner
                .threads
                .await_departure(&id, &attempt.id)
                .await
                .unwrap_or(false)
            {
                let outcome = inner.transfer(&id, &attempt).await;
                inner.conclude(id, attempt, outcome).await;
            }
        });
        Ok(summary)
    }
}

impl Inner {
    pub(super) async fn recover_moves(self: &Arc<Self>) {
        for (id, attempt) in self.threads.recovering_moves().await {
            let inner = self.clone();
            tokio::spawn(async move {
                inner.conclude(id, attempt, None).await;
            });
        }
    }

    async fn move_call(
        self: &Arc<Self>,
        computer: &HostId,
        request: Request,
    ) -> Result<Answer, Failure> {
        let peer = self
            .followers
            .peers()
            .into_iter()
            .find(|p| p.machine_id.as_deref() == Some(computer.as_str()) && p.online)
            .ok_or(Failure::Offline)?;
        let timeout = match request {
            Request::Options { .. } => 10,
            Request::Publish { .. } => 120,
            _ => 30,
        };
        let params = serde_json::json!({"computer":computer,"request":request});
        let value = self
            .call(&peer.host, METHOD, params, Duration::from_secs(timeout))
            .await
            .map_err(move_call_failure)?;
        serde_json::from_value(value).map_err(|_| Failure::Interrupted)
    }

    async fn prepare(
        self: &Arc<Self>,
        id: &ThreadId,
        attempt: &ComputerMove,
    ) -> Result<usize, Failure> {
        if self.threads.owns_damaged_descendant(id) {
            return Err(Failure::Busy);
        }
        if !self.threads.thread_moves_enabled().await {
            return Err(Failure::SourceDisabled);
        }
        if self
            .records
            .lock()
            .await
            .values()
            .any(|record| &record.view.parent_thread_id == id && !record.view.is_terminal())
        {
            return Err(Failure::Busy);
        }
        let (workspace, conversation) = self.threads.export_move(id).await?;
        let gathered = self.gather_work(id).await?;
        let project = attempt.project_id.clone();
        let repo = tokio::task::spawn_blocking({
            let workspace = workspace.clone();
            move || git::repository(Path::new(&workspace))
        })
        .await
        .map_err(|_| Failure::Git)??;
        let foreign = conversation.foreign;
        let answer = self
            .move_call(
                &attempt.computer,
                Request::Options {
                    repo: repo.clone(),
                    harness: Some(conversation.harness),
                    foreign,
                },
            )
            .await?;
        if !projects_for(foreign, answer)?
            .iter()
            .any(|p| p.id == project)
        {
            return Err(Failure::Repository);
        }
        let secondaries = self.threads.folder_checkouts(id);
        let bytes = tokio::task::spawn_blocking(move || {
            // Check after any pending turn has ended, immediately before packing.
            for checkout in &secondaries {
                git::check_secondary(Path::new(checkout))?;
            }
            let (branch, bundle) = git::pack(Path::new(&workspace), &repo)?;
            let mut manifest = Manifest {
                repo,
                project,
                branch,
                conversation,
                subagents: None,
            };
            if !secondaries.is_empty() {
                manifest.conversation.push_note(format!(
                    "Only the main repository moved. {} stayed on the source computer. At transfer time, each checkout was clean and its commit was on a remote-tracking branch.",
                    match secondaries.len() {
                        1 => "One additional worktree".to_owned(),
                        n => format!("{n} additional worktrees"),
                    }
                ));
            }
            let json = |manifest: &Manifest| {
                serde_json::to_vec(manifest).map_err(|_| Failure::Interrupted)
            };
            // The subagents take only the room the thread itself leaves, so
            // they never make a move too large.
            let taken = json(&manifest)?.len() + 1 + bundle.len() + NOTE_ROOM;
            let room = git::MAX_BYTES.saturating_sub(taken);
            let computer = gathered.computer();
            let mut work = gathered.settle(Path::new(&workspace));
            work.fit(room.min(MAX_WORK_BYTES));
            if let Some(note) = work.note(&computer) {
                manifest.conversation.push_note(note);
                manifest.subagents =
                    Some(serde_json::to_value(&work).map_err(|_| Failure::Interrupted)?);
            }
            let mut bytes = json(&manifest)?;
            if bytes.len() + 1 + bundle.len() > git::MAX_BYTES {
                return Err(Failure::Size);
            }
            bytes.push(b'\n');
            bytes.extend_from_slice(&bundle);
            Ok(bytes)
        })
        .await
        .map_err(|_| Failure::Interrupted)??;
        self.threads.check_moved_files(id).await?;
        if let Err(reason) = self.upload(id, attempt, &bytes).await {
            // No Publish was sent. Resolve consumes any partial upload,
            // including a final chunk whose acknowledgement was lost.
            let inner = self.clone();
            let computer = attempt.computer.clone();
            let id = attempt.id.clone();
            tokio::spawn(async move {
                let _ = inner.move_call(&computer, Request::Resolve { id }).await;
            });
            return Err(reason);
        }
        Ok(bytes.len())
    }

    async fn upload(
        self: &Arc<Self>,
        id: &ThreadId,
        attempt: &ComputerMove,
        bytes: &[u8],
    ) -> Result<(), Failure> {
        // One link for the whole transfer: between two chunks nothing waits for
        // an answer, and an idle link closes, so each chunk would dial again.
        self.followers.hold_for_workflow(&attempt.computer);
        let sent = self.upload_chunks(id, attempt, bytes).await;
        self.followers.release_from_workflow(&attempt.computer);
        sent
    }

    async fn upload_chunks(
        self: &Arc<Self>,
        id: &ThreadId,
        attempt: &ComputerMove,
        bytes: &[u8],
    ) -> Result<(), Failure> {
        for (index, chunk) in bytes.chunks(CHUNK).enumerate() {
            let request = Request::Chunk {
                id: attempt.id.clone(),
                offset: index * CHUNK,
                data: STANDARD.encode(chunk),
            };
            match self.move_call(&attempt.computer, request).await? {
                Answer::Received => {}
                Answer::Refused(reason) => return Err(reason),
                _ => return Err(Failure::Interrupted),
            }
        }
        if !self.threads.thread_moves_enabled().await {
            return Err(Failure::SourceDisabled);
        }
        self.threads
            .set_departure(id, &attempt.id, None)
            .await
            .map_err(|_| Failure::Interrupted)
    }

    async fn transfer(
        self: &Arc<Self>,
        id: &ThreadId,
        attempt: &ComputerMove,
    ) -> Option<Result<ThreadId, Failure>> {
        let length = match self.prepare(id, attempt).await {
            Ok(length) => length,
            Err(reason) => return Some(Err(reason)),
        };
        let request = Request::Publish {
            id: attempt.id.clone(),
            length,
        };
        outcome(self.move_call(&attempt.computer, request).await)
    }

    async fn conclude(
        self: &Arc<Self>,
        id: ThreadId,
        attempt: ComputerMove,
        mut result: Option<Result<ThreadId, Failure>>,
    ) {
        let mut delay = 1;
        while !self.closed.load(Ordering::Relaxed) {
            if result.is_none() {
                result = outcome(
                    self.move_call(
                        &attempt.computer,
                        Request::Resolve {
                            id: attempt.id.clone(),
                        },
                    )
                    .await,
                );
            }
            if result.is_some()
                && self
                    .threads
                    .set_departure(&id, &attempt.id, result.clone())
                    .await
                    .is_ok()
            {
                break;
            }
            tokio::time::sleep(Duration::from_secs(delay)).await;
            delay = (delay * 2).min(30);
        }
    }

    async fn matching(&self, repo: &str) -> Result<Vec<MoveProject>, Failure> {
        if !self.threads.thread_moves_enabled().await {
            return Err(Failure::Disabled);
        }
        let projects = self.projects.get().ok_or(Failure::Repository)?.list().await;
        let repo = repo.to_owned();
        tokio::task::spawn_blocking(move || {
            projects
                .into_iter()
                .filter(|p| {
                    crate::projects::repo::repo_key(Path::new(&p.path)).as_ref() == Some(&repo)
                })
                .map(|p| MoveProject {
                    id: p.id,
                    path: p.path,
                })
                .collect()
        })
        .await
        .map_err(|_| Failure::Interrupted)
    }

    async fn import(&self, key: &str, bytes: Vec<u8>) -> Result<ThreadId, Failure> {
        let (json, bundle) = bytes.split_at(
            bytes
                .iter()
                .position(|b| *b == b'\n')
                .ok_or(Failure::Interrupted)?,
        );
        let manifest: Manifest = serde_json::from_slice(json).map_err(|_| Failure::Interrupted)?;
        let path = self
            .matching(&manifest.repo)
            .await?
            .into_iter()
            .find(|p| p.id == manifest.project)
            .ok_or(Failure::Repository)?
            .path;
        let target = path.clone();
        let bundle = bundle[1..].to_vec();
        let snapshot = tokio::task::spawn_blocking(move || {
            git::unpack(
                Path::new(&target),
                &manifest.repo,
                &manifest.branch,
                &bundle,
            )
        })
        .await
        .map_err(|_| Failure::Interrupted)??;
        let work = self.received_work(manifest.subagents);
        self.threads
            .accept_move(key, &path, snapshot, manifest.conversation, work)
            .await
    }

    pub(super) async fn answer_move(
        self: &Arc<Self>,
        origin: &RemoteOrigin,
        params: Value,
    ) -> Result<Value, SubagentError> {
        let unknown = || SubagentError::Invalid("invalid thread move".into());
        let peer = self
            .followers
            .peers()
            .into_iter()
            .find(|p| p.host == origin.machine)
            .and_then(|p| p.machine_id)
            .ok_or_else(unknown)?;
        let request: Request =
            serde_json::from_value(params["request"].clone()).map_err(|_| unknown())?;
        let answer = match request {
            Request::Options {
                repo,
                harness,
                foreign,
            } => match self.matching(&repo).await {
                Err(reason) => Answer::Refused(reason),
                Ok(projects) => {
                    if !projects.is_empty()
                        && let Some(kind) = harness
                        && let Err(reason) = self.threads.check_move_harness(kind).await
                    {
                        Answer::Refused(reason)
                    } else if foreign {
                        Answer::ForeignProjects(projects)
                    } else {
                        Answer::Projects(projects)
                    }
                }
            },
            request => {
                let id = match &request {
                    Request::Options { .. } => unreachable!(),
                    Request::Chunk { id, .. }
                    | Request::Publish { id, .. }
                    | Request::Resolve { id } => id,
                };
                let key = format!(
                    "move:{peer}:{}",
                    uuid::Uuid::parse_str(id).map_err(|_| unknown())?
                );
                if let Request::Chunk { offset, data, .. } = request {
                    self.receive_chunk(key, offset, data)
                        .await
                        .unwrap_or_else(Answer::Refused)
                } else {
                    // The session JoinSet may be dropped on disconnect. Never
                    // cancel a worktree adoption or its transaction with it.
                    let inner = self.clone();
                    tokio::spawn(async move { inner.publish_or_resolve(key, request).await })
                        .await
                        .map_err(|_| SubagentError::Internal("move interrupted".into()))??
                }
            }
        };
        serde_json::to_value(answer).map_err(|_| unknown())
    }

    async fn receive_chunk(
        self: &Arc<Self>,
        key: String,
        offset: usize,
        data: String,
    ) -> Result<Answer, Failure> {
        let enabled = self.threads.thread_moves_enabled().await;
        let mut uploads = self.moves.uploads.lock().await;
        let now = Instant::now();
        uploads.retain(|_, upload| upload.expires > now);
        // Take first, so any refusal frees this attempt's slot immediately.
        let previous = uploads.remove(&key);
        if !enabled {
            return Err(Failure::Disabled);
        }
        let bytes = STANDARD.decode(data).map_err(|_| Failure::Interrupted)?;
        if bytes.is_empty()
            || bytes.len() > CHUNK
            || offset.saturating_add(bytes.len()) > git::MAX_BYTES
        {
            return Err(Failure::Size);
        }
        let mut staged = match previous {
            Some(upload) if upload.bytes.len() == offset => upload.bytes,
            None if offset == 0 => {
                if uploads.len() >= MAX_UPLOADS {
                    return Err(Failure::DestinationBusy);
                }
                let weak = Arc::downgrade(self);
                let id = key.clone();
                tokio::spawn(async move {
                    let mut deadline = now + TTL;
                    loop {
                        tokio::time::sleep_until(deadline).await;
                        let Some(inner) = weak.upgrade() else { break };
                        let mut uploads = inner.moves.uploads.lock().await;
                        let Some(upload) = uploads.get(&id) else {
                            break;
                        };
                        deadline = upload.expires;
                        if deadline <= Instant::now() {
                            uploads.remove(&id);
                            break;
                        }
                    }
                });
                Vec::new()
            }
            _ => return Err(Failure::Interrupted),
        };
        staged.extend_from_slice(&bytes);
        uploads.insert(
            key,
            Upload {
                bytes: staged,
                expires: now + TTL,
            },
        );
        Ok(Answer::Received)
    }

    async fn publish_or_resolve(
        &self,
        key: String,
        request: Request,
    ) -> Result<Answer, SubagentError> {
        let _lock = self.moves.publication.lock().await;
        let bytes = self
            .moves
            .uploads
            .lock()
            .await
            .remove(&key)
            .filter(|upload| upload.expires > Instant::now())
            .map(|upload| upload.bytes);
        let receipt = || async {
            let id = self
                .threads
                .move_receipt(&key)
                .await
                .map_err(|_| SubagentError::Internal("cannot read move receipt".into()))?;
            // Keep both sides fenced until the destination can be restored.
            if id.as_ref().is_some_and(|id| self.threads.quarantined(id)) {
                return Err(SubagentError::Internal(
                    "move destination unavailable".into(),
                ));
            }
            Ok::<_, SubagentError>(id)
        };
        if let Some(id) = receipt().await? {
            return Ok(Answer::Published(id));
        }
        if let (Request::Publish { length, .. }, Some(bytes)) = (request, bytes)
            && bytes.len() == length
        {
            return match self.import(&key, bytes).await {
                Ok(id) => Ok(Answer::Published(id)),
                Err(reason) => Ok(receipt()
                    .await?
                    .map_or(Answer::Refused(reason), Answer::Published)),
            };
        }
        Ok(Answer::Refused(Failure::Interrupted))
    }
}

fn move_call_failure(error: CallError) -> Failure {
    match error {
        CallError::Refused(error) if error.kind == "unsupported" => Failure::Update,
        CallError::Refused(_) => Failure::Interrupted,
        CallError::NotSent(_) | CallError::Lost(_) => Failure::Offline,
    }
}

fn outcome(answer: Result<Answer, Failure>) -> Option<Result<ThreadId, Failure>> {
    match answer {
        Ok(Answer::Published(id)) => Some(Ok(id)),
        Ok(Answer::Refused(reason)) => Some(Err(reason)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thread_move_new_peer_refusal_is_definitive() {
        let answer = serde_json::from_value(serde_json::json!({"Refused":"future_reason"}));
        assert!(matches!(
            outcome(answer.map_err(|_| Failure::Update)),
            Some(Err(Failure::Unknown))
        ));
    }

    /// An older computer ignores the question about a stranger's code and
    /// would run its setup, so such a thread waits for its update.
    #[test]
    fn thread_move_of_a_forks_code_needs_a_computer_that_holds_its_setup() {
        let project = || MoveProject {
            id: "p".into(),
            path: "/code/api".into(),
        };
        let offered = |foreign, answer| projects_for(foreign, answer).map(|found| found.len());
        assert_eq!(
            offered(true, Answer::Projects(vec![project()])),
            Err(Failure::Update)
        );
        assert_eq!(offered(true, Answer::Projects(vec![])), Ok(0));
        assert_eq!(
            offered(true, Answer::ForeignProjects(vec![project()])),
            Ok(1)
        );
        assert_eq!(offered(false, Answer::Projects(vec![project()])), Ok(1));
        assert_eq!(
            offered(true, Answer::Refused(Failure::Dirty)),
            Err(Failure::Dirty)
        );

        // The question is left out for other threads, as before, and an older
        // computer's own question reads as one about such a thread.
        let ask = |foreign| {
            serde_json::to_value(Request::Options {
                repo: "r".into(),
                harness: None,
                foreign,
            })
            .unwrap()
        };
        assert!(ask(false).get("foreign").is_none());
        assert_eq!(ask(true)["foreign"], true);
        assert!(matches!(
            serde_json::from_value::<Request>(ask(false)).unwrap(),
            Request::Options { foreign: false, .. }
        ));
    }

    #[test]
    fn thread_move_only_unsupported_requires_an_update() {
        for (kind, expected) in [
            ("unsupported", Failure::Update),
            ("internal", Failure::Interrupted),
            ("invalid", Failure::Interrupted),
        ] {
            let err = super::super::wire::WireError {
                kind: kind.into(),
                message: "refused".into(),
            };
            assert_eq!(move_call_failure(CallError::Refused(err)), expected);
        }
    }

    #[tokio::test]
    async fn thread_move_upload_expires_only_when_idle_and_resolve_fences_a_late_publish() {
        let data = tempfile::tempdir().unwrap();
        let catalog: Arc<dyn crate::harnesses::HarnessCatalog> =
            Arc::new(crate::harnesses::StaticHarnessCatalog::new());
        let threads = Arc::new(
            crate::threads::ThreadManager::open(
                Arc::new(crate::journal::SqliteJournal::in_memory().await.unwrap()),
                catalog.clone(),
                HostId::new("studio"),
                crate::threads::ThreadManagerOptions::default(),
                None,
            )
            .await
            .unwrap(),
        );
        let manager = SubagentManager::in_memory(
            threads.clone(),
            catalog,
            data.path().to_owned(),
            Default::default(),
        )
        .await
        .unwrap();
        let peer = &manager.inner;
        let id = uuid::Uuid::now_v7().to_string();
        let key = format!("move:laptop:{id}");
        let part = || STANDARD.encode(b"inert");
        assert!(matches!(
            peer.receive_chunk(key.clone(), 0, part()).await,
            Err(Failure::Disabled)
        ));
        assert_eq!(
            manager.thread_move_options(&ThreadId::new("source")).await,
            Err(Failure::SourceDisabled)
        );
        threads.set_thread_moves_enabled(true).await.unwrap();
        assert!(matches!(
            peer.receive_chunk(key.clone(), 0, part()).await,
            Ok(Answer::Received)
        ));
        assert!(matches!(
            peer.receive_chunk(key.clone(), 2, part()).await,
            Err(Failure::Interrupted)
        ));
        assert!(matches!(
            peer.receive_chunk(key.clone(), git::MAX_BYTES, part())
                .await,
            Err(Failure::Size)
        ));
        assert!(peer.moves.uploads.lock().await.is_empty());
        tokio::time::pause();
        let accepted = |k: String, n| peer.receive_chunk(k, n, part());
        assert!(accepted(key.clone(), 0).await.is_ok());
        assert!(accepted("idle".into(), 0).await.is_ok());
        for i in 2..MAX_UPLOADS {
            assert!(accepted(i.to_string(), 0).await.is_ok());
        }
        assert!(matches!(
            accepted("overflow".into(), 0).await,
            Err(Failure::DestinationBusy)
        ));
        tokio::task::yield_now().await;
        tokio::time::advance(TTL * 2 / 3).await;
        assert!(accepted(key.clone(), 5).await.is_ok());
        tokio::time::advance(TTL * 2 / 3).await;
        tokio::task::yield_now().await;
        assert!(!peer.moves.uploads.lock().await.contains_key("idle"));
        assert!(accepted(key.clone(), 10).await.is_ok());
        tokio::time::resume();
        // A disconnect alone must never be interpreted as a negative receipt.
        assert!(outcome(Err(Failure::Offline)).is_none());
        let reply = peer
            .publish_or_resolve(key.clone(), Request::Resolve { id: id.clone() })
            .await
            .unwrap();
        assert_eq!(outcome(Ok(reply)), Some(Err(Failure::Interrupted)));
        assert!(peer.moves.uploads.lock().await.is_empty());
        let late = peer
            .publish_or_resolve(key, Request::Publish { id, length: 15 })
            .await
            .unwrap();
        assert_eq!(outcome(Ok(late)), Some(Err(Failure::Interrupted)));
        manager.shutdown().await;
        threads.shutdown().await;
    }
}
