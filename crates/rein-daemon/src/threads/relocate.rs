//! Moves a thread into a new worktree of its own repository.
//!
//! The thread keeps its id, history, model and permissions; only the folder
//! its next session runs in changes. A harness stores its sessions per folder,
//! so the old session is ended and the next turn opens with the bounded
//! history handoff, as after a harness switch.
//!
//! The checkout is made before the thread is locked, because a project's
//! checkout hook can run for minutes. The move then commits only when the
//! thread is still exactly as it was found. Otherwise the new checkout is
//! rolled back and the thread stays where it is. The old checkout is only
//! read, never changed.

use std::path::PathBuf;

use serde::Deserialize;

use super::*;
use crate::worktrees::create::restore::Target;
use crate::worktrees::create::{CreateError, WorktreeBase};
use crate::worktrees::git;

/// The limit on one git step of a snapshot.
const SNAPSHOT_LIMIT: Duration = Duration::from_secs(90);

/// What a move does with changes that are not committed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum UncommittedChanges {
    /// Do not move while there are any.
    #[default]
    Refuse,
    /// Move without them.
    Leave,
    /// Put a copy of them in the new worktree.
    Copy,
}

/// The worktree a thread should move to.
#[derive(Clone, Debug)]
pub(crate) struct Relocation {
    /// The branch to check out there; `None` for a generated name.
    pub(crate) branch: Option<String>,
    /// Fetch first and start from the remote's default branch.
    pub(crate) start_from_origin: bool,
    pub(crate) changes: UncommittedChanges,
}

/// A finished move.
#[derive(Clone, Debug)]
pub(crate) struct Relocated {
    /// The folder the thread left.
    pub(crate) from: String,
    /// The folder it runs in now.
    pub(crate) path: String,
    pub(crate) branch: String,
    /// The old folder has changes that are not committed.
    pub(crate) dirty: bool,
}

/// The uncommitted state of a checkout, as trees in the repository's own
/// object database. No ref names them, so git collects them later.
struct Snapshot {
    head: String,
    staged: String,
    working: String,
}

fn refused(message: impl Into<String>, hint: &str) -> ManagerError {
    ManagerError::Refused {
        message: message.into(),
        hint: Some(hint.to_owned()),
    }
}

impl Snapshot {
    /// Reads the checkout whose top level is `top`. Everything is staged in a
    /// private copy of the index, so the checkout's own is untouched.
    fn take(top: &Path) -> Result<Self, String> {
        let head = git::run_with_timeout(top, ["rev-parse", "--verify", "HEAD"], SNAPSHOT_LIMIT)?;
        let index = git::run_path_with_timeout(
            top,
            ["rev-parse", "--path-format=absolute", "--git-path", "index"],
            SNAPSHOT_LIMIT,
        )?;
        let scratch = tempfile::tempdir().map_err(|error| error.to_string())?;
        let copy = scratch.path().join("index");
        if index.try_exists().map_err(|error| error.to_string())? {
            std::fs::copy(&index, &copy).map_err(|error| error.to_string())?;
        }
        let run = |args: &[&str]| {
            let args = [SAFE, args].concat();
            git::run_bytes_with_index(top, &copy, &args, SNAPSHOT_LIMIT)
                .map(|out| String::from_utf8_lossy(&out).trim().to_owned())
        };
        // This fails while a merge has unresolved conflicts.
        let staged = run(&["write-tree"])?;
        run(&["add", "-A"])?;
        let working = run(&["write-tree"])?;
        Ok(Self {
            head,
            staged,
            working,
        })
    }

    /// Writes the snapshot into the new worktree at `top`.
    fn restore(&self, top: &Path) -> Result<(), String> {
        let run = |args: &[&str]| {
            git::run_with_timeout(top, [SAFE, args].concat(), SNAPSHOT_LIMIT).map(|_| ())
        };
        let head = git::run_with_timeout(top, ["rev-parse", "--verify", "HEAD"], SNAPSHOT_LIMIT)?;
        if head != self.head {
            return Err("that branch is at another commit than this checkout".to_owned());
        }
        run(&["read-tree", "--reset", "-u", &self.working])?;
        run(&["read-tree", &self.staged])
    }

