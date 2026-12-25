//! A thread whose worktree was removed goes on (ADR-264).
//!
//! The thread keeps what was checked out in the worktree rein made for it
//! (`ThreadMeta::checkout`). When the folder is gone, the next session start
//! checks the same branch out at the same path before it starts the harness,
//! or fails the turn saying why it cannot
//! ([`crate::worktrees::create::restore`]).

use rein_protocol::MissingWorktree;

use super::*;
use crate::worktrees::create::WorktreeCreator;
use crate::worktrees::create::restore::{RestoreError, Restored, Target, checked_out};

/// Told that a thread's worktree is back at a path, so what forgot the folder
/// (the IDE roots, Settings → Worktrees) learns it again. Must not wait.
pub type WorktreeRestored = Arc<dyn Fn(ThreadId, std::path::PathBuf) + Send + Sync>;

impl ThreadManager {
    /// Installs what is told when a removed worktree is back; later calls are
    /// ignored.
    pub fn set_worktree_restored(&self, told: WorktreeRestored) {
        let _ = self.inner.worktree_restored.set(told);
    }

    /// Records what is checked out in the thread's worktree now: after each
    /// turn, and before a clear removes the folder. Best effort.
    pub(crate) async fn note_checkout(&self, thread_id: &ThreadId) {
        let Ok(handle) = self.inner.handle(thread_id).await else {
            return;
        };
        let (target, identity) = {
            let record = handle.lock().await;
            let Some(target) = Target::of(&record.meta) else {
                return;
            };
            (target, record.meta.worktree_identity.clone())
        };
        let path = target.path.clone();
        let Ok(Some(checkout)) = tokio::task::spawn_blocking(move || {
            // Another checkout's branch is not the one to bring back.
            if target.is_missing() {
                return None;
            }
            checked_out(&target.path, identity.as_ref())
        })
        .await
        else {
            return;
        };
        let mut record = handle.lock().await;
        if record.closed
            || Path::new(&record.meta.workspace_path) != path
            || record.meta.checkout.as_ref() == Some(&checkout)
        {
            return;
        }
        record.meta.checkout = Some(checkout);
        if let Err(error) = self.inner.journal.upsert_thread(&record.meta).await {
            tracing::warn!(%thread_id, %error, "could not record a thread's checkout");
        }
    }

    /// The thread's worktree when its folder is gone, and whether it can come
    /// back.
    pub(crate) async fn missing_worktree(&self, thread_id: &ThreadId) -> Option<MissingWorktree> {
        let creator = self.inner.worktrees.get()?;
        let handle = self.inner.handle(thread_id).await.ok()?;
        let target = Target::of(&handle.lock().await.meta)?;
        creator.missing(target).await
    }

    /// Checks the thread's removed worktree out again, for a person who asked.
    /// With `commit`, its deleted branch is made again there first.
    pub async fn restore_worktree(
        &self,
        thread_id: &ThreadId,
        commit: Option<String>,
    ) -> Result<(), ManagerError> {
        let handle = self.inner.handle(thread_id).await?;
        let (target, person_started) = {
            let record = handle.lock().await;
            record.check_move_open()?;
            (
                Target::of(&record.meta),
                record.meta.parent_thread_id.is_none(),
            )
        };
        let (Some(creator), Some(target)) = (self.inner.worktrees.get(), target) else {
            return Err(ManagerError::InvalidRequest(
                "rein made no worktree for this thread".into(),
            ));
        };
        self.inner
            .bring_worktree_back(creator, thread_id, target, commit, person_started)
            .await
            .map_err(|error| {
                let (message, hint) = error.explain();
                ManagerError::Refused {
                    message,
                    hint: Some(hint),
                }
            })
    }
}

