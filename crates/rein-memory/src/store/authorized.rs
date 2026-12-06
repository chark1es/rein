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
//! The person's review is here too, for the same reason: accepting,
//! rejecting and editing a suggestion all run in one transaction that
//! re-reads the suggestion and its target, checks the suggestion is still
//! waiting and the target is still at the revision the agent read, and only
//! then changes or deletes anything and consumes the suggestion.

use rein_protocol::{
    HarnessKind, Memory, MemoryId, MemoryOrigin, MemoryProposal, MemoryScopeKind, MemoryStatus,
    MemoryVerification, ThreadId,
};

use super::{
    Access, Actor, Change, MemoryStore, NewMemory, ScopeSet, harness_label, live_duplicate,
    tombstoned,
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
    /// Acknowledged and not stored: an agent's "useful" or "not useful" on
    /// personal memory, which only the person's review may change.
    Ignored,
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
    /// Holds an agent write (or a review) before its transaction when a test
    /// asked for it:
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

    /// Holds the next agent write or review until the test resumes it.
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
        let mut tx = self.begin_write().await?;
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
        tx.commit().await?;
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
        let mut tx = self.begin_write().await?;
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
            tx.commit().await?;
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
        tx.commit().await?;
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
        let mut tx = self.begin_write().await?;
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
            tx.commit().await?;
            return Ok((memory, WriteOutcome::Archived));
        }
        let memory = self
            .propose_forget(&mut tx, &current, authority, "Forget", reason)
            .await?;
        if let Some(memory) = memory {
            tx.commit().await?;
            return Ok((memory, WriteOutcome::Suggested));
        }
        // The same request is already waiting.
        let existing = self
            .forget_duplicate(&mut tx, &current, "Forget", reason)
            .await?;
        Ok((existing, WriteOutcome::Duplicate))
    }

    fn forget_title(current: &Memory, verb: &str) -> String {
        truncate_chars(
            &format!("{verb}: {}", current.title),
            rein_protocol::memory::MEMORY_TITLE_MAX_CHARS,
        )
    }

    async fn forget_duplicate(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        current: &Memory,
        verb: &str,
        reason: &str,
    ) -> Result<Memory, MemoryError> {
        let title = Self::forget_title(current, verb);
        let hash = crate::model::content_hash(&title, reason);
        live_duplicate(tx, &hash, current.scope.kind, &current.scope.id, None)
            .await?
            .ok_or_else(|| MemoryError::Store("a duplicate vanished inside its transaction".into()))
    }

    /// Saves a request to delete `current` for the person's review, carrying
    /// the revision the agent read. `None` when the same request is already
    /// waiting. Refused when the person deleted the same text.
    async fn propose_forget(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        current: &Memory,
        authority: &WriteAuthority,
        verb: &str,
        reason: &str,
    ) -> Result<Option<Memory>, MemoryError> {
        let title = Self::forget_title(current, verb);
        let (kind, scope_id) = (current.scope.kind, current.scope.id.clone());
        let hash = crate::model::content_hash(&title, reason);
        if tombstoned(tx, &hash, kind, &scope_id).await? {
            return Err(deleted_by_person());
        }
        if live_duplicate(tx, &hash, kind, &scope_id, None)
            .await?
            .is_some()
        {
            return Ok(None);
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
                target_revision: current.revision,
            }),
            source_harness: authority.harness(),
            source_thread_id: authority.thread_id.clone(),
            source_turn_id: None,
            expires_at: None,
        };
        Self::insert_in(tx, suggestion, &authority.actor, reason)
            .await
            .map(Some)
    }

    /// An agent's verdict. Incorrect or outdated marks the memory disputed,
    /// unless the person wrote or pinned it: then it is only counted.
    ///
    /// Personal memory follows the same rule as an update or a forget: an
    /// agent never changes it on its own. Feedback there changes nothing
    /// that ranks or describes it (no counts, no verification): "incorrect"
    /// and "outdated" become a request to delete it for the person's review,
    /// and "useful" or "not useful" are acknowledged and not stored
    /// ([`WriteOutcome::Ignored`]).
    pub async fn agent_feedback(
        &self,
        id: &MemoryId,
        verdict: Feedback,
        read_revision: u32,
        authority: &WriteAuthority,
        reason: &str,
    ) -> Result<(Memory, WriteOutcome), MemoryError> {
        self.pause_for_tests().await;
        let mut tx = self.begin_write().await?;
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
        if authority.suggests(current.scope.kind) {
            return match verdict {
                Feedback::Useful | Feedback::NotUseful => Ok((current, WriteOutcome::Ignored)),
                Feedback::Incorrect | Feedback::Outdated => {
                    let verb = if verdict == Feedback::Incorrect {
                        "Incorrect"
                    } else {
                        "Outdated"
                    };
                    match self
                        .propose_forget(&mut tx, &current, authority, verb, reason)
                        .await?
                    {
                        Some(memory) => {
                            tx.commit().await?;
                            Ok((memory, WriteOutcome::Suggested))
                        }
                        None => Ok((
                            self.forget_duplicate(&mut tx, &current, verb, reason)
                                .await?,
                            WriteOutcome::Duplicate,
                        )),
                    }
                }
            };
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
        tx.commit().await?;
        Ok((memory, WriteOutcome::Saved))
    }

    /// The person's decision on a suggestion, in one transaction that
    /// re-reads the suggestion and its target under the writer lock:
    ///
    /// - the suggestion must still be waiting (a second client that accepted
    ///   or rejected it first wins; this one is a conflict and nothing is
    ///   deleted or applied);
    /// - rejecting deletes the suggestion and tombstones its text;
    /// - accepting a new memory makes it active and verified, with the
    ///   person's edits;
    /// - accepting a proposed change applies only the fields the agent
    ///   changed (title, body), or the person's edits of those, while the
    ///   target is still at the revision the agent read;
    /// - accepting a proposed delete removes the target (and every other
    ///   suggestion about it) while it is still at the revision the agent
    ///   read.
    ///
    /// A target that changed or is gone is a conflict shown to the person.
    pub async fn review_suggestion(
        &self,
        id: &MemoryId,
        decision: Review,
        actor: &Actor,
    ) -> Result<Reviewed, MemoryError> {
        self.pause_for_tests().await;
        let mut tx = self.begin_write().await?;
        let suggestion = Self::read_in(&mut tx, id)
            .await?
            .ok_or_else(|| MemoryError::NotFound(id.clone()))?;
        if suggestion.status != MemoryStatus::Suggested {
            return Err(MemoryError::Conflict(
                "that memory is not waiting for review any more; it was accepted or changed \
                 meanwhile"
                    .into(),
            ));
        }
        let suggestion_hash = crate::model::content_hash(&suggestion.title, &suggestion.body);
        let target = match &suggestion.proposal {
            Some(MemoryProposal::Update { target, .. } | MemoryProposal::Forget { target, .. }) => {
                Some(target.clone())
            }
            None | Some(MemoryProposal::Create) => None,
        };
        let edit = match decision {
            Review::Reject => {
                // The same text is not proposed again in this scope.
                Self::delete_rows(&mut tx, &suggestion, &suggestion_hash, actor, true).await?;
                tx.commit().await?;
                return Ok(Reviewed {
                    memory: None,
                    target,
                });
            }
            Review::Accept(edit) => edit,
        };
        let agent = suggestion
            .source_harness
            .map(harness_label)
            .unwrap_or("an agent");
        let changed = |title: &str| {
            MemoryError::Conflict(format!(
                "“{title}” changed after {agent} proposed this, so accepting it could undo that \
                 change. Open the memory and decide yourself, or reject the suggestion."
            ))
        };
        let gone = || {
            MemoryError::Conflict(
                "the memory this suggestion was about no longer exists; reject the suggestion"
                    .into(),
            )
        };
        let memory = match suggestion.proposal.clone() {
            None | Some(MemoryProposal::Create) => {
                let mut change = edit.unwrap_or_default();
                change.status = Some(MemoryStatus::Active);
                change.verification = Some(MemoryVerification::Verified);
                change.proposal = Some(None);
                Some(
                    Self::update_in(
                        &mut tx,
                        id,
                        change,
                        actor,
                        "accepted",
                        Some(suggestion.revision),
                    )
                    .await?,
                )
            }
            Some(MemoryProposal::Update {
                target,
                target_revision,
                title,
                body,
                ..
            }) => {
                let (title, body) = match edit {
                    Some(edit) => {
                        if !edit.only_title_and_body() {
                            return Err(MemoryError::Invalid(
                                "a proposed change carries only a title and a body; change the \
                                 memory's other fields on the memory itself"
                                    .into(),
                            ));
                        }
                        (edit.title.or(title), edit.body.or(body))
                    }
                    None => (title, body),
                };
                let current = Self::read_in(&mut tx, &target).await?.ok_or_else(gone)?;
                if current.revision != target_revision {
                    return Err(changed(&current.title));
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
            Some(MemoryProposal::Forget {
                target,
                target_revision,
                ..
            }) => {
                if edit.is_some() {
                    return Err(MemoryError::Invalid(
                        "a request to delete is accepted or rejected as it is".into(),
                    ));
                }
                let current = Self::read_in(&mut tx, &target).await?.ok_or_else(gone)?;
                if current.revision != target_revision {
                    return Err(changed(&current.title));
                }
                let hash = crate::model::content_hash(&current.title, &current.body);
                // Removes this suggestion too: it is about the target.
                Self::delete_rows(&mut tx, &current, &hash, actor, true).await?;
                if Self::read_in(&mut tx, id).await?.is_some() {
                    Self::delete_rows(&mut tx, &suggestion, &suggestion_hash, actor, false).await?;
                }
                None
            }
        };
        tx.commit().await?;
        Ok(Reviewed { memory, target })
    }
}

/// The person's decision on a suggestion.
#[derive(Clone, Debug)]
pub enum Review {
    /// Accept it, with the person's edits (cleaned) when they changed it.
    Accept(Option<Change>),
    /// Drop it; the same text is not proposed again in that scope.
    Reject,
}

/// What a review did.
#[derive(Clone, Debug)]
pub struct Reviewed {
    /// The memory now in use (`None` after a reject or a delete).
    pub memory: Option<Memory>,
    /// The memory a proposed change or delete was about.
    pub target: Option<MemoryId>,
}
