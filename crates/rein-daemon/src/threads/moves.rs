//! Move a thread to a registered project on another account computer (ADR-176).
use super::*;

pub(crate) mod carried;

impl ThreadManager {
    pub(crate) async fn thread_moves_enabled(&self) -> bool {
        self.thread_lifecycle_settings().await.thread_moves == Some(true)
    }

    pub(crate) fn subscribe_thread_moves(&self) -> tokio::sync::broadcast::Receiver<bool> {
        self.inner
            .lifecycle_settings_store()
            .subscribe_thread_moves()
    }

    pub(crate) async fn set_thread_moves_enabled(
        &self,
        enabled: bool,
    ) -> Result<rein_protocol::ThreadLifecycleSettings, ManagerError> {
        self.inner
            .lifecycle_settings_store()
            .set_thread_moves(enabled)
            .await
    }
}

use rein_protocol::{ComputerMove, MoveFailure, MovePhase};
use serde::{Deserialize, Serialize};

/// Only settings and journaled message text travel. No native resume id,
/// host-specific overrides, approvals, credentials, or pending prompts.
#[derive(Serialize, Deserialize)]
pub(crate) struct Conversation {
    pub(crate) harness: HarnessKind,
    model: String,
    title: String,
    created: DateTime<Utc>,
    mode: RuntimeMode,
    effort: Option<String>,
    fast: bool,
    group: Option<rein_protocol::ThreadGroupRef>,
    pinned: bool,
    // Older peers do not attest to origin. Keep their imported threads
    // out of privileged agent tools rather than granting new capabilities.
    #[serde(default)]
    person_started: bool,
    messages: Vec<crate::journal::ImportedMessage>,
    /// The code is a stranger's, and nothing of it runs by itself there either
    /// (ADR-266). An older computer has no thread like that to send.
    #[serde(default)]
    pub(crate) foreign: bool,
    #[serde(default)]
    on_pull_request: bool,
}

impl Conversation {
    /// Adds rein's own note at the end, for the agent and the person there.
    pub(crate) fn push_note(&mut self, text: String) {
        self.messages.push(crate::journal::ImportedMessage {
            role: MessageRole::System,
            text,
            at: Utc::now(),
        });
    }
}

impl ThreadRecord {
    pub(super) fn move_closed(&self) -> bool {
        self.meta
            .moves
            .outgoing
            .as_ref()
            .is_some_and(|m| matches!(m.phase, MovePhase::Departing | MovePhase::Departed { .. }))
    }

    pub(super) fn check_move_open(&self) -> Result<(), ManagerError> {
        if self.move_closed() {
            return Err(ManagerError::Conflict(
                "This thread is moving or continues on another computer.".into(),
            ));
        }
        Ok(())
    }

    fn can_depart(&self) -> bool {
        self.active.is_none()
            && self.meta.goal_controls.is_empty()
            && !self.meta.goal.as_ref().is_some_and(|goal| goal.is_active())
            && self.meta.queued.is_empty()
            && self.meta.claimed.is_empty()
            && self.meta.parked.is_none()
            && self.pending_approvals.is_empty()
            && self.pending_secrets.is_empty()
            && self.scheduled_limit.is_none()
            && self.resume_at.is_none()
            && self.native_live.is_empty()
            && !matches!(self.session, SessionSlot::Starting(_))
    }
}

impl ThreadManager {
    async fn write_move(
        &self,
        record: &mut ThreadRecord,
        next: Option<ComputerMove>,
        confirming: bool,
    ) -> Result<ThreadSummary, ManagerError> {
        let old = record.meta.moves.clone();
        // A harness may wake up on its own after a turn (ADR-078). Stop
        // its pump at the ownership boundary, and preserve the continuation
        // if we need to release this checkout after a refusal.
        let leaving = !record.move_closed()
            && next
                .as_ref()
                .is_some_and(|m| m.phase == MovePhase::Departing);
        let old_handoff = record.meta.handoff_pending;
        let generation = record.live_generation().filter(|_| leaving);
        if generation.is_some() {
            record.owe_history_after_retiring();
        }
        record.meta.moves.outgoing = next;
        record.meta.moves.confirming = confirming;
        match self.inner.emit(record, vec![], vec![]).await {
            Ok((summary, _)) => {
                if let Some((session, done)) =
                    generation.and_then(|g| record.retire_idle_session(g))
                {
                    self.inner
                        .retire_in_background(record.meta.thread_id.clone(), session, done);
                }
                Ok(summary)
            }
            Err(err) => {
                record.meta.handoff_pending = old_handoff;
                record.meta.moves = old;
                Err(err)
            }
        }
    }

