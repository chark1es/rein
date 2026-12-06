//! Agent and outside-client writes, authorized inside the write transaction.
//!
//! Every rule that decides whether an agent may change a memory is checked
//! here, under the store's writer lock and in the same SQLite transaction as
//! the write, against the row the write is about to change: read access,
//! write scope, the revision the agent read, protection (pinned or written
//! or asked for by the person), pending review, tombstones and duplicates.
//! A check made earlier, outside this transaction, could be overtaken by a
//! pin, an edit or a delete; one made here cannot.
//!
//! Accepting a suggestion is here too: it applies a proposal's changed
//! fields only while the target is still at the revision the agent read,
//! and consumes the suggestion in the same transaction.

use rein_protocol::{
    HarnessKind, Memory, MemoryId, MemoryOrigin, MemoryProposal, MemoryScopeKind, MemoryStatus,
    MemoryVerification, ThreadId,
};

use super::{
    Access, Actor, Change, MemoryStore, NewMemory, ScopeSet, harness_label, live_duplicate,
    store_error, tombstoned,
};
use crate::MemoryError;

/// Who is writing, what it may read and what it may change.
#[derive(Clone, Debug)]
pub struct WriteAuthority {
    /// Recorded in the revision log.
    pub actor: Actor,
    /// What the caller may see. An id outside it is "not found".
    pub read: Access,
    /// What the caller may change: its own thread's working memory (never an
    /// ancestor's), its project, its machine, and personal memory as
    /// suggestions only.
    pub write: ScopeSet,
    /// The caller's own thread: an agent archives only what it saved.
    pub thread_id: Option<ThreadId>,
    /// Every write is a suggestion (outside agents).
    pub suggest_only: bool,
}

impl WriteAuthority {
    fn suggests(&self, kind: MemoryScopeKind) -> bool {
        self.suggest_only || kind == MemoryScopeKind::Global
    }

    fn harness(&self) -> Option<HarnessKind> {
        match &self.actor {
            Actor::Agent { harness, .. } => Some(*harness),
            _ => None,
        }
    }

    /// Read access, then write scope, against the row as it is now.
    fn check(&self, memory: &Memory) -> Result<(), MemoryError> {
        if !self.read.contains(memory.scope.kind, &memory.scope.id) {
            return Err(MemoryError::NotFound(memory.id.clone()));
        }
        if !self.write.contains(memory.scope.kind, &memory.scope.id) {
            return Err(MemoryError::Forbidden(
                "that memory belongs to another thread; an agent can read a parent thread's \
                 working memory but changes only its own"
                    .into(),
            ));
        }
        Ok(())
    }
}

/// What an agent write did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

/// An agent's verdict on a memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Feedback {
    /// It helped.
    Useful,
    /// It did not help.
    NotUseful,
    /// It is wrong.
    Incorrect,
    /// It was right once.
    Outdated,
}

impl Feedback {
    /// Parses the tool's word.
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "useful" => Self::Useful,
            "not_useful" => Self::NotUseful,
            "incorrect" => Self::Incorrect,
            "outdated" => Self::Outdated,
            _ => return None,
        })
    }

    /// The tool's word.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Useful => "useful",
            Self::NotUseful => "not_useful",
            Self::Incorrect => "incorrect",
            Self::Outdated => "outdated",
        }
    }
}

fn is_protected(memory: &Memory) -> bool {
    memory.pinned || memory.origin.is_from_person()
}

fn stale(memory: &Memory, read: u32) -> MemoryError {
    MemoryError::Conflict(format!(
        "memory {} changed since you read it (it is at revision {}, you read {read}); read it \
         again and decide whether your change still applies",
        memory.id, memory.revision
    ))
}

fn waiting_for_review() -> MemoryError {
    MemoryError::Conflict("that memory is waiting for the person's review".into())
}

fn deleted_by_person() -> MemoryError {
    MemoryError::Forbidden(
        "the person deleted a memory with this text; it will not be saved again".into(),
    )
}

fn truncate_chars(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        return value.to_owned();
    }
    let mut out: String = value.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// A test's hold between a write's call and its transaction.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct WritePause {
    /// Signalled when a write reaches the hold.
    pub reached: tokio::sync::Notify,
    /// The write continues once this is signalled.
    pub resume: tokio::sync::Notify,
}

impl MemoryStore {
    /// Holds an agent write before its transaction when a test asked for it:
    /// whatever the test does there is what the old "check, then write" code
    /// let slip between the two.
    async fn pause_for_tests(&self) {
        #[cfg(test)]
        {
            let pause = self
                .pause
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
            if let Some(pause) = pause {
                pause.reached.notify_one();
                pause.resume.notified().await;
            }
        }
    }

