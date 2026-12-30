//! Checking a thread's removed worktree out again (ADR-264).
//!
//! Clearing a worktree in Settings removes its folder and keeps its branch, so
//! the thread that worked there can go on once the checkout is back. It comes
//! back at the path the thread recorded, on the branch it recorded, and
//! through the same claim, recovery record and rollback as a new worktree.
//!
//! It is one step: [`WorktreeCreator::look`] says what will be checked out and
//! under which token, the thread records that, and only then does
//! [`WorktreeCreator::restore`] make all of it in one go. A daemon can be killed
//! meanwhile, and what is there then is **never continued**: nobody can tell what
//! git, a hook or a person did in it. Rein does not remove it either: no agent is
//! let in until the person chose to use it as it is, in which rein runs nothing
//! more, or to give it up ([`Target::cut_short`]).
//!
//! Nothing is taken from anyone: a path that exists is never written to, a
//! branch checked out elsewhere stays there, and a registration that still
//! holds work git would delete is left alone. Each of those is a refusal that
//! says what is in the way. Whose a checkout is, and whether one may go, is for
//! [`crate::worktrees::ownership`] to say.

use rein_protocol::{InterruptedWorktree, MissingWorktree, WorktreeRestore, WorktreeSubmodules};

use super::super::ownership::{Claimant, Delete, Minted, Standing, Whose, made_at, minted};
use super::super::{
    branch_in_progress, branch_tip, own_admin_dirs, verify_missing_registration,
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
    /// The token in the registration rein made for the thread.
    owner: Option<String>,
    /// The token of a restore that began and is not finished.
    restoring: Option<String>,
    /// The code is a stranger's: it comes back held, without running anything of
    /// it (ADR-266).
    pub(crate) foreign: bool,
    /// What stands in for the token in a row without it.
    minted: Option<Minted>,
    /// Every restore that is not finished, with the title of its thread
    /// ([`Self::told_by`]).
    unfinished: Vec<(String, Target)>,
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
                minted: checkout.minted,
                foreign: meta.has_foreign_code(),
                unfinished: Vec::new(),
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
            // A thread that moved here got its id right after its worktree. For
            // any other, `worktrees.db` knows (`ThreadManager::note_minted`).
            minted: meta.moves.project.as_ref().and_then(|_| {
                Some(Minted {
                    from: meta.created_at.timestamp_millis(),
                    by: minted(meta.thread_id.as_str().rsplit('_').next()?)?,
                })
            }),
            foreign: meta.has_foreign_code(),
            unfinished: Vec::new(),
        })
    }

    fn claimant(&self) -> Claimant<'_> {
        Claimant {
            path: &self.path,
            common_dir: &self.common_dir,
            branch: self.branch.as_deref(),
            token: self.owner.as_deref(),
            minted: self.minted,
        }
    }

    /// The checkout at the thread's path, when it is the thread's and no restore
    /// was cut short in it: not its own, and in another one not anybody's. Git writes
    /// the index last, so another one without it has not all of its files.
    fn present(&self) -> Option<(Standing, git::CheckoutAt)> {
        self.claimant().present().filter(|(standing, found)| {
            !self.began(&found.admin, found.in_place)
                && (*standing == Standing::Own
                    || (ownership::has_index(&found.admin)
                        && self.restorer(&found.admin).is_none()))
        })
    }

    /// The title of the thread whose unfinished restore registered `admin`.
    fn restorer(&self, admin: &Path) -> Option<&str> {
        let mut unfinished = self.unfinished.iter();
        let theirs = |it: &Self| it.interrupted().is_some_and(|found| found.admin == admin);
        unfinished.find_map(|(title, it)| theirs(it).then_some(title.as_str()))
    }

    /// Whether the unfinished restore registered `admin`. Killed between git's
    /// registration and the token, only the folder's claim has that, so it also
    /// has to be in the thread's repository, at its path and on its branch.
    fn began(&self, admin: &Path, in_place: bool) -> bool {
        let unfinished = self.restoring.as_ref();
        unfinished
            .filter(|_| self.owner != self.restoring)
            .is_some_and(|restoring| match ownership::token_of(admin) {
                Some(token) => token == *restoring,
                None => {
                    !ownership::has_index(admin)
                        && claim_names_owner(&self.path, restoring)
                        && self.claimant().standing(admin, in_place).is_some()
                }
            })
    }

    /// Takes what all `threads` recorded, by title. One that has the token of an
    /// unfinished restore for its own says that it is done: a daemon can be killed
    /// between the records of two threads that share the worktree. No thread gets it
    /// in another way, since none accepts what a restore of another one left.
    pub(crate) fn told_by(&mut self, mut threads: Vec<(String, Self)>) {
        let owners: Vec<_> = threads.iter().map(|(_, it)| it.owner.clone()).collect();
        let open = |it: &Self| it.restoring.is_some() && !owners.contains(&it.restoring);
        if self.restoring.is_some() && !open(self) {
            self.owner = self.restoring.clone();
        }
        threads.retain(|(_, it)| open(it));
        self.unfinished = threads;
    }

    /// The record of a thread that takes over what a restore of `leaving` left that
    /// was cut short, when it could otherwise take that for its own: it has the same
    /// path and branch. The files there are not the ones it left, and a stranger's
    /// code stays one (ADR-266).
    pub(crate) fn taking_over(&self, leaving: &Self) -> Option<ThreadCheckout> {
        let same = self.path == leaving.path
            && self.common_dir == leaving.common_dir
            && self.branch == leaving.branch;
        (same && self.restoring != leaving.restoring).then(|| ThreadCheckout {
            restoring: leaving.restoring.clone(),
            foreign: Some(self.foreign || leaving.foreign),
            ..self.record()
        })
    }

    /// What a restore that was cut short left at the path.
    pub(crate) fn interrupted(&self) -> Option<git::CheckoutAt> {
        self.restoring.as_ref()?;
        git::checkout_at(&self.path).filter(|found| self.began(&found.admin, found.in_place))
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

    /// What is checked out in the very checkout rein made for the thread, all of
    /// it read from that one. `None` when another is there, or git cannot say.
    pub(crate) fn read_own(&self) -> Option<(ThreadCheckout, WorktreeIdentity)> {
        let read = checked_out(&self.path)?;
        let (Standing::Own, found) = self.present()? else {
            return None;
        };
        // One token is of one registration, so this is the one that was read.
        (ownership::token_of(&found.admin) == read.0.owner).then_some(read)
    }

    /// Whether an agent can go on in it as it is: its own, with no restore
    /// left to finish or to end.
    pub(crate) fn is_settled(&self) -> bool {
        self.restoring.is_none() && self.is_own()
    }

    /// Whether `other` is the same worktree: forks and side chats share their
    /// source's. Another thread's may have had the same path.
    pub(crate) fn is_shared_with(&self, other: &Self) -> bool {
        self.path == other.path
            && self.common_dir == other.common_dir
            && match (&self.owner, &other.owner) {
                (Some(own), Some(theirs)) => own == theirs,
                (None, None) => self.minted == other.minted && self.branch == other.branch,
                _ => false,
            }
    }

    /// The thread's record of this worktree.
    pub(crate) fn record(&self) -> ThreadCheckout {
        ThreadCheckout {
            path: self.path.display().to_string(),
            common_dir: self.common_dir.display().to_string(),
            branch: self.branch.clone(),
            head: self.head.clone(),
            owner: self.owner.clone(),
            restoring: self.restoring.clone(),
            foreign: Some(self.foreign),
            minted: self.minted,
        }
    }

    /// The same worktree with what `record` says of it.
    pub(crate) fn recorded(self, record: &ThreadCheckout) -> Self {
        Self {
            common_dir: PathBuf::from(&record.common_dir),
            branch: record.branch.clone(),
            head: record.head.clone(),
            owner: record.owner.clone(),
            restoring: record.restoring.clone(),
            minted: record.minted,
            ..self
        }
    }

    /// What the person has to decide about `found`, which a restore left that was
    /// cut short, with what a look finds in it. Changes nothing.
    fn cut_short(&self, found: &git::CheckoutAt) -> MissingWorktree {
        let identity = ownership::identity(&found.admin);
        let holds = ownership::may_delete(&Delete {
            admin: &found.admin,
            path: &self.path,
            folder: &self.path,
            whose: Whose::Picked(identity.as_deref()),
            content: Content::Unfinished { ignored: true },
            running: &|| ownership::in_use(&self.path),
            own_lock: false,
        });
        let reason = holds.err().map_or_else(
            || "nothing is in it but what git wrote".to_owned(),
            |refusal| refusal.to_string(),
        );
        MissingWorktree {
            // As Settings lists it, for a request to remove it.
            path: git::norm_listed(&self.path).display().to_string(),
            branch: self.branch.clone(),
            // For an app that does not know the choice.
            restore: WorktreeRestore::Blocked {
                reason: format!(
                    "checking it out again was cut short, and rein left what is at {} as it is: {reason}. To start over, remove it in Settings → Worktrees, which deletes everything in it. To use it as it is, update this app",
                    self.path.display()
                ),
            },
            interrupted: identity.map(|identity| InterruptedWorktree { identity, reason }),
        }
    }

    /// Takes the checkout at the path for the thread's as it is, if it is the one
    /// the person was `shown`. Nothing is run in it.
    fn use_as_it_is(&self, shown: &str) -> Result<Look, String> {
        let found = git::checkout_at(&self.path)
            .filter(|found| ownership::identity(&found.admin).as_deref() == Some(shown))
            .ok_or(NOT_AS_SHOWN)?;
        if !self.began(&found.admin, found.in_place) {
            // Chosen before, here or in a thread that shares it.
            self.present().ok_or(NOT_AS_SHOWN)?;
            return Ok(self.found().map_or(Look::There, Look::Found));
        }
        let token = self.restoring.as_deref().unwrap_or_default();
        if ownership::token_of(&found.admin).is_none() {
            ownership::mark(&found.admin, token);
        }
        // Cut short before that was done, or by an older daemon. Only the setup a
        // person asks for lets the code go (ADR-266).
        if self.foreign {
            git::hold(&found.admin)?;
        }
        let (checkout, _) = accepted(&self.path, token, self.record())?;
        Ok(Look::Found(Found {
            admin: found.admin,
            own: true,
            checkout: ThreadCheckout {
                restoring: None,
                ..checkout
            },
        }))
    }

    /// The record of the checkout at the thread's path, where that says more
    /// than the thread's own does: another one that stands in its place, which
    /// is the thread's on any branch from here on; or its own in a repository
    /// that was moved, or in a row without the token.
    fn found(&self) -> Option<Found> {
        let (standing, found) = self.present()?;
        let own = standing == Standing::Own;
        if own
            && self.owner.is_some()
            && self.restoring.is_none()
            && found.common == git::norm(&self.common_dir)
        {
            return None;
        }
        Some(Found {
            admin: found.admin.clone(),
            own,
            checkout: ThreadCheckout {
                common_dir: found.common.display().to_string(),
                owner: Some(ownership::token_of(&found.admin).unwrap_or_else(new_token)),
                restoring: None,
                minted: None,
                ..self.record()
            },
        })
    }

    /// The refusal of a path that something other than the thread's checkout
    /// is at. A row from an older version may only lack what would tell; the
    /// person knows, and the thread's branch at its path is answer enough.
    fn something_else(&self) -> String {
        let at = self.path.display();
        let found = git::checkout_at(&self.path);
        if let Some(title) = found.as_ref().and_then(|it| self.restorer(&it.admin)) {
            return format!(
                "checking out the worktree at {at} was cut short in another thread, \"{title}\"; choose there what becomes of it"
            );
        }
        if found.as_ref().is_some_and(|it| {
            !ownership::has_index(&it.admin)
                && self.claimant().standing(&it.admin, it.in_place).is_some()
        }) {
            return format!(
                "the files of the worktree at {at} are not complete: git did not finish checking it out. To start over, remove it in Settings → Worktrees"
            );
        }
        let known = match (&self.owner, &self.branch, found) {
            (None, Some(branch), Some(found))
                if found.in_place && found.common == git::norm(&self.common_dir) =>
            {
                format!(". If it is the thread's after all, check out `{branch}` there")
            }
            _ => String::new(),
        };
        format!("something else is at {at} now, not this thread's checkout{known}")
    }

    /// Whether the registration `admin` is the thread's to drop.
    fn is_theirs(&self, admin: &Path, in_place: bool) -> bool {
        self.claimant().standing(admin, in_place).is_some() || self.began(admin, in_place)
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
            && self.is_theirs(admin, git::names(admin, &self.path) == Some(true))
        {
            return Ok(Some((found, admin.as_path())));
        }
        let on = match found.branch() {
            Some(branch) => format!(" on branch `{branch}`"),
            None => String::new(),
        };
        Err(format!(
            "git has another worktree{on} registered at {at}, and its folder is missing too. If it is gone for good, run `git worktree remove {word}` in the repository",
            at = listed.display(),
            word = git::shell_word(listed),
        ))
    }
}

