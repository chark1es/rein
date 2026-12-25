//! Checking a thread's removed worktree out again (ADR-264).
//!
//! Clearing a worktree in Settings removes its folder and keeps its branch, so
//! the thread that worked there can go on once the checkout is back. It comes
//! back at the path the thread recorded, on the branch it recorded, and
//! through the same claim, recovery record and rollback as a new worktree.
//!
//! Nothing is taken from anyone: a path that exists is never written to, a
//! branch checked out elsewhere stays there, and a registration that still
//! holds work git would delete is left alone. Each of those is a refusal that
//! says what is in the way.

use rein_protocol::{MissingWorktree, WorktreeRestore};

use super::super::{
    branch_in_progress, branch_tip, drop_registration, verify_missing_registration,
    verify_no_operation, verify_nothing_staged,
};
use super::*;
use crate::journal::{ThreadCheckout, ThreadMeta, WorktreeIdentity};

/// The worktree a thread recorded: what to check out, and where.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    /// The thread's workspace.
    pub(crate) path: PathBuf,
    common_dir: PathBuf,
    branch: Option<String>,
    head: Option<String>,
    /// Where `path` led, and git's record of the checkout, as last recorded.
    location: Option<PathBuf>,
    admin: Option<PathBuf>,
    /// The code is a stranger's: it comes back without running anything of it
    /// (ADR-266).
    pub(crate) foreign: bool,
}

impl Target {
    /// The worktree rein made for this thread; `None` when it made none.
    ///
    /// A subagent's checkout is the supervisor's to bring back (ADR-250).
    pub(crate) fn of(meta: &ThreadMeta) -> Option<Self> {
        if meta.chat || meta.subagent_id.is_some() {
            return None;
        }
        let path = PathBuf::from(&meta.workspace_path);
        let admin = meta
            .worktree_identity
            .as_ref()
            .map(|identity| PathBuf::from(&identity.git_dir));
        if let Some(checkout) = &meta.checkout {
            return Some(Self {
                path,
                common_dir: PathBuf::from(&checkout.common_dir),
                branch: checkout.branch.clone(),
                head: checkout.head.clone(),
                location: checkout.location.as_ref().map(PathBuf::from),
                admin,
                foreign: meta.has_foreign_code(),
            });
        }
        // A row from before the record: the repository is known, and the
        // branch when the person named it.
        let request = meta
            .worktree
            .as_ref()
            .filter(|request| request.is_requested())?;
        Some(Self {
            path,
            common_dir: PathBuf::from(&meta.worktree_identity.as_ref()?.common_dir),
            branch: request
                .branch()
                .map(str::trim)
                .filter(|branch| !branch.is_empty())
                .map(str::to_owned),
            head: None,
            location: None,
            admin,
            foreign: meta.has_foreign_code(),
        })
    }

    /// Whether the thread's checkout is not at its path. Another folder there,
    /// an empty one or another repository's, is not it; another branch is.
    /// Nor is a link to another checkout, at the path or above it.
    pub(crate) fn is_missing(&self) -> bool {
        match git::checkout_at(&self.path, &self.common_dir) {
            None => true,
            Some(git::CheckoutAt::Exactly) => false,
            Some(git::CheckoutAt::ThroughLink { location, admin }) => {
                !self.is_led_to(&location, &admin)
            }
        }
    }

    /// Whether the checkout a link above `path` leads to is the thread's: the
    /// worktrees folder may be a link, and may move behind one.
    ///
    /// The record's name alone does not tell once a location is known: git
    /// gives a removed checkout's name to the next folder called the same.
    fn is_led_to(&self, location: &Path, admin: &Path) -> bool {
        if self.location.as_deref() == Some(location) {
            return true;
        }
        if self.location.is_none() && self.admin.as_deref() == Some(admin) {
            return true;
        }
        self.branch.as_ref().is_some_and(|branch| {
            git::read_head(&admin.join("HEAD")) == git::Head::Branch(branch.clone())
        })
    }
}

