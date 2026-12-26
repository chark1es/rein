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
//! a checkout whose files are not whole, if nobody put anything into it since,
//! and starts over. One whose files are whole stays, and only the steps that
//! were never done in it are done: the hook, or the setup if no agent was let
//! into it. Submodules that git did not finish are for the person to finish: rein
//! says how, and lets nobody work there until they are
//! ([`Target::verify_submodules`]).
//!
//! Nothing is taken from anyone: a path that exists is never written to, a
//! branch checked out elsewhere stays there, and a registration that still
//! holds work git would delete is left alone. Each of those is a refusal that
//! says what is in the way. Whose a checkout is, and whether one may go, is for
//! [`crate::worktrees::ownership`] to say.

use rein_protocol::{MissingWorktree, WorktreeRestore, WorktreeSubmodules};

use super::super::ownership::{
    Claimant, Minted, Standing, Unfinished, made_at, minted, unfinished_submodules,
};
use super::super::{
    OPERATION_STATE, branch_in_progress, branch_tip, own_admin_dirs, verify_missing_registration,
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
    /// Whether that restore owes only the project's setup.
    pub(crate) whole: bool,
    /// What stands in for the token in a row without it.
    minted: Option<Minted>,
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
                whole: checkout.whole,
                minted: checkout.minted,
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
            whole: false,
            // A thread that moved here got its id right after its worktree. For
            // any other, `worktrees.db` knows (`ThreadManager::note_minted`).
            minted: meta.moves.project.as_ref().and_then(|_| {
                Some(Minted {
                    from: meta.created_at.timestamp_millis(),
                    by: minted(meta.thread_id.as_str().rsplit('_').next()?)?,
                })
            }),
            foreign: meta.has_foreign_code(),
        })
    }

    fn claimant(&self) -> Claimant<'_> {
        Claimant {
            path: &self.path,
            common_dir: &self.common_dir,
            branch: self.branch.as_deref(),
            token: self.owner.as_deref(),
            restoring: self.restoring.as_deref(),
            minted: self.minted,
        }
    }

    /// The checkout at the thread's path, when it is the thread's and its files
    /// are whole.
    fn present(&self) -> Option<(Standing, git::CheckoutAt)> {
        self.claimant()
            .present()
            .filter(|(_, found)| !self.is_half_made(&found.admin))
    }

    /// Whether `admin` is what the unfinished restore registered before it was
    /// killed, and its files were never written to the end. Killed between
    /// git's registration and the token, only the folder's claim has that.
    fn is_half_made(&self, admin: &Path) -> bool {
        self.restoring.as_ref().is_some_and(|restoring| {
            !ownership::has_index(admin)
                && ownership::token_of(admin).map_or_else(
                    || claim_names_owner(&self.path, restoring),
                    |token| token == *restoring,
                )
        })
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
            whole: self.whole,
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
            whole: record.whole,
            minted: record.minted,
            ..self
        }
    }

    fn blocked(&self, reason: String) -> MissingWorktree {
        MissingWorktree {
            path: self.path.display().to_string(),
            branch: self.branch.clone(),
            restore: WorktreeRestore::Blocked { reason },
        }
    }

    /// Whether the checkout there is one that the restore `restoring` made and
    /// did not finish.
    fn is_unfinished(&self) -> bool {
        self.restoring.is_some()
            && self
                .present()
                .is_some_and(|(_, found)| ownership::token_of(&found.admin) == self.restoring)
    }

    /// Refuses a checkout whose restore was cut short before its submodules were
    /// done: an agent would find empty folders that look like real ones. What a
    /// killed git leaves of one cannot be told from what somebody does there
    /// since, so rein changes nothing, and the error has the way on. `mode` says
    /// how the project in a folder has its submodules checked out.
    fn verify_submodules(
        &self,
        mode: impl FnOnce(&Path) -> WorktreeSubmodules,
    ) -> Result<(), String> {
        // A stranger's code is made without them (ADR-266).
        if self.foreign
            || self.whole
            || !self.is_unfinished()
            || !self.path.join(".gitmodules").is_file()
        {
            return Ok(());
        }
        let mode = mode(&project_folder(&self.common_dir));
        if mode == WorktreeSubmodules::None {
            return Ok(());
        }
        let nested = mode == WorktreeSubmodules::Recursive;
        let unfinished = unfinished_submodules(&self.path, nested)?;
        if unfinished.is_empty() {
            return Ok(());
        }
        Err(format!(
            "that was cut short before its submodules were done, and rein leaves what is at {at} as it is. To finish it, {steps}. To start over, choose Remove anyway for it in Settings → Worktrees, which deletes everything in it",
            at = self.path.display(),
            steps = finishing(&unfinished, mode),
        ))
    }

    /// Removes what the restore `token` left when it was killed before its
    /// files were whole, unless somebody put something into it since. An error
    /// says what is in the way, and how to go on.
    fn clear_half_made(&self, token: &str) -> Result<(), String> {
        let dest = &self.path;
        let empty = std::fs::read_dir(dest).is_ok_and(|mut entries| entries.next().is_none());
        let half = git::checkout_at(dest).is_some_and(|found| self.is_half_made(&found.admin));
        if !empty && !half {
            return Ok(());
        }
        let Some((_, location, project)) = folders_of(dest) else {
            return Ok(());
        };
        let claim = ClaimLock::acquire(location, project, dest)?;
        if empty {
            // Made last thing before it was killed. Its registration, if there
            // is one, is dropped where the plan finds it.
            return match std::fs::remove_dir(dest) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    Err(format!("could not remove {}: {error}", dest.display()))
                }
                _ => Ok(()),
            };
        }
        ownership::remove(&Removal {
            path: dest,
            common_dir: &self.common_dir,
            token,
            claimed: claim.names(token),
            content: Content::Unfinished { ignored: true },
            running: &|| ownership::in_use(dest),
            before: &|_| Ok(()),
        })
        .map_err(|refusal| self.half_made_stays(&refusal))
    }

    /// Why a checkout that was cut short is neither cleared nor worked in, and
    /// what the person can do.
    fn half_made_stays(&self, refusal: &Refusal) -> String {
        let at = self.path.display();
        let then = match refusal {
            Refusal::Locked => {
                format!("Run `git worktree unlock {at}` in the repository if nothing needs it")
            }
            Refusal::InUse => "Close what has it open".to_owned(),
            _ => format!(
                "Move out what you need, then run `git worktree remove --force {at}` in the repository"
            ),
        };
        format!(
            "checking it out again was cut short, and what is at {at} was left: {refusal}. {then}"
        )
    }

    /// The record of the checkout at the thread's path, where that says more
    /// than the thread's own does: another one that stands in its place, which
    /// is the thread's on any branch from here on; or its own in a repository
    /// that was moved, or in a row without the token.
    fn found(&self) -> Option<Found> {
        let (standing, found) = self.present()?;
        let own = standing == Standing::Own;
        if own && self.owner.is_some() && found.common == git::norm(&self.common_dir) {
            return None;
        }
        Some(Found {
            admin: found.admin.clone(),
            own,
            checkout: ThreadCheckout {
                common_dir: found.common.display().to_string(),
                owner: Some(ownership::token_of(&found.admin).unwrap_or_else(new_token)),
                restoring: self.restoring.clone().filter(|_| own),
                whole: self.whole && own,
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
        let known = match (&self.owner, &self.branch, git::checkout_at(&self.path)) {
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
        self.claimant().standing(admin, in_place).is_some() || self.is_half_made(admin)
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
        let at = listed.display();
        Err(format!(
            "git has another worktree{on} registered at {at}, and its folder is missing too. If it is gone for good, run `git worktree remove {at}` in the repository"
        ))
    }
}

/// What a person does to finish `unfinished` submodules. A plain update is enough
/// once nothing is in git's way: with its `.git` there, git takes a submodule for
/// made, and a lock or a repository that a killed git left stops the next one.
fn finishing(unfinished: &[Unfinished], mode: WorktreeSubmodules) -> String {
    let mut steps = String::new();
    let in_the_way: Vec<String> = unfinished
        .iter()
        .flat_map(|submodule| &submodule.in_the_way)
        .map(|path| quoted(&path.display().to_string()))
        .collect();
    if !in_the_way.is_empty() {
        steps = format!(
            "move out what you need from {all} and delete {what}, then ",
            all = in_the_way.join(", "),
            what = if in_the_way.len() == 1 { "it" } else { "them" },
        );
    }
    // One in another that was made is made from there: from further out, git
    // would put the outer one back on the commit it is pinned to.
    let commands: Vec<String> = unfinished
        .chunk_by(|one, next| one.within == next.within)
        .map(|together| {
            let within = &together[0].within;
            let mut command = format!("git -C {}", quoted(&within.display().to_string()));
            for arg in submodule_args(within, mode) {
                command = format!("{command} {arg}");
            }
            command.push_str(" --");
            for submodule in together {
                let name = submodule.name.display().to_string();
                // In a pattern, `lib[1]` is `lib1` as well.
                let literal = name.starts_with(':') || name.contains(['*', '?', '[', '\\']);
                let magic = if literal { ":(literal)" } else { "" };
                command = format!("{command} {}", quoted(&format!("{magic}{name}")));
            }
            format!("`{command}`")
        })
        .collect();
    format!("{steps}run {}", commands.join(" and "))
}

/// `text` as one word of a command that a person copies into a shell.
fn quoted(text: &str) -> String {
    let plain =
        |c: char| c.is_alphanumeric() || "/._-+=:,@%".contains(c) || (cfg!(windows) && c == '\\');
    if !text.is_empty() && text.chars().all(plain) {
        text.to_owned()
    } else if cfg!(windows) {
        format!("\"{text}\"")
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    }
}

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
        restoring: None,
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

/// What [`WorktreeCreator::look`] found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Look {
    /// The thread's checkout is there.
    There,
    /// The thread's checkout is there, and is to be recorded first.
    Found(Found),
    /// There is something to restore, or to finish. The thread records this
    /// before [`WorktreeCreator::restore`] does it.
    Begin(ThreadCheckout),
}

/// A worktree that is back.
#[derive(Clone, Debug)]
pub(crate) struct Restored {
    pub(crate) path: PathBuf,
    pub(crate) checkout: ThreadCheckout,
    pub(crate) identity: WorktreeIdentity,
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

    /// The thread's record of what is checked out could not be written.
    pub(crate) fn not_recorded(error: &str) -> Self {
        Self::early(format!("the thread's record could not be written: {error}"))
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
    fn folder(&self, path: &Path) -> Arc<tokio::sync::Mutex<()>> {
        let mut folders = lock(&self.0);
        folders.retain(|_, folder| Arc::strong_count(folder) > 1);
        Arc::clone(folders.entry(path.to_path_buf()).or_default())
    }

    async fn hold(&self, path: &Path) -> FolderHold {
        self.folder(path).lock_owned().await
    }

    fn try_hold(&self, path: &Path) -> Option<FolderHold> {
        self.folder(path).try_lock_owned().ok()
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

    /// [`Self::hold_folder`], unless somebody has it.
    pub(crate) fn try_hold_folder(&self, path: &Path) -> Option<FolderHold> {
        self.restoring.try_hold(path)
    }

    /// How the project in a folder has its submodules checked out.
    pub(super) fn submodules(&self) -> impl Fn(&Path) -> WorktreeSubmodules + Send + use<> {
        let project_config = self.project_config.clone();
        move |project| {
            project_config
                .as_ref()
                .map(|store| ProjectWorktreeOptions::resolve(store, project).submodules)
                .unwrap_or_default()
        }
    }

    /// How `target` can come back; `None` while its checkout is there and can be
    /// worked in.
    pub(crate) async fn missing(&self, target: Target) -> Option<MissingWorktree> {
        let path = target.path.clone();
        let data_dir = self.data_dir.clone();
        let submodules = self.submodules();
        let missing = tokio::task::spawn_blocking(move || {
            if target.is_missing() {
                return Some(plan(&target, &data_dir).describe(&target));
            }
            let unfinished = target.verify_submodules(submodules).err()?;
            Some(target.blocked(unfinished))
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
        let submodules = self.submodules();
        // This daemon finished the checkout, and runs the setup now.
        let setting_up = target
            .restoring
            .as_ref()
            .is_some_and(|token| lock(&self.setting_up).contains(token));
        tokio::task::spawn_blocking(move || {
            if let Some(token) = target.restoring.as_ref().filter(|_| !setting_up) {
                if !target.whole {
                    target
                        .clear_half_made(token)
                        .and_then(|()| target.verify_submodules(submodules))
                        .map_err(|reason| RestoreError::Refused(target.blocked(reason)))?;
                }
                if target.is_unfinished() {
                    return Ok(Look::Begin(target.record()));
                }
            }
            if !target.is_missing() {
                return Ok(target.found().map_or(Look::There, Look::Found));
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
                whole: false,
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
        let submodules = self.submodules();
        let restored = tokio::task::spawn_blocking(move || {
            // Held to the end even when nobody waits for the answer any more:
            // a shutdown and the next restore wait for the rollback.
            let (folder, _admission) = (folder, admission);
            let created = if target.is_unfinished() {
                finish_blocking(&target, &cancel)?;
                None
            } else {
                let created =
                    restore_blocking(&target, commit.as_deref(), &data_dir, submodules, &cancel)?;
                if cancel.is_cancelled() {
                    let left = created.rollback_and_say();
                    return Err(RestoreError::Failed {
                        error: format!("the checkout was cancelled{left}"),
                        branch: Some(created.branch),
                    });
                }
                Some(created)
            };
            let branch = match &created {
                Some(created) => Some(created.branch.clone()),
                None => target.branch.clone(),
            };
            let token = created.as_ref().and_then(CreatedWorktree::owner);
            let token = token.or_else(|| target.restoring.clone());
            let known = ThreadCheckout {
                branch: branch.clone(),
                ..target.record()
            };
            // Whatever is there by now: only what this restore made is the
            // thread's, and goes into its record.
            let accepted = accepted(&target.path, &token.unwrap_or_default(), known);
            let (checkout, identity) = accepted.map_err(|error| {
                if let Some(created) = &created {
                    created.rollback();
                }
                RestoreError::Failed { error, branch }
            })?;
            if let Some(created) = created {
                // The thread has owned this path all along.
                created.keep();
            }
            let restored = Restored {
                checkout: ThreadCheckout {
                    restoring: target.restoring.clone(),
                    whole: true,
                    ..checkout
                },
                identity,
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
/// owed: the checkout hook, which may have been cut short. Nothing that somebody
/// may have used since is touched: no agent was let in, but a person may have
/// worked there. So the hook is left out on another branch or in the middle of a
/// merge, which are theirs. A stranger's code owes nothing: it comes back without
/// it (ADR-266).
fn finish_blocking(
    target: &Target,
    cancel: &crate::process_tree::Cancel,
) -> Result<(), RestoreError> {
    if target.whole {
        return Ok(());
    }
    let dest = &target.path;
    let token = target.restoring.as_deref().unwrap_or_default();
    tracing::info!(path = %dest.display(), "finishing a restore that was cut short");
    if target.foreign {
        // Killed before it was, or put there by an older daemon.
        return made_at(dest, token, false)
            .and_then(|found| git::hold(&found.admin))
            .map(|()| git::refresh_new_checkout(dest, CREATE_TIMEOUT))
            .map_err(RestoreError::early);
    }
    if let Some((_, found)) = target.present()
        && let Some(branch) = &target.branch
        && git::read_head(&found.admin.join("HEAD")) == git::Head::Branch(branch.clone())
        && OPERATION_STATE
            .iter()
            .all(|name| found.admin.join(name).symlink_metadata().is_err())
    {
        git::run_new_worktree_hook(&target.common_dir, dest, cancel, LONG_WRITE)
            .map_err(|error| RestoreError::early(long_step_error(CHECKOUT_STEP, error)))?;
    }
    #[cfg(test)]
    test_hooks::killed(dest, "hook repeated").map_err(RestoreError::early)?;
    // A hook takes its time, and somebody can put another checkout there meanwhile.
    made_at(dest, token, false).map_err(RestoreError::early)?;
    git::refresh_new_checkout(dest, CREATE_TIMEOUT);
    Ok(())
}

/// Checks the submodules out that a held checkout was made without (ADR-266).
/// `still_there` is asked before each clone, whether `dest` is that checkout.
///
/// One that was made since stays on whatever commit it is on. One that has
/// something in the way is not touched, as after a restore that was cut short:
/// the error says how a person finishes it.
pub(super) fn init_left_out_submodules(
    dest: &Path,
    mode: WorktreeSubmodules,
    still_there: &dyn Fn() -> Result<(), String>,
    cancel: &crate::process_tree::Cancel,
) -> Result<(), String> {
    if mode == WorktreeSubmodules::None || !dest.join(".gitmodules").is_file() {
        return Ok(());
    }
    let unfinished = unfinished_submodules(dest, mode == WorktreeSubmodules::Recursive)?;
    if unfinished.iter().any(|it| !it.in_the_way.is_empty()) {
        return Err(format!(
            "some submodules are there in part, and rein leaves them as they are. To finish them, {}",
            finishing(&unfinished, mode)
        ));
    }
    for together in unfinished.chunk_by(|one, next| one.within == next.within) {
        still_there()?;
        let names = together.iter().map(|submodule| submodule.name.as_path());
        init_submodules(&together[0].within, mode, names, cancel)?;
    }
    Ok(())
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
        Ok(_) => {
            // What a restore left half made is cleared before anything else.
            if let Some(found) = git::checkout_at(path)
                && target.is_half_made(&found.admin)
            {
                return Ok(WorktreeRestore::Ready);
            }
            return Err(target.something_else());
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
                path.display()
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
    submodules: impl FnOnce(&Path) -> WorktreeSubmodules,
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