    /// Takes the copy out of the worktree at `top` again, which is then as git
    /// made it. Everything in the copy is still in the checkout it is of.
    fn take_back(&self, top: &Path) -> Result<(), String> {
        let run = |args: &[&str]| {
            git::run_with_timeout(top, [SAFE, args].concat(), SNAPSHOT_LIMIT).map(|_| ())
        };
        // By the index git knows which of the files are the copy's.
        run(&["read-tree", &self.working])?;
        run(&["read-tree", "--reset", "-u", &self.head])
    }
}

/// [`WorktreeRollback`] for a worktree that changes may have been copied into.
/// rein deletes no checkout that holds changes (ADR-264), so the copy goes
/// first.
struct CopyRollback {
    created: WorktreeRollback,
    copied: Option<Snapshot>,
}

impl CopyRollback {
    /// The thread now owns the worktree, with the changes in it.
    fn keep(mut self) {
        self.copied = None;
        if let Some(created) = self.created.0.take() {
            created.keep();
        }
    }
}

impl Drop for CopyRollback {
    fn drop(&mut self) {
        let Some(copied) = self.copied.take() else {
            return;
        };
        let created = WorktreeRollback(self.created.0.take());
        let take_back = move || {
            // Nothing is changed in another checkout that took its place.
            if let Some(made) = &created.0
                && made.accept().is_ok()
                && let Err(error) = copied.take_back(&made.path)
            {
                tracing::warn!(%error, path = %made.path.display(), "could not take copied changes out of a worktree again");
            }
            drop(created);
        };
        // It shells out to git, as the rollback does.
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn_blocking(take_back);
            }
            Err(_) => take_back(),
        }
    }
}

/// Keeps the snapshot's git steps from running hooks or a file watcher.
const SAFE: &[&str] = &[
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "submodule.recurse=false",
];

/// Reads the checkout a thread is about to leave: whether it is dirty, and
/// the snapshot to carry over when one was asked for.
fn inspect(
    workspace: &Path,
    changes: UncommittedChanges,
) -> Result<(bool, Option<Snapshot>), ManagerError> {
    let top = git::toplevel(workspace).ok_or_else(|| {
        refused(
            format!("{} is not in a git checkout", workspace.display()),
            "Only a thread in a git repository can move to a worktree.",
        )
    })?;
    let dirty = git::is_dirty(&top).ok_or_else(|| {
        refused(
            format!("git could not read the state of {}", top.display()),
            "Check `git status` there, then try again.",
        )
    })?;
    if !dirty {
        return Ok((false, None));
    }
    match changes {
        UncommittedChanges::Refuse => Err(refused(
            format!("{} has uncommitted changes", top.display()),
            "Commit them, or choose to copy or leave them.",
        )),
        UncommittedChanges::Leave => Ok((true, None)),
        UncommittedChanges::Copy => Snapshot::take(&top)
            .map(|snapshot| (true, Some(snapshot)))
            .map_err(|error| {
                refused(
                    format!("the uncommitted changes could not be copied: {error}"),
                    "Commit them or resolve the conflict, then try again.",
                )
            }),
    }
}

impl ThreadManager {
    /// Do not restart a thread stopped during worktree creation, including
    /// while waiting for the session lock. The caller supplies the move notice.
    pub(crate) async fn send_relocation_notice(
        &self,
        thread_id: &ThreadId,
        text: String,
    ) -> Result<AcceptedMessage, ManagerError> {
        self.send_message_with_work(
            thread_id,
            text,
            Vec::new(),
            SendWork {
                mode: SendMode::Queue,
                automatic: true,
                yields_to_stop: true,
                ..SendWork::default()
            },
        )
        .await
    }

    /// Whether `thread_id` could move to a new worktree now, and the folder
    /// it runs in. `own_turn` is the running turn that asks for its own
    /// thread: the move waits for that turn, so it alone does not refuse.
    pub(crate) async fn check_relocation(
        &self,
        thread_id: &ThreadId,
        own_turn: Option<&TurnId>,
    ) -> Result<String, ManagerError> {
        let handle = self.inner.handle(thread_id).await?;
        let record = handle.lock().await;
        self.relocatable(&record, own_turn)?;
        Ok(record.meta.workspace_path.clone())
    }

