//! Agent and outside-client writes, authorized inside the write transaction.
//!
//! Every rule that decides whether an agent may change a memory is checked
//! here, under the store's writer lock and in the same SQLite transaction as
//! the write, against the row the write is about to change. A check made
//! earlier, outside this transaction, could be overtaken by a pin, an edit or
//! a delete; one made here cannot.
//!
//! The write path (ADR-240): secret check (patterns and live values) →
//! tombstone → exact duplicate → near duplicate → trust and status → write.
//!
//! Trust: an agent writes project notes active (suggested when its turn saw
//! external content or the project wants review), global notes and every
//! outside-agent write as suggestions. An agent fixes an agent's unaccepted,
//! unpinned note in place, unless another thread lineage changed it in the
//! last 7 days (by its synced `updated_at`); then an update makes a conflict
//! sibling, and a forget or a supersede becomes a proposal or a pair. Pairs
//! never grow past two. Person, pinned and accepted notes get a proposal.
//!
//! The person's review is here too, for the same reason: accepting,
//! rejecting and editing a suggestion all run in one transaction that
//! re-reads the suggestion and its target.

use chrono::{DateTime, TimeDelta, Utc};
use rein_protocol::{
    HarnessKind, Memory, MemoryId, MemoryKind, MemoryOrigin, MemoryProposal, MemoryScopeKind,
    MemoryStatus, ThreadId,
};

use super::{
    Access, Actor, COLUMNS, Change, MemoryStore, NewMemory, ScopeSet, WriteTx, guard_live,
    guard_new, harness_label, latest_actor_thread, live_duplicate, row_to_memory, store_error,
    tombstoned, touch_used_in,
};
use crate::MemoryError;
use crate::model::{SIMILAR_ADVISE, SIMILAR_REFUSE, content_hash, similarity};

/// How long another lineage's change protects a note from in-place fixes.
pub const RECENT_DAYS: i64 = 7;
/// Most near-duplicate candidates compared per write.
const SIMILAR_CANDIDATES: i64 = 10;

/// Who is writing, what it may read and what it may change.
#[derive(Clone, Debug)]
pub struct WriteAuthority {
    /// Recorded in the revision log.
    pub actor: Actor,
    /// What the caller may see. An id outside it is "not found".
    pub read: Access,
    /// What the caller may change: its project, and global memory as
    /// suggestions only. Never a thread scope (ADR-240).
    pub write: ScopeSet,
    /// The caller's own thread.
    pub thread_id: Option<ThreadId>,
    /// The threads of the caller's lineage: its own, and its fork, handoff
    /// and delegation ancestors and descendants. A revision by any other
    /// thread, or with no thread, is another lineage's.
    pub lineage: Vec<String>,
    /// The calling turn saw external content: new notes are suggestions.
    pub external: bool,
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
                "that memory is read-only here: an agent changes project and global notes, \
                 not an earlier thread's working notes"
                    .into(),
            ));
        }
        Ok(())
    }
}

/// Why a write stored nothing, as the tools report it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The person deleted a note with this text from this scope.
    Tombstoned,
    /// The thread wrote too many notes in the last hour.
    RateLimited,
    /// The thread has no project.
    NoProject,
}

impl Refusal {
    /// The tool's word.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tombstoned => "tombstoned",
            Self::RateLimited => "rate_limited",
            Self::NoProject => "no_project",
        }
    }
}

/// What an agent write did.
// A short-lived answer, built once per tool call: boxing the memories would
// only add allocations.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
pub enum AgentWrite {
    /// A new note, active or suggested (`memory.status`), with notes it
    /// resembles (`0.55 ≤ sim < 0.8`) as advice.
    Created {
        /// The new note.
        memory: Memory,
        /// Live notes it resembles.
        similar: Vec<Memory>,
        /// The note it superseded, when it did.
        superseded: Option<MemoryId>,
    },
    /// The same text already lives in this scope; nothing was written.
    Duplicate(Memory),
    /// Near duplicates (`sim ≥ 0.8`); nothing was written.
    Similar(Vec<Memory>),
    /// Changed in place.
    Updated(Memory),
    /// Another lineage changed the target in the last 7 days: a new note
    /// holds this version and both carry `conflicts_with`.
    Sibling {
        /// The new side.
        memory: Memory,
        /// The note it conflicts with.
        target: Memory,
    },
    /// Sent to the person for review (the suggestion).
    Proposed(Memory),
    /// Archived, with `valid_to` set.
    Archived(Memory),
    /// The note changed since the agent read it.
    Stale {
        /// The revision it is at now.
        current_revision: u32,
    },
    /// Nothing was stored.
    Refused(Refusal),
}

