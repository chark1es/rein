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
//! 2. **Delete** ([`may_delete`], and [`forget`] for a registration whose folder
//!    is gone). Rein removes something by itself only when, right before, nothing
//!    at all speaks against it: it is still the one that was looked at, git holds
//!    no lock on it, nothing runs in it, git finds no work in it, and there is
//!    [`no_sign`] of anything git would not say. Rein does not judge whether what
//!    a sign points at is safe elsewhere. A look that fails is a sign too.
//!    Whatever does not pass stays, with the reason.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::{
    HIDDEN_FILES, INCOMPLETE_SNAPSHOT, LOCKED, OPERATION_IN_PROGRESS, OPERATION_STATE, SUBMODULES,
    UNCOMMITTED, any_ref_contains, drop_registration, exact_registration, git, nested_checkout,
    nested_scan_limit, own_admin_dirs, trash, verify_missing_registration, verify_no_operation,
    verify_nothing_staged, worktree_remove_within,
};
use crate::thread_move_git::Snapshot;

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

/// What tells the registration `admin` from every other one, those included that
/// had its name, folder or branch before or get them later, and whether or not
/// rein made it. Opaque: it goes to a client with what a person is shown, and
/// comes back with what they decide about that.
///
/// Git writes `commondir` once, when it adds a worktree, and never again.
pub(crate) fn identity(admin: &Path) -> Option<String> {
    let made = admin.join("commondir").symlink_metadata().ok()?;
    let at = made.modified().ok()?;
    let at = at.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
    let mut hash = blake3::Hasher::new();
    hash.update(&trash::identity_bytes(&made));
    hash.update(&at.to_le_bytes());
    for text in [
        admin.as_os_str().as_encoded_bytes(),
        token_of(admin).unwrap_or_default().as_bytes(),
    ] {
        hash.update(&text.len().to_le_bytes());
        hash.update(text);
    }
    Some(hash.finalize().to_hex().to_string())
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

/// The checkout at `path`, when it is still the one that rein wrote `token` for.
///
/// **What every create and restore asks after each step of git's**: a hook or a
/// clone takes minutes, and somebody can put another checkout, or a plain
/// folder, at the path meanwhile. Nothing is done in that one, and nothing about
/// it recorded.
///
/// With `foreign` its code is a stranger's, and the mark that holds it back is
/// looked at together with the token (ADR-266).
pub(crate) fn made_at(path: &Path, token: &str, foreign: bool) -> Result<git::CheckoutAt, String> {
    let found = git::checkout_at(path)
        .filter(|found| token_of(&found.admin).as_deref() == Some(token))
        .ok_or_else(|| {
            format!(
                "something else took the place of the worktree at {} while it was made, and was left as it is",
                path.display()
            )
        })?;
    if foreign && !git::is_marked(&found.admin) {
        return Err(format!(
            "the worktree at {} lost the mark that holds a fork's code back while it was made",
            path.display()
        ));
    }
    Ok(found)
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
    /// A person picked it in Settings, when its registration had this
    /// [`identity`]. `None` when that could not be read then.
    Picked(Option<&'a str>),
}

/// What may go with a checkout. Only [`Content::GivenUp`] goes against a sign
/// ([`no_sign`]).
#[derive(Clone, Copy, Debug)]
pub(crate) enum Content<'a> {
    /// Nothing git would call work.
    Clean,
    /// Nothing but what rein's own unfinished create or restore put there:
    /// files that are as git writes them, some of them maybe missing. With
    /// `ignored`, a file git ignores counts as somebody's.
    Unfinished { ignored: bool },
    /// The same, or all of what a move from another computer wrote there, which
    /// is still on that computer.
    Moved(&'a Snapshot),
    /// Whatever git knows of: the own work of a subagent that was cancelled
    /// before it answered, or what a restore just looked through.
    Discarded,
    /// All of it: a person confirmed that with **Remove anyway**.
    GivenUp,
}

/// One checkout that is to go, as it is now.
pub(crate) struct Delete<'a> {
    /// Its registration.
    pub(crate) admin: &'a Path,
    /// Where git has it registered.
    pub(crate) path: &'a Path,
    /// Where its files are: there, unless rein moved it aside.
    pub(crate) folder: &'a Path,
    pub(crate) whose: Whose<'a>,
    pub(crate) content: Content<'a>,
    /// Whether anything may run in it. A look that fails says yes.
    pub(crate) running: &'a dyn Fn() -> bool,
    /// Whether rein itself locked it for this removal.
    pub(crate) own_lock: bool,
}

/// **The one check before any checkout is deleted**, forced or not. Blocking.
///
/// `Ok` says whether git's plain `worktree remove` would do it: not when files
/// are missing, which git counts as changes.
pub(crate) fn may_delete(ask: &Delete<'_>) -> Result<bool, Refusal> {
    ask.still_theirs()?;
    if !matches!(ask.content, Content::GivenUp) {
        no_sign(ask.admin, ask.path, Some(ask.folder))?;
    }
    let plain = match ask.content {
        Content::Clean => holds_nothing(ask.admin, ask.folder, None)?,
        Content::Unfinished { ignored } => holds_nothing(ask.admin, ask.folder, Some(ignored))?,
        Content::Moved(written) => {
            !written.is_all_of(ask.folder) && holds_nothing(ask.admin, ask.folder, Some(false))?
        }
        Content::Discarded | Content::GivenUp => false,
    };
    if (ask.running)() {
        return Err(Refusal::InUse);
    }
    // The looks above took their time.
    ask.still_theirs()?;
    Ok(plain)
}

/// **The one look for a sign that a checkout holds something git's own checks
/// do not see**, before anything goes that nobody gave up. `path` is where git
/// has it registered, and `folder` where its files are; `None` when they are
/// gone, and only the registration `admin` is to go.
///
/// A sign is what only the registration holds ([`registration_sign`]); a file git
/// was told not to look at; any other repository or worktree inside, in an ignored
/// folder too; and whatever could not be read, or not in time.
fn no_sign(admin: &Path, path: &Path, folder: Option<&Path>) -> Result<(), Refusal> {
    let sign = |reason: String| Refusal::Holds {
        reason,
        files: Vec::new(),
    };
    registration_sign(admin).map_err(sign)?;
    let Some(folder) = folder else {
        return Ok(());
    };
    if has_index(admin) {
        let out = git::run_through(admin, folder, None, &["ls-files", "-v", "-z"], LIMIT)
            .map_err(|error| unknown(folder, &error))?;
        if git::hidden_in(&out, folder).is_some() {
            return Err(sign(HIDDEN_FILES.to_owned()));
        }
    }
    if let Some(inner) = nested_checkout(folder, None, nested_scan_limit()).map_err(sign)? {
        let at = match inner.at.strip_prefix(folder) {
            Ok(below) => path.join(below),
            Err(_) => inner.at,
        };
        let what = if inner.bare {
            "a bare git repository"
        } else {
            "another git checkout"
        };
        return Err(sign(format!("contains {what} at {}", at.display())));
    }
    // One whose own folder is away just now, too.
    let common = git::common_of(admin).ok_or_else(|| sign(INCOMPLETE_SNAPSHOT.to_owned()))?;
    match git::registered_inside(&common, &git::norm_listed(path), LIMIT).map_err(sign)? {
        Some(inner) => Err(sign(format!(
            "contains another worktree at {}",
            inner.display()
        ))),
        None => Ok(()),
    }
}

/// Why the registration `admin` is not dropped, with its folder or without:
/// something is in it that git keeps nowhere else and that `git worktree remove`
/// takes along without a word. ADR-264 lists the rest of what is only there, and
/// why it may go.
pub(crate) fn registration_sign(admin: &Path) -> Result<(), String> {
    if keeps_submodules(admin) {
        return Err(SUBMODULES.to_owned());
    }
    match private_ref(admin) {
        Ok(None) => Ok(()),
        Ok(Some(name)) => Err(format!("{PRIVATE_REF} {name}")),
        Err(error) if git::timed_out(&error) => Err(error),
        Err(error) => {
            tracing::debug!(%error, admin = %admin.display(), "could not read a worktree's own refs");
            Err("could not read the refs it has of its own".to_owned())
        }
    }
}

/// How the reason for a [`private_ref`] begins.
const PRIVATE_REF: &str = "has a ref of its own:";

/// The refs git itself writes for each worktree: where `HEAD` is and was, what was
/// fetched, and an operation, which has a check of its own ([`OPERATION_STATE`]).
const GITS_OWN_REFS: [&str; 11] = [
    "HEAD",
    "ORIG_HEAD",
    "FETCH_HEAD",
    "MERGE_HEAD",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "REBASE_HEAD",
    "BISECT_HEAD",
    "BISECT_EXPECTED_REV",
    "AUTO_MERGE",
    "NOTES_MERGE_REF",
];

/// A ref that only the worktree `admin` has, and that somebody made or git keeps
/// work under: `refs/worktree`, `refs/bisect` and `refs/rewritten` are not shared
/// (git-worktree, "Refs"), and neither is a name like `WIP_HEAD` directly in the
/// git dir, nor the autostash of a merge.
fn private_ref(admin: &Path) -> Result<Option<String>, String> {
    let mut args = vec!["--git-dir=.", "for-each-ref", "--format=%(refname)"];
    let table = !is_gone(&admin.join("reftable"));
    if table {
        // There, no file tells of the ones directly in the git dir. Every git that
        // knows the format has this option.
        args.push("--include-root-refs");
    } else {
        args.extend(["refs/worktree", "refs/bisect", "refs/rewritten"]);
    }
    let (out, warned) = git::run_capture_with_timeout(admin, args, LIMIT)?;
    if !warned.is_empty() {
        return Err(warned);
    }
    let mut names: Vec<String> = out.lines().map(str::to_owned).collect();
    if !table {
        for entry in std::fs::read_dir(admin).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            names.extend(entry.file_name().into_string());
        }
    }
    Ok(names.into_iter().find(|name| {
        ["refs/worktree/", "refs/bisect/", "refs/rewritten/"]
            .iter()
            .any(|own| name.starts_with(own))
            || ["MERGE_AUTOSTASH", "NOTES_MERGE_PARTIAL"].contains(&name.as_str())
            || (!name.contains('/')
                && name.ends_with("_HEAD")
                && !GITS_OWN_REFS.contains(&name.as_str()))
    }))
}

