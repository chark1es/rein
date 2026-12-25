//! Whose a checkout is, and when rein may delete one (ADR-264).
//!
//! Two rules, each one function that every path asks:
//!
//! 1. **Adopt** ([`Claimant::standing`]). A folder, a branch or a registration
//!    is a thread's, or a subagent's, by the token rein wrote into git's record
//!    of it for them. Nothing else proves it: a link can lead a path to another
//!    checkout, and git gives a removed worktree's name to the next one called
//!    the same. A checkout that merely stands at the path, on the branch, can be
//!    gone on with; its files are not the ones that were left.
//! 2. **Delete** ([`may_delete`]). A checkout goes only when, right before, the
//!    token is still the one that was looked at, git holds no lock on it,
//!    nothing runs in it, and nothing in it could be lost. A look that fails
//!    counts against it. Whatever does not pass stays, with the reason.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::{
    HIDDEN_FILES, INCOMPLETE_SNAPSHOT, LOCKED, OPERATION_IN_PROGRESS, OPERATION_STATE, SUBMODULES,
    UNCOMMITTED, any_ref_contains, drop_registration, exact_registration, git, own_admin_dirs,
    trash, verify_missing_registration, verify_no_operation, verify_nothing_staged,
    worktree_remove_within,
};

/// How long each git read here may take.
const LIMIT: Duration = super::CLEAR_GIT_TIMEOUT;

/// How long removing one checkout in place may take: longer than a read, since
/// it deletes every file.
const REMOVE_LIMIT: Duration = Duration::from_secs(120);

/// The name of the file in a registration's admin dir that holds its token.
const OWNER_MARKER: &str = "rein-owner";

/// The same file as a 1.x daemon named it (ADR-066).
const LEGACY_OWNER_MARKER: &str = "h4rn-owner";

/// The token rein wrote into the registration `admin`. It goes with the
/// registration when git removes that, so another one that gets the same name
/// or folder does not have it.
pub(crate) fn token_of(admin: &Path) -> Option<String> {
    std::fs::read_to_string(admin.join(OWNER_MARKER))
        .or_else(|_| std::fs::read_to_string(admin.join(LEGACY_OWNER_MARKER)))
        .ok()
        .map(|token| token.trim().to_owned())
        .filter(|token| !token.is_empty())
}

/// Writes `token` into the registration `admin`, unless it has one: that is
/// somebody's.
pub(crate) fn mark(admin: &Path, token: &str) -> bool {
    use std::io::Write;
    if token_of(admin).is_some() {
        return false;
    }
    let written = std::fs::File::create(admin.join(OWNER_MARKER))
        .and_then(|mut file| file.write_all(token.as_bytes()));
    if let Err(error) = &written {
        tracing::warn!(%error, admin = %admin.display(), "could not mark a worktree registration");
    }
    written.is_ok()
}

/// When a thread's worktree was made, for a row from before its token was
/// recorded: from the moment the thread was asked for until rein noted the new
/// worktree, right after it made it.
///
/// A token says when it was minted, and one is minted per create. The claim of
/// a folder holds the token of the last create in it, and a create gets a
/// folder only once the one before it is gone. So a token that the claim of the
/// thread's folder names, minted in that time, is the one of the thread's own
/// create, wherever its registration is by now and on whatever branch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Minted {
    /// Milliseconds since the Unix epoch.
    pub from: i64,
    /// Milliseconds since the Unix epoch.
    pub by: i64,
}

impl Minted {
    /// The claim rules out an older token already, so a clock that was set back
    /// a little while the worktree was made does no harm. Nothing else rules
    /// out a newer one.
    const CLOCK: i64 = 2_000;

    fn holds(self, token: &str) -> bool {
        minted(token).is_some_and(|at| self.from - Self::CLOCK <= at && at <= self.by)
    }
}

/// The millisecond a UUID v7 was made.
pub(crate) fn minted(id: &str) -> Option<i64> {
    let (seconds, nanos) = uuid::Uuid::parse_str(id).ok()?.get_timestamp()?.to_unix();
    i64::try_from(seconds)
        .ok()?
        .checked_mul(1_000)?
        .checked_add(i64::from(nanos / 1_000_000))
}