/// What an agent's `memory_update` changes. Content is cleaned.
#[derive(Clone, Debug, Default)]
pub struct AgentChange {
    /// New title.
    pub title: Option<String>,
    /// New body.
    pub body: Option<String>,
    /// New kind.
    pub kind: Option<MemoryKind>,
    /// New tags.
    pub tags: Option<Vec<String>>,
}

impl AgentChange {
    fn is_empty(&self) -> bool {
        self.title.is_none() && self.body.is_none() && self.kind.is_none() && self.tags.is_none()
    }

    fn change(&self) -> Change {
        Change {
            title: self.title.clone(),
            body: self.body.clone(),
            kind: self.kind,
            tags: self.tags.clone(),
            ..Change::default()
        }
    }

    /// [`Self::change`] written in place by `authority`: text from a turn
    /// that read external content keeps that mark, so the rank prior and
    /// the tools' `external` flag follow the new words.
    fn change_from(&self, authority: &WriteAuthority) -> Change {
        Change {
            external_ctx: authority.external.then_some(true),
            ..self.change()
        }
    }
}

/// Why an agent forgets a note.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ForgetAs {
    /// It was true once.
    #[default]
    Outdated,
    /// It is wrong.
    Incorrect,
    /// Another note says the same.
    Duplicate,
}

impl ForgetAs {
    /// Parses the tool's word.
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "outdated" => Self::Outdated,
            "incorrect" => Self::Incorrect,
            "duplicate" => Self::Duplicate,
            _ => return None,
        })
    }

    /// The tool's word.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Outdated => "outdated",
            Self::Incorrect => "incorrect",
            Self::Duplicate => "duplicate",
        }
    }
}

/// Pinned, written by the person, or accepted: an agent only proposes.
fn is_protected(memory: &Memory) -> bool {
    memory.pinned || memory.origin.is_from_person() || memory.accepted
}

/// Changed less than [`RECENT_DAYS`] ago, by its synced `updated_at` (never a
/// local revision or apply time).
fn is_recent(memory: &Memory, now: DateTime<Utc>) -> bool {
    now - memory.updated_at < TimeDelta::days(RECENT_DAYS)
}

