//! Checking a thread's removed worktree out again (ADR-264).
//!
//! Clearing a worktree in Settings removes its folder and keeps its branch, so
//! the thread that worked there can go on once the checkout is back. It comes
//! back at the path the thread recorded, on the branch it recorded, and
//! through the same claim, recovery record and rollback as a new worktree.
//!
//! A daemon can be killed at any step. So [`WorktreeCreator::look`] says what
//! will be checked out and under which token, the thread records that, and only
//! then does [`WorktreeCreator::restore`] change anything. The next look clears
//! a checkout whose files are not whole and starts over, and finishes one whose
//! hook, submodules or setup were cut short.
//!
//! Nothing is taken from anyone: a path that exists is never written to, a
//! branch checked out elsewhere stays there, and a registration that still
//! holds work git would delete is left alone. Each of those is a refusal that
//! says what is in the way.

use rein_protocol::{MissingWorktree, WorktreeRestore};

use super::super::{
    OPERATION_STATE, branch_in_progress, branch_tip, drop_registration, own_admin_dirs,
    verify_missing_registration, verify_no_operation, verify_nothing_staged,
};
use super::*;
use crate::journal::{ThreadCheckout, ThreadMeta, WorktreeIdentity};

/// How long after its thread a worktree older versions made can have been
/// registered: a fetch and git's own steps come before it.
const CREATE_SLACK: i64 = 15 * 60;

/// The worktree a thread recorded: what to check out, and where.
///
/// # Whose worktree it is
///
/// Every adoption of a folder or a branch, and every registration dropped
/// here, asks [`Self::standing`]. A path does not prove anything by itself: a
/// link can lead it to another checkout, and git gives a removed worktree's
/// name to the next one called the same. What proves a registration is the
/// token rein wrote into it, which goes with it.
///
/// - The token the thread recorded, or that of a restore it began: it is the
///   thread's, wherever it is, on any branch, with or without its folder.
/// - A row from before the token was recorded: git's name for the
///   registration, a token that the last create in the thread's folder left,
///   and one minted when the thread was.
/// - Another registration that names the thread's path as it is written, on
///   the thread's branch: the thread can go on there. Its files are not the
///   ones the thread left, so nothing is rewound in them.
/// - Anything else is another worktree. It is refused, with what to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    /// The thread's workspace.
    pub(crate) path: PathBuf,
    common_dir: PathBuf,
    branch: Option<String>,
    head: Option<String>,
    /// The token in the registration rein made for the thread.
    owner: Option<String>,
    /// The token of a restore that began and is not finished.
    restoring: Option<String>,
    /// What tells that registration in a row without the token.
    made: Option<Made>,
    /// The code is a stranger's: it comes back without running anything of it
    /// (ADR-266).
    pub(crate) foreign: bool,
}

/// What a row without its registration's token knows of it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Made {
    admin: PathBuf,
    /// The latest second it can have been registered.
    by: i64,
}

impl Made {
    fn of(meta: &ThreadMeta) -> Option<Self> {
        let identity = meta.worktree_identity.as_ref()?;
        // A thread moved here from another computer keeps its age, but its id
        // is as old as its worktree.
        let id = meta.thread_id.as_str().rsplit('_').next();
        let made = id.and_then(minted).unwrap_or(0);
        Some(Self {
            admin: PathBuf::from(&identity.git_dir),
            by: made.max(meta.created_at.timestamp()) + CREATE_SLACK,
        })
    }

    /// Whether the registration `admin`, with the token `owner`, is this one.
    fn is(&self, path: &Path, admin: &Path, owner: &str) -> bool {
        self.admin == admin
            && minted(owner).is_some_and(|at| at <= self.by)
            && claim_names_owner(path, owner)
    }
}

/// The second a UUID v7 was made.
fn minted(id: &str) -> Option<i64> {
    let (seconds, _) = uuid::Uuid::parse_str(id).ok()?.get_timestamp()?.to_unix();
    i64::try_from(seconds).ok()
}