    /// Holds the next agent write until the test resumes it.
    #[cfg(test)]
    pub(crate) fn pause_next_agent_write(&self) -> std::sync::Arc<WritePause> {
        let pause = std::sync::Arc::new(WritePause::default());
        *self
            .pause
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(pause.clone());
        pause
    }

    /// Saves an agent's (or outside client's) new memory. Content must be
    /// cleaned. Refused outside the caller's write scope, as anything but a
    /// suggestion where it only suggests, and when the person deleted the
    /// same text from that scope; the same live text returns the existing
    /// memory.
    pub async fn agent_insert(
        &self,
        new: NewMemory,
        authority: &WriteAuthority,
        reason: &str,
    ) -> Result<(Memory, WriteOutcome), MemoryError> {
        self.pause_for_tests().await;
        if !authority.write.contains(new.scope_kind, &new.scope_id) {
            return Err(MemoryError::Forbidden(
                "an agent writes only to its own thread, project, machine or (as a \
                 suggestion) personal memory"
                    .into(),
            ));
        }
        if authority.suggests(new.scope_kind) && new.status != MemoryStatus::Suggested {
            return Err(MemoryError::Forbidden(
                "an agent only suggests personal memory; the person decides".into(),
            ));
        }
        if new.origin.is_from_person() || new.pinned {
            return Err(MemoryError::Forbidden(
                "only the person writes or pins their own memories".into(),
            ));
        }
        let hash = crate::model::content_hash(&new.title, &new.body);
        let _writer = self.writer.lock().await;
        let mut tx = self.pool.begin().await.map_err(store_error)?;
        if tombstoned(&mut tx, &hash, new.scope_kind, &new.scope_id).await? {
            return Err(deleted_by_person());
        }
        if let Some(existing) =
            live_duplicate(&mut tx, &hash, new.scope_kind, &new.scope_id, None).await?
        {
            return Ok((existing, WriteOutcome::Duplicate));
        }
        let outcome = if new.status == MemoryStatus::Suggested {
            WriteOutcome::Suggested
        } else {
            WriteOutcome::Saved
        };
        let memory = Self::insert_in(&mut tx, new, &authority.actor, reason).await?;
        tx.commit().await.map_err(store_error)?;
        Ok((memory, outcome))
    }

    /// An agent's correction. `title` and `body` are cleaned; at least one is
    /// set. A memory the person wrote or pinned, or a personal one, is not
    /// changed: a suggestion carrying only the changed fields and the
    /// revision read is saved instead.
    pub async fn agent_update(
        &self,
        id: &MemoryId,
        title: Option<String>,
        body: Option<String>,
        read_revision: u32,
        authority: &WriteAuthority,
        reason: &str,
    ) -> Result<(Memory, WriteOutcome), MemoryError> {
        self.pause_for_tests().await;
        let _writer = self.writer.lock().await;
        let mut tx = self.pool.begin().await.map_err(store_error)?;
        let current = Self::read_in(&mut tx, id)
            .await?
            .ok_or_else(|| MemoryError::NotFound(id.clone()))?;
        authority.check(&current)?;
        if current.revision != read_revision {
            return Err(stale(&current, read_revision));
        }
        if current.status == MemoryStatus::Suggested {
            return Err(waiting_for_review());
        }
        let new_title = title.clone().unwrap_or_else(|| current.title.clone());
        let new_body = body.clone().unwrap_or_else(|| current.body.clone());
        let hash = crate::model::content_hash(&new_title, &new_body);
        let (kind, scope_id) = (current.scope.kind, current.scope.id.clone());
        if tombstoned(&mut tx, &hash, kind, &scope_id).await? {
            return Err(deleted_by_person());
        }
        if is_protected(&current) || authority.suggests(kind) {
            // Unchanged text (or text another live memory already has) is a
            // duplicate, never a second suggestion.
            if let Some(existing) = live_duplicate(&mut tx, &hash, kind, &scope_id, None).await? {
                return Ok((existing, WriteOutcome::Duplicate));
            }
            let suggestion = NewMemory {
                category: current.category,
                scope_kind: kind,
                scope_id,
                title: new_title,
                body: new_body,
                details: None,
                tags: current.tags.clone(),
                origin: MemoryOrigin::AgentProposed,
                status: MemoryStatus::Suggested,
                verification: MemoryVerification::Unverified,
                importance: 3,
                priority: 0,
                pinned: false,
                proposal: Some(MemoryProposal::Update {
                    target: current.id.clone(),
                    reason: reason.to_owned(),
                    target_revision: current.revision,
                    title,
                    body,
                }),
                source_harness: authority.harness(),
                source_thread_id: authority.thread_id.clone(),
                source_turn_id: None,
                expires_at: None,
            };
            let memory = Self::insert_in(&mut tx, suggestion, &authority.actor, reason).await?;
            tx.commit().await.map_err(store_error)?;
            return Ok((memory, WriteOutcome::Suggested));
        }
        if let Some(existing) =
            live_duplicate(&mut tx, &hash, kind, &scope_id, Some(&current.id)).await?
        {
            return Ok((existing, WriteOutcome::Duplicate));
        }
        let memory = Self::update_in(
            &mut tx,
            id,
            Change {
                title,
                body,
                ..Change::default()
            },
            &authority.actor,
            reason,
            Some(read_revision),
        )
        .await?;
        tx.commit().await.map_err(store_error)?;
        Ok((memory, WriteOutcome::Saved))
    }