/// The refusal of a choice about a checkout that is another one by now, or gone.
const NOT_AS_SHOWN: &str = "what is there may not be the checkout you were shown; look at it again";

/// Which worktree is at `path` now, for whoever writes a thread's files back
/// only while it is the one the thread recorded. `None` when it is not
/// `target`, the very one rein made for the thread: git gives a removed
/// worktree's record name to another one, which then has the same identity.
pub(crate) fn identity_now(target: Option<&Target>, path: &Path) -> Option<WorktreeIdentity> {
    let Some(target) = target else {
        return git::linked_identity(path);
    };
    match target.present()? {
        (Standing::Own, found) if git::norm(&target.path) == git::norm(path) => {
            Some(identity_of(&found))
        }
        _ => None,
    }
}

/// The identity of the checkout that was `found`, as [`git::linked_identity`]
/// gives it.
fn identity_of(found: &git::CheckoutAt) -> WorktreeIdentity {
    WorktreeIdentity {
        git_dir: found.admin.display().to_string(),
        common_dir: found.common.display().to_string(),
    }
}

/// What is checked out at `path` now, for the thread's record. Blocking.
///
/// All of it is read from one registration, whatever takes its place meanwhile.
/// `None` when something did, or git cannot say.
pub(crate) fn checked_out(path: &Path) -> Option<(ThreadCheckout, WorktreeIdentity)> {
    let found = git::checkout_at(path)?;
    let of = |admin: &Path| (ownership::token_of(admin), git::is_marked(admin));
    let (owner, held) = of(&found.admin);
    let read = |args: &[&str]| {
        let mut command = git::command_in(&found.admin);
        command.arg("--git-dir=.").args(args);
        git::run_raw_command_with_input(&mut command, None, git::OBSERVATION_GIT_TIMEOUT)
            .ok()
            .map(|(status, stdout, _)| (status.code(), stdout))
    };
    let branch = match read(&["symbolic-ref", "--quiet", "HEAD"])? {
        (Some(0), name) => git::branch_of_ref(&String::from_utf8_lossy(&name)),
        // `--quiet` answers a detached `HEAD` with this status alone.
        (Some(1), _) => None,
        _ => return None,
    };
    let head = match read(&["rev-parse", "--verify", "--quiet", "HEAD"])? {
        (Some(0), commit) => Some(String::from_utf8_lossy(&commit).trim().to_owned()),
        // The same for a branch without a commit.
        (Some(1), _) => None,
        // The commit the thread's record already has is worth more.
        _ => return None,
    };
    if of(&found.admin) != (owner.clone(), held) || git::checkout_at(path).as_ref() != Some(&found)
    {
        return None;
    }
    let identity = identity_of(&found);
    let checkout = ThreadCheckout {
        path: path.display().to_string(),
        branch,
        head,
        common_dir: identity.common_dir.clone(),
        owner,
        // Without the mark it may still be a stranger's: only a record says.
        foreign: held.then_some(true),
        ..ThreadCheckout::default()
    };
    Some((checkout, identity))
}

