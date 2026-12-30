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
use crate::worktrees::git;
use crate::worktrees::ownership::{Minted, minted};

/// What a person can do when an agent cannot be started on a stranger's code.
pub(super) const HELD_CODE_HINT: &str = "Pick another agent for this thread, or, if you trust this code, choose Run setup in the menu of the thread that started on the pull request and send the message again";

/// Only the filesystem read can time out. A late worker holds no thread
/// lock and cannot write a record. Keep it off Tokio's shutdown path.
async fn inspect_checkout<T: Send + 'static>(
    deadline: Option<std::time::Instant>,
    inspect: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let Some(deadline) = deadline else {
        return tokio::task::spawn_blocking(inspect).await.ok();
    };
    if std::time::Instant::now() >= deadline {
        return None;
    }
    let (send, receive) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("checkout-startup".into())
        .spawn(move || {
            let answer = inspect();
            if std::time::Instant::now() < deadline {
                let _ = send.send(answer);
            }
        })
        .ok()?;
    tokio::time::timeout_at(deadline.into(), receive)
        .await
        .ok()?
        .ok()
}

#[cfg(test)]
#[tokio::test]
async fn a_late_checkout_inspection_waits_for_the_next_start() {
    let deadline = std::time::Instant::now();
    let answer = inspect_checkout(Some(deadline), || true).await;
    assert_eq!(answer, None);
}

/// Somebody works on the thread's folder: a setup, a restore or a cleanup.
#[derive(Debug)]
pub(super) struct FolderBusy;

#[cfg(test)]
#[tokio::test(start_paused = true)]
async fn a_start_waits_for_setup_even_when_it_takes_longer_than_a_folder_check() {
    let dir = tempfile::tempdir().unwrap();
    let creator = WorktreeCreator::new(
        dir.path().to_owned(),
        Arc::new(crate::worktrees::settings::WorktreeSettingsStore::in_memory()),
    );
    let setup = creator.hold_folder(dir.path()).await;
    let mut start = std::pin::pin!(creator.hold_for_start(dir.path()));
    assert!(
        tokio::time::timeout(Duration::from_secs(45), &mut start)
            .await
            .is_err()
    );
    drop(setup);
    assert!(start.await.is_ok());
}

