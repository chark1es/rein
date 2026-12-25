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
use crate::worktrees::git;

/// What a person can do when an agent cannot be started on a stranger's code.
pub(super) const HELD_CODE_HINT: &str = "Pick another agent for this thread, or, if you trust this code, choose Run setup in the menu of the thread that started on the pull request and send the message again";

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
        let mut checkout = checkout.of_same_code(record.meta.checkout.as_ref());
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

    /// Whether the setup of the thread's worktree is held back because the
    /// code is a stranger's, so a person can choose to run it (ADR-266).
    pub(crate) async fn setup_held(&self, thread_id: &ThreadId) -> bool {
        let Ok(handle) = self.inner.handle(thread_id).await else {
            return false;
        };
        let record = handle.read().await;
        self.inner.worktrees.get().is_some()
            && Target::of(&record.meta).is_some_and(|target| target.foreign)
    }

    /// Runs what a stranger's checkout was made without, for a person who
    /// asked: its checkout hook, its submodules, its Git LFS files and its
    /// `rein.json` setup. From then on the worktree is like any other, and the
    /// next turn of a thread in it starts a session that has the project's own
    /// agent configuration ([`ThreadSettings::foreign`]). A step that fails leaves
    /// it held, so the person can try again.
    pub async fn set_up_worktree(&self, thread_id: &ThreadId) -> Result<(), ManagerError> {
        let handle = self.inner.handle(thread_id).await?;
        let held = |meta: &ThreadMeta| Target::of(meta).filter(|target| target.foreign);
        let (target, person_started) = {
            let record = handle.read().await;
            record.check_move_open()?;
            (held(&record.meta), record.meta.parent_thread_id.is_none())
        };
        let (Some(creator), Some(target)) = (self.inner.worktrees.get(), target) else {
            return Err(ManagerError::InvalidRequest(
                "no setup is held back in this thread's folder".into(),
            ));
        };
        let refused = |(message, hint): (String, String)| ManagerError::Refused {
            message,
            hint: Some(hint),
        };
        // A folder that is gone comes back first, still without its setup.
        self.inner
            .bring_worktree_back(creator, &handle, &target.path, None, person_started)
            .await
            .map_err(|error| refused(error.explain()))?;
        // Its registration is another one then.
        let target = held(&handle.read().await.meta);
        let ran = match &target {
            Some(target) => creator.set_up(target.clone()).await.map_err(|error| {
                refused((
                    format!("The setup of this thread's worktree failed: {error}"),
                    "Choose Run setup again to retry.".to_owned(),
                ))
            })?,
            None => false,
        };
        let Some(target) = target.filter(|_| ran) else {
            return Err(ManagerError::Conflict(
                "this thread's worktree changed meanwhile; try again".into(),
            ));
        };
        let path = target.path.clone();
        // Whoever works in the worktree works on the same code. One that only
        // had the same path had other code there.
        self.inner
            .update_folder(&target, |record| {
                let held = record.meta.has_foreign_code();
                if held {
                    record.meta.trust_code();
                }
                held
            })
            .await;
        tracing::info!(%thread_id, path = %path.display(), "a person ran the setup of a fork's checkout");
        if person_started {
            self.inner.run_worktree_setup(thread_id, path);
        }
        Ok(())
    }

    /// Whether `folder` is in a checkout whose code is a stranger's: a
    /// worktree made from it holds the same code (ADR-266).
    pub(crate) async fn holds_foreign_code(&self, folder: &Path) -> bool {
        let folder = git::norm(folder);
        if git::is_held(&folder) {
            return true;
        }
        self.inner
            .foreign_threads()
            .await
            .iter()
            .any(|meta| folder.starts_with(git::norm(Path::new(&meta.workspace_path))))
    }

    /// Whether a new worktree for `request` starts at a stranger's commit:
    /// at the `HEAD` of a folder that holds one, or on a branch such a
    /// thread's worktree had.
    pub(super) async fn starts_on_foreign_code(&self, request: &NewThread) -> bool {
        let workspace = Path::new(&request.workspace_path);
        if !request.start_from_origin && self.holds_foreign_code(workspace).await {
            return true;
        }
        let Some(branch) = request.worktree.as_ref().and_then(WorktreeRequest::branch) else {
            return false;
        };
        let repositories: Vec<String> = self
            .inner
            .foreign_threads()
            .await
            .into_iter()
            .filter_map(|meta| meta.checkout)
            .filter(|checkout| checkout.branch.as_deref() == Some(branch.trim()))
            .map(|checkout| checkout.common_dir)
            .collect();
        if repositories.is_empty() {
            return false;
        }
        let workspace = workspace.to_path_buf();
        let common = tokio::task::spawn_blocking(move || {
            git::common_dir(&workspace, git::observation_timeout())
        })
        .await;
        match common {
            Ok(Ok(common)) => repositories
                .iter()
                .any(|repository| Path::new(repository) == common),
            // Not a repository, or a git that did not answer.
            _ => true,
        }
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

    /// What a session in the thread's folder gets in its environment when the
    /// code there is a stranger's, `None` when it is not (ADR-266): no git it
    /// or its agent starts runs a hook or a filter of the checkout either.
    ///
    /// The thread's own worktree is marked first, if it is not yet: a record
    /// can say more than git's (a lost one counts as a stranger's code).
    pub(super) async fn held_environment(
        &self,
        handle: &ThreadHandle,
    ) -> Result<Option<Vec<(String, String)>>, String> {
        let (folder, foreign, own) = {
            let record = handle.lock().await;
            let own = Target::of(&record.meta).filter(|target| target.foreign);
            let folder = std::path::PathBuf::from(&record.meta.workspace_path);
            (folder, record.meta.has_foreign_code(), own.is_some())
        };
        tokio::task::spawn_blocking(move || {
            if !foreign && !git::is_held(&folder) {
                return Ok(None);
            }
            if own
                && !git::is_held(&folder)
                && let Some(admin) = git::registration_of(&folder)
            {
                git::hold(&admin)?;
            }
            git::held_environment(&folder).map(Some)
        })
        .await
        .map_err(|error| format!("could not look at the checkout: {error}"))?
        .map_err(|error| format!("could not read this checkout's git config: {error}"))
    }

    /// Restores the thread's worktree at `path` unless it is there, finishes a
    /// restore that was cut short, and tells whoever has to know.
    /// `person_started` threads run the project's worktree setup again: what it
    /// installed went with the folder (ADR-147). A stranger's code comes back
    /// as it was made, without it (ADR-266).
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
        let hook = self
            .worktree_hook
            .get()
            .filter(|_| person_started && !target.foreign)
            .cloned();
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

    /// Starts the project's worktree setup in `path`, without waiting for it.
    fn run_worktree_setup(&self, thread_id: &ThreadId, path: std::path::PathBuf) {
        let Some(hook) = self.worktree_hook.get().cloned() else {
            return;
        };
        let thread_id = thread_id.clone();
        tokio::spawn(async move {
            hook.worktree_created(&thread_id, &path).await;
        });
    }

    /// The threads whose folder holds a stranger's code.
    async fn foreign_threads(&self) -> Vec<ThreadMeta> {
        let handles: Vec<ThreadHandle> = self.threads.lock().await.values().cloned().collect();
        let mut foreign = Vec::new();
        for handle in handles {
            let record = handle.read().await;
            if !record.closed && record.meta.has_foreign_code() {
                foreign.push(record.meta.clone());
            }
        }
        foreign
    }

    /// Changes and records every thread whose worktree is `target`: forks and
    /// side chats share their source's. A thread that only had the same path
    /// keeps its own record.
    async fn update_checkouts(
        &self,
        target: &Target,
        change: impl Fn(&mut ThreadRecord) + Send + Sync,
    ) {
        self.update_folder(target, |record| {
            let shares = Target::of(&record.meta).is_some();
            if shares {
                change(record);
            }
            shares
        })
        .await;
    }

    /// Records every thread that works in the worktree `target` and that
    /// `change` changed: the ones it was made for, and a subagent in it, which
    /// has no record of its own.
    async fn update_folder(
        &self,
        target: &Target,
        change: impl Fn(&mut ThreadRecord) -> bool + Send + Sync,
    ) {
        let handles: Vec<ThreadHandle> = self.threads.lock().await.values().cloned().collect();
        for handle in handles {
            let mut record = handle.lock().await;
            let works_there = match Target::of(&record.meta) {
                Some(other) => other.is_shared_with(target),
                None => Path::new(&record.meta.workspace_path).starts_with(&target.path),
            };
            if record.closed || !works_there || !change(&mut record) {
                continue;
            }
            if let Err(error) = self.emit(&mut record, Vec::new(), Vec::new()).await {
                tracing::warn!(thread_id = %record.meta.thread_id, %error, "could not record a thread's checkout");
            }
        }
    }
}