/// What a thread records of the checkout that a create or restore of rein's just
/// made at its path and marked with `token`. An error says that something else is
/// there by now. Blocking.
///
/// `known` stands in where git does not answer: a slow read is no reason to
/// forget whose the checkout is. It also says whose code that is, and a
/// stranger's has to be held (ADR-266).
pub(super) fn accepted(
    path: &Path,
    token: &str,
    known: ThreadCheckout,
) -> Result<(ThreadCheckout, WorktreeIdentity), String> {
    let read = checked_out(path);
    let foreign = known.foreign;
    let found = made_at(path, token, foreign == Some(true))?;
    let read = read.filter(|(checkout, _)| checkout.owner.as_deref() == Some(token));
    let (checkout, identity) = read.unwrap_or_else(|| {
        let identity = identity_of(&found);
        let checkout = ThreadCheckout {
            path: path.display().to_string(),
            common_dir: identity.common_dir.clone(),
            owner: Some(token.to_owned()),
            minted: None,
            ..known
        };
        (checkout, identity)
    });
    // Whose code it is was known before git had anything to read.
    Ok((
        ThreadCheckout {
            foreign,
            ..checkout
        },
        identity,
    ))
}

/// The checkout at `path`, when its token and the claim of its folder prove that
/// a create of rein's made it in the time `made`, and no other create used the
/// folder since. For a row that recorded no worktree. Blocking.
pub(crate) fn proven(path: &Path, made: Minted) -> Option<ThreadCheckout> {
    let (checkout, _) = checked_out(path)?;
    let claimant = Claimant {
        path,
        common_dir: Path::new(&checkout.common_dir),
        branch: None,
        token: None,
        minted: Some(made),
    };
    let (Standing::Own, found) = claimant.present()? else {
        return None;
    };
    (ownership::token_of(&found.admin) == checkout.owner).then_some(checkout)
}