/// Whether the registration `admin` holds the repository of a submodule. Its
/// commits may be nowhere else.
///
/// The folders above a repository alone are none: git makes those of
/// `vendor/lib` before it clones, and leaves `vendor` when the clone fails.
fn keeps_submodules(admin: &Path) -> bool {
    fn holds(dir: &Path) -> std::io::Result<bool> {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir()
                || entry.file_name() == "objects"
                || holds(&entry.path())?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
    holds(&admin.join("modules"))
        .unwrap_or_else(|error| error.kind() != std::io::ErrorKind::NotFound)
}

/// Removes the folders that a failed clone leaves in the registration `admin`,
/// which git takes for submodules. Only empty ones go.
pub(crate) fn drop_empty_modules(admin: &Path) {
    fn drop_empty(dir: &Path) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                drop_empty(&entry.path());
            }
        }
        let _ = std::fs::remove_dir(dir);
    }
    drop_empty(&admin.join("modules"));
}

/// The refusal of a checkout that git could not look at.
fn unknown(folder: &Path, error: &str) -> Refusal {
    let reason = if git::timed_out(error) {
        error
    } else {
        tracing::debug!(%error, folder = %folder.display(), "git could not look at a checkout to remove");
        "could not check for uncommitted changes"
    };
    Refusal::Holds {
        reason: reason.to_owned(),
        files: Vec::new(),
    }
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
            Whose::Picked(picked) => picked.is_some() && identity(self.admin).as_deref() == picked,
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
    pub(crate) content: Content<'a>,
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
        forget(ask.common_dir, path, &theirs, ask.content, ask.before)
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
        path,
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
    drop_empty_modules(&found.admin);
    worktree_remove_within(&found.common, path, !plain, REMOVE_LIMIT)
        .map_err(|error| Refusal::Failed(format!("git would not remove it: {error}")))
}