impl Inner {
    /// Makes sure a session starts in the thread's worktree, not in a folder
    /// that is gone or half checked out. `false` when it cannot: the turn has
    /// then failed with the reason.
    ///
    /// Called with the startup slot claimed and nothing locked: a checkout may
    /// run the project's hooks for minutes.
    pub(super) async fn worktree_ready(
        self: &Arc<Self>,
        handle: &ThreadHandle,
        generation: u64,
    ) -> bool {
        let Some(creator) = self.worktrees.get() else {
            return true;
        };
        let (thread_id, path, target, turn, person_started) = {
            let record = handle.lock().await;
            // Whatever ended the turn or its grant meanwhile is handled where
            // the session is built; nothing is checked out for it.
            let Some(turn) = record
                .active
                .as_ref()
                .map(|active| Arc::clone(&active.dispatch))
                .filter(|turn| {
                    !record.closed
                        && record.session.is_starting(generation)
                        && self.grant_allows(turn.grant())
                })
            else {
                return true;
            };
            (
                record.meta.thread_id.clone(),
                std::path::PathBuf::from(&record.meta.workspace_path),
                Target::of(&record.meta),
                Arc::clone(&turn),
                record.meta.parent_thread_id.is_none() && turn.grant().is_none(),
            )
        };
        let Some(target) = target else {
            // Another thread may be bringing this folder back.
            creator.wait_for_restore(&path).await;
            return true;
        };
        let Err(error) = self
            .bring_worktree_back(creator, &thread_id, target, None, person_started)
            .await
        else {
            return true;
        };
        let (message, hint) = error.explain();
        self.fail_session(handle.clone(), Some(generation), turn, message, Some(hint))
            .await;
        false
    }

    /// Restores `target` unless its folder is there, and tells whoever has to
    /// know. `person_started` threads run the project's worktree setup again:
    /// what it installed went with the folder (ADR-147).
    async fn bring_worktree_back(
        &self,
        creator: &WorktreeCreator,
        thread_id: &ThreadId,
        target: Target,
        commit: Option<String>,
        person_started: bool,
    ) -> Result<(), RestoreError> {
        let path = target.path.clone();
        let restored = match creator.restore(target, commit).await {
            Ok(Some(restored)) => restored,
            Ok(None) => return Ok(()),
            Err(error) => {
                if let RestoreError::Failed {
                    branch: Some(branch),
                    ..
                } = &error
                {
                    self.update_checkouts(&path, |record| {
                        if let Some(checkout) = record.meta.checkout.as_mut() {
                            checkout.branch = Some(branch.clone());
                        }
                    })
                    .await;
                }
                return Err(error);
            }
        };
        tracing::info!(%thread_id, path = %path.display(), "checked a thread's removed worktree out again");
        let Restored {
            path,
            checkout,
            identity,
        } = restored;
        self.update_checkouts(&path, |record| {
            record.linked_worktree = true;
            record.branch = checkout.branch.clone();
            // A fork never had one: its files are not its own to restore.
            if record.meta.worktree_identity.is_some() {
                record.meta.worktree_identity = identity.clone();
            }
            record.meta.checkout = Some(checkout.clone());
        })
        .await;
        if let Some(told) = self.worktree_restored.get() {
            told(thread_id.clone(), path.clone());
        }
        if person_started && let Some(hook) = self.worktree_hook.get().cloned() {
            let thread_id = thread_id.clone();
            tokio::spawn(async move {
                hook.worktree_created(&thread_id, &path).await;
            });
        }
        Ok(())
    }

    /// Changes and records every thread whose worktree is at `path`: forks and
    /// side chats share their source's.
    async fn update_checkouts(
        &self,
        path: &Path,
        change: impl Fn(&mut ThreadRecord) + Send + Sync,
    ) {
        let handles: Vec<ThreadHandle> = self.threads.lock().await.values().cloned().collect();
        for handle in handles {
            let mut record = handle.lock().await;
            if record.closed
                || Path::new(&record.meta.workspace_path) != path
                || Target::of(&record.meta).is_none()
            {
                continue;
            }
            change(&mut record);
            if let Err(error) = self.emit(&mut record, Vec::new(), Vec::new()).await {
                tracing::warn!(thread_id = %record.meta.thread_id, %error, "could not record a thread's checkout");
            }
        }
    }
}