/// A checkout at the thread's path that its record does not describe yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Found {
    admin: PathBuf,
    /// Whether it is the very one rein made for the thread, so that its files
    /// are the ones the thread left.
    pub(crate) own: bool,
    /// The thread's record from now on.
    pub(crate) checkout: ThreadCheckout,
}

impl Found {
    /// The identity of the checkout.
    pub(crate) fn identity(&self) -> WorktreeIdentity {
        WorktreeIdentity {
            git_dir: self.admin.display().to_string(),
            common_dir: self.checkout.common_dir.clone(),
        }
    }

    /// Gives the checkout its token, once it is recorded, if it has none: one a
    /// person made by hand. Killed before this, it is found the same way again.
    pub(crate) async fn mark(self) {
        if let Some(token) = self.checkout.owner {
            let _ = tokio::task::spawn_blocking(move || {
                ownership::token_of(&self.admin).is_some() || ownership::mark(&self.admin, &token)
            })
            .await;
        }
    }
}

/// What a person decided about a worktree that is not just checked out again.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RestoreChoice {
    /// The commit to make the deleted branch at again, if it is still the one
    /// that was offered.
    pub commit: Option<String>,
    /// Use what a restore left that was cut short as it is: the
    /// [`InterruptedWorktree::identity`] they were shown.
    pub as_it_is: Option<String>,
}

