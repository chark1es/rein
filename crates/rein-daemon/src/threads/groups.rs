//! Thread groups (ADR-145): threads with a shared goal, listed together
//! across projects and computers, as T3 Code's Labs → Thread groups.
//!
//! A group has no record of its own: each member thread carries the group's
//! id and name on its own row, on its own computer, and clients merge the
//! members by id. Everything here acts on this computer's threads only.

use super::*;
use chrono::SubsecRound;
use rein_protocol::{ThreadGroup, ThreadGroupRef};

/// The name a group made for a thread gets when the thread's title is blank.
const GROUP_FALLBACK_NAME: &str = "Thread group";

/// A new group's id. Random every time, so a thread taken out of a group
/// never rejoins the threads it left by starting another one.
pub(crate) fn new_group_id() -> String {
    format!("grp_{}", uuid::Uuid::now_v7().simple())
}

/// Whether a thread can be in a group: only threads the lists show as rows.
/// A subagent child and a side chat list under their thread instead (T3).
pub(crate) fn groupable(meta: &ThreadMeta) -> bool {
    meta.parent_thread_id.is_none() && meta.subagent_id.is_none() && meta.side_chat_of.is_none()
}

/// The membership a thread takes when it is put in `group` at `now`.
///
/// A thread already in the same group keeps its join time (and so its place
/// in the group) and whichever name is newer.
pub(crate) fn membership(
    current: Option<&ThreadGroupRef>,
    group: ThreadGroup,
    now: DateTime<Utc>,
) -> ThreadGroupRef {
    match current {
        Some(current) if current.id == group.id => {
            let named = if group.named_after(&current.group()) {
                group
            } else {
                current.group()
            };
            ThreadGroupRef {
                id: named.id,
                name: named.name,
                named_at: named.named_at,
                joined_at: current.joined_at,
            }
        }
        _ => ThreadGroupRef {
            id: group.id,
            name: group.name,
            named_at: group.named_at,
            joined_at: now,
        },
    }
}

/// The group a fork joins, and whether its source joins it too (ADR-145):
/// the source's own group, or else a new one named after the source, which
/// the source joins with its first fork. `None` for a source that cannot be
/// in a group.
pub(crate) fn fork_group(source: &ThreadMeta, now: DateTime<Utc>) -> Option<(ThreadGroup, bool)> {
    if !groupable(source) {
        return None;
    }
    Some(match &source.group {
        Some(group) => (group.group(), false),
        None => (
            ThreadGroup {
                id: new_group_id(),
                name: ThreadGroup::name_from_title(&source.title, GROUP_FALLBACK_NAME),
                named_at: now,
            },
            true,
        ),
    })
}

impl ThreadManager {
    /// Every later change of this machine's Thread groups switch.
    pub fn subscribe_thread_groups(&self) -> tokio::sync::broadcast::Receiver<bool> {
        self.inner
            .lifecycle_settings_store()
            .subscribe_thread_groups()
    }

    /// Whether this machine's Thread groups switch is on.
    pub async fn thread_groups_enabled(&self) -> bool {
        self.inner.lifecycle_settings_store().thread_groups().await
    }

    /// Turns this machine's Thread groups switch on or off, and nothing else
    /// (ADR-145). Answers with the saved settings.
    pub async fn set_thread_groups_enabled(
        &self,
        enabled: bool,
    ) -> Result<rein_protocol::ThreadLifecycleSettings, ManagerError> {
        self.inner
            .lifecycle_settings_store()
            .set_thread_groups(enabled)
            .await
            .map_err(ManagerError::InvalidRequest)
    }

    /// The time a group join or name is stamped with: this computer's
    /// clock at millisecond precision, the precision clients read it at
    /// (ADR-145). An ungroup's `joined_before` is a join time a client read
    /// from a list, so a finer stamp could put a member that joined in the
    /// same millisecond after it.
    fn group_now(&self) -> DateTime<Utc> {
        self.now().trunc_subsecs(3)
    }

    async fn require_thread_groups(&self) -> Result<(), ManagerError> {
        if self.thread_groups_enabled().await {
            return Ok(());
        }
        Err(ManagerError::Refused {
            message: "Thread groups is off on this computer.".into(),
            hint: Some("Turn it on in Settings → Labs → Thread groups".into()),
        })
    }

    /// Puts a thread in `group`, moves it there from another group, or
    /// takes it out of its group with `None`.
    pub async fn set_thread_group(
        &self,
        thread_id: &ThreadId,
        group: Option<ThreadGroup>,
    ) -> Result<ThreadSummary, ManagerError> {
        self.require_thread_groups().await?;
        if let Some(group) = &group {
            group.check().map_err(ManagerError::InvalidRequest)?;
        }
        let handle = self.inner.handle(thread_id).await?;
        let mut record = handle.lock().await;
        record.check_move_open()?;
        if record.closed {
            return Err(ManagerError::NotFound(format!(
                "thread {thread_id} is closed"
            )));
        }
        if !groupable(&record.meta) {
            return Err(ManagerError::Refused {
                message: "Subagents and side chats list under their thread, so they cannot be in a group.".into(),
                hint: None,
            });
        }
        let now = self.group_now();
        let next = group.map(|group| membership(record.meta.group.as_ref(), group, now));
        if record.meta.group == next {
            return Ok(record.summary(&self.inner.options.settings, now));
        }
        let previous = std::mem::replace(&mut record.meta.group, next);
        match self.inner.emit(&mut record, Vec::new(), Vec::new()).await {
            Ok((summary, _)) => Ok(summary),
            Err(error) => {
                record.meta.group = previous;
                Err(error)
            }
        }
    }