#[cfg(test)]
#[tokio::test(start_paused = true)]
async fn a_stalled_environment_check_bounds_the_next_start_without_unlocking_setup() {
    let dir = tempfile::tempdir().unwrap();
    let creator = WorktreeCreator::new(
        dir.path().to_owned(),
        Arc::new(crate::worktrees::settings::WorktreeSettingsStore::in_memory()),
    );
    let inspection = creator.try_inspect_folder(dir.path()).unwrap();
    let error = tokio::time::timeout(Duration::from_secs(16), creator.hold_for_start(dir.path()))
        .await
        .expect("the retry must finish")
        .unwrap_err();
    assert!(error.contains("folder check"));
    assert!(creator.try_inspect_folder(dir.path()).is_none());
    drop(inspection);
    assert!(creator.hold_for_start(dir.path()).await.is_ok());
}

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
        let Ok(Some((checkout, identity))) = read else {
            return;
        };
        let mut record = handle.lock().await;
        let mut checkout = checkout.of_same_code(record.meta.checkout.as_ref());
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
        deadline: Option<std::time::Instant>,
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
                foreign: Some(meta.has_foreign_code()),
                ..Default::default()
            },
            // Git did not say in time which repository it was in. The checkout
            // itself does, while it is there.
            None => {
                let at = std::path::PathBuf::from(path);
                let found = inspect_checkout(deadline, move || proven(&at, made)).await;
                let Some(Some(checkout)) = found else {
                    return;
                };
                with_known_code(checkout, meta)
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
    pub(crate) async fn note_forked_checkouts(&self, deadline: Option<std::time::Instant>) {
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
            let Origin::Recorded(checkout) = self.inner.origin_before(&thread_id, deadline).await
            else {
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
        let target = {
            let record = handle.lock().await;
            record.check_move_open()?;
            Target::of(&record.meta)
        };
        let (Some(creator), Some(target)) = (self.inner.worktrees.get(), target) else {
            return Err(ManagerError::InvalidRequest(
                "rein made no worktree for this thread".into(),
            ));
        };
        let folder = creator
            .hold_for_start(&target.path)
            .await
            .map_err(ManagerError::Conflict)?;
        self.inner
            .bring_worktree_back(creator, folder, &handle, &target.path, choice, None)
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
        let target = Target::of(&handle.read().await.meta);
        match target {
            Some(target) if self.inner.worktrees.get().is_some() => is_held_back(&target).await,
            _ => false,
        }
    }

    /// Runs what a stranger's checkout was made without, for a person who
    /// asked: its checkout hook, its submodules, its Git LFS files and its
    /// `rein.json` setup. From then on the worktree is like any other, and the
    /// next turn of a thread in it starts a session that has the project's own
    /// agent configuration ([`ThreadSettings::foreign`]). A step that fails leaves
    /// it held, so the person can try again.
    ///
    /// One request runs it for a worktree at a time; another is told so.
    pub async fn set_up_worktree(&self, thread_id: &ThreadId) -> Result<(), ManagerError> {
        let handle = self.inner.handle(thread_id).await?;
        let target = {
            let record = handle.read().await;
            record.check_move_open()?;
            Target::of(&record.meta)
        };
        let nothing =
            || ManagerError::InvalidRequest("no setup is held back in this thread's folder".into());
        let (Some(creator), Some(target)) = (self.inner.worktrees.get(), target) else {
            return Err(nothing());
        };
        if !is_held_back(&target).await {
            return Err(nothing());
        }
        let Some(asked) = creator.ask_setup(&target.path) else {
            return Err(ManagerError::Refused {
                message: "The setup of this thread's worktree is already running".into(),
                hint: Some("Wait for it to finish.".into()),
            });
        };
        let (inner, creator) = (Arc::clone(&self.inner), Arc::clone(creator));
        // In a task of its own: what ran is recorded, also when nobody waits
        // for the answer any more.
        tokio::spawn(crate::server::checked_task(
            crate::server::current_permission(),
            async move {
                let _asked = asked;
                inner.run_held_setup(&creator, &handle, &target.path).await
            },
        ))
        .await
        .map_err(|error| ManagerError::Internal(format!("the setup task failed: {error}")))?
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
            .any(|(workspace, _)| folder.starts_with(git::norm(Path::new(workspace))))
    }

    /// Whether a new worktree for `request` starts at a stranger's commit:
    /// at the `HEAD` of a folder that holds one, or on a branch such a
    /// thread's worktree had.
    pub(super) async fn starts_on_foreign_code(&self, request: &NewThread) -> bool {
        let workspace = Path::new(&request.workspace_path);
        self.worktree_is_foreign(
            workspace,
            request.worktree.as_ref(),
            request.start_from_origin,
        )
        .await
    }

    /// [`Self::starts_on_foreign_code`] for the `worktree` made from
    /// `workspace`.
    pub(super) async fn worktree_is_foreign(
        &self,
        workspace: &Path,
        worktree: Option<&WorktreeRequest>,
        start_from_origin: bool,
    ) -> bool {
        if !start_from_origin && self.holds_foreign_code(workspace).await {
            return true;
        }
        let Some(branch) = worktree.and_then(WorktreeRequest::branch) else {
            return false;
        };
        let repositories: Vec<String> = self
            .inner
            .foreign_threads()
            .await
            .into_iter()
            .filter_map(|(_, checkout)| checkout)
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

/// `checkout` as a thread records it that had none: whose code is there stays
/// what the thread knew when nothing else says it (ADR-266).
fn with_known_code(
    checkout: crate::journal::ThreadCheckout,
    meta: &ThreadMeta,
) -> crate::journal::ThreadCheckout {
    let foreign = checkout.foreign.unwrap_or(meta.has_foreign_code());
    crate::journal::ThreadCheckout {
        foreign: Some(foreign),
        ..checkout
    }
}

/// Whether the setup of the thread's worktree is held back: its record says
/// that the code is a stranger's, or git's mark in that very checkout does.
/// The two change under one hold, and a daemon that is killed between them
/// leaves a way out: **Run setup**.
async fn is_held_back(target: &Target) -> bool {
    if target.foreign {
        return true;
    }
    let target = target.clone();
    tokio::task::spawn_blocking(move || {
        git::registration_of(&target.path).is_some_and(|admin| git::is_marked(&admin))
            && target.is_own()
    })
    .await
    .unwrap_or(true)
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
        self.origin_before(thread_id, None).await
    }

    async fn origin_before(
        &self,
        thread_id: &ThreadId,
        deadline: Option<std::time::Instant>,
    ) -> Origin {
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
        inspect_checkout(deadline, move || {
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
        record.meta.checkout = Some(with_known_code(checkout, &record.meta));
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
    /// that is gone or was cut short. `false` if this startup no longer
    /// carries a turn or the turn failed with the reason.
    ///
    /// Called with the startup slot claimed and nothing locked: a checkout may
    /// run the project's hooks for minutes.
    pub(super) async fn worktree_ready(
        self: &Arc<Self>,
        handle: &ThreadHandle,
        generation: u64,
    ) -> bool {
        let (creator, path, target, turn) = {
            let mut record = handle.lock().await;
            // A busy folder sends us back here. Never retry an abandoned
            // start, even when there is no checkout to wait for.
            if record.closed
                || self.closed.load(Ordering::Relaxed)
                || !record.session.is_starting(generation)
            {
                return false;
            }
            let Some(active) = &record.active else {
                record.session = SessionSlot::None;
                return false;
            };
            let Some(creator) = self.worktrees.get() else {
                return true;
            };
            let turn = &active.dispatch;
            // A revoked grant is refused where the session is built.
            if !self.grant_allows(turn.grant()) {
                return true;
            }
            (
                creator,
                std::path::PathBuf::from(&record.meta.workspace_path),
                Target::of(&record.meta),
                Arc::clone(turn),
            )
        };
        let folder = match creator.hold_for_start(&path).await {
            Ok(folder) => folder,
            Err(message) => {
                self.fail_session(
                    handle.clone(),
                    Some(generation),
                    turn,
                    message,
                    Some("Check that the folder is connected and retry.".into()),
                )
                .await;
                return false;
            }
        };
        if target.is_none() {
            drop(folder);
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
                folder,
                handle,
                &path,
                RestoreChoice::default(),
                Some((generation, &turn)),
            )
            .await
        else {
            return true;
        };
        if turn.setup_stop.get().is_some_and(SetupStop::stopped) {
            // Stop owns the interruption. A new turn may already have
            // tried to start while the old worker finished its rollback.
            let mut record = handle.lock().await;
            if record.session.is_starting(generation) {
                record.session = SessionSlot::None;
                if record
                    .active
                    .as_ref()
                    .is_some_and(|a| !Arc::ptr_eq(&a.dispatch, &turn))
                {
                    drop(record);
                    self.spawn_session(handle.clone());
                }
            }
            return false;
        }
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
    /// can say more than git's (a lost one counts as a stranger's code). Both
    /// are read under the hold on the folder, so a setup that is running ends,
    /// and is recorded, first. [`FolderBusy`] while it is: the caller has a
    /// launch permit, which is not kept for the minutes that can take.
    pub(super) async fn held_environment(
        &self,
        handle: &ThreadHandle,
    ) -> Result<Result<Option<git::HeldEnvironment>, String>, FolderBusy> {
        let folder = std::path::PathBuf::from(&handle.read().await.meta.workspace_path);
        let _hold = match self.worktrees.get() {
            Some(creator) => Some(creator.try_inspect_folder(&folder).ok_or(FolderBusy)?),
            None => None,
        };
        let (folder, foreign, own) = {
            let record = handle.lock().await;
            let own = Target::of(&record.meta).filter(|target| target.foreign);
            let folder = std::path::PathBuf::from(&record.meta.workspace_path);
            (folder, record.meta.has_foreign_code(), own.is_some())
        };
        let environment = tokio::task::spawn_blocking(move || {
            // A timed-out caller must not let setup race a late git::hold.
            let _folder_hold = _hold;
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
        .unwrap_or_else(|error| Err(format!("the look at the checkout failed: {error}")));
        Ok(environment
            .map_err(|error| format!("could not read this checkout's git config: {error}")))
    }

    /// Tells the person, once for each change, which of their own git settings
    /// a fork's checkout goes without.
    pub(super) async fn tell_left_out(&self, record: &mut ThreadRecord, left_out: &[String]) {
        {
            let mut told = self
                .left_out_told
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let before = told.entry(record.meta.thread_id.clone()).or_default();
            if before == left_out {
                return;
            }
            *before = left_out.to_vec();
        }
        if left_out.is_empty() {
            return;
        }
        let row = Event::Error {
            thread_id: Some(record.meta.thread_id.clone()),
            message: format!(
                "Git goes without these settings of yours in this worktree, which has a fork's code: {}",
                left_out.join(", ")
            ),
            hint: Some(
                "They name a program by a path that can lead into the fork's code. Use its full path, or only its name if it is in your PATH"
                    .into(),
            ),
            retryable: false,
        };
        if let Err(error) = self.emit(record, Vec::new(), vec![row]).await {
            tracing::warn!(%error, "could not tell which git settings are left out");
        }
    }

    /// Whether the start that brings a worktree back is still wanted. An explicit
    /// Restore or Run setup has none, and needs no turn.
    async fn still_asked_for(
        &self,
        handle: &ThreadHandle,
        start: Option<(u64, &Arc<TurnDispatch>)>,
    ) -> bool {
        let Some((generation, turn)) = start else {
            return true;
        };
        let record = handle.read().await;
        !record.closed
            && !self.closed.load(Ordering::Relaxed)
            && record.session.is_starting(generation)
            && record
                .active
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(&active.dispatch, turn))
            && turn.state() == DispatchState::Pending
            && self.grant_allows(turn.grant())
    }

    /// Restores the thread's worktree at `path` unless it is there, and tells
    /// whoever has to know. Threads a person started run the project's worktree
    /// setup again: what it installed went with the folder (ADR-147). As for a new
    /// thread, the checkout is the thread's before that, and one that was cut short
    /// is not run again. A stranger's code comes back without either (ADR-266).
    async fn bring_worktree_back(
        self: &Arc<Self>,
        creator: &WorktreeCreator,
        folder: FolderHold,
        handle: &ThreadHandle,
        path: &Path,
        choice: RestoreChoice,
        start: Option<(u64, &Arc<TurnDispatch>)>,
    ) -> Result<(), RestoreError> {
        // Read under the hold: a thread that shares the folder may just have
        // brought it back, and recorded that for this one.
        let (thread_id, target, person_started) = {
            let record = handle.lock().await;
            (
                record.meta.thread_id.clone(),
                Target::of(&record.meta),
                record.meta.parent_thread_id.is_none()
                    && start.is_none_or(|(_, turn)| turn.grant().is_none()),
            )
        };
        let Some(target) = target.filter(|target| target.path == path) else {
            return Ok(());
        };
        let commit = choice.commit.clone();
        let as_it_is = choice.as_it_is.is_some();
        let known = self.known(target.clone()).await;
        let (look, folder) = creator.look(known, choice, folder).await?;
        crate::server::check_effect().map_err(|e| RestoreError::early(e.message))?;
        let begun = match look {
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
        // A Stop can land while waiting for the folder or inspecting it.
        if !self.still_asked_for(handle, start).await {
            return Ok(());
        }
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
        let stop = start.map(|(_, turn)| turn.setup_stop());
        let (restored, _folder) = match creator
            .restore(folder, target.clone(), commit, stop.as_ref())
            .await
        {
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
        // Once accepted, the checkout belongs to the thread. Stop can
        // still end the automatic setup without deleting the folder.
        if let Some(hook) = self
            .worktree_hook
            .get()
            .filter(|_| person_started && !target.foreign)
        {
            let (inner, hook) = (Arc::clone(self), Arc::clone(hook));
            let target = target.recorded(&checkout);
            tokio::spawn(async move {
                if let Some(stop) = stop {
                    inner
                        .run_new_setups(hook, Some(target), Vec::new(), &thread_id, None, stop)
                        .await;
                } else {
                    inner.run_worktree_setup(hook, &target, &thread_id).await;
                }
            });
        }
        Ok(())
    }

    /// [`ThreadManager::set_up_worktree`] for the request that may run it.
    pub(super) async fn run_held_setup(
        self: &Arc<Self>,
        creator: &WorktreeCreator,
        handle: &ThreadHandle,
        path: &Path,
    ) -> Result<(), ManagerError> {
        let refused = |(message, hint): (String, String)| ManagerError::Refused {
            message,
            hint: Some(hint),
        };
        let changed =
            || ManagerError::Conflict("this thread's worktree changed meanwhile; try again".into());
        let person_started = handle.read().await.meta.parent_thread_id.is_none();
        // A folder that is gone comes back first, still without its setup.
        let choice = RestoreChoice::default();
        let folder = creator
            .hold_for_start(path)
            .await
            .map_err(ManagerError::Conflict)?;
        self.bring_worktree_back(creator, folder, handle, path, choice, None)
            .await
            .map_err(|error| refused(error.explain()))?;
        // From the look at the record to the change of it: whoever comes next
        // finds the setup done and recorded, or not done.
        let folder = creator
            .hold_for_start(path)
            .await
            .map_err(ManagerError::Conflict)?;
        let (thread_id, target) = {
            let record = handle.read().await;
            (record.meta.thread_id.clone(), Target::of(&record.meta))
        };
        let target = target
            .filter(|target| target.path == path)
            .ok_or_else(changed)?;
        if !is_held_back(&target).await {
            // An earlier request ran it since this one was made.
            return Ok(());
        }
        let (ran, _folder) = creator
            .set_up(folder, target.clone())
            .await
            .map_err(|error| {
                refused((
                    format!("The setup of this thread's worktree failed: {error}"),
                    "Choose Run setup again to retry.".to_owned(),
                ))
            })?;
        if !ran {
            return Err(changed());
        }
        // Whoever works in the worktree works on the same code. One that only
        // had the same path had other code there.
        self.update_folder(&thread_id, &target, |record| {
            let held = record.meta.has_foreign_code();
            if held {
                record.meta.trust_code();
            }
            held
        })
        .await
        .map_err(|error| {
            tracing::warn!(%thread_id, ?error, "a setup that worked could not be recorded");
            refused((
                "The setup of this thread's worktree worked, but rein could not record it, so the code counts as a fork's until then".to_owned(),
                "Check that the disk has room, then choose Run setup again.".to_owned(),
            ))
        })?;
        tracing::info!(%thread_id, path = %path.display(), "a person ran the setup of a fork's checkout");
        if person_started && let Some(hook) = self.worktree_hook.get().cloned() {
            let inner = Arc::clone(self);
            tokio::spawn(async move {
                inner.run_worktree_setup(hook, &target, &thread_id).await;
            });
        }
        Ok(())
    }

    /// The threads whose folder holds a stranger's code.
    async fn foreign_threads(&self) -> Vec<(String, Option<crate::journal::ThreadCheckout>)> {
        let handles: Vec<ThreadHandle> = self.threads.lock().await.values().cloned().collect();
        let mut foreign = Vec::new();
        for handle in handles {
            let record = handle.read().await;
            if !record.closed && record.meta.has_foreign_code() {
                foreign.push((
                    record.meta.workspace_path.clone(),
                    record.meta.checkout.clone(),
                ));
            }
        }
        foreign
    }

    /// Before the removed worktree at `path` is checked out again: a file rewind that
    /// was interrupted in the old one is never put back in the new one. The thread it
    /// was for says where its journal is.
    pub(super) async fn set_rewinds_aside(
        &self,
        path: &Path,
        thread_id: &ThreadId,
    ) -> Result<(), RestoreError> {
        let Some(store) = self.snapshots.get().cloned() else {
            return Ok(());
        };
        if let Some(reason) = self
            .restore_scan_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            return Err(RestoreError::early(reason));
        }
        let recovering = self
            .restore_reservations
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|hold| hold.recovering.strong_count() > 0)
            .filter_map(|hold| hold.journal.clone())
            .collect();
        let (at, first) = (path.to_owned(), thread_id.clone());
        let aside = tokio::task::spawn_blocking(move || {
            crate::rewind::set_aside(&store, &at, &first, &recovering)
        })
        .await
        .unwrap_or_else(|error| Err(error.to_string()))
        .map_err(|error| {
            RestoreError::early(format!(
                "the journal of an interrupted file rewind could not be set aside: {error}"
            ))
        })?;
        for (thread_id, kept) in aside {
            // Only a durable rename to .json.aside retires that journal.
            // A live rewind or a different journal still holds the folder.
            self.release_journal(&kept.with_extension(""));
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

    /// Runs the setup of every worktree a new thread got: its own, unless
    /// something else is there by now, and those of the project's `others`
    /// (ADR-278). Its first turn waits until `first_turn` is dropped (ADR-280).
    pub(super) async fn run_new_setups(
        &self,
        hook: Arc<dyn WorktreeHook>,
        own: Option<Target>,
        others: Vec<std::path::PathBuf>,
        thread_id: &ThreadId,
        first_turn: Option<SetupHold>,
        stop: SetupStop,
    ) {
        let mut worktrees = Vec::with_capacity(others.len() + 1);
        if let Some(target) = own {
            let path = target.path.clone();
            if tokio::task::spawn_blocking(move || target.is_own())
                .await
                .unwrap_or(false)
            {
                worktrees.push(path);
            } else {
                tracing::warn!(%thread_id, path = %path.display(), "no setup ran: something else is in the worktree's place");
            }
        }
        worktrees.extend(others);
        hook.worktrees_created(thread_id, worktrees, first_turn, stop)
            .await;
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
        self.update_folder(first, target, |record| {
            let shares = Target::of(&record.meta).is_some();
            if shares {
                change(record);
            }
            shares
        })
        .await
    }

    /// Records every thread that works in the worktree `target` and that
    /// `change` changed: the ones it was made for, and a subagent in it, which
    /// has no record of its own. See [`Self::update_checkouts`].
    async fn update_folder(
        &self,
        first: &ThreadId,
        target: &Target,
        change: impl Fn(&mut ThreadRecord) -> bool + Send + Sync,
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
            let works_there = match Target::of(&record.meta) {
                Some(other) => other.is_shared_with(target),
                None => Path::new(&record.meta.workspace_path).starts_with(&target.path),
            };
            if record.closed || !works_there {
                continue;
            }
            let before = (
                record.linked_worktree,
                record.branch.clone(),
                record.meta.worktree_identity.clone(),
                record.meta.checkout.clone(),
                record.meta.on_pull_request,
            );
            if !change(&mut record) {
                continue;
            }
            if let Err(error) = self.emit(&mut record, Vec::new(), Vec::new()).await {
                (
                    record.linked_worktree,
                    record.branch,
                    record.meta.worktree_identity,
                    record.meta.checkout,
                    record.meta.on_pull_request,
                ) = before;
                tracing::warn!(%thread_id, %error, "could not record a thread's checkout");
                return Err(RestoreError::not_recorded(&error.to_string()));
            }
        }
        Ok(())
    }
}