/// What [`WorktreeCreator::look`] found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Look {
    /// The thread's checkout is there.
    There,
    /// The thread's checkout is there, and is to be recorded first.
    Found(Found),
    /// There is something to restore. The thread records this before
    /// [`WorktreeCreator::restore`] does it.
    Begin(ThreadCheckout),
}

/// A worktree that is back.
#[derive(Clone, Debug)]
pub(crate) struct Restored {
    pub(crate) checkout: ThreadCheckout,
    pub(crate) identity: WorktreeIdentity,
}

/// Why a worktree did not come back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RestoreError {
    /// It cannot, as things are. Nothing was changed.
    Refused(Box<MissingWorktree>),
    /// Checking it out failed.
    Failed {
        /// Why.
        error: String,
        /// The branch to try again, once the registration that named it was
        /// dropped: the thread's own record may be older.
        branch: Option<String>,
        /// Whether something of it stays that the person has to decide about.
        left: bool,
    },
}

impl RestoreError {
    /// A failure before anything changed.
    pub(crate) fn early(error: String) -> Self {
        Self::Failed {
            error,
            branch: None,
            left: false,
        }
    }

    /// The thread's record of what is checked out could not be written.
    pub(crate) fn not_recorded(error: &str) -> Self {
        Self::early(format!("the thread's record could not be written: {error}"))
    }