/// How a registration is the thread's; see [`Target`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Standing {
    /// The one rein made for it.
    Own,
    /// Another one in its place, on its branch.
    InPlace,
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
        if let Some(checkout) = &meta.checkout {
            return Some(Self {
                path,
                common_dir: PathBuf::from(&checkout.common_dir),
                branch: checkout.branch.clone(),
                head: checkout.head.clone(),
                owner: checkout.owner.clone(),
                restoring: checkout.restoring.clone(),
                made: Made::of(meta),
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
            owner: None,
            restoring: None,
            made: Made::of(meta),
            foreign: meta.has_foreign_code(),
        })
    }

    /// How the registration `admin` is the thread's; `None` when it is not.
    /// `in_place` says whether it names the thread's path as it is written.
    ///
    /// The one place that decides it. A few small reads and no git, so a
    /// status can ask.
    fn standing(&self, admin: &Path, in_place: bool) -> Option<Standing> {
        let own = registration_owner(admin).is_some_and(|token| {
            [&self.owner, &self.restoring].contains(&&Some(token.clone()))
                || (self.owner.is_none()
                    && self
                        .made
                        .as_ref()
                        .is_some_and(|made| made.is(&self.path, admin, &token)))
        });
        if own {
            return Some(Standing::Own);
        }
        let branch = self.branch.as_ref()?;
        (in_place && git::read_head(&admin.join("HEAD")) == git::Head::Branch(branch.clone()))
            .then_some(Standing::InPlace)
    }

    /// The checkout at the thread's path, when it is the thread's.
    fn present(&self) -> Option<(Standing, PathBuf)> {
        let found = git::checkout_at(&self.path, &self.common_dir)?;
        let standing = self.standing(&found.admin, found.in_place)?;
        Some((standing, found.admin))
    }

    /// Whether the thread has no checkout at its path. Another folder there,
    /// an empty one or another repository's, is not it; another branch in its
    /// own is.
    pub(crate) fn is_missing(&self) -> bool {
        self.present().is_none()
    }

    /// Whether the checkout at the path is the very one rein made for the
    /// thread, so that its files are the ones the thread left.
    pub(crate) fn is_own(&self) -> bool {
        matches!(self.present(), Some((Standing::Own, _)))
    }

    /// Whether `other` is the same worktree: forks and side chats share their
    /// source's. Another thread's may have had the same path.
    pub(crate) fn is_shared_with(&self, other: &Self) -> bool {
        self.path == other.path
            && self.common_dir == other.common_dir
            && match (&self.owner, &other.owner) {
                (Some(own), Some(theirs)) => own == theirs,
                _ => self.branch == other.branch,
            }
    }

    /// The thread's record of this worktree.
    fn record(&self) -> ThreadCheckout {
        ThreadCheckout {
            path: self.path.display().to_string(),
            common_dir: self.common_dir.display().to_string(),
            branch: self.branch.clone(),
            head: self.head.clone(),
            owner: self.owner.clone(),
            restoring: self.restoring.clone(),
            foreign: Some(self.foreign),
        }
    }

    /// The same worktree with what `record` says of it.
    pub(crate) fn recorded(self, record: &ThreadCheckout) -> Self {
        Self {
            branch: record.branch.clone(),
            head: record.head.clone(),
            owner: record.owner.clone(),
            restoring: record.restoring.clone(),
            ..self
        }
    }

    /// Whether the checkout there is one that the restore `restoring` made:
    /// its hook, submodules or setup may be missing.
    fn is_unfinished(&self) -> bool {
        self.restoring.is_some()
            && self
                .present()
                .is_some_and(|(_, admin)| registration_owner(&admin) == self.restoring)
    }

    /// Removes what the restore `token` left when it was killed before its
    /// files were whole. Git writes a checkout's index last, so nobody can
    /// have worked in one without it.
    fn clear_half_made(&self, token: &str) -> Result<(), String> {
        let dest = &self.path;
        let Some((_, location, project)) = folders_of(dest) else {
            return Ok(());
        };
        let entries = |dir: &Path| -> Vec<PathBuf> {
            let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
            entries.map(|entry| entry.path()).collect()
        };
        let gitfile = dest.join(".git");
        let half: Vec<PathBuf> = entries(&self.common_dir.join("worktrees"))
            .into_iter()
            .filter(|admin| {
                git::names(admin, dest).is_some()
                    && !admin.join("index").exists()
                    && match registration_owner(admin) {
                        Some(owner) => owner == token,
                        // Killed before the token was written there: the claim
                        // has it, and there is no file yet.
                        None => {
                            claim_names_owner(dest, token)
                                && entries(dest).iter().all(|entry| *entry == gitfile)
                        }
                    }
            })
            .map(|admin| git::norm(&admin))
            .collect();
        let empty = dest.is_dir() && entries(dest).is_empty();
        if half.is_empty() && !empty {
            return Ok(());
        }
        let _claim = ClaimLock::acquire(location, project, dest)?;
        let removed = |path: &Path, result: std::io::Result<()>| match result {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                Err(format!("could not remove {}: {error}", path.display()))
            }
            _ => Ok(()),
        };
        // The folder first: its registration is what says it is ours.
        if worktree_gitdir(dest).is_some_and(|admin| half.contains(&admin)) {
            removed(dest, std::fs::remove_dir_all(dest))?;
        } else if empty {
            removed(dest, std::fs::remove_dir(dest))?;
        }
        for admin in &half {
            removed(admin, std::fs::remove_dir_all(admin))?;
        }
        Ok(())
    }

    /// The record of the checkout that stands in the thread's place, once the
    /// thread goes on in it: from here on it is the thread's on any branch.
    /// `None` when it was all along.
    fn adopt(&self) -> Option<ThreadCheckout> {
        let Some((Standing::InPlace, admin)) = self.present() else {
            return None;
        };
        let owner = registration_owner(&admin).or_else(|| {
            let owner = new_token();
            mark_registration(&admin, &owner).then_some(owner)
        })?;
        Some(ThreadCheckout {
            owner: Some(owner),
            restoring: None,
            ..self.record()
        })
    }

    /// The registration that outlived the thread's folder at `listed`, if any.
    /// An error says that it is another worktree's, or could be: dropping it
    /// would take it from them, and so would their branch.
    fn left_behind<'a>(
        &self,
        snapshot: &'a git::RegistrationSnapshot,
        listed: &Path,
    ) -> Result<Option<(&'a git::Registration, &'a Path)>, String> {
        let Some(found) = snapshot
            .iter()
            .find(|registration| registration.path == listed)
        else {
            return Ok(None);
        };
        let admins = own_admin_dirs(
            snapshot,
            listed,
            "git's record of a worktree there could not be read",
        )?;
        // Git drops one by its path, so two that name it are not told apart.
        if let [admin] = admins
            && self
                .standing(admin, git::names(admin, &self.path) == Some(true))
                .is_some()
        {
            return Ok(Some((found, admin.as_path())));
        }
        let on = match found.branch() {
            Some(branch) => format!(" on branch `{branch}`"),
            None => String::new(),
        };
        let at = listed.display();
        Err(format!(
            "git has another worktree{on} registered at {at}, and its folder is missing too. If it is gone for good, run `git worktree remove {at}` in the repository"
        ))
    }
}