fn failed(error: std::io::Error) -> Refusal {
    Refusal::Failed(format!("could not remove it: {error}"))
}

/// **The one way a registration is dropped** whose folder is gone: exactly the
/// one at `path`, once `theirs` says so of it (its admin dir, and whether it
/// names the path as it is written), and never a prune of the repository. It
/// obeys the same rule as a checkout ([`may_delete`]): a lock keeps it, and so
/// does whatever `content` does not let go. A folder that is back keeps it
/// always. All but git's own reads is asked again right before. Blocking.
pub(crate) fn forget(
    common_dir: &Path,
    path: &Path,
    theirs: &dyn Fn(&Path, bool) -> bool,
    content: Content<'_>,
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
    let may_go = || {
        if !theirs(admin, git::names(admin, path) == Some(true)) {
            return Err(Refusal::NotTheirs(
                "git has another worktree registered there".to_owned(),
            ));
        }
        if !is_gone(&admin.join("locked")) {
            return Err(Refusal::Locked);
        }
        if !matches!(content, Content::GivenUp) {
            no_sign(admin, path, None)?;
        }
        if !is_gone(path) {
            return Err(Refusal::Failed(FOLDER_IS_BACK.to_owned()));
        }
        Ok(())
    };
    may_go()?;
    if !matches!(content, Content::Discarded | Content::GivenUp) {
        verify_no_operation(&snapshot, &listed)
            .and_then(|()| verify_missing_registration(common_dir, own))
            .and_then(|()| verify_nothing_staged(&snapshot, &listed, own))
            .map_err(|reason| Refusal::Holds {
                reason,
                files: Vec::new(),
            })?;
    }
    before(admin).map_err(Refusal::Failed)?;
    may_go()?;
    drop_registration(common_dir, &listed).map_err(|error| {
        if error == LOCKED {
            Refusal::Locked
        } else {
            Refusal::Failed(error)
        }
    })
}