    /// What happened, and what the person can do about it.
    pub(crate) fn explain(&self) -> (String, String) {
        const MOVE: &str = "move the thread to its project to go on there";
        const CHOOSE: &str = "Choose one above the message box. Use it as it is: rein runs nothing more in it. Some of the project's own files, its submodules, what the checkout hook makes and the project's setup may be missing, so look there with `git status` before you send. Remove anyway: everything in it is deleted, and your next message checks the recorded branch out afresh. Move to project: go on there.";
        let missing = match self {
            Self::Refused(missing) => missing,
            Self::Failed { error, left, .. } => {
                return (
                    format!(
                        "This thread's worktree was removed and could not be checked out again: {error}"
                    ),
                    if *left {
                        CHOOSE
                    } else {
                        "Send the message again to retry."
                    }
                    .to_owned(),
                );
            }
        };
        if let Some(interrupted) = &missing.interrupted {
            return (
                format!(
                    "Checking this thread's worktree out again was cut short, and rein left what is at {} as it is: {}",
                    missing.path, interrupted.reason
                ),
                CHOOSE.to_owned(),
            );
        }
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

const INSPECTION_LIMIT: Duration = Duration::from_secs(15);

#[derive(Debug, Default)]
struct Folder {
    gate: Arc<tokio::sync::Mutex<()>>,
    inspection_deadline: std::sync::Mutex<Option<tokio::time::Instant>>,
}

/// Nobody else checks this folder out again, or adopts what is there.
#[derive(Debug)]
pub(crate) struct FolderHold {
    _guard: tokio::sync::OwnedMutexGuard<()>,
    folder: Arc<Folder>,
}

impl FolderHold {
    fn begin_inspection(&self) -> tokio::time::Instant {
        let deadline = tokio::time::Instant::now() + INSPECTION_LIMIT;
        *lock(&self.folder.inspection_deadline) = Some(deadline);
        deadline
    }
}

impl Drop for FolderHold {
    fn drop(&mut self) {
        // Also clear a panicked worker's deadline before yielding the lock.
        *lock(&self.folder.inspection_deadline) = None;
    }
}

/// One lock per folder being checked out again, so threads that share it
/// restore it once and none starts in half a checkout.
#[derive(Default)]
pub(super) struct Folders(std::sync::Mutex<std::collections::BTreeMap<PathBuf, Arc<Folder>>>);

impl Folders {
    fn folder(&self, path: &Path) -> Arc<Folder> {
        let mut folders = lock(&self.0);
        folders.retain(|_, folder| Arc::strong_count(folder) > 1);
        Arc::clone(folders.entry(path.to_path_buf()).or_default())
    }

    async fn hold(&self, path: &Path) -> FolderHold {
        let folder = self.folder(path);
        let guard = folder.gate.clone().lock_owned().await;
        FolderHold {
            _guard: guard,
            folder,
        }
    }

    /// Preserve our place behind setups and restores. Only a filesystem
    /// inspection still running past its own deadline can fail a start.
    async fn for_start(&self, path: &Path) -> Result<FolderHold, String> {
        let folder = self.folder(path);
        let mut waiting = std::pin::pin!(folder.gate.clone().lock_owned());
        loop {
            if let Ok(guard) = tokio::time::timeout(INSPECTION_LIMIT, &mut waiting).await {
                return Ok(FolderHold {
                    _guard: guard,
                    folder,
                });
            }
            if lock(&folder.inspection_deadline)
                .is_some_and(|end| tokio::time::Instant::now() >= end)
            {
                return Err(format!(
                    "An earlier folder check is still using {}.",
                    path.display()
                ));
            }
        }
    }

    fn try_hold(&self, path: &Path) -> Option<FolderHold> {
        let folder = self.folder(path);
        let guard = folder.gate.clone().try_lock_owned().ok()?;
        Some(FolderHold {
            _guard: guard,
            folder,
        })
    }

    /// Whether somebody is checking `path` out again right now.
    fn held(&self, path: &Path) -> bool {
        lock(&self.0)
            .get(path)
            .is_some_and(|folder| folder.gate.try_lock().is_err())
    }
}

/// A disconnected mount can block a filesystem call indefinitely. The
/// start may give up, but the worker must keep the folder exclusively
/// until it has stopped inspecting it, including on cancellation.
async fn inspect_folder(
    folder: FolderHold,
    inspect: impl FnOnce() -> Result<Look, RestoreError> + Send + 'static,
) -> Result<(Look, FolderHold), RestoreError> {
    let deadline = folder.begin_inspection();
    let worker = tokio::task::spawn_blocking(move || {
        let look = inspect()?;
        *lock(&folder.folder.inspection_deadline) = None;
        Ok((look, folder))
    });
    tokio::time::timeout_at(deadline, worker)
        .await
        .map_err(|_| {
            RestoreError::early(
                "checking the worktree timed out. Check that the folder is connected.".into(),
            )
        })?
        .map_err(|error| RestoreError::early(format!("the worktree check failed: {error}")))?
}

impl WorktreeCreator {
    /// Waits until nobody is checking `path` out again, and is the one who may
    /// until the answer is dropped. The automatic cleanup holds it too: a
    /// thread that starts meanwhile waits, and then finds its folder or brings
    /// it back (ADR-267).
    pub(crate) async fn hold_folder(&self, path: &Path) -> FolderHold {
        self.restoring.hold(path).await
    }

    pub(crate) async fn hold_for_start(&self, path: &Path) -> Result<FolderHold, String> {
        self.restoring.for_start(path).await
    }

    /// The environment check can outlive the launch that requested it.
    pub(crate) fn try_inspect_folder(&self, path: &Path) -> Option<FolderHold> {
        let hold = self.restoring.try_hold(path)?;
        hold.begin_inspection();
        Some(hold)
    }

    /// How the project in a folder has its submodules checked out.
    pub(super) fn submodules(&self) -> impl Fn(&Path) -> WorktreeSubmodules + Send + use<> {
        let project_config = self.project_config.clone();
        move |project| {
            project_config
                .as_ref()
                .map(|store| {
                    store
                        .resolve(&crate::project_config::read_folder(project))
                        .submodules
                })
                .unwrap_or_default()
        }
    }

    /// The project's own create command (ADR-280), or why its worktree may not
    /// be made: one that is not approved is never replaced by git quietly.
    fn create_command(
        &self,
    ) -> impl Fn(&Path) -> Result<Option<WorktreeCommand>, String> + Send + use<> {
        let project_config = self.project_config.clone();
        move |project| match &project_config {
            Some(store) => worktree_commands::resolve(store, project, WorktreeStep::Create)
                .map_err(|_| CREATE_NOT_APPROVED.to_owned()),
            None => Ok(None),
        }
    }

    /// How `target` can come back; `None` while its checkout is there and can be
    /// worked in.
    pub(crate) async fn missing(&self, target: Target) -> Option<MissingWorktree> {
        let path = target.path.clone();
        // A restore under way has made the folder but not yet registered it, or has
        // not finished it.
        let under_way = || path.exists() && self.restoring.held(&path);
        if under_way() {
            return None;
        }
        let data_dir = self.data_dir.clone();
        let missing = tokio::task::spawn_blocking(move || {
            if let Some(found) = target.interrupted() {
                return Some(target.cut_short(&found));
            }
            target
                .is_missing()
                .then(|| plan(&target, &data_dir).describe(&target))
        })
        .await
        .ok()??;
        (!under_way()).then_some(missing)
    }

    /// What a thread that goes on in `target` has to do first. Changes nothing
    /// but the mark of a checkout that the person chose to use as it is.
    ///
    /// `target` is read under the hold on its path ([`Self::hold_folder`]),
    /// which is kept until the outcome is recorded: a thread that shares the
    /// folder then knows the new registration for its own.
    ///
    /// `choice` is what the person decided about what [`Self::missing`] offers.
    pub(crate) async fn look(
        &self,
        target: Target,
        choice: RestoreChoice,
        folder: FolderHold,
    ) -> Result<(Look, FolderHold), RestoreError> {
        let data_dir = self.data_dir.clone();
        inspect_folder(folder, move || {
            let commit = choice.commit.as_deref();
            if let Some(shown) = &choice.as_it_is {
                return target.use_as_it_is(shown).map_err(RestoreError::early);
            }
            if let Some(found) = target.interrupted() {
                return Err(RestoreError::Refused(target.cut_short(&found).into()));
            }
            if !target.is_missing() {
                return Ok(target.found().map_or(Look::There, Look::Found));
            }
            let plan = plan(&target, &data_dir);
            if !plan.comes_back(commit) {
                return Err(RestoreError::Refused(plan.describe(&target).into()));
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
    }

    /// Does what [`Self::look`] said has to begin, for a `target` that is
    /// recorded so. The hold comes back with it.
    pub(crate) async fn restore(
        &self,
        folder: FolderHold,
        target: Target,
        commit: Option<String>,
        stop: Option<&crate::threads::SetupStop>,
    ) -> Result<(Restored, FolderHold), RestoreError> {
        let admission = self.admit().map_err(RestoreError::early)?;
        let running = self.pending.running();
        let cancel = running.cancel.clone();
        let data_dir = self.data_dir.clone();
        let submodules = self.submodules();
        let create_command = self.create_command();
        if stop.is_some_and(crate::threads::SetupStop::stopped) {
            return Err(RestoreError::early("the checkout was cancelled".to_owned()));
        }
        let mut worker = tokio::task::spawn_blocking(crate::server::checked_worker(move || {
            // Held to the end even when nobody waits for the answer any more:
            // a shutdown and the next restore wait for the rollback.
            let (folder, _admission) = (folder, admission);
            let left = || target.interrupted().is_some();
            let created = restore_blocking(
                &target,
                commit.as_deref(),
                &data_dir,
                submodules,
                create_command,
                &cancel,
            )
            .map_err(|error| match error {
                RestoreError::Failed { error, branch, .. } => RestoreError::Failed {
                    error,
                    branch,
                    left: left(),
                },
                refused => refused,
            })?;
            let branch = Some(created.branch.clone());
            if cancel.is_cancelled() {
                let why = created.rollback_and_say();
                return Err(RestoreError::Failed {
                    error: format!("the checkout was cancelled{why}"),
                    branch,
                    left: left(),
                });
            }
            let known = ThreadCheckout {
                branch: branch.clone(),
                ..target.record()
            };
            // Whatever is there by now: only what this restore made is the
            // thread's, and goes into its record.
            let token = created.owner().unwrap_or_default();
            let (checkout, identity) = accepted(&target.path, &token, known).map_err(|error| {
                created.rollback();
                RestoreError::Failed {
                    error,
                    branch,
                    left: false,
                }
            })?;
            // The thread has owned this path all along.
            created.keep();
            let restored = Restored {
                checkout: ThreadCheckout {
                    restoring: None,
                    ..checkout
                },
                identity,
            };
            Ok((restored, folder))
        }));
        // Keep the folder hold and await the worker's normal rollback.
        let restored = match stop {
            Some(stop) => tokio::select! {
                result = &mut worker => result,
                () = stop.wait() => {
                    running.cancel.cancel();
                    worker.await
                }
            },
            None => worker.await,
        }
        .map_err(|error| RestoreError::early(format!("the checkout task failed: {error}")))??;
        drop(running);
        Ok(restored)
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
pub(super) fn project_folder(common: &Path) -> PathBuf {
    git::repo_of(common).unwrap_or_else(|| common.to_path_buf())
}

/// What git says about a removed worktree.
struct Plan {
    /// The branch it was on.
    branch: Option<String>,
    /// Whether git still has it registered.
    registered: bool,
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
            interrupted: None,
        }
    }
}

/// Reads whether `target` can be checked out again, changing nothing.
/// Blocking.
fn plan(target: &Target, data_dir: &Path) -> Plan {
    let mut plan = Plan {
        branch: target.branch.clone(),
        registered: false,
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
        Ok(_) => return Err(target.something_else()),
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
    plan.token = left.and_then(|(_, admin)| ownership::token_of(admin));
    let own = left.map(|(registration, _)| registration);
    let mut head = target.head.clone();
    if let Some(own) = own {
        plan.registered = true;
        // Written by every switch, so newer than the thread's record.
        plan.branch = own.branch().map(str::to_owned);
        if let git::Head::Detached(commit) = &own.head {
            head = Some(commit.clone());
        }
        if own.locked {
            return Err(format!(
                "git has it locked, so its files may only be somewhere else for now. If they are gone, run `git worktree unlock {}` in the repository",
                git::shell_word(path)
            ));
        }
        verify_no_operation(&snapshot, &listed)
            .and_then(|()| verify_missing_registration(common, own))
            .map_err(|reason| holds_work(path, &reason))?;
        if let Some((_, admin)) = left {
            ownership::registration_sign(admin).map_err(|reason| holds_work(path, &reason))?;
        }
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
        "git still keeps work from it ({reason}). To give that up, remove it in Settings → Worktrees, or run `git worktree remove --force {}` in the repository",
        git::shell_word(path)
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
/// the project in a folder checks its submodules out, and `create_command` which
/// command of its own makes its worktrees.
fn restore_blocking(
    target: &Target,
    commit: Option<&str>,
    data_dir: &Path,
    submodules: impl FnOnce(&Path) -> WorktreeSubmodules,
    create_command: impl FnOnce(&Path) -> Result<Option<WorktreeCommand>, String>,
    cancel: &crate::process_tree::Cancel,
) -> Result<CreatedWorktree, RestoreError> {
    let refused = |plan: Plan| RestoreError::Refused(plan.describe(target).into());
    // Looked at before the claim, which makes folders of its own.
    let before = plan(target, data_dir);
    if !before.comes_back(commit) {
        return Err(refused(before));
    }
    let project = project_folder(&target.common_dir);
    // A stranger's code runs nothing, and a command that is not approved stops
    // the restore before anything changed.
    let command = if target.foreign {
        None
    } else {
        create_command(&project).map_err(RestoreError::early)?
    };
    // `<location>/<project>/<branch>`, as for every checkout rein makes.
    let dest = target.path.clone();
    let Some((parent, location, project_name)) = folders_of(&dest) else {
        return Err(RestoreError::early(format!(
            "{} is not a folder rein puts worktrees in",
            dest.display()
        )));
    };
    let claim_lock =
        ClaimLock::acquire(location, project_name, &dest).map_err(RestoreError::early)?;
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
    crate::server::check_effect().map_err(|e| RestoreError::early(e.message))?;
    if target.restoring.is_some() {
        // The plan took an empty folder for an earlier restore's.
        let _ = std::fs::remove_dir(&dest);
    }
    // Only the thread's own registration, which the plan just found to hold
    // nothing; never a prune of the repository.
    if now.registered {
        ownership::forget(
            &target.common_dir,
            &dest,
            &|admin, in_place| target.is_theirs(admin, in_place),
            Content::Discarded,
            &|_| Ok(()),
        )
        .map_err(|refusal| RestoreError::early(refusal.to_string()))?;
    }
    let kept = branch.clone();
    let failed = |error| RestoreError::Failed {
        error,
        branch: Some(kept),
        left: false,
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
                submodules(&project)
            },
            create_command: command.as_ref(),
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