    /// [`Self::check_relocation`], with the folder's git state: everything
    /// that would refuse the move now.
    pub(crate) async fn check_relocation_checkout(
        &self,
        thread_id: &ThreadId,
        own_turn: Option<&TurnId>,
        relocation: &Relocation,
    ) -> Result<(), ManagerError> {
        let workspace = self.check_relocation(thread_id, own_turn).await?;
        // The turn that asked can still edit files, so a copy is taken when
        // the thread really moves.
        let changes = match relocation.changes {
            UncommittedChanges::Copy => UncommittedChanges::Leave,
            other => other,
        };
        tokio::task::spawn_blocking(move || inspect(Path::new(&workspace), changes))
            .await
            .map_err(|error| ManagerError::Internal(error.to_string()))??;
        Ok(())
    }

    fn relocatable(
        &self,
        record: &ThreadRecord,
        own_turn: Option<&TurnId>,
    ) -> Result<(), ManagerError> {
        let meta = &record.meta;
        if record.closed {
            return Err(ManagerError::NotFound(format!(
                "thread {} is closed",
                meta.thread_id
            )));
        }
        record.check_move_open()?;
        if meta
            .moves
            .outgoing
            .as_ref()
            .is_some_and(|attempt| attempt.phase == rein_protocol::MovePhase::Pending)
        {
            return Err(refused(
                "this thread is waiting to move to another computer",
                "Cancel that move first.",
            ));
        }
        if meta.chat {
            return Err(refused(
                "this thread is a chat, so it has no repository",
                "Start a thread in a project instead.",
            ));
        }
        if meta.parent_thread_id.is_some()
            || meta.subagent_id.is_some()
            || meta.side_chat_of.is_some()
        {
            return Err(refused(
                "this thread belongs to another one",
                "Move the thread it belongs to.",
            ));
        }
        if record.linked_worktree {
            return Err(refused(
                "this thread already runs in a worktree",
                "Switch branches there instead.",
            ));
        }
        if meta.harness == HarnessKind::Acp
            && let Some(agent_id) = meta.agent_id.as_deref()
            && self
                .inner
                .harnesses
                .get(HarnessKind::Acp)
                .is_some_and(|harness| harness.instance_fixes_workspace(agent_id))
        {
            return Err(refused(
                "this thread's agent always runs in its own configured folder",
                "Give the agent the thread's workspace in Settings → Harnesses.",
            ));
        }
        if let Some(conflict) = self.inner.restore_conflict(Path::new(&meta.workspace_path)) {
            return Err(ManagerError::Conflict(format!(
                "{} is being rewound",
                conflict.display()
            )));
        }
        match (&record.active, own_turn) {
            (Some(active), Some(turn)) if &active.turn_id == turn => {}
            (Some(_), _) => {
                return Err(refused(
                    "this thread is still working",
                    "Wait for the turn to finish.",
                ));
            }
            (None, Some(_)) => {
                return Err(ManagerError::Conflict(
                    "the turn that asked for the move is over".into(),
                ));
            }
            (None, None) => {
                if !meta.claimed.is_empty() || matches!(record.session, SessionSlot::Starting(_)) {
                    return Err(refused("this thread is starting", "Wait a moment."));
                }
            }
        }
        if !meta.queued.is_empty() || !meta.goal_controls.is_empty() {
            return Err(refused(
                "a message is waiting for this thread's next turn",
                "Let it run or remove it first.",
            ));
        }
        if meta.goal.as_ref().is_some_and(|goal| goal.is_active()) {
            return Err(refused(
                "this thread is working on a goal",
                "Pause the goal first.",
            ));
        }
        if meta.parked.is_some() || record.scheduled_limit.is_some() || record.resume_at.is_some() {
            return Err(refused(
                "this thread is paused on a usage limit",
                "Wait for it to resume.",
            ));
        }
        if !record.pending_approvals.is_empty() || !record.pending_secrets.is_empty() {
            return Err(refused(
                "this thread is waiting for an answer from the person",
                "Wait until it is answered.",
            ));
        }
        // Ending the session would kill this work, or leave it writing to
        // the old folder.
        if !record.native_live.is_empty()
            || record
                .live_generation()
                .is_some_and(|generation| record.waits.holds_session_for_work(generation))
        {
            return Err(refused(
                "this thread has background work running",
                "Wait for it or stop it first.",
            ));
        }
        Ok(())
    }