    /// Checked under the record lock on both sides of the session switch
    /// gate, and before a direct steer. A pending move loses to a new send.
    pub(super) async fn before_move_send(
        &self,
        record: &mut ThreadRecord,
    ) -> Result<(), ManagerError> {
        record.check_move_open()?;
        if record.meta.moves.outgoing.is_some() {
            self.write_move(record, None, false).await?;
        }
        Ok(())
    }

    pub(crate) async fn begin_move(
        &self,
        id: &ThreadId,
        mut attempt: ComputerMove,
    ) -> Result<ThreadSummary, ManagerError> {
        if !self.thread_moves_enabled().await {
            return Err(ManagerError::Unsupported(
                "Turn on thread moves in Labs.".into(),
            ));
        }
        let handle = self.inner.handle(id).await?;
        let settings = handle.lock().await.settings_lock.clone();
        let _settings = settings.lock().await;
        let switch = handle.lock().await.switch_lock.clone();
        let _switch = switch.lock().await;
        let mut record = handle.lock().await;
        if record.closed
            || !groups::groupable(&record.meta)
            || record.meta.chat
            || record.meta.agent_id.is_some()
            || record
                .meta
                .moves
                .outgoing
                .as_ref()
                .is_some_and(|m| !matches!(m.phase, MovePhase::Failed { .. }))
        {
            return Err(ManagerError::Conflict(
                "This thread cannot move now.".into(),
            ));
        }
        attempt.phase = if record.active.is_some() {
            MovePhase::Pending
        } else if record.can_depart() {
            MovePhase::Departing
        } else {
            MovePhase::Failed {
                reason: MoveFailure::Busy,
            }
        };
        crate::server::check_effect().map_err(|e| ManagerError::Conflict(e.message))?;
        self.write_move(&mut record, Some(attempt), false).await
    }

    pub(crate) async fn cancel_move(
        &self,
        id: &ThreadId,
        attempt: &str,
    ) -> Result<ThreadSummary, ManagerError> {
        let handle = self.inner.handle(id).await?;
        let mut record = handle.lock().await;
        if !record.meta.moves.outgoing.as_ref().is_some_and(|m| {
            m.id == attempt && matches!(m.phase, MovePhase::Pending | MovePhase::Failed { .. })
        }) {
            return Err(ManagerError::Conflict(
                "This move is no longer waiting.".into(),
            ));
        }
        crate::server::check_effect().map_err(|e| ManagerError::Conflict(e.message))?;
        self.write_move(&mut record, None, false).await
    }

    pub(crate) async fn await_departure(
        &self,
        id: &ThreadId,
        attempt: &str,
    ) -> Result<bool, ManagerError> {
        let mut events = self.subscribe_shared();
        let handle = self.inner.handle(id).await?;
        loop {
            {
                let mut record = handle.lock().await;
                let Some(mut current) = record
                    .meta
                    .moves
                    .outgoing
                    .clone()
                    .filter(|m| m.id == attempt)
                else {
                    return Ok(false);
                };
                match current.phase {
                    MovePhase::Departing => return Ok(true),
                    MovePhase::Pending if record.active.is_none() => {
                        let ready = record.can_depart();
                        current.phase = if ready {
                            MovePhase::Departing
                        } else {
                            MovePhase::Failed {
                                reason: MoveFailure::Busy,
                            }
                        };
                        self.write_move(&mut record, Some(current), false).await?;
                        return Ok(ready);
                    }
                    MovePhase::Pending => {}
                    _ => return Ok(false),
                }
            }
            // Subscribe before checking, including when the turn ends while
            // the client is still waiting for the start acknowledgement.
            while let Ok(event) = events.recv().await {
                if &event.thread_id == id {
                    break;
                }
            }
        }
    }