/// Which worktree is at `path` now, for whoever writes a thread's files back
/// only while it is the one the thread recorded. `None` when it is not
/// `target`, the very one rein made for the thread: git gives a removed
/// worktree's record name to another one, which then has the same identity.
pub(crate) fn identity_now(target: Option<&Target>, path: &Path) -> Option<WorktreeIdentity> {
    if target.is_some_and(|target| !target.is_own()) {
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
    let branch = git::current_branch(path, git::OBSERVATION_GIT_TIMEOUT).ok()?;
    let mut read = git::command_in(path);
    read.args(["rev-parse", "--verify", "--quiet", "HEAD"]);
    let (status, stdout, _) =
        git::run_raw_command_with_input(&mut read, None, git::OBSERVATION_GIT_TIMEOUT).ok()?;
    let head = match status.code() {
        Some(0) => Some(String::from_utf8_lossy(&stdout).trim().to_owned()),
        // `--quiet` answers a branch without a commit with this status alone.
        Some(1) => None,
        // The commit the thread's record already has is worth more.
        _ => return None,
    };
    Some(ThreadCheckout {
        path: path.display().to_string(),
        branch,
        head,
        common_dir: now.common_dir,
        owner: registration_owner(Path::new(&now.git_dir)),
        restoring: None,
        foreign: None,
    })
}

/// What [`WorktreeCreator::look`] found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Look {
    /// The thread's checkout is there.
    There,
    /// Another checkout of its branch is in its place, and is the thread's
    /// from now on.
    Adopted(ThreadCheckout),
    /// There is something to restore, or to finish. The thread records this
    /// before [`WorktreeCreator::restore`] does it.
    Begin(ThreadCheckout),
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

/// Nobody else checks this folder out again, or adopts what is there.
pub(crate) type FolderHold = tokio::sync::OwnedMutexGuard<()>;

/// One lock per folder being checked out again, so threads that share it
/// restore it once and none starts in half a checkout.
#[derive(Default)]
pub(super) struct Folders(
    std::sync::Mutex<std::collections::BTreeMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>,
);

impl Folders {
    async fn hold(&self, path: &Path) -> FolderHold {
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
    /// Waits until nobody is checking `path` out again, and is the one who may
    /// until the answer is dropped. The automatic cleanup holds it too: a
    /// thread that starts meanwhile waits, and then finds its folder or brings
    /// it back (ADR-267).
    pub(crate) async fn hold_folder(&self, path: &Path) -> FolderHold {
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

    /// What a thread that goes on in `target` has to do first. Changes nothing
    /// but what an earlier restore left half done.
    ///
    /// `target` is read under the hold on its path ([`Self::hold_folder`]),
    /// which is kept until the outcome is recorded: a thread that shares the
    /// folder then knows the new registration for its own.
    ///
    /// With `commit`, a branch that was deleted is made again at it, if that
    /// is still the commit [`Self::missing`] offers.
    pub(crate) async fn look(
        &self,
        target: Target,
        commit: Option<String>,
    ) -> Result<Look, RestoreError> {
        let data_dir = self.data_dir.clone();
        // This daemon finished the checkout, and runs the setup now.
        let setting_up = target
            .restoring
            .as_ref()
            .is_some_and(|token| lock(&self.setting_up).contains(token));
        tokio::task::spawn_blocking(move || {
            if let Some(token) = target.restoring.as_ref().filter(|_| !setting_up) {
                target.clear_half_made(token).map_err(RestoreError::early)?;
                if target.is_unfinished() {
                    return Ok(Look::Begin(target.record()));
                }
            }
            if !target.is_missing() {
                return Ok(target.adopt().map_or(Look::There, Look::Adopted));
            }
            let plan = plan(&target, &data_dir);
            if !plan.comes_back(commit.as_deref()) {
                return Err(RestoreError::Refused(plan.describe(&target)));
            }
            Ok(Look::Begin(ThreadCheckout {
                head: match &plan.restore {
                    WorktreeRestore::BranchGone { commit } => commit.clone(),
                    _ => target.head.clone(),
                },
                branch: plan.branch,
                owner: plan.token.or_else(|| target.owner.clone()),
                restoring: Some(new_token()),
                ..target.record()
            }))
        })
        .await
        .map_err(|error| RestoreError::early(format!("the worktree check failed: {error}")))?
    }

    /// Does what [`Self::look`] said has to begin, for a `target` that is
    /// recorded so. The hold comes back with it.
    pub(crate) async fn restore(
        &self,
        folder: FolderHold,
        target: Target,
        commit: Option<String>,
    ) -> Result<(Restored, FolderHold), RestoreError> {
        let admission = self.admit().map_err(RestoreError::early)?;
        let running = self.pending.running();
        let cancel = running.cancel.clone();
        let data_dir = self.data_dir.clone();
        let project_config = self.project_config.clone();
        let restored = tokio::task::spawn_blocking(move || {
            // Held to the end even when nobody waits for the answer any more:
            // a shutdown and the next restore wait for the rollback.
            let (folder, _admission) = (folder, admission);
            let submodules = |project: &Path| {
                project_config
                    .map(|store| ProjectWorktreeOptions::resolve(&store, project).submodules)
                    .unwrap_or_default()
            };
            let branch = if target.is_unfinished() {
                finish_blocking(&target, submodules, &cancel)?;
                target.branch.clone()
            } else {
                let created =
                    restore_blocking(&target, commit.as_deref(), &data_dir, submodules, &cancel)?;
                if cancel.is_cancelled() {
                    created.rollback();
                    return Err(RestoreError::Failed {
                        error: "the checkout was cancelled".to_owned(),
                        branch: Some(created.branch),
                    });
                }
                // The thread has owned this path all along.
                created.keep();
                Some(created.branch)
            };
            let checkout = checked_out(&target.path, None).unwrap_or(ThreadCheckout {
                branch,
                owner: target.restoring.clone(),
                ..target.record()
            });
            let restored = Restored {
                checkout: ThreadCheckout {
                    restoring: target.restoring.clone(),
                    foreign: Some(target.foreign),
                    ..checkout
                },
                identity: git::linked_identity(&target.path),
                path: target.path,
            };
            Ok((restored, folder))
        })
        .await
        .map_err(|error| RestoreError::early(format!("the checkout task failed: {error}")))??;
        drop(running);
        Ok(restored)
    }

    /// The restore `token` is done but for the project's setup, which this
    /// daemon runs now: nobody else has to finish it.
    pub(crate) fn runs_setup(&self, token: String) {
        lock(&self.setting_up).insert(token);
    }

    /// Forgets the setups this daemon runs, as one that was killed does.
    #[cfg(test)]
    pub(crate) fn forget_setups(&self) {
        lock(&self.setting_up).clear();
    }
}

/// The token a create or restore writes into its registration.
pub(super) fn new_token() -> String {
    uuid::Uuid::now_v7().simple().to_string()
}

/// `<location>/<project>/<branch>` of a checkout rein made: its parent, the
/// location, and the project's folder name.
fn folders_of(dest: &Path) -> Option<(&Path, &Path, &str)> {
    let parent = dest.parent()?;
    Some((parent, parent.parent()?, parent.file_name()?.to_str()?))
}

/// The folder whose settings say how `common`'s submodules are checked out.
fn project_folder(common: &Path) -> PathBuf {
    git::repo_of(common).unwrap_or_else(|| common.to_path_buf())
}

/// Does what a restore that was killed after its files were written still
/// owed: the checkout hook, which may have been cut short, and the submodules.
///
/// Nothing is removed when it fails, since a person may have worked there.
/// Where they did (another branch, a merge), the hook is left out: git would
/// refuse, or change what they have. A stranger's code owes nothing: it comes
/// back without either (ADR-266).
fn finish_blocking(
    target: &Target,
    submodules: impl FnOnce(&Path) -> rein_protocol::WorktreeSubmodules,
    cancel: &crate::process_tree::Cancel,
) -> Result<(), RestoreError> {
    let dest = &target.path;
    tracing::info!(path = %dest.display(), "finishing a restore that was cut short");
    if target.foreign {
        // Killed before it was, or put there by an older daemon.
        if let Some(admin) = git::registration_of(dest) {
            git::hold(&admin).map_err(RestoreError::early)?;
        }
        git::refresh_new_checkout(dest, CREATE_TIMEOUT);
        return Ok(());
    }
    if let Some((_, admin)) = target.present()
        && let Some(branch) = &target.branch
        && git::read_head(&admin.join("HEAD")) == git::Head::Branch(branch.clone())
        && OPERATION_STATE
            .iter()
            .all(|name| admin.join(name).symlink_metadata().is_err())
    {
        checkout(dest, branch, cancel).map_err(RestoreError::early)?;
    }
    let submodules = submodules(&project_folder(&target.common_dir));
    if submodules != rein_protocol::WorktreeSubmodules::None && dest.join(".gitmodules").is_file() {
        init_submodules(dest, submodules, cancel).map_err(RestoreError::early)?;
    }
    git::refresh_new_checkout(dest, CREATE_TIMEOUT);
    Ok(())
}

/// What git says about a removed worktree.
struct Plan {
    /// The branch it was on.
    branch: Option<String>,
    /// Where git still has it registered, as its registrations name it.
    registered: Option<PathBuf>,
    /// The token in that registration.
    token: Option<String>,
    restore: WorktreeRestore,
}

impl Plan {
    /// Whether it can be done now. `commit` is the one a person agreed to make
    /// the deleted branch at.
    fn comes_back(&self, commit: Option<&str>) -> bool {
        match &self.restore {
            WorktreeRestore::Ready => true,
            WorktreeRestore::BranchGone { commit: Some(last) } => commit == Some(last.as_str()),
            _ => false,
        }
    }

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
        token: None,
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
        // The folder a restore made last thing before it was killed.
        Ok(meta)
            if target.restoring.is_some()
                && meta.is_dir()
                && std::fs::read_dir(path).is_ok_and(|mut entries| entries.next().is_none()) => {}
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
    let left = target.left_behind(&snapshot, &listed)?;
    plan.token = left.and_then(|(_, admin)| registration_owner(admin));
    let own = left.map(|(registration, _)| registration);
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
    // Looked at before the claim, which makes folders of its own.
    let before = plan(target, data_dir);
    if !before.comes_back(commit) {
        return Err(refused(before));
    }
    // `<location>/<project>/<branch>`, as for every checkout rein makes.
    let dest = target.path.clone();
    let Some((parent, location, project)) = folders_of(&dest) else {
        return Err(RestoreError::early(format!(
            "{} is not a folder rein puts worktrees in",
            dest.display()
        )));
    };
    let claim_lock = ClaimLock::acquire(location, project, &dest).map_err(RestoreError::early)?;
    // And again under it: a create may have used the folder or the branch.
    let now = plan(target, data_dir);
    if !now.comes_back(commit) {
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
    if target.restoring.is_some() {
        // The plan took an empty folder for an earlier restore's.
        let _ = std::fs::remove_dir(&dest);
    }
    // Only the thread's own registration, which the plan proved and found to
    // hold nothing; never a prune of the repository.
    if let Some(registered) = &now.registered {
        drop_registration(&target.common_dir, registered, false).map_err(RestoreError::early)?;
    }
    let kept = branch.clone();
    let failed = |error| RestoreError::Failed {
        error,
        branch: Some(kept),
    };
    #[cfg(test)]
    test_hooks::killed(&dest, "registration dropped").map_err(RestoreError::early)?;
    let claimed = std::fs::create_dir_all(parent)
        .map_err(|error| format!("could not create {}: {error}", parent.display()))
        .and_then(|()| claim_folder(claim_lock, &dest));
    let claim = match claimed {
        Ok(Some(claim)) => claim,
        Ok(None) => return Err(refused(plan(target, data_dir))),
        Err(error) => return Err(failed(error)),
    };
    #[cfg(test)]
    test_hooks::killed(&dest, "folder made").map_err(RestoreError::early)?;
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
                submodules(&project_folder(&target.common_dir))
            },
            owner: target.restoring.clone().unwrap_or_else(new_token),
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