    /// An agent's "stop using this". It archives a memory its own thread
    /// saved; anything else (the person's, a pinned one, personal memory,
    /// another thread's project note) becomes a request to delete it.
    pub async fn agent_forget(
        &self,
        id: &MemoryId,
        read_revision: u32,
        authority: &WriteAuthority,
        reason: &str,
    ) -> Result<(Memory, WriteOutcome), MemoryError> {
        self.pause_for_tests().await;
        let _writer = self.writer.lock().await;
        let mut tx = self.pool.begin().await.map_err(store_error)?;
        let current = Self::read_in(&mut tx, id)
            .await?
            .ok_or_else(|| MemoryError::NotFound(id.clone()))?;
        authority.check(&current)?;
        if current.revision != read_revision {
            return Err(stale(&current, read_revision));
        }
        if current.status == MemoryStatus::Suggested {
            return Err(waiting_for_review());
        }
        let own = authority.thread_id.is_some() && current.source_thread_id == authority.thread_id;
        if own && !is_protected(&current) && !authority.suggests(current.scope.kind) {
            let memory = Self::update_in(
                &mut tx,
                id,
                Change {
                    status: Some(MemoryStatus::Archived),
                    ..Change::default()
                },
                &authority.actor,
                reason,
                Some(read_revision),
            )
            .await?;
            tx.commit().await.map_err(store_error)?;
            return Ok((memory, WriteOutcome::Archived));
        }
        let title = truncate_chars(
            &format!("Forget: {}", current.title),
            rein_protocol::memory::MEMORY_TITLE_MAX_CHARS,
        );
        let (kind, scope_id) = (current.scope.kind, current.scope.id.clone());
        let hash = crate::model::content_hash(&title, reason);
        if tombstoned(&mut tx, &hash, kind, &scope_id).await? {
            return Err(deleted_by_person());
        }
        if let Some(existing) = live_duplicate(&mut tx, &hash, kind, &scope_id, None).await? {
            return Ok((existing, WriteOutcome::Duplicate));
        }
        let suggestion = NewMemory {
            category: current.category,
            scope_kind: kind,
            scope_id,
            title,
            body: reason.to_owned(),
            details: None,
            tags: Vec::new(),
            origin: MemoryOrigin::AgentProposed,
            status: MemoryStatus::Suggested,
            verification: MemoryVerification::Unverified,
            importance: 3,
            priority: 0,
            pinned: false,
            proposal: Some(MemoryProposal::Forget {
                target: current.id.clone(),
                reason: reason.to_owned(),
            }),
            source_harness: authority.harness(),
            source_thread_id: authority.thread_id.clone(),
            source_turn_id: None,
            expires_at: None,
        };
        let memory = Self::insert_in(&mut tx, suggestion, &authority.actor, reason).await?;
        tx.commit().await.map_err(store_error)?;
        Ok((memory, WriteOutcome::Suggested))
    }