/// Which worktree is at `path` now, for whoever writes a thread's files back
/// only while it is the one the thread recorded. `None` when it is not
/// `target`, the thread's own: git gives a removed worktree's record name to
/// another one, so a link there could lead to the same identity.
pub(crate) fn identity_now(target: Option<&Target>, path: &Path) -> Option<WorktreeIdentity> {
    if target.is_some_and(Target::is_missing) {
        return None;
    }
    git::linked_identity(path)
}

/// What is checked out at `path` now, for the thread's record. Blocking.
///
/// `None` when git cannot say, or when `path` is not the worktree `identity`
/// names (another checkout took its place).
pub(crate) fn checked_out(
    path: &Path,
    identity: Option<&WorktreeIdentity>,
) -> Option<ThreadCheckout> {
    let now = git::linked_identity(path)?;
    if identity.is_some_and(|identity| *identity != now) {
        return None;
    }
    let branch = git::current_branch(path, step_limit()).ok()?;
    let mut read = git::command_in(path);
    read.args(["rev-parse", "--verify", "--quiet", "HEAD"]);
    let (status, stdout, _) =
        git::run_raw_command_with_input(&mut read, None, step_limit()).ok()?;
    let head = match status.code() {
        Some(0) => Some(String::from_utf8_lossy(&stdout).trim().to_owned()),
        // `--quiet` answers a branch without a commit with this status alone.
        Some(1) => None,
        // The commit the thread's record already has is worth more.
        _ => return None,
    };
    Some(ThreadCheckout {
        branch,
        head,
        common_dir: now.common_dir,
        location: Some(location_of(path)),
        foreign: None,
    })
}

/// Where the checkout at `path` is, for [`ThreadCheckout::location`].
pub(crate) fn location_of(path: &Path) -> String {
    git::norm_listed(path).display().to_string()
}

/// A worktree that is back.
#[derive(Clone, Debug)]
pub(crate) struct Restored {
    pub(crate) path: PathBuf,
    pub(crate) checkout: ThreadCheckout,
    pub(crate) identity: Option<WorktreeIdentity>,
}

/// Why a worktree did not come back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RestoreError {
    /// It cannot, as things are. Nothing was changed.
    Refused(MissingWorktree),
    /// Checking it out failed. Nothing was kept.
    Failed {
        /// Why.
        error: String,
        /// The branch to try again, once the registration that named it was
        /// dropped: the thread's own record may be older.
        branch: Option<String>,
    },
}

impl RestoreError {
    /// A failure before anything changed.
    fn early(error: String) -> Self {
        Self::Failed {
            error,
            branch: None,
        }
    }

    /// What happened, and what the person can do about it.
    pub(crate) fn explain(&self) -> (String, String) {
        const MOVE: &str = "move the thread to its project to go on there";
        let missing = match self {
            Self::Refused(missing) => missing,
            Self::Failed { error, .. } => {
                return (
                    format!(
                        "This thread's worktree was removed and could not be checked out again: {error}"
                    ),
                    "Send the message again to retry.".to_owned(),
                );
            }
        };
        let branch = missing.branch.as_deref().unwrap_or("?");
        match &missing.restore {
            WorktreeRestore::Ready => (
                format!("This thread's worktree at {} was removed", missing.path),
                "Send the message again to check it out.".to_owned(),
            ),
            WorktreeRestore::BranchGone { commit } => (
                format!(
                    "This thread's worktree was removed, and its branch `{branch}` no longer exists"
                ),
                match commit {
                    Some(commit) => format!(
                        "Its last commit {} is still in the repository: choose Recreate branch above the message box, or {MOVE}.",
                        short(commit)
                    ),
                    None => format!(
                        "rein knows no commit to make it from. Create a branch with that name and send the message again, or {MOVE}."
                    ),
                },
            ),
            WorktreeRestore::BranchInUse { path } => (
                format!(
                    "This thread's worktree was removed, and its branch `{branch}` is now checked out at {path}"
                ),
                format!(
                    "Switch that checkout to another branch and send the message again, or {MOVE}."
                ),
            ),
            WorktreeRestore::Blocked { reason } => (
                format!(
                    "This thread's worktree was removed and cannot be checked out again: {reason}"
                ),
                format!("Send the message again once that is solved, or {MOVE}."),
            ),
        }
    }
}