/// Why a registration is not dropped whose folder came back.
pub(crate) const FOLDER_IS_BACK: &str = "its folder is there again";

/// Whether nothing at all is at `path`, for sure.
fn is_gone(path: &Path) -> bool {
    matches!(
        path.symlink_metadata(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound
    )
}

/// Whether git wrote an index for the checkout `admin`: a checkout writes it
/// last, so without one its files are not whole.
pub(crate) fn has_index(admin: &Path) -> bool {
    !is_gone(&admin.join("index"))
}

/// Whether `folder` holds its `.git` file and nothing else.
pub(crate) fn only_gitfile(folder: &Path) -> bool {
    let gitfile = folder.join(".git");
    gitfile.symlink_metadata().is_ok_and(|meta| meta.is_file())
        && std::fs::read_dir(folder).is_ok_and(|mut entries| {
            entries.all(|entry| entry.is_ok_and(|entry| entry.path() == gitfile))
        })
}

/// Refuses a checkout that holds what git would call work, for one with
/// [`no_sign`] of anything else.
///
/// With `unfinished` `None`, git's own check, with what it leaves out: files in
/// the folder of a submodule that is not checked out, an unfinished operation,
/// commits on no branch.
///
/// With `unfinished`, the same for what rein's own create or restore left:
/// files may be missing. A checkout without an index is compared with what git
/// would have written. `Some(true)` counts ignored files, too.
///
/// `Ok` says whether git would call it clean as well.
fn holds_nothing(admin: &Path, folder: &Path, unfinished: Option<bool>) -> Result<bool, Refusal> {
    let holds = |reason: &str| Refusal::Holds {
        reason: reason.to_owned(),
        files: Vec::new(),
    };
    let unknown = |error: String| unknown(folder, &error);
    if OPERATION_STATE
        .iter()
        .any(|name| !is_gone(&admin.join(name)))
    {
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

    // Git looks into no submodule that is not checked out.
    let out = read(&["ls-files", "-s", "-z"]).map_err(unknown)?;
    for (name, _) in git::pinned_submodules(&out) {
        let empty = match std::fs::read_dir(folder.join(&name)) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
            Err(error) => return Err(unknown(error.to_string())),
            Ok(mut entries) => entries.next().is_none(),
        };
        if !empty {
            return Err(Refusal::Holds {
                reason: UNCOMMITTED.to_owned(),
                files: vec![name.display().to_string()],
            });
        }
    }

    let mut status = vec!["status", "--porcelain", "-z", "--untracked-files=all"];
    if unfinished.is_some() {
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

    let detached = if is_gone(&admin.join("reftable")) {
        match git::read_head(&admin.join("HEAD")) {
            git::Head::Detached(commit) => Some(commit),
            _ => None,
        }
    } else {
        // There, the file `HEAD` is the same for every worktree.
        let format = "--format=%(objectname) %(symref)";
        let head =
            read(&["for-each-ref", "--include-root-refs", format, "HEAD"]).map_err(unknown)?;
        let head = String::from_utf8_lossy(&head).trim_end().to_owned();
        (!head.is_empty() && !head.contains(' ')).then_some(head)
    };
    if let Some(commit) = detached
        && let Some(common) = git::common_of(admin)
        && !any_ref_contains(&common, &commit).map_err(unknown)?
    {
        return Err(holds("detached HEAD has commits on no branch"));
    }
    Ok(index.is_none() && !missing)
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

/// Clears away what a git that was killed left of the submodule `name` of the
/// checkout `folder`, one of the [`unmade_submodules`], so that the next git can
/// make it: the lock on an index it never wrote, or a clone it never finished,
/// which no git goes on with. `root` is the checkout all of it is in.
///
/// Nothing of any other submodule, and nothing while a git that runs may be at
/// work there: nobody has the lock open, and nothing runs in `root`, where that
/// git would.
pub(crate) fn release_unmade(folder: &Path, name: &Path, root: &Path) -> Result<(), String> {
    let inside = folder.join(name);
    let gitfile = inside.join(".git");
    let Some(own) = git::gitfile_target(&folder.join(".git")) else {
        return Ok(());
    };
    let modules = git::norm(&own.join("modules"));
    let linked = git::gitfile_target(&gitfile);
    let repository = match &linked {
        Some(repository) => Some(repository.clone()),
        None => submodule_name(folder, name)?.map(|name| modules.join(name)),
    };
    // Only where git puts the ones of this checkout.
    let Some(repository) =
        repository.filter(|found| *found != modules && found.starts_with(&modules))
    else {
        return Ok(());
    };
    if is_gone(&repository) {
        // The link alone keeps git from cloning it.
        if linked.is_some() && only_gitfile(&inside) {
            std::fs::remove_file(&gitfile)
                .map_err(|error| format!("could not remove {}: {error}", gitfile.display()))?;
        }
        return Ok(());
    }
    if has_index(&repository) {
        return Ok(());
    }
    let lock = repository.join("index.lock");
    let cloned = is_cloned(&repository)?;
    if cloned && is_gone(&lock) {
        return Ok(());
    }
    if (!is_gone(&lock) && in_use(&lock)) || in_use(root) {
        return Err(format!(
            "git may still be at work on the submodule {}, and a program is open in {}. Close it",
            inside.display(),
            root.display()
        ));
    }
    if cloned {
        return std::fs::remove_file(&lock)
            .map_err(|error| format!("could not remove {}: {error}", lock.display()));
    }
    // A clone makes refs only for what it fetched. Anything else is somebody's.
    let (refs, warned) = git::run_capture_with_timeout(
        &repository,
        [
            "--git-dir=.",
            "--work-tree=.",
            "for-each-ref",
            "--format=%(refname)",
        ],
        LIMIT,
    )?;
    let fetched = |name: &str| name.starts_with("refs/remotes/") || name.starts_with("refs/tags/");
    if !warned.is_empty() || !refs.lines().all(fetched) {
        return Err(format!(
            "the clone of the submodule {at} was cut short, and its repository has branches. Take what you need from {repository} and remove it, and the folder {at}",
            at = inside.display(),
            repository = repository.display()
        ));
    }
    if linked.is_some() {
        std::fs::remove_file(&gitfile)
            .map_err(|error| format!("could not remove {}: {error}", gitfile.display()))?;
    }
    std::fs::remove_dir_all(&repository)
        .map_err(|error| format!("could not remove {}: {error}", repository.display()))
}

/// Whether the clone that made `repository` came to its end: `HEAD` names no
/// commit until then.
fn is_cloned(repository: &Path) -> Result<bool, String> {
    // Its own config names a folder that may be gone.
    let git_dir = ["--git-dir=.", "--work-tree=."];
    let args = git_dir
        .into_iter()
        .chain(["rev-parse", "--verify", "--quiet", "HEAD"]);
    match git::run_with_timeout(repository, args, LIMIT) {
        Ok(_) => Ok(true),
        Err(error) if git::timed_out(&error) => Err(error),
        Err(_) => Ok(false),
    }
}

/// The name `folder`'s `.gitmodules` gives the submodule at `path`, which is what
/// git calls its repository. `None` when it names none, or not a plain one.
fn submodule_name(folder: &Path, path: &Path) -> Result<Option<PathBuf>, String> {
    if is_gone(&folder.join(".gitmodules")) {
        return Ok(None);
    }
    let args = [
        "config",
        "-z",
        "--file",
        ".gitmodules",
        "--get-regexp",
        r"^submodule\..*\.path$",
    ];
    let out = match git::run_bytes_with_timeout(folder, args, LIMIT) {
        Ok(out) => out,
        Err(error) if git::timed_out(&error) => return Err(error),
        Err(_) => return Ok(None),
    };
    let name = out.split(|byte| *byte == 0).find_map(|record| {
        // `submodule.<name>.path\n<path>`
        let end = record.iter().position(|byte| *byte == b'\n')?;
        (git::path_from_bytes(&record[end + 1..]) == path).then_some(())?;
        let name = record[..end].strip_prefix(b"submodule.")?;
        Some(git::path_from_bytes(name.strip_suffix(b".path")?))
    });
    Ok(name.filter(|name| {
        name.components()
            .all(|part| matches!(part, std::path::Component::Normal(_)))
    }))
}

#[cfg(test)]
mod tests;
