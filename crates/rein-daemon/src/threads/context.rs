//! Context recovery keeps the active dispatch, including its queue claim,
//! attachments and permission ceiling. Only the harness session changes.
//!
//! A session that compacts in place (Claude Code, ADR-245) is first asked to:
//! rein sends `/compact` on the same session, and once the harness reports
//! the compaction done the refused prompt goes again there. A failed
//! compaction, one that does not finish within
//! [`crate::compaction::OVERFLOW_COMPACT_DEADLINE`], or a second refusal of the
//! same turn falls back to the ADR-177 fresh session with recent history.

use super::*;

pub(super) const NOTE: &str = "Started a fresh session with recent history: the context was full";
pub(super) const TOO_LARGE: &str = "Your message and attachments are too large. Shorten the message, remove attachments, or choose a model with a larger context window.";
pub(super) const APPROVAL: &str =
    "The context is full. Answer or dismiss the pending request before trying again.";
pub(super) const BUSY: &str =
    "The context is full. Let background work finish or stop it before trying again.";

/// What a completion that ended a native overflow compaction means.
pub(super) enum OverflowEnd {
    /// The completion was the compaction's own: the refused prompt goes
    /// again on this session (or the turn already ended elsewhere).
    Consumed,
    /// The person stopped the turn while it compacted.
    Stopped,
    /// The compaction failed: recover with a fresh session, reporting the
    /// provider's original refusal if that is refused too.
    Fallback(Arc<TurnDispatch>, String),
}