/// A commit as a person reads it.
fn short(commit: &str) -> &str {
    commit.get(..8).unwrap_or(commit)
}

/// One lock per folder being checked out again, so threads that share it
/// restore it once and none starts in half a checkout.
#[derive(Default)]
pub(super) struct Folders(
    std::sync::Mutex<std::collections::BTreeMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>,
);

impl Folders {
    async fn hold(&self, path: &Path) -> tokio::sync::OwnedMutexGuard<()> {
        let folder = {
            let mut folders = lock(&self.0);
            folders.retain(|_, folder| Arc::strong_count(folder) > 1);
            Arc::clone(folders.entry(path.to_path_buf()).or_default())
        };
        folder.lock_owned().await
    }

    /// Whether somebody is checking `path` out again right now.
    fn held(&self, path: &Path) -> bool {
        lock(&self.0)
            .get(path)
            .is_some_and(|folder| folder.try_lock().is_err())
    }
}

impl WorktreeCreator {
    /// Waits until nobody is checking `path` out again.
    pub(crate) async fn wait_for_restore(&self, path: &Path) {
        drop(self.restoring.hold(path).await);
    }

    /// Keeps `path` from being checked out again, and the threads that would
    /// ask for it waiting, while the guard is held (ADR-267).
    pub(crate) async fn hold_folder(&self, path: &Path) -> tokio::sync::OwnedMutexGuard<()> {
        self.restoring.hold(path).await
    }

    /// How `target` can come back; `None` while its checkout is there.
    pub(crate) async fn missing(&self, target: Target) -> Option<MissingWorktree> {
        let path = target.path.clone();
        let data_dir = self.data_dir.clone();
        let missing = tokio::task::spawn_blocking(move || {
            target
                .is_missing()
                .then(|| plan(&target, &data_dir).describe(&target))
        })
        .await
        .ok()??;
        // A restore under way has made the folder but not yet registered it.
        if path.exists() && self.restoring.held(&path) {
            return None;
        }
        Some(missing)
    }

    /// Checks `target` out again; `Ok(None)` when its checkout is there.
    ///
    /// With `commit`, a branch that was deleted is made again at it, if that
    /// is still the commit [`Self::missing`] offers.
    pub(crate) async fn restore(
        &self,
        target: Target,
        commit: Option<String>,
    ) -> Result<Option<Restored>, RestoreError> {
        let folder = self.restoring.hold(&target.path).await;
        if !target.is_missing() {
            return Ok(None);
        }
        let admission = self.admit().map_err(RestoreError::early)?;
        let running = self.pending.running();
        let cancel = running.cancel.clone();
        let data_dir = self.data_dir.clone();
        let project_config = self.project_config.clone();
        let restored = tokio::task::spawn_blocking(move || {
            // Held to the end even when nobody waits for the answer any more:
            // a shutdown and the next restore wait for the rollback.
            let _held = (folder, admission);
            let created = restore_blocking(
                &target,
                commit.as_deref(),
                &data_dir,
                |project| {
                    project_config
                        .map(|store| ProjectWorktreeOptions::resolve(&store, project).submodules)
                        .unwrap_or_default()
                },
                &cancel,
            )?;
            if cancel.is_cancelled() {
                created.rollback();
                return Err(RestoreError::Failed {
                    error: "the checkout was cancelled".to_owned(),
                    branch: Some(created.branch),
                });
            }
            // The thread has owned this path all along.
            created.keep();
            let identity = git::linked_identity(&created.path);
            let checkout = checked_out(&created.path, None).unwrap_or(ThreadCheckout {
                common_dir: target.common_dir.display().to_string(),
                branch: Some(created.branch),
                head: None,
                location: Some(location_of(&created.path)),
                foreign: None,
            });
            Ok(Restored {
                checkout: ThreadCheckout {
                    foreign: Some(target.foreign),
                    ..checkout
                },
                identity,
                path: created.path,
            })
        })
        .await
        .map_err(|error| RestoreError::early(format!("the checkout task failed: {error}")))??;
        drop(running);
        Ok(Some(restored))
    }
}

