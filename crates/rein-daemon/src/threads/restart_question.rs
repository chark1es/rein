//! A session that is gone cannot take an approval. The latest question
//! its main agent left open can still be answered as ordinary text (ADR-313).

use super::{
    ApprovalKind, Event, ManagerError, SendMode, SendWork, ThreadId, ThreadManager, ThreadRecord,
    TurnId, upkeep::NewestTurn,
};

pub(super) fn outstanding(record: &ThreadRecord, turn: &TurnId) -> Option<String> {
    if record.meta.parent_thread_id.is_some() || record.meta.subagent_id.is_some() {
        return None;
    }
    record
        .pending_approvals
        .iter()
        .rev()
        .find(|(_, hand)| {
            hand.kind == ApprovalKind::Question
                && hand.owning_turn() == Some(turn)
                && !hand.mirror
                && hand.subagent_id.is_none()
                && hand.options.iter().all(|o| o.decision.is_none())
        })
        .map(|(id, _)| id.clone())
}

fn question<'a>(event: &'a Event, thread: &ThreadId, turn: &TurnId) -> Option<&'a str> {
    match event {
        Event::ApprovalRequested {
            thread_id,
            turn_id,
            approval_id,
            subagent_id: None,
            native_subagent: None,
            kind: ApprovalKind::Question,
            options,
            ..
        } if thread_id == thread
            && turn_id == turn
            && options.iter().all(|o| o.decision.is_none()) =>
        {
            Some(approval_id)
        }
        _ => None,
    }
}

pub(super) fn interrupted(
    record: &ThreadRecord,
    latest: &NewestTurn,
    open: &[String],
) -> Option<String> {
    if record.meta.parent_thread_id.is_some() || record.meta.subagent_id.is_some() {
        return None;
    }
    latest.events.iter().rev().find_map(|wire| {
        let id = question(&wire.event, &record.meta.thread_id, &latest.turn_id)?;
        open.iter()
            .any(|waiting| waiting == id)
            .then(|| id.to_owned())
    })
}

fn stale() -> ManagerError {
    ManagerError::Conflict("This question is no longer waiting for an answer.".into())
}

impl ThreadManager {
    pub(crate) async fn answer_interrupted_question(
        &self,
        thread: &ThreadId,
        turn: &TurnId,
        id: &str,
        answers: &[(Vec<String>, String)],
    ) -> Result<(), ManagerError> {
        let handle = self.inner.handle(thread).await?;
        {
            let mut record = handle.lock().await;
            if record.closed
                || record.active.is_some()
                || record.meta.parent_thread_id.is_some()
                || record.meta.subagent_id.is_some()
            {
                return Err(stale());
            }
            let mark = record
                .meta
                .restart
                .interrupted
                .as_mut()
                .filter(|mark| {
                    &mark.turn_id == turn
                        && mark.awaiting_person
                        && mark.question_id.as_deref() == Some(id)
                })
                .ok_or_else(stale)?;
            if answers.is_empty() {
                // Dismiss the card only. Continue still needs a person's choice.
                let before = mark.clone();
                mark.question_id = None;
                if let Err(error) = self.inner.emit(&mut record, vec![], vec![]).await {
                    record.meta.restart.interrupted = Some(before);
                    return Err(error);
                }
                return Ok(());
            }
        }
        let latest = self
            .inner
            .newest_turn(thread)
            .await
            .filter(|t| &t.turn_id == turn)
            .ok_or_else(stale)?;
        if latest.events.iter().any(|wire| match &wire.event {
            Event::ThreadRewound { .. } => true,
            Event::ApprovalResolved {
                approval_id,
                option_id,
                by_device,
                public_answer,
                ..
            } => {
                approval_id == id
                    && (option_id.is_some() || by_device.is_some() || *public_answer == Some(false))
            }
            _ => false,
        }) {
            return Err(stale());
        }
        let event = latest
            .events
            .iter()
            .find(|wire| question(&wire.event, thread, turn) == Some(id))
            .ok_or_else(stale)?;
        let text = {
            let record = handle.read().await;
            let event = self.inner.redact_exported(&record, event.event.clone());
            message(&event, answers).ok_or_else(|| {
                ManagerError::InvalidRequest(
                    "Check the answers to the interrupted question.".into(),
                )
            })?
        };
        // The send rechecks this exact mark under the lock. Its accepting
        // append consumes it, so a concurrent reply or a retry cannot win too.
        self.send_message_with_work(
            thread,
            text,
            Vec::new(),
            SendWork {
                mode: SendMode::Queue,
                restart_of: Some((turn.clone(), Some(id.to_owned()))),
                ..SendWork::default()
            },
        )
        .await
        .map(|_| ())
    }
}

/// Resolve suggestions against the scrubbed card. Opaque provider ids and
/// unrecognised choices never become answer text.
fn message(event: &Event, answers: &[(Vec<String>, String)]) -> Option<String> {
    let Event::ApprovalRequested {
        prompt,
        questions,
        options,
        ..
    } = event
    else {
        return None;
    };
    if answers.len() != questions.len().max(1) {
        return None;
    }
    let mut lines = Vec::new();
    for (index, (picks, words)) in answers.iter().enumerate() {
        let q = questions.get(index);
        let words = words.trim();
        let count = picks.len() + usize::from(!words.is_empty());
        if count == 0 || (count > 1 && !q.is_some_and(|q| q.multi_select)) {
            return None;
        }
        let mut choices = Vec::new();
        for (n, key) in picks.iter().enumerate() {
            if picks[..n].contains(key) {
                return None;
            }
            let label = match q {
                Some(q) => {
                    &q.options
                        .iter()
                        .find(|o| o.id.as_ref().unwrap_or(&o.label) == key)?
                        .label
                }
                None => &options.iter().find(|o| &o.label == key)?.label,
            };
            choices.push(label.as_str());
        }
        if !words.is_empty() {
            choices.push(words)
        }
        let asked = q.map_or(prompt, |q| &q.question);
        lines.push(format!("{asked}\n{}", choices.join(", ")));
    }
    Some(lines.join("\n\n"))
}