impl Inner {
    /// Called under the record lock on a terminal refusal, either from the
    /// prompt write itself or after the pump has seen its failed completion.
    /// A stale pump, a Stop or a second overflow never claims another attempt.
    pub(super) async fn recover_context(
        &self,
        record: &mut ThreadRecord,
        generation: u64,
        turn: &Arc<TurnDispatch>,
    ) -> Result<bool, &'static str> {
        if let Some(refused) = self.recovery_refusal(record, generation, turn) {
            return refused;
        }
        #[cfg(test)]
        turn.pause_recovery().await;
        // Stop and requeue compete under the dispatch lock. Once requeued,
        // retire this generation even if Stop cancels the pending retry while
        // the journal write is in flight.
        if !matches!(turn.recover_lost_session().await, RecoveryOutcome::Requeue) {
            return Ok(false);
        }
        self.retire_for_context(record, generation, turn).await
    }

    /// Why a refused turn cannot get a new context now, or `None` when it
    /// can: `Ok(false)` for a turn this call is not the one to recover (a
    /// stale pump, a Stop, a second overflow), `Err` with what the person
    /// should do.
    fn recovery_refusal(
        &self,
        record: &ThreadRecord,
        generation: u64,
        turn: &Arc<TurnDispatch>,
    ) -> Option<Result<bool, &'static str>> {
        if record.closed
            || record.force_stop_holds()
            || record.session.generation() != Some(generation)
            || !record.active.as_ref().is_some_and(|active| {
                Arc::ptr_eq(&active.dispatch, turn) && !active.provider && !active.provider_inside
            })
            || turn.state() != DispatchState::Claimed
            || turn.recovered.load(Ordering::SeqCst)
            || record.scheduled_limit.is_some()
        {
            return Some(Ok(false));
        }
        let input = &turn.input;
        let window = record.resolved_context_window();
        if crate::handoff::room(
            window,
            &input.text,
            input.attachments.iter().map(|a| &a.media_type),
        )
        .is_err()
        {
            return Some(Err(TOO_LARGE));
        }
        if !record.pending_approvals.is_empty() {
            return Some(Err(APPROVAL));
        }
        // Scheduled jobs alone do not block recovery (ADR-228).
        if record.waits.holds_session_for_work(generation)
            || !record.native_live.is_empty()
            || record
                .active
                .as_ref()
                .is_some_and(|active| !active.tools.is_empty())
        {
            return Some(Err(BUSY));
        }
        None
    }

    /// The requeued turn's session is retired: the next start is a fresh
    /// session that owes the thread's recent history (ADR-177).
    async fn retire_for_context(
        &self,
        record: &mut ThreadRecord,
        generation: u64,
        turn: &Arc<TurnDispatch>,
    ) -> Result<bool, &'static str> {
        let window = record.resolved_context_window();
        let mut next = record.meta.clone();
        next.resume_id = None;
        next.agent_fingerprint = None;
        next.handoff_pending = true;
        next.context = None;
        next.provider_turns = crate::journal::ProviderTurns::Remove(vec![turn.turn_id.clone()]);
        if let Some(imported) = &mut next.imported {
            imported.native_resume = false;
        }
        if let Some(fork) = &mut next.forked_from {
            fork.native_fork = false;
        }
        if next.pending_rewind.is_some() {
            next.pending_rewind = Some(rein_protocol::PendingRewind::Handoff);
        }
        if let Err(error) = self.journal.upsert_thread(&next).await {
            // Restore the claim for ordinary failure settlement unless Stop
            // already took the pending turn.
            turn.claim();
            tracing::warn!(%error, "could not save the context handoff");
            return Ok(false);
        }
        next.provider_turns = Default::default();
        record.meta = next;
        turn.recovered.store(true, Ordering::SeqCst);
        turn.handoff_applied.store(false, Ordering::SeqCst);
        record.context_window = window;
        record.memory_epoch += 1;
        record.take_transport_report(&turn.turn_id);
        record.clear_session(generation);
        // The caller may be the pump itself. Dropping its handle does not
        // abort it, and the generation check fences any late reports.
        record.pump = None;
        let thread_id = record.meta.thread_id.clone();
        if let Some(active) = record.active.as_mut() {
            active.native_turn_id = None;
            if let Some(message) = active.end_message(&thread_id) {
                self.emit(record, Vec::new(), vec![message]).await.ok();
            }
        }
        Ok(true)
    }

    /// How long a native compaction after a context refusal may take.
    fn overflow_compact_deadline(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.overflow_compact_deadline_ms.load(Ordering::SeqCst))
    }

    /// Called by the pump under the record lock on a refused turn's failed
    /// completion, before [`Self::recover_context`]. A session that compacts
    /// in place (Claude Code) is asked to, once per turn, and keeps the turn
    /// meanwhile: its completion is read by [`Self::overflow_compact_ended`].
    /// Returns whether the compaction was asked for; `false` leaves the turn
    /// to the fresh-session recovery as before.
    pub(super) fn try_overflow_compact(
        self: &Arc<Self>,
        handle: &ThreadHandle,
        record: &mut ThreadRecord,
        generation: u64,
        turn: &Arc<TurnDispatch>,
        session: &SharedSession,
        message: &str,
    ) -> bool {
        if turn.native_compact_tried.load(Ordering::SeqCst)
            || record.compaction.overflow.is_some()
            || !record.session.is_live(session)
            || self.recovery_refusal(record, generation, turn).is_some()
        {
            return false;
        }
        // Asked without waiting: a session that is busy writing or being
        // cancelled is not one to compact now.
        let native = session
            .try_lock()
            .is_ok_and(|session| session.compacts_on_overflow());
        if !native {
            return false;
        }
        turn.native_compact_tried.store(true, Ordering::SeqCst);
        record.compaction.overflow = Some(crate::compaction::OverflowCompact {
            turn_id: turn.turn_id.clone(),
            generation,
            message: message.to_owned(),
            compacted: false,
        });
        let inner = Arc::clone(self);
        let handle = handle.clone();
        let turn = Arc::clone(turn);
        let session = Arc::clone(session);
        tokio::spawn(async move {
            inner
                .run_overflow_compact(handle, generation, turn, session)
                .await;
        });
        true
    }

    /// Writes the `/compact` and holds the deadline. A write that fails, a
    /// Stop that came first, or a compaction still running at the deadline
    /// ends in [`Self::overflow_compact_fallback`].
    ///
    /// The deadline is one absolute instant from the moment the compaction
    /// is asked for: waiting for the session and cancel locks and the write
    /// itself count against it, and a write still blocked at the deadline is
    /// dropped (its guards with it) so the fallback can run.
    async fn run_overflow_compact(
        self: Arc<Self>,
        handle: ThreadHandle,
        generation: u64,
        turn: Arc<TurnDispatch>,
        session: SharedSession,
    ) {
        let deadline = tokio::time::Instant::now() + self.overflow_compact_deadline();
        let write = async {
            let mut guard = session.lock().await;
            // The same fence a prompt write takes: a Stop is ordered either
            // before the write (the turn settles interrupted) or after it,
            // where its cancel reaches the running compaction.
            let fence = session.cancel.lock().await;
            if turn.state() != DispatchState::Claimed {
                return false;
            }
            let sent = guard
                .send(rein_harness::UserInput {
                    text: checkpoints::compact_prompt(None),
                    attachments: Vec::new(),
                })
                .await;
            drop(fence);
            match sent {
                Ok(()) => true,
                Err(error) => {
                    tracing::info!(%error, "could not ask the harness to compact; starting a fresh session");
                    false
                }
            }
        };
        match tokio::time::timeout_at(deadline, write).await {
            Ok(true) => tokio::time::sleep_until(deadline).await,
            Ok(false) => {}
            Err(_) => {
                tracing::info!(
                    "the harness did not take the /compact in time; starting a fresh session"
                );
            }
        }
        self.overflow_compact_fallback(&handle, generation, &turn, &session)
            .await;
    }

    /// The native compaction could not be asked for, or did not end in
    /// time: the ADR-177 fresh session takes the turn, as it would have
    /// without it, and the hung session is shut down. A no-op once the
    /// compaction ended or the turn moved on.
    async fn overflow_compact_fallback(
        self: &Arc<Self>,
        handle: &ThreadHandle,
        generation: u64,
        turn: &Arc<TurnDispatch>,
        session: &SharedSession,
    ) {
        let mut record = handle.lock().await;
        let Some(armed) = record
            .compaction
            .overflow
            .take_if(|armed| armed.generation == generation && armed.turn_id == turn.turn_id)
        else {
            return;
        };
        if record.session.generation() != Some(generation)
            || !record
                .dispatch_for(&turn.turn_id)
                .is_some_and(|active| Arc::ptr_eq(&active, turn))
        {
            return;
        }
        let end = match turn.state() {
            DispatchState::ClaimedStopped => {
                TurnEnd::new(TurnStatus::Interrupted, Usage::default())
            }
            DispatchState::Claimed => {
                // The harness's compaction never finished: its row ends now,
                // before the session it ran in is retired (ADR-245).
                self.close_running_compaction_now(
                    &mut record,
                    rein_protocol::CompactionStatus::Failed,
                    Some("the compaction did not finish in time"),
                )
                .await;
                match self.recover_context(&mut record, generation, turn).await {
                    Ok(true) => {
                        drop(record);
                        // The new session does not wait for the hung one:
                        // its shutdown may wait on a write still stuck in it.
                        let session = Arc::clone(session);
                        tokio::spawn(async move {
                            let _ = session.lock().await.shutdown().await;
                        });
                        self.spawn_session(handle.clone());
                        return;
                    }
                    Ok(false) => TurnEnd::failed(armed.message, None, false),
                    Err(reason) => TurnEnd::failed(reason.into(), None, false),
                }
            }
            // Another path owns the turn now.
            _ => return,
        };
        let settled = self
            .settle_turn_locked(&mut record, &turn.turn_id, end)
            .await;
        drop(record);
        if settled {
            self.spawn_advance(handle.clone());
        }
    }

    /// The pump read a turn completion on `generation`. When it ends the
    /// native compaction a refused turn waits for, this says what happens
    /// to the turn; `None` when no such compaction was running.
    ///
    /// A completed compaction puts the refused prompt back on this same
    /// session, keeping its turn; anything else falls back to the fresh
    /// session, and a Stop ends the turn interrupted.
    pub(super) async fn overflow_compact_ended(
        self: &Arc<Self>,
        handle: &ThreadHandle,
        record: &mut ThreadRecord,
        generation: u64,
        session: &SharedSession,
        status: TurnStatus,
    ) -> Option<OverflowEnd> {
        let armed = record
            .compaction
            .overflow
            .take_if(|armed| armed.generation == generation)?;
        let turn = record.dispatch_for(&armed.turn_id)?;
        if turn.state() == DispatchState::ClaimedStopped {
            return Some(OverflowEnd::Stopped);
        }
        if status != TurnStatus::Completed || !armed.compacted || !record.session.is_live(session) {
            // The compaction cut nothing: its row ends failed before the
            // turn moves to a fresh session (ADR-245).
            self.close_running_compaction_now(
                record,
                rein_protocol::CompactionStatus::Failed,
                Some("the compaction did not finish"),
            )
            .await;
            return Some(OverflowEnd::Fallback(turn, armed.message));
        }
        match turn.recover_lost_session().await {
            RecoveryOutcome::Requeue => {
                turn.native_compacted.store(true, Ordering::SeqCst);
                if let Some(active) = record.active.as_mut() {
                    active.native_turn_id = None;
                }
                let inner = Arc::clone(self);
                let handle = handle.clone();
                tokio::spawn(async move {
                    inner.schedule_active(&handle).await;
                });
                Some(OverflowEnd::Consumed)
            }
            RecoveryOutcome::Stopped => Some(OverflowEnd::Stopped),
            RecoveryOutcome::Settled => Some(OverflowEnd::Consumed),
        }
    }

    pub(super) async fn note_context_recovery(
        &self,
        record: &mut ThreadRecord,
        turn: &TurnDispatch,
    ) {
        let note = Event::ItemCompleted {
            thread_id: record.meta.thread_id.clone(),
            turn_id: turn.turn_id.clone(),
            item: Item::Message {
                item_id: format!("context_recovery_{}", turn.turn_id),
                role: MessageRole::System,
                text: NOTE.into(),
                attachments: Vec::new(),
            },
            at: None,
        };
        if let Err(error) = self.emit(record, Vec::new(), vec![note]).await {
            tracing::warn!(%error,"could not record a context recovery");
        }
    }
}