/// Whoever says a checkout is theirs, with what rein recorded for them.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Claimant<'a> {
    /// The folder it is recorded at.
    pub(crate) path: &'a Path,
    /// The repository it was recorded in.
    pub(crate) common_dir: &'a Path,
    /// The branch it was recorded on.
    pub(crate) branch: Option<&'a str>,
    /// The token of their registration.
    pub(crate) token: Option<&'a str>,
    /// The token of a restore that began and is not finished.
    pub(crate) restoring: Option<&'a str>,
    /// What stands in for the token in a row from before it was recorded.
    pub(crate) minted: Option<Minted>,
}

/// How a registration is somebody's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Standing {
    /// The one rein made for them, wherever it is, on any branch, with or
    /// without its folder.
    Own,
    /// Another one at their path as it is written, in the recorded repository
    /// and on the recorded branch. They can go on in it, or have it made again
    /// when its folder is gone, but its files are not the ones they left.
    Replacement,
}

impl Claimant<'_> {
    /// **The one place that decides whose a registration is.** `in_place` says
    /// whether it names the path as it is written (see [`git::names`]). `None`
    /// means that it is another worktree: its folder is not worked in, its
    /// branch not recorded, and its registration not dropped.
    ///
    /// A few small reads and no git, so a status can ask.
    pub(crate) fn standing(&self, admin: &Path, in_place: bool) -> Option<Standing> {
        if let Some(token) = token_of(admin) {
            let recorded = [self.token, self.restoring].contains(&Some(token.as_str()));
            let made_for_them = || {
                self.token.is_none()
                    && self.minted.is_some_and(|made| made.holds(&token))
                    && super::create::claim_names_owner(self.path, &token)
            };
            if recorded || made_for_them() {
                return Some(Standing::Own);
            }
        }
        let branch = self.branch?;
        (in_place
            && git::common_of(admin) == Some(git::norm(self.common_dir))
            && git::read_head(&admin.join("HEAD")) == git::Head::Branch(branch.to_owned()))
        .then_some(Standing::Replacement)
    }

    /// The checkout at the path, when it is theirs.
    pub(crate) fn present(&self) -> Option<(Standing, git::CheckoutAt)> {
        let found = git::checkout_at(self.path)?;
        let standing = self.standing(&found.admin, found.in_place)?;
        Some((standing, found))
    }
}

/// Why a checkout was not deleted. Nothing was changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// It is not, or no longer, the one that was to go.
    NotTheirs(String),
    /// Git holds a lock on it.
    Locked,
    /// Something runs in it, or could for all rein can see.
    InUse,
    /// Something in it could be lost: why, and which files where they say it.
    Holds { reason: String, files: Vec<String> },
    /// Removing it failed.
    Failed(String),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotTheirs(why) | Self::Failed(why) => f.write_str(why),
            Self::Locked => f.write_str("git has it locked"),
            Self::InUse => f.write_str("something may still run in it"),
            Self::Holds { reason, files } => {
                f.write_str(reason)?;
                let shown = files.iter().take(3).map(String::as_str);
                let shown = shown.collect::<Vec<_>>().join(", ");
                match files.len() {
                    0 => Ok(()),
                    1..=3 => write!(f, " ({shown})"),
                    more => write!(f, " ({shown} and {} more)", more - 3),
                }
            }
        }
    }
}

/// How the checkout that is to go is told from another one.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Whose<'a> {
    /// By the token rein wrote for it. With `claimed`, the claim of its folder
    /// names the token as well: a create or restore that was killed between
    /// git's registration and the token left one without, which is known by
    /// that while there is no file in it yet.
    Token { token: &'a str, claimed: bool },
    /// A person picked it in Settings, when its registration had this token.
    /// One rein did not make has none.
    Picked(Option<&'a str>),
}

/// What may go with a checkout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Content {
    /// Nothing git would call work.
    Clean,
    /// Nothing but what rein's own unfinished create or restore put there:
    /// files that are as git writes them, some of them maybe missing, and
    /// submodules in the same state. With `ignored`, a file git ignores counts
    /// as somebody's.
    Unfinished { ignored: bool },
    /// Whatever it holds: a cancelled subagent's own work, or what a person
    /// confirmed to give up with **Remove anyway**.
    GivenUp,
}