    pub(crate) async fn export_move(
        &self,
        id: &ThreadId,
    ) -> Result<(String, Conversation), MoveFailure> {
        let handle = self
            .inner
            .handle(id)
            .await
            .map_err(|_| MoveFailure::Interrupted)?;
        let retiring = handle.lock().await.retiring.clone();
        if let Some(mut session) = retiring {
            tokio::time::timeout(RETIRING_SESSION_WAIT, session.wait_for(|done| *done))
                .await
                .map_err(|_| MoveFailure::Busy)?
                .map_err(|_| MoveFailure::Interrupted)?;
        }
        let origin = self.inner.origin_of(id).await;
        let unproven = matches!(origin, super::checkout::Origin::Unproven);
        // The looks at the folder below, and after its files were read, go by it.
        if let super::checkout::Origin::Recorded(checkout) = origin {
            self.inner.record_origin(&handle, checkout).await;
        }
        // What stands in a removed worktree's place is not this thread's to
        // send (ADR-264).
        if unproven || !self.inner.worktree_is_there(&handle).await {
            return Err(MoveFailure::Repository);
        }
        let record = handle.lock().await;
        if !record.can_depart() || !record.move_closed() {
            return Err(MoveFailure::Busy);
        }
        let meta = &record.meta;
        let messages = self
            .inner
            .journaled_history(id)
            .await
            .map_err(|_| MoveFailure::Interrupted)?
            .into_iter()
            .map(|entry| entry.message)
            // Local handoffs and thread_read include tool outcomes as system
            // entries. Only the conversation travels to another computer.
            .filter(|message| matches!(message.role, MessageRole::User | MessageRole::Assistant))
            .collect();
        Ok((
            meta.workspace_path.clone(),
            Conversation {
                harness: meta.harness,
                model: meta.model.clone(),
                title: meta.title.clone(),
                created: meta.created_at,
                mode: meta.runtime_mode,
                effort: meta.reasoning_effort.clone(),
                fast: meta.fast,
                group: meta.group.clone(),
                pinned: record.state.pinned(),
                person_started: !meta
                    .start_id
                    .as_deref()
                    .is_some_and(|id| id.starts_with(AGENT_LAUNCH_PREFIX)),
                messages,
                foreign: meta.has_foreign_code(),
                on_pull_request: meta.on_pull_request,
            },
        ))
    }

    /// Whether the files that were just read for a move are the thread's: reading
    /// them takes minutes, and something else can be in the folder since.
    pub(crate) async fn check_moved_files(&self, id: &ThreadId) -> Result<(), MoveFailure> {
        let handle = self.inner.handle(id).await;
        let handle = handle.map_err(|_| MoveFailure::Interrupted)?;
        if self.inner.worktree_is_there(&handle).await {
            Ok(())
        } else {
            Err(MoveFailure::Repository)
        }
    }

    /// A confirming source can be released only by a definitive receipt
    /// (or definitive refusal) from this exact authenticated destination.
    pub(crate) async fn set_departure(
        &self,
        id: &ThreadId,
        attempt: &str,
        outcome: Option<Result<ThreadId, MoveFailure>>,
    ) -> Result<(), ManagerError> {
        let handle = self.inner.handle(id).await?;
        let mut record = handle.lock().await;
        let Some(mut current) = record
            .meta
            .moves
            .outgoing
            .clone()
            .filter(|m| m.id == attempt && m.phase == MovePhase::Departing)
        else {
            return Err(ManagerError::Conflict("The move has changed.".into()));
        };
        let confirming = outcome.is_none();
        current.phase = match outcome {
            None => MovePhase::Departing,
            Some(Ok(thread_id)) => MovePhase::Departed { thread_id },
            Some(Err(reason)) => MovePhase::Failed { reason },
        };
        let departed = matches!(current.phase, MovePhase::Departed { .. });
        self.write_move(&mut record, Some(current), confirming)
            .await?;
        drop(record);
        // Nothing here can take a watch's wake any more: every send is
        // refused, so the watch would be retried on each poll (ADR-250).
        if departed && let Some(source) = self.inner.link_facts.get() {
            source.stop_watching(id).await;
        }
        Ok(())
    }

    /// Whether the thread now continues on another computer. One still
    /// departing does not count: the move can fail and leave it here.
    pub(crate) async fn departed(&self, id: &ThreadId) -> bool {
        let Ok(handle) = self.inner.handle(id).await else {
            return false;
        };
        let record = handle.lock().await;
        record
            .meta
            .moves
            .outgoing
            .as_ref()
            .is_some_and(|m| matches!(m.phase, MovePhase::Departed { .. }))
    }

    pub(crate) async fn recovering_moves(&self) -> Vec<(ThreadId, ComputerMove)> {
        let handles: Vec<_> = self.inner.threads.lock().await.values().cloned().collect();
        let mut moves = Vec::new();
        for handle in handles {
            let record = handle.lock().await;
            if record.meta.moves.confirming
                && let Some(attempt) = record.meta.moves.outgoing.clone()
            {
                moves.push((record.meta.thread_id.clone(), attempt));
            }
        }
        moves
    }
}

impl ThreadManager {
    pub(crate) async fn move_receipt(&self, key: &str) -> Result<Option<ThreadId>, ManagerError> {
        self.inner
            .journal
            .list_imported_sources()
            .await
            .map(|claims| {
                claims
                    .into_iter()
                    .find(|claim| claim.key == key)
                    .map(|claim| claim.thread_id)
            })
            .map_err(|err| ManagerError::Internal(err.to_string()))
    }