/// What git says about a removed worktree.
struct Plan {
    /// The branch it was on.
    branch: Option<String>,
    /// Where git still has it registered, as its registrations name it.
    registered: Option<PathBuf>,
    restore: WorktreeRestore,
}

impl Plan {
    fn describe(self, target: &Target) -> MissingWorktree {
        MissingWorktree {
            path: target.path.display().to_string(),
            branch: self.branch,
            restore: self.restore,
        }
    }
}

/// Reads whether `target` can be checked out again, changing nothing.
/// Blocking.
fn plan(target: &Target, data_dir: &Path) -> Plan {
    let mut plan = Plan {
        branch: target.branch.clone(),
        registered: None,
        restore: WorktreeRestore::Ready,
    };
    plan.restore = read(target, data_dir, &mut plan)
        .unwrap_or_else(|reason| WorktreeRestore::Blocked { reason });
    plan
}

/// [`plan`]'s reading; an error is the reason it is blocked.
fn read(target: &Target, data_dir: &Path, plan: &mut Plan) -> Result<WorktreeRestore, String> {
    let path = &target.path;
    let common = &target.common_dir;
    match path.symlink_metadata() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Ok(_) => {
            return Err(format!(
                "something else is at {} now, not this thread's checkout",
                path.display()
            ));
        }
        Err(error) => return Err(format!("could not look at {}: {error}", path.display())),
    }
    // Clearing leaves the folder that held the checkout. Without it, a drive
    // may be missing, and a checkout made now would hide the one on it.
    let parent = path.parent().unwrap_or(path);
    if !git::norm(path).starts_with(git::norm(data_dir)) && !parent.is_dir() {
        return Err(format!(
            "the folder {} is missing; its drive may not be connected",
            parent.display()
        ));
    }
    if !common.is_dir() {
        return Err(format!("there is no repository at {}", common.display()));
    }
    let snapshot = git::registrations(common)
        .map_err(|error| format!("git could not list the repository's worktrees: {error}"))?;
    let listed = git::norm_listed(path);
    let own = snapshot
        .iter()
        .find(|registration| registration.path == listed);
    let mut head = target.head.clone();
    if let Some(own) = own {
        plan.registered = Some(listed.clone());
        // Written by every switch, so newer than the thread's record.
        plan.branch = own.branch().map(str::to_owned);
        if let git::Head::Detached(commit) = &own.head {
            head = Some(commit.clone());
        }
        if own.locked {
            return Err(format!(
                "git has it locked, so its files may only be somewhere else for now. If they are gone, run `git worktree unlock {}` in the repository",
                path.display()
            ));
        }
        verify_no_operation(&snapshot, &listed)
            .and_then(|()| verify_missing_registration(common, own))
            .map_err(|reason| holds_work(path, &reason))?;
    }
    let Some(branch) = plan.branch.clone() else {
        return Err(match head {
            Some(commit) => format!("it was on no branch, at commit {}", short(&commit)),
            None => "rein did not record its branch".to_owned(),
        });
    };
    if let Some(holder) = snapshot.iter().find(|registration| {
        registration.path != listed && registration.branch() == Some(branch.as_str())
    }) {
        return Ok(WorktreeRestore::BranchInUse {
            path: holder.path.display().to_string(),
        });
    }
    if let Some(why) = branch_in_progress(common, &branch)? {
        return Err(format!("its branch `{branch}` is not free: {why}"));
    }
    let tip = branch_tip(common, &branch)
        .map_err(|error| format!("git could not read the branch `{branch}`: {error}"))?;
    let commit = match &tip {
        Some(_) => None,
        None => head.filter(|commit| commit_exists(common, commit)),
    };
    if let Some(own) = own {
        // The index goes with the registration. A deleted branch leaves its
        // last commit to compare it with.
        let mut own = own.clone();
        if let Some(commit) = &commit {
            own.head = git::Head::Detached(commit.clone());
        }
        verify_nothing_staged(&snapshot, &listed, &own)
            .map_err(|reason| holds_work(path, &reason))?;
    }
    Ok(match tip {
        Some(_) => WorktreeRestore::Ready,
        None => WorktreeRestore::BranchGone { commit },
    })
}