/// One checkout that is to go, as it is now.
pub(crate) struct Delete<'a> {
    /// Its registration.
    pub(crate) admin: &'a Path,
    /// Where its files are.
    pub(crate) folder: &'a Path,
    pub(crate) whose: Whose<'a>,
    pub(crate) content: Content,
    /// Whether anything may run in it. A look that fails says yes.
    pub(crate) running: &'a dyn Fn() -> bool,
    /// Whether rein itself locked it for this removal.
    pub(crate) own_lock: bool,
}

/// **The one check before any checkout is deleted**, forced or not. Blocking.
///
/// `Ok` says whether git's plain `worktree remove` would do it: not when files
/// are missing or a submodule is checked out, which git counts as changes.
pub(crate) fn may_delete(ask: &Delete<'_>) -> Result<bool, Refusal> {
    ask.still_theirs()?;
    let plain = match ask.content {
        Content::GivenUp => false,
        Content::Clean => holds_nothing(ask.admin, ask.folder, None)?,
        Content::Unfinished { ignored } => holds_nothing(ask.admin, ask.folder, Some(ignored))?,
    };
    if (ask.running)() {
        return Err(Refusal::InUse);
    }
    // The looks above took their time.
    ask.still_theirs()?;
    Ok(plain)
}

impl Delete<'_> {
    /// The token, the folder and the lock, read again.
    pub(crate) fn still_theirs(&self) -> Result<(), Refusal> {
        let token = token_of(self.admin);
        let theirs = match self.whose {
            Whose::Token {
                token: wanted,
                claimed,
            } => match &token {
                Some(token) => token == wanted,
                None => claimed && !has_index(self.admin) && only_gitfile(self.folder),
            },
            Whose::Picked(picked) => self.admin.is_dir() && token.as_deref() == picked,
        };
        if !theirs {
            if let Whose::Token { claimed: true, .. } = self.whose
                && token.is_none()
                && !has_index(self.admin)
            {
                // Rein's, as far as the claim goes, and files that are not.
                let entries = std::fs::read_dir(self.folder).into_iter().flatten();
                let files = entries
                    .flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .filter(|name| name != ".git");
                return Err(Refusal::Holds {
                    reason: "it holds files that rein did not write".to_owned(),
                    files: files.collect(),
                });
            }
            return Err(Refusal::NotTheirs(
                match token {
                    Some(_) => "git's record of it is another worktree's",
                    None => "git's record of it does not have rein's mark",
                }
                .to_owned(),
            ));
        }
        // The registration can have been moved to another folder, and another
        // worktree be here. One that rein moved aside is told by its lock.
        let here = || {
            git::checkout_at(self.folder).is_some_and(|found| found.admin == git::norm(self.admin))
        };
        if !self.own_lock && !here() {
            return Err(Refusal::NotTheirs(
                "git's record of it is about another folder now".to_owned(),
            ));
        }
        let lock = self.admin.join("locked");
        match lock.symlink_metadata() {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            _ if self.own_lock && trash::is_own_lock(&lock) => Ok(()),
            _ => Err(Refusal::Locked),
        }
    }
}

/// Whether a program works in `dir`. One of rein's own short git reads there
/// is over by the next look.
pub(crate) fn in_use(dir: &Path) -> bool {
    (0..5).all(|look| {
        if look > 0 {
            std::thread::sleep(Duration::from_millis(50));
        }
        trash::in_use_by_process(dir)
    })
}

/// A checkout rein made and is to remove from its place.
pub(crate) struct Removal<'a> {
    pub(crate) path: &'a Path,
    /// The repository, for a registration whose folder is gone.
    pub(crate) common_dir: &'a Path,
    pub(crate) token: &'a str,
    /// See [`Whose::Token`].
    pub(crate) claimed: bool,
    pub(crate) content: Content,
    pub(crate) running: &'a dyn Fn() -> bool,
    /// Runs once every check passed, before anything is deleted, with the
    /// registration that is about to go.
    pub(crate) before: &'a dyn Fn(&Path) -> Result<(), String>,
}

