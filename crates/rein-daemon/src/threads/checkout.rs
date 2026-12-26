//! A thread whose worktree was removed goes on (ADR-264).
//!
//! The thread keeps what was checked out in the worktree rein made for it
//! (`ThreadMeta::checkout`). When the folder is gone, the next session start
//! checks the same branch out at the same path before it starts the harness,
//! or fails the turn saying why it cannot
//! ([`crate::worktrees::create::restore`]).

use rein_protocol::MissingWorktree;

use super::*;
pub use crate::worktrees::create::restore::RestoreChoice;
use crate::worktrees::create::restore::{FolderHold, Look, RestoreError, Restored, Target, proven};
use crate::worktrees::create::{WorktreeCreator, was_made_by_rein};
use crate::worktrees::ownership::{Minted, minted};

/// Told that a thread's worktree is being checked out at its path again, and that
/// it is back, so what forgot the folder (the IDE roots, Settings → Worktrees)
/// learns it again. Must not wait.
pub type WorktreeRestored = Arc<dyn Fn(ThreadId, crate::journal::ThreadCheckout) + Send + Sync>;

impl ThreadManager {
    /// Installs what is told when a removed worktree comes back; later calls are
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
        let Some(target) = Target::of(&handle.lock().await.meta) else {
            return;
        };
        let path = target.path.clone();
        // Another checkout's branch is not the one to bring back, and one in the
        // thread's place is recorded when the thread adopts it.
        let read = tokio::task::spawn_blocking(move || target.read_own()).await;
        let Ok(Some((mut checkout, identity))) = read else {
            return;
        };
        let mut record = handle.lock().await;
        if let Some(recorded) = &record.meta.checkout {
            checkout.restoring = recorded.restoring.clone();
        }
        let identity = record.meta.worktree_identity.as_ref().map(|_| identity);
        if record.closed
            || Path::new(&record.meta.workspace_path) != path
            || (record.meta.checkout.as_ref() == Some(&checkout)
                && record.meta.worktree_identity == identity)
        {
            return;
        }
        record.meta.checkout = Some(checkout);
        // Its own one, in a repository that may have been moved since.
        record.meta.worktree_identity = identity;
        if let Err(error) = self.inner.journal.upsert_thread(&record.meta).await {
            tracing::warn!(%thread_id, %error, "could not record a thread's checkout");
        }
    }

    /// Notes when the worktree of a thread from before its token was recorded
    /// was made: rein noted it at `noted`, right after it made it at `path`
    /// (ADR-264). `branch` is the one it was on then, where that is known to be
    /// this thread's; a name the person gave counts first.
    pub(crate) async fn note_minted(
        &self,
        thread_id: &ThreadId,
        path: &str,
        noted: DateTime<Utc>,
        branch: Option<&str>,
    ) {
        let Ok(handle) = self.inner.handle(thread_id).await else {
            return;
        };
        let mut record = handle.lock().await;
        let meta = &record.meta;
        let Some(request) = &meta.worktree else {
            return;
        };
        if record.closed
            || meta.checkout.is_some()
            || !request.is_requested()
            || meta.workspace_path != path
        {
            return;
        }
        let named = request.branch().map(str::trim).filter(|it| !it.is_empty());
        let made = Minted {
            from: meta.created_at.timestamp_millis(),
            by: noted.timestamp_millis(),
        };
        let checkout = match &meta.worktree_identity {
            Some(identity) => crate::journal::ThreadCheckout {
                path: path.to_owned(),
                common_dir: identity.common_dir.clone(),
                branch: named.or(branch).map(str::to_owned),
                minted: Some(made),
                ..Default::default()
            },
            // Git did not say in time which repository it was in. The checkout
            // itself does, while it is there.
            None => {
                let at = std::path::PathBuf::from(path);
                let found = tokio::task::spawn_blocking(move || proven(&at, made)).await;
                let Ok(Some(checkout)) = found else {
                    return;
                };
                checkout
            }
        };
        record.meta.checkout = Some(checkout);
        if let Err(error) = self.inner.journal.upsert_thread(&record.meta).await {
            tracing::warn!(%thread_id, %error, "could not record when a thread's worktree was made");
        }
    }

    /// Gives the forks and side chats from before the record the one of the
    /// thread they were made from, and theirs in turn: they share its folder.
    /// The files there are not theirs to rewind, so that stays its own.
    pub(crate) async fn note_forked_checkouts(&self) {
        let handles: Vec<ThreadHandle> =
            self.inner.threads.lock().await.values().cloned().collect();
        let mut forks = Vec::new();
        for handle in handles {
            let record = handle.lock().await;
            if record.meta.checkout.is_none() && record.meta.forked_from.is_some() {
                forks.push(record.meta.thread_id.clone());
            }
        }
        for thread_id in forks {
            let Origin::Recorded(checkout) = self.inner.origin_of(&thread_id).await else {
                continue;
            };
            if let Ok(handle) = self.inner.handle(&thread_id).await {
                self.inner.record_origin(&handle, checkout).await;
            }
        }
    }

    /// The thread's worktree when its folder is gone, and whether it can come
    /// back.
    pub(crate) async fn missing_worktree(&self, thread_id: &ThreadId) -> Option<MissingWorktree> {
        let creator = self.inner.worktrees.get()?;
        let handle = self.inner.handle(thread_id).await.ok()?;
        let target = Target::of(&handle.lock().await.meta)?;
        creator.missing(self.inner.known(target).await).await
    }

    /// Checks the thread's removed worktree out again, for a person who asked, or
    /// does what they chose about it.
    pub async fn restore_worktree(
        &self,
        thread_id: &ThreadId,
        choice: RestoreChoice,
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
            .bring_worktree_back(creator, &handle, &target.path, choice, person_started)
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

/// Whose folder a thread works in that rein recorded no worktree for.
pub(super) enum Origin {
    /// The one of the thread it was forked from, which rein made for that.
    Recorded(crate::journal::ThreadCheckout),
    /// Rein made a worktree for it, or there once, and nothing says that it was
    /// this one.
    Unproven,
    /// Not one rein made for it: the project, a chat's folder, or a checkout
    /// that a person opened.
    NotReins,
}

impl Inner {
    /// Looks through the threads `thread_id` was forked from for the one whose
    /// worktree it shares.
    pub(super) async fn origin_of(&self, thread_id: &ThreadId) -> Origin {
        let mut next = Some(thread_id.clone());
        let mut folder = None;
        // Whether one of them asked for a worktree. Rein made one then, whatever
        // else its row lacks.
        let mut asked = false;
        let mut seen = HashSet::new();
        while let Some(id) = next.take() {
            let Ok(handle) = self.handle(&id).await else {
                break;
            };
            let record = handle.lock().await;
            let meta = &record.meta;
            if !seen.insert(id)
                || *folder.get_or_insert(meta.workspace_path.clone()) != meta.workspace_path
            {
                break;
            }
            if let Some(target) = Target::of(meta) {
                return Origin::Recorded(target.record());
            }
            if meta.chat || meta.subagent_id.is_some() {
                return Origin::NotReins;
            }
            asked = meta.worktree.as_ref().is_some_and(|it| it.is_requested());
            match &meta.forked_from {
                Some(origin) => next = Some(origin.thread_id.clone()),
                None if asked => break,
                None => return Origin::NotReins,
            }
        }
        // The thread it was made from is gone, works elsewhere by now, or does not
        // know its worktree either.
        let Some(folder) = folder else {
            return Origin::NotReins;
        };
        // A fork's id says when it was made. The last create in the folder was
        // before that, and its checkout is still there: the one it started in.
        let forked = minted(thread_id.as_str().rsplit('_').next().unwrap_or_default());
        tokio::task::spawn_blocking(move || {
            let folder = Path::new(&folder);
            let found = forked.and_then(|by| proven(folder, Minted { from: 0, by }));
            match found {
                Some(checkout) => Origin::Recorded(checkout),
                None if asked || was_made_by_rein(folder) => Origin::Unproven,
                None => Origin::NotReins,
            }
        })
        .await
        .unwrap_or(Origin::Unproven)
    }

    /// Records the worktree a fork shares ([`Self::origin_of`]), unless it has a
    /// record of its own.
    pub(super) async fn record_origin(
        &self,
        handle: &ThreadHandle,
        checkout: crate::journal::ThreadCheckout,
    ) {
        let mut record = handle.lock().await;
        if record.closed
            || record.meta.workspace_path != checkout.path
            || Target::of(&record.meta).is_some()
        {
            return;
        }
        record.meta.checkout = Some(checkout);
        if let Err(error) = self.journal.upsert_thread(&record.meta).await {
            let thread_id = &record.meta.thread_id;
            tracing::warn!(%thread_id, %error, "could not record a fork's worktree");
        }
    }

    /// `target` with what the other threads know of its restore, and of theirs.
    async fn known(&self, mut target: Target) -> Target {
        let handles: Vec<ThreadHandle> = self.threads.lock().await.values().cloned().collect();
        let mut threads = Vec::new();
        for handle in handles {
            let meta = &handle.lock().await.meta;
            threads.extend(Target::of(meta).map(|other| (meta.title.clone(), other)));
        }
        target.told_by(threads);
        target
    }

    /// Before the thread moves away: what its restore left that was cut short is from
    /// then on for the other threads to decide about that have the same path and
    /// branch. Nobody restores it while the answer is held, and a move does not wait
    /// for a restore that runs the project's hooks.
    pub(super) async fn pass_on_restore(
        &self,
        handle: &ThreadHandle,
    ) -> Result<Option<FolderHold>, ManagerError> {
        let path = std::path::PathBuf::from(&handle.lock().await.meta.workspace_path);
        let Some(creator) = self.worktrees.get() else {
            return Ok(None);
        };
        let folder = tokio::time::timeout(Duration::from_secs(2), creator.hold_folder(&path));
        let folder = folder.await.map_err(|_| ManagerError::Refused {
            message:
                "This thread's worktree is being checked out. Move the thread once that is done."
                    .into(),
            hint: None,
        })?;
        let Some(leaving) = Target::of(&handle.lock().await.meta) else {
            return Ok(Some(folder));
        };
        let leaving = self.known(leaving).await;
        let left = leaving.clone();
        let left = tokio::task::spawn_blocking(move || left.interrupted().is_some()).await;
        if !left.map_err(|error| ManagerError::Internal(error.to_string()))? {
            return Ok(Some(folder));
        }
        let handles: Vec<ThreadHandle> = self.threads.lock().await.values().cloned().collect();
        for handle in handles {
            let mut record = handle.lock().await;
            let other = Target::of(&record.meta).filter(|_| !record.closed);
            let Some(checkout) = other.and_then(|other| other.taking_over(&leaving)) else {
                continue;
            };
            let meta = &mut record.meta;
            let before = (
                meta.checkout.replace(checkout),
                meta.worktree_identity.take(),
            );
            if let Err(error) = self.journal.upsert_thread(&record.meta).await {
                (record.meta.checkout, record.meta.worktree_identity) = before;
                return Err(ManagerError::Internal(error.to_string()));
            }
        }
        Ok(Some(folder))
    }

    /// Whether the thread's worktree is there, for one that has any.
    pub(super) async fn worktree_is_there(&self, handle: &ThreadHandle) -> bool {
        let Some(target) = Target::of(&handle.lock().await.meta) else {
            return true;
        };
        let target = self.known(target).await;
        tokio::task::spawn_blocking(move || !target.is_missing())
            .await
            .unwrap_or(false)
    }

    /// Makes sure a session starts in the thread's worktree, not in a folder
    /// that is gone or was cut short. `false` when it cannot: the turn has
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
            let (thread_id, forked) = {
                let record = handle.lock().await;
                let meta = &record.meta;
                (meta.thread_id.clone(), meta.forked_from.is_some())
            };
            match self.origin_of(&thread_id).await {
                Origin::Unproven => {}
                Origin::Recorded(checkout) => {
                    self.record_origin(handle, checkout).await;
                    return true;
                }
                Origin::NotReins => return true,
            }
            let at = path.display();
            let (message, hint) = if forked {
                (
                    format!(
                        "This thread was forked in a worktree rein made for another thread, which left it. rein cannot tell whether {at} is still that worktree"
                    ),
                    "Move this thread to its project to go on there, or fork again from the other thread.",
                )
            } else {
                (
                    format!(
                        "rein made a worktree for this thread, but its record of it is incomplete. rein cannot tell whether {at} is still that worktree"
                    ),
                    "Move this thread to its project to go on there. Files you need stay in that folder.",
                )
            };
            self.fail_session(
                handle.clone(),
                Some(generation),
                turn,
                message,
                Some(hint.into()),
            )
            .await;
            return false;
        }
        let Err(error) = self
            .bring_worktree_back(
                creator,
                handle,
                &path,
                RestoreChoice::default(),
                person_started,
            )
            .await
        else {
            return true;
        };
        let (message, hint) = error.explain();
        self.fail_session(handle.clone(), Some(generation), turn, message, Some(hint))
            .await;
        false
    }

    /// Restores the thread's worktree at `path` unless it is there, and tells
    /// whoever has to know. `person_started` threads run the project's worktree
    /// setup again: what it installed went with the folder (ADR-147). As for a new
    /// thread, the checkout is the thread's before that, and one that was cut short
    /// is not run again.
    async fn bring_worktree_back(
        self: &Arc<Self>,
        creator: &WorktreeCreator,
        handle: &ThreadHandle,
        path: &Path,
        choice: RestoreChoice,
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
        let commit = choice.commit.clone();
        let as_it_is = choice.as_it_is.is_some();
        let known = self.known(target.clone()).await;
        let begun = match creator.look(known, choice).await? {
            Look::There => return Ok(()),
            Look::Found(found) => {
                // Otherwise the files there are not the ones the thread left.
                let identity = found.own.then(|| found.identity());
                self.update_checkouts(&thread_id, &target, |record| {
                    record.linked_worktree = true;
                    if !found.own || as_it_is {
                        record.branch = found.checkout.branch.clone();
                    }
                    if record.meta.worktree_identity.is_some() {
                        record.meta.worktree_identity = identity.clone();
                    }
                    record.meta.checkout = Some(found.checkout.clone());
                })
                .await?;
                if as_it_is && let Some(told) = self.worktree_restored.get() {
                    told(thread_id, found.checkout.clone());
                }
                found.mark().await;
                return Ok(());
            }
            Look::Begin(checkout) => checkout,
        };
        self.set_rewinds_aside(path, &thread_id).await?;
        // Before anything changes: a daemon killed from here on still knows
        // the branch, which git's registration alone may have named, and that
        // what is there was cut short. So a record that cannot be written stops
        // it here, with nothing changed.
        self.update_checkouts(&thread_id, &target, |record| {
            record.meta.checkout = Some(begun.clone());
        })
        .await?;
        if let Err(error) = self.journal.sync().await {
            tracing::warn!(%thread_id, %error, "a worktree's restore may be forgotten if this computer loses power");
        }
        // Settings lists what is left of it, whatever becomes of it and the thread.
        if let Some(told) = self.worktree_restored.get() {
            told(thread_id.clone(), begun.clone());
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
                let noted = self
                    .update_checkouts(&thread_id, &target, |record| {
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
                if noted.is_err() {
                    // The record says that a restore began, and the next look
                    // finds nothing of it.
                    tracing::debug!(%thread_id, "a failed restore stays recorded as begun");
                }
                return Err(error);
            }
        };
        tracing::info!(%thread_id, path = %path.display(), "checked a thread's removed worktree out again");
        let Restored { checkout, identity } = restored;
        self.update_checkouts(&thread_id, &target, |record| {
            record.linked_worktree = true;
            record.branch = checkout.branch.clone();
            // A fork never had one: its files are not its own to restore.
            if record.meta.worktree_identity.is_some() {
                record.meta.worktree_identity = Some(identity.clone());
            }
            record.meta.checkout = Some(checkout.clone());
        })
        .await?;
        if let Some(told) = self.worktree_restored.get() {
            told(thread_id.clone(), checkout.clone());
        }
        if let Some(hook) = self.worktree_hook.get().filter(|_| person_started) {
            let (inner, hook) = (Arc::clone(self), Arc::clone(hook));
            let target = target.recorded(&checkout);
            tokio::spawn(async move {
                inner.run_worktree_setup(hook, &target, &thread_id).await;
            });
        }
        Ok(())
    }

    /// Before the removed worktree at `path` is checked out again: a file rewind that
    /// was interrupted in the old one is never put back in the new one. The thread it
    /// was for says where its journal is.
    async fn set_rewinds_aside(
        &self,
        path: &Path,
        thread_id: &ThreadId,
    ) -> Result<(), RestoreError> {
        let Some(store) = self.snapshots.get().cloned() else {
            return Ok(());
        };
        let (at, first) = (path.to_owned(), thread_id.clone());
        let aside =
            tokio::task::spawn_blocking(move || crate::rewind::set_aside(&store, &at, &first))
                .await
                .unwrap_or_else(|error| Err(error.to_string()))
                .map_err(|error| {
                    RestoreError::early(format!(
                        "the journal of an interrupted file rewind could not be set aside: {error}"
                    ))
                })?;
        for (thread_id, kept) in aside {
            let Ok(handle) = self.handle(&thread_id).await else {
                continue;
            };
            let said = Event::Error {
                thread_id: Some(thread_id.clone()),
                message: format!(
                    "a file rewind was interrupted in this thread's worktree before that was removed, and is not applied to the new checkout; its journal is kept at {}",
                    kept.display()
                ),
                hint: None,
                retryable: false,
            };
            let mut record = handle.lock().await;
            if let Err(error) = self.emit(&mut record, Vec::new(), vec![said]).await {
                tracing::warn!(%thread_id, %error, "could not say where an interrupted rewind's journal is");
            }
        }
        Ok(())
    }

    /// Runs the project's setup in the thread's worktree, unless something else
    /// is there by now.
    pub(super) async fn run_worktree_setup(
        &self,
        hook: Arc<dyn WorktreeHook>,
        target: &Target,
        thread_id: &ThreadId,
    ) {
        let own = target.clone();
        if !tokio::task::spawn_blocking(move || own.is_own())
            .await
            .unwrap_or(false)
        {
            tracing::warn!(%thread_id, path = %target.path.display(), "no setup ran: something else is in the worktree's place");
            return;
        }
        hook.worktree_created(thread_id, &target.path).await;
    }

    /// Changes and records every thread whose worktree is `target`: forks and
    /// side chats share their source's. A thread that only had the same path
    /// keeps its own record.
    ///
    /// `first` is the one this is done for. A record that cannot be written
    /// stays as it was, in memory too, and ends it with the reason: what
    /// follows would rest on something a restart does not know.
    async fn update_checkouts(
        &self,
        first: &ThreadId,
        target: &Target,
        change: impl Fn(&mut ThreadRecord) + Send + Sync,
    ) -> Result<(), RestoreError> {
        let mut handles: Vec<(String, ThreadHandle)> = {
            let threads = self.threads.lock().await;
            threads
                .iter()
                .map(|(id, handle)| (id.clone(), handle.clone()))
                .collect()
        };
        handles.sort_by_key(|(id, _)| id != first.as_str());
        for (thread_id, handle) in handles {
            let mut record = handle.lock().await;
            if record.closed
                || !Target::of(&record.meta).is_some_and(|other| other.is_shared_with(target))
            {
                continue;
            }
            let before = (
                record.linked_worktree,
                record.branch.clone(),
                record.meta.worktree_identity.clone(),
                record.meta.checkout.clone(),
            );
            change(&mut record);
            if let Err(error) = self.emit(&mut record, Vec::new(), Vec::new()).await {
                (
                    record.linked_worktree,
                    record.branch,
                    record.meta.worktree_identity,
                    record.meta.checkout,
                ) = before;
                tracing::warn!(%thread_id, %error, "could not record a thread's checkout");
                return Err(RestoreError::not_recorded(&error.to_string()));
            }
        }
        Ok(())
    }
}