    /// Waits until `turn` is over. `Ok(false)` when the thread should then be
    /// left alone: another turn has started, or the person pressed Stop.
    pub(crate) async fn await_relocation_turn(
        &self,
        thread_id: &ThreadId,
        turn: &TurnId,
    ) -> Result<bool, ManagerError> {
        let handle = self.inner.handle(thread_id).await?;
        // Subscribed before the first look, so an end in between is seen.
        let mut events = self.subscribe_shared();
        loop {
            {
                let record = handle.lock().await;
                if record.closed || record.meta.restart.stopped_at.is_some() {
                    return Ok(false);
                }
                match &record.active {
                    Some(active) if &active.turn_id == turn => {}
                    Some(_) => return Ok(false),
                    None => return Ok(record.last_turn_id.as_ref() == Some(turn)),
                }
            }
            loop {
                match events.recv().await {
                    Ok(event) if &event.thread_id == thread_id => break,
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(_)) => break,
                    Err(broadcast::error::RecvError::Closed) => return Ok(false),
                }
            }
        }
    }

    /// Moves an idle thread into a new worktree. The next turn starts there.
    ///
    /// Run it on its own task: a dropped future rolls the checkout back.
    pub(crate) async fn relocate_thread(
        &self,
        thread_id: &ThreadId,
        relocation: &Relocation,
    ) -> Result<Relocated, ManagerError> {
        if relocation.start_from_origin && relocation.changes == UncommittedChanges::Copy {
            return Err(ManagerError::InvalidRequest(
                "uncommitted changes can only be copied to a branch from the current commit".into(),
            ));
        }
        let handle = self.inner.handle(thread_id).await?;
        let (from, last_turn, switch_generation) = {
            let record = handle.lock().await;
            self.relocatable(&record, None)?;
            (
                record.meta.workspace_path.clone(),
                record.last_turn_id.clone(),
                record.meta.switch_generation,
            )
        };
        let creator = self.inner.worktrees.get().ok_or_else(|| {
            ManagerError::Internal("this daemon build has no worktree support".into())
        })?;
        // Held until the thread owns the checkout or its rollback started, so
        // a shutdown waits for that outcome.
        let admission = creator.admit().map_err(ManagerError::Conflict)?;
        let (dirty, snapshot) = tokio::task::spawn_blocking({
            let from = from.clone();
            let changes = relocation.changes;
            move || inspect(Path::new(&from), changes)
        })
        .await
        .map_err(|error| ManagerError::Internal(error.to_string()))??;

        let worktree = match &relocation.branch {
            Some(branch) => WorktreeRequest::Named(branch.clone()),
            None => WorktreeRequest::Generated(true),
        };
        let base = if relocation.start_from_origin {
            WorktreeBase::Origin
        } else {
            WorktreeBase::Head
        };
        let title = handle.lock().await.meta.title.clone();
        // A worktree made from a fork's code holds it too (ADR-266).
        let foreign = self
            .worktree_is_foreign(
                Path::new(&from),
                Some(&worktree),
                relocation.start_from_origin,
            )
            .await;
        let created = creator
            .create_for_thread_from(&from, &worktree, &title, base, foreign)
            .await
            .map_err(|error| match error {
                CreateError::OriginUnavailable(message) => ManagerError::OriginUnavailable(message),
                CreateError::HeadMoved(message) => ManagerError::Conflict(message),
                CreateError::Failed(message) => ManagerError::InvalidRequest(message),
            })?;
        let branch = created.branch.clone();
        let folder: PathBuf = created.path.clone();
        let made = created.clone();
        let mut guard = CopyRollback {
            created: WorktreeRollback(Some(created)),
            copied: None,
        };
        let path = folder
            .to_str()
            .ok_or_else(|| {
                ManagerError::Internal("the new worktree path is not valid UTF-8".into())
            })?
            .to_owned();
        // What brings the worktree back should its folder be removed, and what
        // tells it from another one (ADR-264).
        let accepted = tokio::task::spawn_blocking(move || {
            let accept = || made.accept().map_err(ManagerError::InvalidRequest);
            // Nothing is written into another checkout that took its place.
            let accepted = accept();
            match snapshot {
                Some(snapshot) if accepted.is_ok() => {
                    let copied = snapshot.restore(&made.path).map_err(|error| {
                        refused(
                            format!("the uncommitted changes could not be copied: {error}"),
                            "Use a new branch name, or commit the changes first.",
                        )
                    });
                    (copied.and_then(|()| accept()), Some(snapshot))
                }
                _ => (accepted, None),
            }
        })
        .await
        .map_err(|error| ManagerError::Internal(error.to_string()))?;
        guard.copied = accepted.1;
        let (checkout, identity) = accepted.0?;

        // The gates a harness switch takes, in its order: no settings change
        // interleaves, and no send picks a session until the old one ended.
        let settings_lock = handle.lock().await.settings_lock.clone();
        let _settings = settings_lock.lock().await;
        let switch_lock = handle.lock().await.switch_lock.clone();
        let _switch = switch_lock.lock().await;
        let (ended, target) = {
            let mut record = handle.lock().await;
            self.relocatable(&record, None)?;
            if record.meta.workspace_path != from
                || record.last_turn_id != last_turn
                || record.meta.switch_generation != switch_generation
            {
                return Err(ManagerError::Conflict(
                    "this thread changed while its worktree was made, so it was not moved".into(),
                ));
            }
            let previous = record.clone_for_switch();
            let previous_branch = record.branch.replace(branch.clone());
            record.linked_worktree = true;
            record.meta.workspace_path = path.clone();
            record.meta.worktree = Some(worktree);
            record.meta.worktree_identity = Some(identity);
            record.meta.checkout = Some(checkout);
            record.meta.on_pull_request = foreign;
            // The old session belongs to the old folder, so it is not
            // resumed: the next one gets the history instead.
            record.meta.resume_id = None;
            record.meta.agent_fingerprint = None;
            record.meta.handoff_pending = true;
            record.meta.context = None;
            record.meta.instructions.conversation_replaced();
            if let Some(imported) = record.meta.imported.as_mut() {
                imported.native_resume = false;
            }
            let mut wire = Vec::new();
            if matches!(
                record.meta.pending_rewind,
                Some(rein_protocol::PendingRewind::Native { .. })
            ) {
                record.meta.pending_rewind = Some(rein_protocol::PendingRewind::Handoff);
                wire.push(Event::RewindFellBack {
                    thread_id: thread_id.clone(),
                    at: self.now(),
                });
            }
            // A late write from the session that goes must not restore its id.
            record.meta.switch_generation = record.meta.switch_generation.saturating_add(1);
            if let Err(error) = self.inner.emit(&mut record, Vec::new(), wire).await {
                previous.restore(&mut record);
                record.branch = previous_branch;
                record.linked_worktree = false;
                return Err(error);
            }
            // The thread owns the checkout from here.
            guard.keep();
            let live = record
                .live_generation()
                .and_then(|generation| record.detach_session(generation));
            let dying = std::mem::take(&mut record.dying_sessions)
                .into_values()
                .map(|dying| dying.session);
            let ended = live
                .into_iter()
                .chain(dying)
                .collect::<Vec<SharedSession>>();
            (ended, Target::of(&record.meta))
        };
        drop(admission);
        for session in ended {
            if let Err(error) = session.lock().await.shutdown().await {
                tracing::warn!(%thread_id, %error, "a session left by a move to a worktree did not shut down cleanly");
            }
        }
        // The project's own setup for a new worktree, as for a new thread.
        // A stranger's code runs none.
        if !foreign
            && let Some(target) = target
            && let Some(hook) = self.inner.worktree_hook.get().cloned()
        {
            let (inner, thread_id) = (Arc::clone(&self.inner), thread_id.clone());
            tokio::spawn(async move {
                inner.run_worktree_setup(hook, &target, &thread_id).await;
            });
        }
        Ok(Relocated {
            from,
            path,
            branch,
            dirty,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.email", "wt@rein.invalid"],
            &["config", "user.name", "rein test"],
        ] {
            git::run(dir.path(), args).unwrap();
        }
        std::fs::write(dir.path().join("kept"), "base\n").unwrap();
        std::fs::write(dir.path().join("gone"), "base\n").unwrap();
        std::fs::write(dir.path().join(".gitignore"), "private\n").unwrap();
        git::run(dir.path(), ["add", "."]).unwrap();
        git::run(dir.path(), ["commit", "-q", "-m", "init"]).unwrap();
        dir
    }

    #[test]
    fn a_snapshot_copies_staged_unstaged_new_and_deleted_files_and_changes_nothing() {
        let repo = repo();
        let top = repo.path();
        std::fs::write(top.join("kept"), "staged\n").unwrap();
        git::run(top, ["add", "kept"]).unwrap();
        std::fs::write(top.join("kept"), "working\n").unwrap();
        std::fs::remove_file(top.join("gone")).unwrap();
        std::fs::write(top.join("new"), [0, 255, 16]).unwrap();
        std::fs::write(top.join("private"), "ignored").unwrap();
        let before = git::status(top, SNAPSHOT_LIMIT).unwrap();

        let (dirty, snapshot) = inspect(top, UncommittedChanges::Copy).unwrap();
        assert!(dirty);
        assert_eq!(git::status(top, SNAPSHOT_LIMIT).unwrap(), before);

        let other = tempfile::tempdir().unwrap();
        let dest = other.path().join("copy");
        let shown = dest.to_str().unwrap();
        git::run(top, ["worktree", "add", "-q", "-b", "copy", shown]).unwrap();
        snapshot.unwrap().restore(&dest).unwrap();
        assert_eq!(git::status(&dest, SNAPSHOT_LIMIT).unwrap(), before);
        assert_eq!(git::run(&dest, ["show", ":kept"]).unwrap(), "staged");
        assert_eq!(
            std::fs::read_to_string(dest.join("kept")).unwrap(),
            "working\n"
        );
        assert_eq!(std::fs::read(dest.join("new")).unwrap(), [0, 255, 16]);
        assert!(!dest.join("gone").exists());
        assert!(!dest.join("private").exists());

        // Taken out again, the worktree is as git made it.
        let (_, snapshot) = inspect(top, UncommittedChanges::Copy).unwrap();
        snapshot.unwrap().take_back(&dest).unwrap();
        assert!(git::status(&dest, SNAPSHOT_LIMIT).unwrap().is_empty());
        assert!(dest.join("gone").exists() && !dest.join("new").exists());
    }

    #[test]
    fn a_snapshot_is_not_written_over_another_commit() {
        let repo = repo();
        let top = repo.path();
        std::fs::write(top.join("kept"), "working\n").unwrap();
        let snapshot = Snapshot::take(top).unwrap();
        git::run(top, ["commit", "-q", "-am", "next"]).unwrap();
        assert!(
            snapshot
                .restore(top)
                .unwrap_err()
                .contains("another commit")
        );
    }

    #[test]
    fn uncommitted_changes_refuse_the_move_unless_the_caller_chose() {
        let repo = repo();
        let top = repo.path();
        assert!(!inspect(top, UncommittedChanges::Refuse).unwrap().0);
        std::fs::write(top.join("new"), "x").unwrap();
        assert!(matches!(
            inspect(top, UncommittedChanges::Refuse),
            Err(ManagerError::Refused { .. })
        ));
        let (dirty, snapshot) = inspect(top, UncommittedChanges::Leave).unwrap();
        assert!(dirty && snapshot.is_none());
        let plain = tempfile::tempdir().unwrap();
        assert!(inspect(plain.path(), UncommittedChanges::Leave).is_err());
    }
}
