//! Context recovery keeps the active dispatch, including its queue claim,
//! attachments and permission ceiling. Only the harness session changes.

use super::*;

pub(super) const NOTE: &str = "Started a fresh session with recent history: the context was full";
pub(super) const TOO_LARGE: &str = "Your message and attachments are too large. Shorten the message, remove attachments, or choose a model with a larger context window.";
pub(super) const APPROVAL: &str =
    "The context is full. Answer or dismiss the pending request before trying again.";
pub(super) const BUSY: &str =
    "The context is full. Let background work finish or stop it before trying again.";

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
            return Ok(false);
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
            return Err(TOO_LARGE);
        }
        if !record.pending_approvals.is_empty() {
            return Err(APPROVAL);
        }
        // Scheduled jobs alone do not block recovery (ADR-228).
        if record.waits.holds_session_for_work(generation)
            || !record.native_live.is_empty()
            || record
                .active
                .as_ref()
                .is_some_and(|active| !active.tools.is_empty())
        {
            return Err(BUSY);
        }
        #[cfg(test)]
        turn.pause_recovery().await;
        // Stop and requeue compete under the dispatch lock. Once requeued,
        // retire this generation even if Stop cancels the pending retry while
        // the journal write is in flight.
        if !matches!(turn.recover_lost_session().await, RecoveryOutcome::Requeue) {
            return Ok(false);
        }
        let mut next = record.meta.clone();
        next.resume_id = None;
        next.agent_fingerprint = None;
        next.handoff_pending = true;
        next.context = None;
        next.provider_turns.remove(turn.turn_id.as_str());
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
        record.meta = next;
        turn.recovered.store(true, Ordering::SeqCst);
        turn.handoff_applied.store(false, Ordering::SeqCst);
        record.context_window = window;
        record.native_memory = None;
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