fn waiting_for_review() -> MemoryError {
    MemoryError::Conflict("that memory is waiting for the person's review".into())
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
    /// asked for it.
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

    /// Whether the latest revision of `memory` came from outside the
    /// caller's lineage: a thread not in it, or no thread at all (another
    /// computer, the person, rein). A note with no revision counts as
    /// another lineage's too: unknown is not "mine".
    async fn other_lineage(
        tx: &mut WriteTx<'_>,
        memory: &Memory,
        authority: &WriteAuthority,
    ) -> Result<bool, MemoryError> {
        Ok(match latest_actor_thread(tx, &memory.id).await? {
            Some(Some(thread)) => !authority.lineage.contains(&thread),
            Some(None) | None => true,
        })
    }

    /// Whether the 7-day lineage rule protects `memory` from this caller.
    async fn lineage_rule_fires(
        tx: &mut WriteTx<'_>,
        memory: &Memory,
        authority: &WriteAuthority,
        now: DateTime<Utc>,
    ) -> Result<bool, MemoryError> {
        if !is_recent(memory, now) {
            return Ok(false);
        }
        Self::other_lineage(tx, memory, authority).await
    }

    /// The other side of `memory`'s conflict pair while the pair is open:
    /// both exist, the other is active, points back and sits in the same
    /// scope. A link across scopes (a side moved to another project) is not
    /// a pair a write may follow.
    async fn open_partner(
        tx: &mut WriteTx<'_>,
        memory: &Memory,
    ) -> Result<Option<Memory>, MemoryError> {
        let Some(other) = &memory.conflicts_with else {
            return Ok(None);
        };
        if memory.status != MemoryStatus::Active {
            return Ok(None);
        }
        Ok(Self::read_in(tx, other).await?.filter(|other| {
            other.status == MemoryStatus::Active
                && other.conflicts_with.as_ref() == Some(&memory.id)
                && other.scope.kind == memory.scope.kind
                && other.scope.id == memory.scope.id
        }))
    }

    /// Links two notes as a conflict pair without a new revision: the link
    /// is bookkeeping about both, not an edit of either.
    async fn link_pair(
        tx: &mut WriteTx<'_>,
        a: &MemoryId,
        b: &MemoryId,
    ) -> Result<(), MemoryError> {
        for (from, to) in [(a, b), (b, a)] {
            sqlx::query("UPDATE memories SET conflicts_with = ? WHERE id = ?")
                .bind(to.as_str())
                .bind(from.as_str())
                .execute(&mut ***tx)
                .await
                .map_err(store_error)?;
        }
        Ok(())
    }

    /// Live same-scope notes resembling `title`/`body`, best first, with
    /// their similarity. Proposals (change and delete requests) are left out.
    async fn similar_notes(
        tx: &mut WriteTx<'_>,
        kind: MemoryScopeKind,
        scope_id: &str,
        title: &str,
        body: &str,
        except: Option<&MemoryId>,
    ) -> Result<Vec<(Memory, f64)>, MemoryError> {
        let Some(query) = crate::search::build_query(&format!("{title} {body}")) else {
            return Ok(Vec::new());
        };
        let rows = sqlx::query(&format!(
            "SELECT {COLUMNS} FROM memory_fts JOIN memories m ON m.seq = memory_fts.rowid \
             WHERE memory_fts MATCH ? AND m.scope_kind = ? AND m.scope_id = ? \
             AND m.status IN ('active', 'suggested') AND m.id <> ? \
             AND (m.proposal_json IS NULL OR json_extract(m.proposal_json, '$.kind') = 'create') \
             ORDER BY bm25(memory_fts, 3.0, 1.0, 0.5) ASC, m.id ASC LIMIT ?"
        ))
        .bind(&query.expression)
        .bind(kind.as_str())
        .bind(scope_id)
        .bind(except.map_or("", MemoryId::as_str))
        .bind(SIMILAR_CANDIDATES)
        .fetch_all(&mut ***tx)
        .await
        .map_err(store_error)?;
        let mut found = Vec::with_capacity(rows.len());
        for row in &rows {
            found.push(row_to_memory(row)?.0);
        }
        // The other candidate source: notes sharing an anchor (ADR-241).
        let anchors = crate::anchors::extract(&format!("{title}\n{body}"));
        let neighbours = crate::backfill::anchor_neighbours(
            tx,
            kind,
            scope_id,
            &anchors,
            except,
            SIMILAR_CANDIDATES,
        )
        .await?;
        for id in neighbours {
            if found.len() >= SIMILAR_CANDIDATES as usize {
                break;
            }
            if found.iter().any(|memory| memory.id == id) {
                continue;
            }
            if let Some(memory) = Self::read_in(tx, &id).await? {
                found.push(memory);
            }
        }
        let ids: Vec<MemoryId> = found.iter().map(|memory| memory.id.clone()).collect();
        let stored = crate::backfill::anchors_of(tx, &ids).await?;
        let mut out = Vec::with_capacity(found.len());
        for memory in found {
            let theirs = stored.get(&memory.id).map(Vec::as_slice).unwrap_or(&[]);
            let a = crate::anchors::jaccard(&anchors, theirs);
            let sim = similarity((title, body), (&memory.title, &memory.body), a);
            out.push((memory, sim));
        }
        out.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.id.cmp(&b.0.id))
        });
        Ok(out)
    }

    /// Saves an agent's (or outside client's) new memory. Content must be
    /// cleaned. `supersedes` names a live same-scope note it replaces.
    pub async fn agent_insert(
        &self,
        mut new: NewMemory,
        authority: &WriteAuthority,
        reason: &str,
        supersedes: Option<&MemoryId>,
    ) -> Result<AgentWrite, MemoryError> {
        self.pause_for_tests().await;
        if !matches!(
            new.scope_kind,
            MemoryScopeKind::Global | MemoryScopeKind::Project
        ) || !authority.write.contains(new.scope_kind, &new.scope_id)
        {
            return Err(MemoryError::Forbidden(
                "an agent writes only to its own project or (as a suggestion) to notes about \
                 the person"
                    .into(),
            ));
        }
        // A note the service sends as a suggestion (the project review
        // switch, external content) is one: it never retires another note
        // before the person has seen it.
        let must_suggest = authority.suggests(new.scope_kind)
            || authority.external
            || new.status == MemoryStatus::Suggested;
        if must_suggest && new.status != MemoryStatus::Suggested {
            return Err(MemoryError::Forbidden(
                "this note can only be a suggestion; the person decides".into(),
            ));
        }
        if new.origin.is_from_person() || new.pinned || new.accepted {
            return Err(MemoryError::Forbidden(
                "only the person writes, pins or accepts their own memories".into(),
            ));
        }
        new.external_ctx = new.external_ctx || authority.external;
        let hash = content_hash(&new.title, &new.body);
        let mut tx = self.begin_write().await?;
        guard_new(&new, tx.live.as_ref())?;
        guard_live([reason], tx.live.as_ref())?;
        if tombstoned(&mut tx, &hash, new.scope_kind, &new.scope_id).await? {
            return Ok(AgentWrite::Refused(Refusal::Tombstoned));
        }
        if let Some(existing) =
            live_duplicate(&mut tx, &hash, new.scope_kind, &new.scope_id, None).await?
        {
            // Saving it again is a sign it is still used; retries and
            // replays after a resume land here and stay idempotent.
            touch_used_in(&mut tx, &existing.id).await?;
            tx.commit_bookkeeping().await?;
            return Ok(AgentWrite::Duplicate(existing));
        }
        let similar = Self::similar_notes(
            &mut tx,
            new.scope_kind,
            &new.scope_id,
            &new.title,
            &new.body,
            supersedes,
        )
        .await?;
        let refuse: Vec<Memory> = similar
            .iter()
            .filter(|(_, sim)| *sim >= SIMILAR_REFUSE)
            .map(|(memory, _)| memory.clone())
            .collect();
        if !refuse.is_empty() {
            return Ok(AgentWrite::Similar(refuse));
        }
        let advice: Vec<Memory> = similar
            .into_iter()
            .filter(|(_, sim)| *sim >= SIMILAR_ADVISE)
            .map(|(memory, _)| memory)
            .collect();
        let now = Utc::now();
        if let Some(target_id) = supersedes {
            let target = Self::read_in(&mut tx, target_id)
                .await?
                .ok_or_else(|| MemoryError::NotFound(target_id.clone()))?;
            authority.check(&target)?;
            if target.scope.kind != new.scope_kind || target.scope.id != new.scope_id {
                return Err(MemoryError::Invalid(
                    "supersedes names a note in another scope; save it in the same scope".into(),
                ));
            }
            match target.status {
                MemoryStatus::Active => {}
                MemoryStatus::Suggested => return Err(waiting_for_review()),
                MemoryStatus::Archived | MemoryStatus::Superseded => {
                    return Err(MemoryError::Invalid(
                        "supersedes names a note that is no longer in use".into(),
                    ));
                }
            }
            let paired = Self::open_partner(&mut tx, &target).await?.is_some();
            if must_suggest || paired || is_protected(&target) {
                let proposal = Self::propose_update(
                    &mut tx,
                    &target,
                    authority,
                    AgentChange {
                        title: Some(new.title.clone()),
                        body: Some(new.body.clone()),
                        kind: new.kind.filter(|kind| Some(*kind) != target.kind),
                        tags: (new.tags != target.tags).then(|| new.tags.clone()),
                    },
                    reason,
                )
                .await?;
                return Self::finish_proposal(tx, proposal).await;
            }
            if Self::lineage_rule_fires(&mut tx, &target, authority, now).await? {
                let memory = Self::insert_in(&mut tx, new, &authority.actor, reason).await?;
                Self::link_pair(&mut tx, &memory.id, &target.id).await?;
                let memory = Self::read_in(&mut tx, &memory.id)
                    .await?
                    .ok_or_else(|| MemoryError::NotFound(memory.id.clone()))?;
                let target = Self::read_in(&mut tx, &target.id)
                    .await?
                    .ok_or_else(|| MemoryError::NotFound(target.id.clone()))?;
                tx.commit().await?;
                return Ok(AgentWrite::Sibling { memory, target });
            }
            let memory = Self::insert_in(&mut tx, new, &authority.actor, reason).await?;
            Self::update_in(
                &mut tx,
                &target.id,
                Change {
                    status: Some(MemoryStatus::Superseded),
                    superseded_by: Some(Some(memory.id.clone())),
                    valid_to: Some(Some(now)),
                    ..Change::default()
                },
                &authority.actor,
                reason,
                Some(target.revision),
            )
            .await?;
            tx.commit().await?;
            return Ok(AgentWrite::Created {
                memory,
                similar: advice,
                superseded: Some(target.id),
            });
        }
        let memory = Self::insert_in(&mut tx, new, &authority.actor, reason).await?;
        tx.commit().await?;
        Ok(AgentWrite::Created {
            memory,
            similar: advice,
            superseded: None,
        })
    }

    async fn finish_proposal(
        tx: WriteTx<'_>,
        proposal: Result<Memory, Memory>,
    ) -> Result<AgentWrite, MemoryError> {
        match proposal {
            Ok(memory) => {
                tx.commit().await?;
                Ok(AgentWrite::Proposed(memory))
            }
            // The same request is already waiting.
            Err(existing) => Ok(AgentWrite::Duplicate(existing)),
        }
    }

    /// Saves a change to `target` for the person's review. `Err(existing)`
    /// when the same text already lives in its scope.
    async fn propose_update(
        tx: &mut WriteTx<'_>,
        target: &Memory,
        authority: &WriteAuthority,
        change: AgentChange,
        reason: &str,
    ) -> Result<Result<Memory, Memory>, MemoryError> {
        let AgentChange {
            title,
            body,
            kind: new_kind,
            tags,
        } = change;
        let new_title = title.clone().unwrap_or_else(|| target.title.clone());
        let new_body = body.clone().unwrap_or_else(|| target.body.clone());
        let hash = content_hash(&new_title, &new_body);
        let (kind, scope_id) = (target.scope.kind, target.scope.id.clone());
        // The target itself never counts: a kind- or tags-only change keeps
        // its text. Another suggestion or note with this text does.
        if let Some(existing) = live_duplicate(tx, &hash, kind, &scope_id, Some(&target.id)).await?
        {
            return Ok(Err(existing));
        }
        if title.is_none() && body.is_none() && new_kind.is_none() && tags.is_none() {
            return Err(MemoryError::Invalid("this change changes nothing".into()));
        }
        let suggestion = NewMemory {
            kind: new_kind.or(target.kind),
            scope_kind: kind,
            scope_id,
            title: new_title,
            body: new_body,
            details: None,
            tags: tags.clone().unwrap_or_else(|| target.tags.clone()),
            origin: MemoryOrigin::AgentProposed,
            status: MemoryStatus::Suggested,
            pinned: false,
            accepted: false,
            local_only: target.local_only,
            external_ctx: authority.external,
            origin_model: None,
            proposal: Some(MemoryProposal::Update {
                target: target.id.clone(),
                reason: reason.to_owned(),
                target_revision: target.revision,
                title,
                body,
                new_kind,
                tags,
            }),
            source_harness: authority.harness(),
            source_thread_id: authority.thread_id.clone(),
            source_turn_id: None,
            expires_at: None,
        };
        Self::insert_in(tx, suggestion, &authority.actor, reason)
            .await
            .map(Ok)
    }

    /// An agent's correction (ADR-240). In place for an agent's unaccepted,
    /// unpinned note; a conflict sibling when another lineage changed it in
    /// the last 7 days; a proposal for the person's, a pinned or an accepted
    /// note, or a global one.
    pub async fn agent_update(
        &self,
        id: &MemoryId,
        change: AgentChange,
        read_revision: u32,
        authority: &WriteAuthority,
        reason: &str,
    ) -> Result<AgentWrite, MemoryError> {
        self.pause_for_tests().await;
        if change.is_empty() {
            return Err(MemoryError::Invalid(
                "give a new title, body, kind or tags".into(),
            ));
        }
        let mut tx = self.begin_write().await?;
        let current = Self::read_in(&mut tx, id)
            .await?
            .ok_or_else(|| MemoryError::NotFound(id.clone()))?;
        authority.check(&current)?;
        // Secrets first: a refused text is refused whatever the note's state.
        let texts = [
            change.title.as_deref(),
            change.body.as_deref(),
            Some(reason),
        ];
        guard_live(
            texts
                .into_iter()
                .flatten()
                .chain(change.tags.iter().flatten().map(String::as_str)),
            tx.live.as_ref(),
        )?;
        if current.revision != read_revision {
            return Ok(AgentWrite::Stale {
                current_revision: current.revision,
            });
        }
        if current.status == MemoryStatus::Suggested {
            return Err(waiting_for_review());
        }
        let new_title = change
            .title
            .clone()
            .unwrap_or_else(|| current.title.clone());
        let new_body = change.body.clone().unwrap_or_else(|| current.body.clone());
        let hash = content_hash(&new_title, &new_body);
        let (kind, scope_id) = (current.scope.kind, current.scope.id.clone());
        if tombstoned(&mut tx, &hash, kind, &scope_id).await? {
            return Ok(AgentWrite::Refused(Refusal::Tombstoned));
        }
        let now = Utc::now();
        // Pairs stay binary: a write to either side edits the newer side in
        // place when this caller may, and is otherwise a proposal.
        if let Some(partner) = Self::open_partner(&mut tx, &current).await? {
            let newer = if (partner.created_at, &partner.id) > (current.created_at, &current.id) {
                partner
            } else {
                current.clone()
            };
            // The note actually written must be one this caller may
            // touch, not only the one it named.
            authority.check(&newer)?;
            let allowed = !authority.suggests(kind)
                && !is_protected(&newer)
                && !Self::lineage_rule_fires(&mut tx, &newer, authority, now).await?;
            if allowed {
                if let Some(existing) =
                    live_duplicate(&mut tx, &hash, kind, &scope_id, Some(&newer.id)).await?
                {
                    return Ok(AgentWrite::Duplicate(existing));
                }
                let memory = Self::update_in(
                    &mut tx,
                    &newer.id,
                    change.change_from(authority),
                    &authority.actor,
                    reason,
                    Some(newer.revision),
                )
                .await?;
                tx.commit().await?;
                return Ok(AgentWrite::Updated(memory));
            }
            let proposal =
                Self::propose_update(&mut tx, &current, authority, change, reason).await?;
            return Self::finish_proposal(tx, proposal).await;
        }
        if is_protected(&current) || authority.suggests(kind) {
            let proposal =
                Self::propose_update(&mut tx, &current, authority, change, reason).await?;
            return Self::finish_proposal(tx, proposal).await;
        }
        if let Some(existing) =
            live_duplicate(&mut tx, &hash, kind, &scope_id, Some(&current.id)).await?
        {
            return Ok(AgentWrite::Duplicate(existing));
        }
        if Self::lineage_rule_fires(&mut tx, &current, authority, now).await? {
            // A sibling is the version agents get in an open pair; one
            // written in a turn that read external content only proposes.
            if authority.external {
                let proposal =
                    Self::propose_update(&mut tx, &current, authority, change, reason).await?;
                return Self::finish_proposal(tx, proposal).await;
            }
            let sibling = NewMemory {
                kind: change.kind.or(current.kind),
                scope_kind: kind,
                scope_id,
                title: new_title,
                body: new_body,
                details: None,
                tags: change.tags.clone().unwrap_or_else(|| current.tags.clone()),
                origin: MemoryOrigin::AgentProposed,
                status: MemoryStatus::Active,
                pinned: false,
                accepted: false,
                local_only: current.local_only,
                external_ctx: authority.external,
                origin_model: None,
                proposal: None,
                source_harness: authority.harness(),
                source_thread_id: authority.thread_id.clone(),
                source_turn_id: None,
                expires_at: None,
            };
            let memory = Self::insert_in(&mut tx, sibling, &authority.actor, reason).await?;
            Self::link_pair(&mut tx, &memory.id, &current.id).await?;
            let memory = Self::read_in(&mut tx, &memory.id)
                .await?
                .ok_or_else(|| MemoryError::NotFound(memory.id.clone()))?;
            let target = Self::read_in(&mut tx, &current.id)
                .await?
                .ok_or_else(|| MemoryError::NotFound(current.id.clone()))?;
            tx.commit().await?;
            return Ok(AgentWrite::Sibling { memory, target });
        }
        let memory = Self::update_in(
            &mut tx,
            id,
            change.change_from(authority),
            &authority.actor,
            reason,
            Some(read_revision),
        )
        .await?;
        tx.commit().await?;
        Ok(AgentWrite::Updated(memory))
    }

    /// An agent's "this is no longer true" (ADR-240). An agent's
    /// unaccepted, unpinned note is archived at once with `valid_to` set,
    /// unless another lineage changed it in the last 7 days; that, and
    /// anything protected or global, becomes a request to delete it.
    pub async fn agent_forget(
        &self,
        id: &MemoryId,
        read_revision: u32,
        authority: &WriteAuthority,
        reason: &str,
        as_: ForgetAs,
    ) -> Result<AgentWrite, MemoryError> {
        self.pause_for_tests().await;
        let mut tx = self.begin_write().await?;
        let current = Self::read_in(&mut tx, id)
            .await?
            .ok_or_else(|| MemoryError::NotFound(id.clone()))?;
        authority.check(&current)?;
        let reason = format!("{}: {reason}", as_.as_str());
        guard_live([reason.as_str()], tx.live.as_ref())?;
        if current.revision != read_revision {
            return Ok(AgentWrite::Stale {
                current_revision: current.revision,
            });
        }
        if current.status == MemoryStatus::Suggested {
            return Err(waiting_for_review());
        }
        let now = Utc::now();
        if is_protected(&current)
            || authority.suggests(current.scope.kind)
            || Self::lineage_rule_fires(&mut tx, &current, authority, now).await?
        {
            let proposal = Self::propose_forget(&mut tx, &current, authority, &reason).await?;
            return Self::finish_proposal(tx, proposal).await;
        }
        let memory = Self::update_in(
            &mut tx,
            id,
            Change {
                status: Some(MemoryStatus::Archived),
                valid_to: Some(Some(now)),
                ..Change::default()
            },
            &authority.actor,
            &reason,
            Some(read_revision),
        )
        .await?;
        tx.commit().await?;
        Ok(AgentWrite::Archived(memory))
    }

    fn forget_title(current: &Memory) -> String {
        truncate_chars(
            &format!("Forget: {}", current.title),
            rein_protocol::memory::MEMORY_TITLE_MAX_CHARS,
        )
    }

    /// Saves a request to delete `current` for the person's review, carrying
    /// the revision the agent read. `Err(existing)` when the same request is
    /// already waiting.
    async fn propose_forget(
        tx: &mut WriteTx<'_>,
        current: &Memory,
        authority: &WriteAuthority,
        reason: &str,
    ) -> Result<Result<Memory, Memory>, MemoryError> {
        let title = Self::forget_title(current);
        let (kind, scope_id) = (current.scope.kind, current.scope.id.clone());
        let hash = content_hash(&title, reason);
        if let Some(existing) = live_duplicate(tx, &hash, kind, &scope_id, None).await? {
            return Ok(Err(existing));
        }
        let suggestion = NewMemory {
            kind: current.kind,
            scope_kind: kind,
            scope_id,
            title,
            body: reason.to_owned(),
            details: None,
            tags: Vec::new(),
            origin: MemoryOrigin::AgentProposed,
            status: MemoryStatus::Suggested,
            pinned: false,
            accepted: false,
            local_only: current.local_only,
            external_ctx: authority.external,
            origin_model: None,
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
            .map(Ok)
    }

    /// The person's decision on a suggestion, in one transaction that
    /// re-reads the suggestion and its target under the writer lock:
    ///
    /// - the suggestion must still be waiting (a second client that accepted
    ///   or rejected it first wins; this one is a conflict);
    /// - rejecting deletes the suggestion and tombstones its text;
    /// - accepting a new memory makes it active and accepted, with the
    ///   person's edits;
    /// - accepting a proposed change applies only the fields the agent
    ///   changed (title, body, kind, tags), or the person's edits of those, while the
    ///   target is still at the revision the agent read, and accepts it;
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
        let suggestion_hash = content_hash(&suggestion.title, &suggestion.body);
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
                change.accepted = Some(true);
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
                new_kind: kind,
                tags,
                ..
            }) => {
                let (title, body, kind, tags) = match edit {
                    Some(edit) => {
                        if !edit.only_proposal_fields() {
                            return Err(MemoryError::Invalid(
                                "a proposed change carries only a title, a body, a kind and \
                                 tags; change the memory's other fields on the memory itself"
                                    .into(),
                            ));
                        }
                        (
                            edit.title.or(title),
                            edit.body.or(body),
                            edit.kind.or(kind),
                            edit.tags.or(tags),
                        )
                    }
                    None => (title, body, kind, tags),
                };
                let current = Self::read_in(&mut tx, &target).await?.ok_or_else(gone)?;
                if current.revision != target_revision {
                    return Err(changed(&current.title));
                }
                if title.is_none() && body.is_none() && kind.is_none() && tags.is_none() {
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
                        kind,
                        tags,
                        accepted: Some(true),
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
                let hash = content_hash(&current.title, &current.body);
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
// Built once per review and consumed at once.
#[allow(clippy::large_enum_variant)]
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