    /// A registered adapter alone says nothing about the CLI on this computer.
    pub(crate) async fn check_move_harness(&self, harness: HarnessKind) -> Result<(), MoveFailure> {
        if harness == HarnessKind::Acp {
            return Err(MoveFailure::Harness);
        }
        let catalog = self.inner.harnesses.clone();
        match tokio::task::spawn_blocking(move || catalog.detect_install(harness))
            .await
            .map_err(|_| MoveFailure::Interrupted)?
        {
            rein_harness::Detection::Installed(_) => Ok(()),
            rein_harness::Detection::Missing => Err(MoveFailure::HarnessMissing),
            rein_harness::Detection::TimedOut => Err(MoveFailure::HarnessTimeout),
        }
    }

    pub(crate) async fn accept_move(
        &self,
        key: &str,
        project: &str,
        snapshot: crate::thread_move_git::Snapshot,
        conversation: Conversation,
        work: carried::Work,
    ) -> Result<ThreadId, MoveFailure> {
        use crate::worktrees::create::WorktreeBase;
        if !self.thread_moves_enabled().await {
            return Err(MoveFailure::Disabled);
        }
        self.check_move_harness(conversation.harness).await?;
        if let Some(group) = &conversation.group {
            group
                .group()
                .check()
                .map_err(|_| MoveFailure::Interrupted)?;
        }
        let creator = self.inner.worktrees.get().ok_or(MoveFailure::Git)?;
        let _admission = creator.admit().map_err(|_| MoveFailure::Interrupted)?;
        let request = rein_protocol::WorktreeRequest::Named(snapshot.branch.clone());
        let mut created = creator
            .create_for_thread_from(
                project,
                &request,
                "",
                WorktreeBase::Moved(snapshot.head.clone()),
                conversation.foreign,
            )
            .await
            .map_err(|_| MoveFailure::Git)?;
        let path = created.path.clone();
        created.writes(snapshot.clone());
        let made = created.clone();
        let guard = WorktreeRollback(Some(created));
        let workspace_path = path.to_str().ok_or(MoveFailure::Git)?.to_owned();
        let (checkout, identity) = tokio::task::spawn_blocking(move || {
            // Nothing is written into another checkout that took its place, and
            // the thread does not get one either.
            made.accept().map_err(|_| MoveFailure::Git)?;
            snapshot.restore(&path)?;
            made.accept().map_err(|_| MoveFailure::Git)
        })
        .await
        .map_err(|_| MoveFailure::Interrupted)??;
        let thread_id = ThreadId::new_uuid_v7();
        let now = self.now();
        let meta = ThreadMeta {
            thread_id: thread_id.clone(),
            parent_thread_id: None,
            subagent_id: None,
            host: self.local_host(),
            harness: conversation.harness,
            agent_id: None,
            title: conversation.title,
            title_source: TitleSource::Prompt,
            workspace_path,
            model: conversation.model,
            reported_model: None,
            effort_named: Some(conversation.effort.is_some()),
            runtime_mode: conversation.mode,
            reasoning_effort: conversation.effort,
            fast: conversation.fast,
            advertised_models: Vec::new(),
            model_fast: Default::default(),
            worktree: Some(request),
            created_at: conversation.created.min(now),
            usage: Usage::default(),
            context: None,
            resume_id: None,
            agent_fingerprint: None,
            parked: None,
            pending_rewind: None,
            worktree_identity: Some(identity),
            checkout: Some(checkout),
            on_pull_request: conversation.on_pull_request || conversation.foreign,
            provider_turns: Default::default(),
            queued: Vec::new(),
            claimed: Vec::new(),
            imported: None,
            forked_from: None,
            handoff_pending: true,
            switch_generation: 0,
            chat: false,
            start_id: (!conversation.person_started)
                .then(|| format!("{AGENT_LAUNCH_PREFIX}move:{thread_id}")),
            previous_harnesses: Vec::new(),
            side_chat_of: None,
            restart: Default::default(),
            group: conversation.group,
            goal: None,
            goal_controls: Vec::new(),
            instructions: Default::default(),
            moves: crate::journal::ThreadMoves {
                project: Some(project.to_owned()),
                ..Default::default()
            },
        };
        if !self.thread_moves_enabled().await {
            return Err(MoveFailure::Disabled);
        }
        if self
            .commit_history(
                meta,
                conversation.messages,
                now,
                key.to_owned(),
                String::new(),
                conversation.pinned,
                work,
            )
            .await
            .map_err(|_| MoveFailure::Interrupted)?
        {
            guard.keep();
            Ok(thread_id)
        } else {
            Err(MoveFailure::Interrupted)
        }
    }
}