/// Removes a checkout rein made, with its registration, once [`may_delete`]
/// allows it; what is left of one whose folder is gone, too. `Ok` means nothing
/// of it is there any more. Blocking.
pub(crate) fn remove(ask: &Removal<'_>) -> Result<(), Refusal> {
    let path = ask.path;
    let left_behind = || {
        let theirs = |admin: &Path, _: bool| match token_of(admin) {
            Some(token) => token == ask.token,
            None => ask.claimed && !has_index(admin),
        };
        let given_up = ask.content == Content::GivenUp;
        forget(ask.common_dir, path, &theirs, given_up, ask.before)
    };
    match path.symlink_metadata() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return left_behind(),
        Err(error) => return Err(Refusal::Failed(format!("could not look at it: {error}"))),
        Ok(_) => {}
    }
    let Some(found) = git::checkout_at(path) else {
        // The folder a create or restore made before git ran, or emptied last.
        if ask.claimed && std::fs::remove_dir(path).is_ok() {
            return left_behind();
        }
        return Err(Refusal::NotTheirs(
            "what is there is not a checkout of its repository".to_owned(),
        ));
    };
    let delete = Delete {
        admin: &found.admin,
        folder: path,
        whose: Whose::Token {
            token: ask.token,
            claimed: ask.claimed,
        },
        content: ask.content,
        running: ask.running,
        own_lock: false,
    };
    let plain = may_delete(&delete)?;
    (ask.before)(&found.admin).map_err(Refusal::Failed)?;
    delete.still_theirs()?;
    if !has_index(&found.admin) && only_gitfile(path) {
        // Nothing was checked out: taken apart by hand, since an emptied
        // folder goes only while nobody put anything into it.
        let gitfile = path.join(".git");
        let link = std::fs::read(&gitfile).map_err(failed)?;
        std::fs::remove_file(&gitfile).map_err(failed)?;
        if let Err(error) = std::fs::remove_dir(path) {
            let _ = std::fs::write(&gitfile, link);
            return Err(failed(error));
        }
        return drop_registration(&found.common, &git::norm_listed(path)).map_err(Refusal::Failed);
    }
    worktree_remove_within(&found.common, path, !plain, REMOVE_LIMIT)
        .map_err(|error| Refusal::Failed(format!("git would not remove it: {error}")))
}

fn failed(error: std::io::Error) -> Refusal {
    Refusal::Failed(format!("could not remove it: {error}"))
}