/// Why a registration that outlived its folder is not dropped.
fn holds_work(path: &Path, reason: &str) -> String {
    format!(
        "git still keeps work from it ({reason}). To give that up, run `git worktree remove --force {}` in the repository",
        path.display()
    )
}

/// Whether the repository still holds `commit`.
fn commit_exists(repo: &Path, commit: &str) -> bool {
    matches!(commit.len(), 40 | 64)
        && commit.bytes().all(|byte| byte.is_ascii_hexdigit())
        && git::run_with_timeout(
            repo,
            [
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{commit}^{{commit}}"),
            ],
            step_limit(),
        )
        .is_ok()
}

/// [`WorktreeCreator::restore`] as a blocking call. `submodules` answers how
/// the project in a folder checks its submodules out.
fn restore_blocking(
    target: &Target,
    commit: Option<&str>,
    data_dir: &Path,
    submodules: impl FnOnce(&Path) -> rein_protocol::WorktreeSubmodules,
    cancel: &crate::process_tree::Cancel,
) -> Result<CreatedWorktree, RestoreError> {
    let refused = |plan: Plan| RestoreError::Refused(plan.describe(target));
    let comes_back = |plan: &Plan| match &plan.restore {
        WorktreeRestore::Ready => true,
        WorktreeRestore::BranchGone { commit: Some(last) } => commit == Some(last.as_str()),
        _ => false,
    };
    // Looked at before the claim, which makes folders of its own.
    let before = plan(target, data_dir);
    if !comes_back(&before) {
        return Err(refused(before));
    }
    // `<location>/<project>/<branch>`, as for every checkout rein makes.
    let dest = target.path.clone();
    let folders = dest.parent().and_then(|parent| {
        let project = parent.file_name()?.to_str()?;
        Some((parent, parent.parent()?, project))
    });
    let Some((parent, location, project)) = folders else {
        return Err(RestoreError::early(format!(
            "{} is not a folder rein puts worktrees in",
            dest.display()
        )));
    };
    let claim_lock = ClaimLock::acquire(location, project, &dest).map_err(RestoreError::early)?;
    // And again under it: a create may have used the folder or the branch.
    let now = plan(target, data_dir);
    if !comes_back(&now) {
        return Err(refused(now));
    }
    let start = match &now.restore {
        WorktreeRestore::BranchGone {
            commit: Some(commit),
        } => Some(OriginBase {
            remote: String::new(),
            branch: String::new(),
            commit: commit.clone(),
        }),
        _ => None,
    };
    let Some(branch) = now.branch.clone() else {
        return Err(refused(now));
    };
    // Only this path's own registration, which the plan found to hold
    // nothing; never a prune of the repository.
    if let Some(registered) = &now.registered {
        drop_registration(&target.common_dir, registered, false).map_err(RestoreError::early)?;
    }
    let kept = branch.clone();
    let failed = |error| RestoreError::Failed {
        error,
        branch: Some(kept),
    };
    let claimed = std::fs::create_dir_all(parent)
        .map_err(|error| format!("could not create {}: {error}", parent.display()))
        .and_then(|()| claim_folder(claim_lock, &dest));
    let claim = match claimed {
        Ok(Some(claim)) => claim,
        Ok(None) => return Err(refused(plan(target, data_dir))),
        Err(error) => return Err(failed(error)),
    };
    let project_folder =
        git::repo_of(&target.common_dir).unwrap_or_else(|| target.common_dir.clone());
    add_claimed(
        Adding {
            data_dir,
            repo: target.common_dir.clone(),
            dest,
            branch,
            created_branch: start.is_some(),
            claim,
            origin: start.as_ref(),
            submodules: if target.foreign {
                rein_protocol::WorktreeSubmodules::None
            } else {
                submodules(&project_folder)
            },
            moving: false,
            foreign: target.foreign,
            restoring: true,
        },
        cancel,
    )
    .map_err(failed)
}

#[cfg(test)]
mod tests;
