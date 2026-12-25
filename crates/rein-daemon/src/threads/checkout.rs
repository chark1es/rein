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
use crate::worktrees::create::restore::{Look, RestoreError, Restored, Target, checked_out};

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
        let Ok(Some(mut checkout)) = tokio::task::spawn_blocking(move || {
            // Another checkout's branch is not the one to bring back, and one
            // in the thread's place is recorded when the thread adopts it.
            if !target.is_own() {
                return None;
            }
            checked_out(&target.path, identity.as_ref())
        })
        .await
        else {
            return;
        };
        let mut record = handle.lock().await;
        // Still to be finished, whatever is checked out there meanwhile.
        checkout.restoring = record
            .meta
            .checkout
            .as_ref()
            .and_then(|checkout| checkout.restoring.clone());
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
            .bring_worktree_back(creator, &handle, &target.path, commit, person_started)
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
        let (path, target, turn, person_started) = {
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
                std::path::PathBuf::from(&record.meta.workspace_path),
                Target::of(&record.meta),
                Arc::clone(&turn),
                record.meta.parent_thread_id.is_none() && turn.grant().is_none(),
            )
        };
        if target.is_none() {
            // Another thread may be bringing this folder back.
            drop(creator.hold_folder(&path).await);
            return true;
        }
        let Err(error) = self
            .bring_worktree_back(creator, handle, &path, None, person_started)
            .await
        else {
            return true;
        };
        let (message, hint) = error.explain();
        self.fail_session(handle.clone(), Some(generation), turn, message, Some(hint))
            .await;
        false
    }

    /// Restores the thread's worktree at `path` unless it is there, finishes a
    /// restore that was cut short, and tells whoever has to know.
    /// `person_started` threads run the project's worktree setup again: what it
    /// installed went with the folder (ADR-147).
    async fn bring_worktree_back(
        self: &Arc<Self>,
        creator: &WorktreeCreator,
        handle: &ThreadHandle,
        path: &Path,
        commit: Option<String>,
        person_started: bool,
    ) -> Result<(), RestoreError> {
        let folder = creator.hold_folder(path).await;
        // Read under the hold: a thread that shares the folder may just have
        // brought it back, and recorded that for this one.
        let (thread_id, target) = {
            let record = handle.lock().await;
            (record.meta.thread_id.clone(), Target::of(&record.meta))
        };
        let Some(target) = target.filter(|target| target.path == path) else {
            return Ok(());
        };
        let begun = match creator.look(target.clone(), commit.clone()).await? {
            Look::There => return Ok(()),
            Look::Adopted(checkout) => {
                self.update_checkouts(&target, |record| {
                    record.linked_worktree = true;
                    record.branch = checkout.branch.clone();
                    // The files there are not the ones the thread left.
                    record.meta.worktree_identity = None;
                    record.meta.checkout = Some(checkout.clone());
                })
                .await;
                return Ok(());
            }
            Look::Begin(checkout) => checkout,
        };
        // Before anything changes: a daemon killed from here on still knows
        // the branch, which git's registration alone may have named, and whose
        // the half-made checkout is.
        self.update_checkouts(&target, |record| {
            record.meta.checkout = Some(begun.clone());
        })
        .await;
        if let Err(error) = self.journal.sync().await {
            tracing::warn!(%thread_id, %error, "a worktree's restore may be forgotten if this computer loses power");
        }
        let target = target.recorded(&begun);
        let (restored, _folder) = match creator.restore(folder, target.clone(), commit).await {
            Ok(done) => done,
            Err(error) => {
                let branch = match &error {
                    RestoreError::Failed { branch, .. } => branch.clone(),
                    RestoreError::Refused(_) => None,
                };
                // Nothing is left of it, so there is nothing to go on from.
                let gone = path.symlink_metadata().is_err();
                self.update_checkouts(&target, |record| {
                    if let Some(checkout) = record.meta.checkout.as_mut() {
                        if branch.is_some() {
                            checkout.branch = branch.clone();
                        }
                        if gone {
                            checkout.restoring = None;
                        }
                    }
                })
                .await;
                return Err(error);
            }
        };
        tracing::info!(%thread_id, path = %path.display(), "checked a thread's removed worktree out again");
        let Restored {
            path,
            mut checkout,
            identity,
        } = restored;
        let hook = self.worktree_hook.get().filter(|_| person_started).cloned();
        if hook.is_none() {
            checkout.restoring = None;
        }
        self.update_checkouts(&target, |record| {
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
        if let Some(hook) = hook {
            let token = checkout.restoring.clone();
            if let Some(token) = &token {
                creator.runs_setup(token.clone());
            }
            let inner = Arc::clone(self);
            let target = target.recorded(&checkout);
            tokio::spawn(async move {
                hook.worktree_created(&thread_id, &path).await;
                // A daemon killed before this runs the setup again.
                inner
                    .update_checkouts(&target, |record| {
                        if let Some(checkout) = record.meta.checkout.as_mut()
                            && checkout.restoring == token
                        {
                            checkout.restoring = None;
                        }
                    })
                    .await;
            });
        }
        Ok(())
    }

    /// Changes and records every thread whose worktree is `target`: forks and
    /// side chats share their source's. A thread that only had the same path
    /// keeps its own record.
    async fn update_checkouts(
        &self,
        target: &Target,
        change: impl Fn(&mut ThreadRecord) + Send + Sync,
    ) {
        let handles: Vec<ThreadHandle> = self.threads.lock().await.values().cloned().collect();
        for handle in handles {
            let mut record = handle.lock().await;
            if record.closed
                || !Target::of(&record.meta).is_some_and(|other| other.is_shared_with(target))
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