    /// Renames a group on this computer: each thread here in it takes the
    /// name when it is newer than its own. Answers with how many took it.
    pub async fn rename_thread_group(&self, group: ThreadGroup) -> Result<u32, ManagerError> {
        self.require_thread_groups().await?;
        group.check().map_err(ManagerError::InvalidRequest)?;
        self.update_group_members(&group.id, |current| {
            group
                .named_after(&current.group())
                .then(|| ThreadGroupRef {
                    name: group.name.clone(),
                    named_at: group.named_at,
                    ..current.clone()
                })
                .map(Some)
        })
        .await
    }

    /// Takes every thread on this computer out of a group. Answers with how
    /// many left it.
    ///
    /// With `joined_before`, only threads that joined at or before it leave:
    /// an ungroup a device could not deliver at once (the computer was
    /// offline) never takes out a thread that joined the group after it.
    /// Each thread's join time is checked under its own lock.
    pub async fn ungroup_threads(
        &self,
        group_id: &str,
        joined_before: Option<DateTime<Utc>>,
    ) -> Result<u32, ManagerError> {
        self.require_thread_groups().await?;
        self.update_group_members(group_id, |current| {
            joined_before
                .is_none_or(|cutoff| current.joined_at <= cutoff)
                .then_some(None)
        })
        .await
    }

    /// Pins or unpins a thread only while it is in group `group_id`
    /// (ADR-145): a queued Pin group or Unpin group that reaches this
    /// computer late leaves alone a thread that has left the group since.
    /// The group is checked under the thread's lock; a thread in another
    /// group, or already pinned or unpinned, answers with its row unchanged.
    pub async fn pin_group_member(
        &self,
        thread_id: &ThreadId,
        group_id: &str,
        pinned: bool,
    ) -> Result<ThreadSummary, ManagerError> {
        let handle = self.inner.handle(thread_id).await?;
        let mut record = handle.lock().await;
        let now = self.now();
        let member = record
            .meta
            .group
            .as_ref()
            .is_some_and(|group| group.id == group_id);
        if record.closed || record.move_closed() || !member || record.state.pinned() == pinned {
            return Ok(record.summary(&self.inner.options.settings, now));
        }
        let domain = if pinned {
            vec![ThreadEvent::Pinned {
                order_key: None,
                at: now,
            }]
        } else {
            vec![ThreadEvent::Unpinned { at: now }]
        };
        self.inner
            .emit(&mut record, domain, Vec::new())
            .await
            .map(|(summary, _)| summary)
    }

    /// Applies `change` to every open thread in group `group_id`: `None`
    /// leaves the thread alone, `Some(next)` stores `next` as its group.
    async fn update_group_members(
        &self,
        group_id: &str,
        change: impl Fn(&ThreadGroupRef) -> Option<Option<ThreadGroupRef>>,
    ) -> Result<u32, ManagerError> {
        let handles: Vec<ThreadHandle> = {
            let threads = self.inner.threads.lock().await;
            threads.values().cloned().collect()
        };
        let mut changed = 0u32;
        let mut failure = None;
        for handle in handles {
            let mut record = handle.lock().await;
            if record.closed || record.move_closed() {
                continue;
            }
            let Some(current) = record
                .meta
                .group
                .as_ref()
                .filter(|group| group.id == group_id)
            else {
                continue;
            };
            let Some(next) = change(current) else {
                continue;
            };
            let previous = std::mem::replace(&mut record.meta.group, next);
            match self.inner.emit(&mut record, Vec::new(), Vec::new()).await {
                Ok(_) => changed += 1,
                Err(error) => {
                    record.meta.group = previous;
                    failure.get_or_insert(error);
                }
            }
        }
        // A thread that could not be saved keeps its group; asking again
        // finishes the job, because the rest no longer match.
        match failure {
            Some(error) => Err(error),
            None => Ok(changed),
        }
    }

    /// **New thread in group**: the new thread joins `group` while the
    /// switch is on. `Ok(None)` when it is off, as T3 ignores the group then.
    pub(crate) async fn join_new_thread_group(
        &self,
        thread_id: &ThreadId,
        group: ThreadGroup,
    ) -> Result<Option<ThreadSummary>, ManagerError> {
        if !self.thread_groups_enabled().await {
            return Ok(None);
        }
        self.set_thread_group(thread_id, Some(group))
            .await
            .map(Some)
    }

    /// A fork joins its source's group; a source with no group joins a new
    /// one with its first fork, named after it (ADR-145, as T3). Nothing
    /// happens while the switch is off. Answers with the fork's summary when
    /// it joined.
    pub(crate) async fn group_fork(
        &self,
        source_id: &ThreadId,
        fork_id: &ThreadId,
    ) -> Option<ThreadSummary> {
        if !self.thread_groups_enabled().await {
            return None;
        }
        let group = {
            let handle = self.inner.handle(source_id).await.ok()?;
            let mut record = handle.lock().await;
            let now = self.group_now();
            let (group, source_joins) = fork_group(&record.meta, now)?;
            if source_joins {
                record.check_move_open().ok()?;
                record.meta.group = Some(membership(None, group.clone(), now));
                if let Err(error) = self.inner.emit(&mut record, Vec::new(), Vec::new()).await {
                    record.meta.group = None;
                    tracing::warn!(thread = %source_id, %error, "a forked thread could not join a new group");
                    return None;
                }
            }
            group
        };
        match self.set_thread_group(fork_id, Some(group)).await {
            Ok(summary) => Some(summary),
            Err(error) => {
                tracing::warn!(thread = %fork_id, %error, "a fork could not join its source's group");
                None
            }
        }
    }
}