    /// An agent's verdict. Incorrect or outdated marks the memory disputed,
    /// unless the person wrote or pinned it: then it is only counted.
    pub async fn agent_feedback(
        &self,
        id: &MemoryId,
        verdict: Feedback,
        read_revision: u32,
        authority: &WriteAuthority,
        reason: &str,
    ) -> Result<Memory, MemoryError> {
        self.pause_for_tests().await;
        let _writer = self.writer.lock().await;
        let mut tx = self.pool.begin().await.map_err(store_error)?;
        let current = Self::read_in(&mut tx, id)
            .await?
            .ok_or_else(|| MemoryError::NotFound(id.clone()))?;
        authority.check(&current)?;
        if current.revision != read_revision {
            return Err(stale(&current, read_revision));
        }
        let change = match verdict {
            Feedback::Useful => Change {
                add_useful: 1,
                ..Change::default()
            },
            Feedback::NotUseful => Change {
                add_not_useful: 1,
                ..Change::default()
            },
            Feedback::Incorrect | Feedback::Outdated => Change {
                add_not_useful: 1,
                verification: (!is_protected(&current)).then_some(MemoryVerification::Disputed),
                ..Change::default()
            },
        };
        let memory = Self::update_in(
            &mut tx,
            id,
            change,
            &authority.actor,
            reason,
            Some(read_revision),
        )
        .await?;
        tx.commit().await.map_err(store_error)?;
        Ok(memory)
    }

    /// Accepts a suggestion as the person, with their edits (cleaned) when
    /// they changed it first. One transaction:
    ///
    /// - a new memory becomes active and verified;
    /// - a proposed change applies only the fields the agent changed (or the
    ///   person edited), and only while the target is still at the revision
    ///   the agent read; otherwise nothing changes and the person is told;
    /// - a proposed delete removes the target (and every other suggestion
    ///   about it).
    ///
    /// The suggestion is consumed in the same transaction. Returns the
    /// memory now in use, or `None` after a delete.
    pub async fn accept_suggestion(
        &self,
        id: &MemoryId,
        edit: Option<Change>,
        actor: &Actor,
    ) -> Result<Option<Memory>, MemoryError> {
        let _writer = self.writer.lock().await;
        let mut tx = self.pool.begin().await.map_err(store_error)?;
        let suggestion = Self::read_in(&mut tx, id)
            .await?
            .ok_or_else(|| MemoryError::NotFound(id.clone()))?;
        if suggestion.status != MemoryStatus::Suggested {
            return Err(MemoryError::Conflict(
                "that memory is not waiting for review".into(),
            ));
        }
        let suggestion_hash = crate::model::content_hash(&suggestion.title, &suggestion.body);
        let agent = suggestion
            .source_harness
            .map(harness_label)
            .unwrap_or("an agent");
        let result = match suggestion.proposal.clone() {
            None | Some(MemoryProposal::Create) => {
                let mut change = edit.unwrap_or_default();
                change.status = Some(MemoryStatus::Active);
                change.verification = Some(MemoryVerification::Verified);
                change.proposal = Some(None);
                Some(Self::update_in(&mut tx, id, change, actor, "accepted", None).await?)
            }
            Some(MemoryProposal::Update {
                target,
                target_revision,
                title,
                body,
                ..
            }) => {
                let (title, body) = match edit {
                    Some(edit) => (edit.title.or(title), edit.body.or(body)),
                    None => (title, body),
                };
                let Some(current) = Self::read_in(&mut tx, &target).await? else {
                    return Err(MemoryError::Conflict(
                        "the memory this change was for no longer exists; reject the suggestion"
                            .into(),
                    ));
                };
                if current.revision != target_revision {
                    return Err(MemoryError::Conflict(format!(
                        "“{}” changed after {agent} proposed this, so accepting it could undo \
                         that change. Open the memory and edit it yourself, or reject the \
                         suggestion.",
                        current.title
                    )));
                }
                if title.is_none() && body.is_none() {
                    return Err(MemoryError::Invalid(
                        "this suggestion changes nothing".into(),
                    ));
                }
                let memory = Self::update_in(
                    &mut tx,
                    &target,
                    Change {
                        title,
                        body,
                        ..Change::default()
                    },
                    actor,
                    &format!("accepted a change {agent} proposed"),
                    Some(target_revision),
                )
                .await?;
                Self::delete_rows(&mut tx, &suggestion, &suggestion_hash, actor, false).await?;
                Some(memory)
            }
            Some(MemoryProposal::Forget { target, .. }) => {
                if let Some(current) = Self::read_in(&mut tx, &target).await? {
                    let hash = crate::model::content_hash(&current.title, &current.body);
                    // Removes this suggestion too: it is about the target.
                    Self::delete_rows(&mut tx, &current, &hash, actor, true).await?;
                }
                if Self::read_in(&mut tx, id).await?.is_some() {
                    Self::delete_rows(&mut tx, &suggestion, &suggestion_hash, actor, false).await?;
                }
                None
            }
        };
        tx.commit().await.map_err(store_error)?;
        Ok(result)
    }
}