/// **The one way a registration is dropped** whose folder is gone: exactly the
/// one at `path`, once `theirs` says so of it (its admin dir, and whether it
/// names the path as it is written), and never a prune of the repository. A
/// lock keeps it, and so does work it still holds, unless that is `settled`.
/// Blocking.
pub(crate) fn forget(
    common_dir: &Path,
    path: &Path,
    theirs: &dyn Fn(&Path, bool) -> bool,
    settled: bool,
    before: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<(), Refusal> {
    let snapshot = git::registrations(common_dir).map_err(Refusal::Failed)?;
    let listed = git::norm_listed(path);
    let Some(own) = exact_registration(&snapshot, &listed) else {
        return if snapshot.complete {
            Ok(())
        } else {
            Err(Refusal::Failed(INCOMPLETE_SNAPSHOT.to_owned()))
        };
    };
    let admins = own_admin_dirs(
        &snapshot,
        &listed,
        "git's record of a worktree there could not be read",
    )
    .map_err(Refusal::Failed)?;
    // Git drops one by its path, so two that name it are not told apart.
    let [admin] = admins else {
        return Err(Refusal::NotTheirs(
            "git has more than one worktree registered there".to_owned(),
        ));
    };
    let is_theirs = || theirs(admin, git::names(admin, path) == Some(true));
    if !is_theirs() {
        return Err(Refusal::NotTheirs(
            "git has another worktree registered there".to_owned(),
        ));
    }
    if own.locked {
        return Err(Refusal::Locked);
    }
    if !settled {
        verify_no_operation(&snapshot, &listed)
            .and_then(|()| verify_missing_registration(common_dir, own))
            .and_then(|()| verify_nothing_staged(&snapshot, &listed, own))
            .map_err(|reason| Refusal::Holds {
                reason,
                files: Vec::new(),
            })?;
    }
    before(admin).map_err(Refusal::Failed)?;
    if !is_theirs() {
        return Err(Refusal::NotTheirs(
            "git's record of it is another worktree's now".to_owned(),
        ));
    }
    drop_registration(common_dir, &listed).map_err(|error| {
        if error == LOCKED {
            Refusal::Locked
        } else {
            Refusal::Failed(error)
        }
    })
}

/// Whether git wrote an index for the checkout `admin`: a checkout writes it
/// last, so without one its files are not whole.
pub(crate) fn has_index(admin: &Path) -> bool {
    !matches!(
        admin.join("index").symlink_metadata(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound
    )
}

/// Whether `folder` holds its `.git` file and nothing else.
pub(crate) fn only_gitfile(folder: &Path) -> bool {
    let gitfile = folder.join(".git");
    gitfile.symlink_metadata().is_ok_and(|meta| meta.is_file())
        && std::fs::read_dir(folder).is_ok_and(|mut entries| {
            entries.all(|entry| entry.is_ok_and(|entry| entry.path() == gitfile))
        })
}

/// Refuses a checkout that holds anything which would be lost with it.
///
/// With `unfinished` `None`, git's own check, with what it leaves out: a file
/// hidden from `status`, one in the folder of a submodule that is not checked
/// out, an unfinished operation, commits on no branch.
///
/// With `unfinished`, the same for what rein's own create or restore left:
/// files may be missing, and a submodule may be checked out if all of it came
/// from its remote. A checkout without an index is compared with what git would
/// have written. `Some(true)` counts ignored files, too.
///
/// `Ok` says whether git would call it clean as well.
fn holds_nothing(admin: &Path, folder: &Path, unfinished: Option<bool>) -> Result<bool, Refusal> {
    let holds = |reason: &str| Refusal::Holds {
        reason: reason.to_owned(),
        files: Vec::new(),
    };
    let unknown = |error: String| {
        if git::timed_out(&error) {
            holds(&error)
        } else {
            tracing::debug!(%error, folder = %folder.display(), "git could not look at a checkout to remove");
            holds("could not check for uncommitted changes")
        }
    };
    let started = OPERATION_STATE.iter().any(|name| {
        !matches!(
            admin.join(name).symlink_metadata(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound
        )
    });
    if started {
        return Err(holds(OPERATION_IN_PROGRESS));
    }
    let scratch;
    let index = if has_index(admin) {
        None
    } else if unfinished.is_none() {
        return Err(holds(UNCOMMITTED));
    } else if only_gitfile(folder) {
        return Ok(false);
    } else {
        scratch = tempfile::tempdir().map_err(|error| unknown(error.to_string()))?;
        let index = scratch.path().join("index");
        git::run_through(admin, folder, Some(&index), &["read-tree", "HEAD"], LIMIT)
            .map_err(unknown)?;
        Some(index)
    };
    let index = index.as_deref();
    let read = |args: &[&str]| git::run_through(admin, folder, index, args, LIMIT);

    // First, since the status of a checkout that was moved aside cannot look into
    // a submodule.
    let mut submodules = false;
    let out = read(&["ls-files", "-s", "-z"]).map_err(unknown)?;
    for (name, pinned) in git::pinned_submodules(&out) {
        let inside = folder.join(&name);
        match std::fs::read_dir(&inside) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(unknown(error.to_string())),
            Ok(mut entries) => {
                if inside.join(".git").symlink_metadata().is_ok() {
                    submodules = true;
                    if let Some(ignored) = unfinished {
                        submodule_holds_nothing(&inside, &pinned, ignored)?;
                    }
                } else if entries.next().is_some() {
                    // Git looks into no submodule that is not checked out.
                    return Err(Refusal::Holds {
                        reason: UNCOMMITTED.to_owned(),
                        files: vec![name.display().to_string()],
                    });
                }
            }
        }
    }
    submodules |= admin.join("modules").is_dir();
    if submodules && unfinished.is_none() {
        return Err(holds(SUBMODULES));
    }

    let mut status = vec!["status", "--porcelain", "-z", "--untracked-files=all"];
    if unfinished.is_some() {
        // Submodules were looked at one by one above.
        status.push("--ignore-submodules=all");
        if !git::index_matches(admin, "HEAD", LIMIT).map_err(unknown)? {
            return Err(holds(super::STAGED_CHANGES));
        }
    } else {
        status.push("--ignore-submodules=none");
    }
    if unfinished == Some(true) {
        status.push("--ignored=matching");
    }
    let mut missing = false;
    let mut files = Vec::new();
    let out = read(&status).map_err(unknown)?;
    let mut records = out.split(|byte| *byte == 0);
    while let Some(record) = records.next() {
        let [x, y, b' ', name @ ..] = record else {
            continue;
        };
        if matches!(x, b'R' | b'C') {
            // Followed by the name it had.
            records.next();
        }
        if unfinished.is_some() && (*x, *y) == (b' ', b'D') {
            missing = true;
        } else {
            files.push(String::from_utf8_lossy(name).into_owned());
        }
    }
    if !files.is_empty() {
        return Err(Refusal::Holds {
            reason: UNCOMMITTED.to_owned(),
            files,
        });
    }
    if index.is_none() {
        let out = read(&["ls-files", "-v", "-z"]).map_err(unknown)?;
        if git::hidden_in(&out, folder).is_some() {
            return Err(holds(HIDDEN_FILES));
        }
    }

    if let git::Head::Detached(commit) = git::read_head(&admin.join("HEAD"))
        && let Some(common) = git::common_of(admin)
        && !any_ref_contains(&common, &commit).map_err(unknown)?
    {
        return Err(holds("detached HEAD has commits on no branch"));
    }
    Ok(index.is_none() && !missing && !submodules)
}

/// [`holds_nothing`] for a submodule in an unfinished checkout, pinned to
/// `pinned`: every commit in it must be its remote's, too, since its own
/// repository goes with the worktree.
fn submodule_holds_nothing(folder: &Path, pinned: &str, ignored: bool) -> Result<(), Refusal> {
    let within = |refusal: Refusal| match refusal {
        Refusal::Holds { reason, files } => Refusal::Holds {
            reason: format!("its submodule {} {reason}", folder.display()),
            files,
        },
        other => other,
    };
    let lost = |reason: &str| {
        within(Refusal::Holds {
            reason: reason.to_owned(),
            files: Vec::new(),
        })
    };
    let Some(admin) = git::gitfile_target(&folder.join(".git")) else {
        return Err(lost("is a repository of its own"));
    };
    if only_gitfile(folder) && !has_index(&admin) {
        return Ok(());
    }
    let own = git::run_through(
        &admin,
        folder,
        None,
        &[
            "rev-list",
            "--ignore-missing",
            "--max-count=1",
            "HEAD",
            "--all",
            "--not",
            "--remotes",
            pinned,
        ],
        LIMIT,
    )
    .map_err(|error| lost(&format!("could not be read ({error})")))?;
    if !own.trim_ascii().is_empty() {
        return Err(lost("has commits of its own"));
    }
    holds_nothing(&admin, folder, Some(ignored))
        .map(drop)
        .map_err(within)
}

/// The submodules of the checkout at `folder` that were never checked out: each
/// with the checkout that it is directly in. One that was is not looked for,
/// whatever commit it is on by now, only into, with `nested`. An error names
/// one that was cut short with files in it.
pub(crate) fn unmade_submodules(
    folder: &Path,
    nested: bool,
) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    let out = git::run_bytes_with_timeout(folder, ["ls-files", "-s", "-z"], LIMIT)?;
    let mut unmade = Vec::new();
    for (name, _) in git::pinned_submodules(&out) {
        let inside = folder.join(&name);
        let empty = match std::fs::read_dir(&inside) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
            Err(error) => return Err(format!("could not read {}: {error}", inside.display())),
            Ok(mut entries) => entries.next().is_none(),
        };
        let Some(admin) = git::gitfile_target(&inside.join(".git")) else {
            // Files where git would put the submodule are somebody's.
            if empty {
                unmade.push((folder.to_path_buf(), name));
            }
            continue;
        };
        if has_index(&admin) {
            if nested {
                unmade.extend(unmade_submodules(&inside, true)?);
            }
        } else if only_gitfile(&inside) {
            unmade.push((folder.to_path_buf(), name));
        } else {
            return Err(format!(
                "the checkout of the submodule {at} was cut short, and it holds files. Move out what you need and remove the folder {at}",
                at = inside.display()
            ));
        }
    }
    Ok(unmade)
}

#[cfg(test)]
mod tests;
