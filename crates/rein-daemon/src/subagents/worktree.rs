//! Git worktrees for isolated subagents (ADR-039).
//!
//! A worktree-isolated child runs in `<data_dir>/subagents/<subagent id>/worktree`
//! on its own branch. The parent workspace keeps its checkout, so the child can
//! build and test without fighting the parent's uncommitted work. On settle a
//! worktree directory that holds nothing git would lose is removed and the
//! branch is kept; any other stays where it is (ADR-250). Stopping a child
//! before any of its turns completed removes the directory and the branch,
//! because nobody asked for that work. Neither happens while something the
//! child started may still run there.
//!
//! The child's checkout is known by the token rein writes into git's record of
//! it, the child's id, and by nothing else; whether it may go is for
//! [`crate::worktrees::ownership`] to say, as for every other one (ADR-264).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use rein_protocol::SubagentFileChange;

use crate::worktrees::ownership::{self, Claimant, Content, Refusal, Removal, Standing};

/// Whether `path` is inside a git work tree.
pub fn is_git_repo(path: &Path) -> bool {
    crate::worktrees::git::is_git_repo(path)
}

/// The token of the child whose worktree folder `dest` is: its id, so that no
/// record of it can be lost or be out of date.
fn token(dest: &Path) -> Result<&str, String> {
    dest.parent()
        .and_then(Path::file_name)
        .and_then(OsStr::to_str)
        .filter(|_| dest.file_name().is_some_and(|name| name == "worktree"))
        .ok_or_else(|| format!("{} is not a subagent worktree folder", dest.display()))
}

/// Adds the worktree at `dest` as `args` say, marks it as the child's, and then
/// checks it out. A failure leaves nothing of it, or what it says.
///
/// Marked first: the checkout runs the project's hook, and what is at `dest` after
/// that may be somebody else's. The child does not start in it then. A checkout of
/// `foreign` code is held from the same moment, before its first file is there.
fn add(repo: &Path, dest: &Path, args: &[&OsStr], foreign: bool) -> Result<(), String> {
    use crate::worktrees::git;
    let args = [OsStr::new("--no-checkout")]
        .into_iter()
        .chain(args.iter().copied());
    // Bounded and run as its own process tree (ADR-125): a checkout that
    // never finishes (a hung filter, a stalled mount) fails the start
    // instead of holding it forever, and leaves no git behind.
    git::add_worktree_of(repo, dest, args, CREATE_TIMEOUT, foreign)?;
    let made = git::checkout_at(dest)
        .ok_or_else(|| format!("{} is not a worktree of its own", dest.display()))?;
    if !token(dest).is_ok_and(|token| ownership::mark(&made.admin, token)) {
        // It works, but rein will not delete it.
        tracing::warn!(path = %dest.display(), "a subagent's checkout has no mark, so it will stay");
    }
    let identity = ownership::identity(&made.admin);
    let still_there = || {
        (git::checkout_at(dest).as_ref() == Some(&made)
            && identity.is_some()
            && ownership::identity(&made.admin) == identity)
            .then_some(())
            .ok_or("something else took its place while it was made, and was left as it is")
            .map_err(str::to_owned)
    };
    let held = if foreign {
        git::hold(&made.admin)
    } else {
        Ok(())
    };
    let cancel = crate::process_tree::Cancel::new();
    let populated = held
        .and_then(|()| git::populate_worktree(repo, dest, &still_there, &cancel, CREATE_TIMEOUT));
    still_there()?;
    populated.map_err(|error| {
        let _ = token(dest).map_err(Refusal::NotTheirs).and_then(|token| {
            ownership::remove(&Removal {
                path: dest,
                common_dir: repo,
                token,
                claimed: false,
                content: Content::Unfinished { ignored: false },
                running: &|| ownership::in_use(dest),
                before: &|_| Ok(()),
            })
        });
        format!("{error}{}", crate::worktrees::create::still_listed(dest))
    })
}

/// Makes the folder that `dest` goes in.
fn make_parent(dest: &Path) -> Result<(), String> {
    let Some(parent) = dest.parent() else {
        return Ok(());
    };
    std::fs::create_dir_all(parent).map_err(|error| {
        format!(
            "could not create the subagent worktree directory {}: {error}",
            parent.display()
        )
    })
}

/// Has Settings list the checkout of a child that never started: rein keeps no
/// other record of it. With `head`, `branch` was made for it at that commit.
fn note_left(repo: &Path, dest: &Path, branch: &str, head: Option<&str>) {
    // `<data_dir>/subagents/<id>/worktree`
    if let (Some(data_dir), Ok(token)) = (dest.ancestors().nth(3), token(dest)) {
        crate::worktrees::create::note_left_child(data_dir, repo, dest, branch, head, token);
    }
}

/// Creates a worktree at `dest` on a new `branch` from `repo`'s `HEAD`. When that
/// fails, the branch goes again with the worktree.
///
/// When the code there is `foreign`, a stranger's, its checkout runs no hook
/// (ADR-266).
pub fn create(repo: &Path, dest: &Path, branch: &str, foreign: bool) -> Result<(), String> {
    use crate::worktrees::{create, git};
    make_parent(dest)?;
    // One that is there already, for all git can say, is somebody's.
    let start = matches!(crate::worktrees::branch_tip(repo, branch), Ok(None))
        .then(|| git::run_with_timeout(repo, ["rev-parse", "HEAD"], GIT_TIMEOUT).ok())
        .flatten();
    let new = ["-b".as_ref(), branch.as_ref(), dest.as_os_str()];
    add(repo, dest, &new, foreign).map_err(|error| {
        let ours = git::checkout_at(dest)
            .is_some_and(|found| ownership::token_of(&found.admin).as_deref() == token(dest).ok());
        let start = start.filter(|_| !create::branch_was_there(&error));
        if ours {
            note_left(repo, dest, branch, start.as_deref());
        } else {
            create::delete_created_branch(repo, dest, branch, start.as_deref());
        }
        format!("git worktree add failed for {}: {error}", dest.display())
    })
}

/// Checks out the existing `branch` at `dest` again, for a follow-up to a
/// child whose worktree was removed when it finished (its branch was kept). What a
/// failure leaves there is still the child's, and its record lists it. `foreign`
/// is as for [`create`].
pub fn reattach(repo: &Path, dest: &Path, branch: &str, foreign: bool) -> Result<(), String> {
    make_parent(dest)?;
    // A folder deleted by hand leaves git's record of it, which refuses the
    // path. Only this child's own goes: another thread's may be what brings
    // its worktree back (ADR-264).
    let common = crate::worktrees::git::common_dir(repo, GIT_TIMEOUT)?;
    let child = claimant(dest, &common, Some(branch))?;
    let theirs = |admin: &Path, in_place: bool| child.standing(admin, in_place).is_some();
    ownership::forget(&common, dest, &theirs, Content::Clean, &|_| Ok(())).map_err(|refusal| {
        format!(
            "git's record of the subagent's removed checkout {at} was not dropped: {refusal}. If it is gone for good, run `git worktree remove --force {word}` in the repository",
            at = dest.display(),
            word = crate::worktrees::git::shell_word(dest),
        )
    })?;
    add(repo, dest, &[dest.as_os_str(), branch.as_ref()], foreign).map_err(|error| {
        format!(
            "could not check out the subagent's branch {branch} again at {}: {error}",
            dest.display()
        )
    })
}

/// How long `git worktree add` may take: it checks out every file, so it gets
/// longer than the other calls here.
const CREATE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// What rein knows of the child whose worktree folder `dest` is, in the
/// repository with the common dir `common`, and on `branch` where that counts.
fn claimant<'a>(
    dest: &'a Path,
    common: &'a Path,
    branch: Option<&'a str>,
) -> Result<Claimant<'a>, String> {
    Ok(Claimant {
        path: dest,
        common_dir: common,
        branch,
        token: Some(token(dest)?),
        minted: None,
    })
}

/// Whose the checkout at `dest` is, asked of the destination itself (ADR-157):
/// a registration elsewhere, or the folder's name, says nothing about what sits
/// at the path now. It is a worktree folder inside rein's subagents folder of
/// `data_dir`, with no link on the way, and [`Claimant::standing`] knows it.
///
/// The child's own one is the child's on any branch: it may switch (`git
/// checkout -b`) or detach `HEAD` there.
fn standing(
    data_dir: &Path,
    repo: &Path,
    dest: &Path,
    branch: Option<&str>,
) -> Result<(Standing, PathBuf), String> {
    use crate::worktrees::git;
    contained(&data_dir.join("subagents"), dest)?;
    let common = git::common_dir(repo, GIT_TIMEOUT)?;
    let child = claimant(dest, &common, branch)?;
    if let Some((standing, found)) = child.present() {
        return Ok((standing, found.admin));
    }
    Err(match git::checkout_at(dest) {
        Some(found) if ownership::token_of(&found.admin).is_some() => {
            format!("{} is another worktree", dest.display())
        }
        Some(_) => format!(
            "the worktree at {} does not have the mark rein gave the subagent's own",
            dest.display()
        ),
        None => format!("{} is not a worktree of its own", dest.display()),
    })
}

/// Checks that `dest` is this child's own checkout ([`standing`]).
pub fn verify(data_dir: &Path, repo: &Path, dest: &Path) -> Result<(), String> {
    standing(data_dir, repo, dest, None).map(drop)
}

/// Checks that a follow-up can go on in `dest`: the child's own checkout, or one
/// on its `branch` in its place, which is the child's from now on. One that an
/// older version made is such a one, since it has no mark.
pub fn take(data_dir: &Path, repo: &Path, dest: &Path, branch: &str) -> Result<(), String> {
    match standing(data_dir, repo, dest, Some(branch))? {
        (Standing::Own, _) => Ok(()),
        (Standing::Replacement, admin) => {
            let token = token(dest)?;
            (ownership::mark(&admin, token) || ownership::token_of(&admin).is_some())
                .then_some(())
                .ok_or_else(|| format!("the worktree at {} could not be marked", dest.display()))
        }
    }
}

/// Removes the child's worktree at `dest`, or git's record of one whose folder
/// is gone, once [`ownership::remove`] allows it. With `discard`, the work in the
/// child's own checkout goes, and then its `branch`; otherwise only one that
/// holds nothing git would lose. `running` says whether anything may still run
/// there.
///
/// Whatever stays is left as it is, and the reason returned. A refusal never
/// turns a finished delegation into a failure the user cannot act on.
pub(crate) fn remove(
    data_dir: &Path,
    repo: &Path,
    dest: &Path,
    branch: &str,
    discard: bool,
    running: &dyn Fn() -> bool,
) -> Result<(), Refusal> {
    contained(&data_dir.join("subagents"), dest).map_err(Refusal::NotTheirs)?;
    // The work that is given up: what somebody adds after this stays.
    let tip = discard
        .then(|| crate::worktrees::branch_tip(repo, branch).ok().flatten())
        .flatten();
    let removed = ownership::remove(&Removal {
        path: dest,
        common_dir: repo,
        token: token(dest).map_err(Refusal::NotTheirs)?,
        claimed: false,
        content: if discard {
            Content::Discarded
        } else {
            Content::Clean
        },
        running,
        before: &|_| Ok(()),
    });
    match &removed {
        Ok(()) => {
            if let Some(tip) = tip
                && let Err(why) = crate::worktrees::delete_branch_at(repo, branch, &tip)
            {
                tracing::warn!(%branch, "left a discarded subagent's branch: {why}");
            }
        }
        Err(refusal) => {
            tracing::warn!(path = %dest.display(), "left a subagent's folder in place: {refusal}");
        }
    }
    removed
}

/// [`remove`] for a child that never got to work: no thread asks about the
/// folder yet, so the programs in it are looked for. With `discard` nothing
/// remembers the child either, so what stays is noted for Settings.
pub(crate) fn abandon(data_dir: &Path, repo: &Path, dest: &Path, branch: &str, discard: bool) {
    let tip = crate::worktrees::branch_tip(repo, branch).ok().flatten();
    let removed = remove(data_dir, repo, dest, branch, discard, &|| {
        ownership::in_use(dest)
    });
    if discard && !matches!(removed, Ok(()) | Err(Refusal::NotTheirs(_))) {
        note_left(repo, dest, branch, tip.as_deref());
    }
}

/// What became of a finished child's checkout.
#[derive(Debug, Default)]
pub struct Settled {
    /// The uncommitted files in it, for the parent's result card.
    pub changes: Vec<SubagentFileChange>,
    /// Why it was kept, when it was.
    pub kept: Option<String>,
    /// What a kept checkout has checked out now (`branch x`, `detached HEAD`):
    /// the child may have left the branch rein made for it. `None` when it
    /// could not be read, or the folder is not known to be the child's.
    pub on: Option<String>,
}

/// Settles the checkout of a child whose run ended.
///
/// While something the child started may still run there (`running`), checkout
/// and branch both stay, whatever else holds: its work would go on in a
/// deleted folder. So does whatever may hold more than the child's own work, as
/// a repository in it does. Otherwise `discard` (a child stopped before any of
/// its turns completed) removes the child's own checkout and its branch with that
/// work. Without it the branch stays, and the checkout goes only when
/// nothing in it can be lost: git says it is clean, no git operation is
/// unfinished, and its commits are on a branch. Git's own refusal to remove it
/// is the last word. Whatever stays, the parent hears why.
pub(crate) fn settle(
    data_dir: &Path,
    repo: &Path,
    dest: &Path,
    branch: &str,
    discard: bool,
    running: &dyn Fn() -> bool,
) -> Settled {
    let mut settled = Settled::default();
    let own = verify(data_dir, repo, dest);
    // One that an older version made has no mark. On the child's branch, it is
    // the child's to read, though not to delete.
    let readable = own.is_ok() || standing(data_dir, repo, dest, Some(branch)).is_ok();
    let changes = if readable {
        changes(dest)
    } else {
        Ok(Vec::new())
    };
    if let Err(refusal) = remove(data_dir, repo, dest, branch, discard, running)
        && std::fs::symlink_metadata(dest).is_ok()
    {
        settled.kept = Some(match (&own, &changes, refusal) {
            (Err(reason), _, _) if readable => {
                format!("it could not be confirmed as the subagent's checkout ({reason})")
            }
            // What is there is not known to be the child's, so its files were
            // not read either: the parent hears that they may be there.
            (Err(reason), _, _) => format!(
                "it could not be confirmed as the subagent's checkout, so its files were not read ({reason})"
            ),
            (_, _, Refusal::InUse) => "work it started may still be using it".into(),
            (_, Err(error), _) => {
                format!("git could not say whether it has uncommitted changes ({error})")
            }
            (_, Ok(changes), Refusal::Holds { .. }) if !changes.is_empty() => {
                "it has uncommitted changes".into()
            }
            (_, _, Refusal::Holds { reason, .. }) => {
                format!("removing it could lose work ({reason})")
            }
            (_, _, refusal) => refusal.to_string(),
        });
    }
    settled.changes = changes.unwrap_or_default();
    if settled.kept.is_some() && readable {
        settled.on = match crate::worktrees::git::current_branch(dest, GIT_TIMEOUT) {
            Ok(Some(branch)) => Some(format!("branch {branch}")),
            Ok(None) => Some("detached HEAD".to_owned()),
            Err(_) => None,
        };
    }
    settled
}

/// Files changed in a worktree, read from `git status --porcelain`, or why
/// git could not say.
pub fn changes(worktree: &Path) -> Result<Vec<SubagentFileChange>, String> {
    use crate::worktrees::git;
    // The same overrides as the clearing checks (including the mode checks for
    // a checkout on another filesystem), so the result card does not
    // under-report, and the same per-command deadline, so a wedged checkout
    // cannot stall finalize. `normal` collapses an untracked directory to one
    // row, so a child's `dist/` cannot flood the result card. `-z` keeps paths
    // exactly as stored: no quoting, no ambiguous ` -> ` in a rename.
    let args = git::SAFETY_CONFIG
        .into_iter()
        .chain(git::mode_config(worktree).iter().copied())
        .chain([
            "status",
            "--porcelain",
            "-z",
            "--untracked-files=normal",
            "--ignore-submodules=none",
        ]);
    git::run_bytes_with_timeout(worktree, args, GIT_TIMEOUT)
        .map(|stdout| parse_porcelain_z(&stdout))
}

/// How long each git call here may take.
const GIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Parses `git status --porcelain -z`: NUL-terminated `XY path` records, where
/// a rename or copy is followed by one more field holding the original path.
fn parse_porcelain_z(output: &[u8]) -> Vec<SubagentFileChange> {
    let mut changes = Vec::new();
    let mut fields = output.split(|byte| *byte == 0);
    while let Some(field) = fields.next() {
        if field.len() < 4 {
            continue;
        }
        let status = String::from_utf8_lossy(&field[..2]).trim().to_owned();
        // Valid UTF-8 kept readable with only `\` escaped (as `\\`); invalid
        // bytes escaped as `\xNN`. Backslash is escaped on both sides, so a
        // literal `\xff` in a valid name and a raw 0xFF byte stay distinct.
        let path = match std::str::from_utf8(&field[3..]) {
            Ok(path) => path.replace('\\', "\\\\"),
            Err(_) => field[3..].escape_ascii().to_string(),
        };
        if status.starts_with('R') || status.starts_with('C') {
            // The original path; the parent cares about the new one.
            fields.next();
        }
        if !path.is_empty() {
            changes.push(SubagentFileChange { path, status });
        }
    }
    changes
}

/// The uuid in a canonical subagent id, `sa_` and a lower-case hyphenated
/// uuid. Anything else is refused before it can name a path: an id can come
/// from another computer (ADR-157).
pub fn canonical_id(subagent_id: &str) -> Result<uuid::Uuid, String> {
    let refused = || format!("{subagent_id:?} is not a subagent id (sa_ and a uuid)");
    let uuid = subagent_id.strip_prefix("sa_").ok_or_else(refused)?;
    let parsed = uuid::Uuid::try_parse(uuid).map_err(|_| refused())?;
    if parsed.hyphenated().to_string() != uuid {
        return Err(refused());
    }
    Ok(parsed)
}

/// The worktree path for one subagent under the daemon data directory.
///
/// Only a canonical id ([`canonical_id`]) names one, and the path is checked
/// to stay inside `<data_dir>/subagents`, on every platform.
pub fn worktree_path(data_dir: &Path, subagent_id: &str) -> Result<PathBuf, String> {
    canonical_id(subagent_id)?;
    let base = data_dir.join("subagents");
    let path = base.join(subagent_id).join("worktree");
    contained(&base, &path)?;
    Ok(path)
}

/// Checks `path` lies strictly inside `base`: by its parts (only plain
/// names below `base`, no `..`, root or drive), and, for the part of it
/// that exists, without a link or junction below `base`: one there leads out,
/// or to another child's folder. `base` itself may be reached through one.
pub fn contained(base: &Path, path: &Path) -> Result<(), String> {
    use std::path::Component;
    let outside = || format!("{} is outside {}", path.display(), base.display());
    let rest = path.strip_prefix(base).map_err(|_| outside())?;
    let mut parts = 0;
    for part in rest.components() {
        match part {
            Component::Normal(_) => parts += 1,
            _ => return Err(outside()),
        }
    }
    if parts == 0 {
        return Err(outside());
    }
    // The deepest part that exists must resolve inside the resolved base, so
    // a link planted along the way cannot lead out.
    if let Ok(real_base) = std::fs::canonicalize(base) {
        let existing = path.ancestors().find(|ancestor| ancestor.exists());
        if let Some(existing) = existing {
            let real = std::fs::canonicalize(existing).map_err(|error| error.to_string())?;
            if !real.starts_with(&real_base) {
                return Err(outside());
            }
            if let Ok(below) = existing.strip_prefix(base)
                && real != real_base.join(below)
            {
                return Err(format!(
                    "{} is a link to {}, not a folder of its own",
                    existing.display(),
                    real.display()
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remove(
        data_dir: &Path,
        repo: &Path,
        dest: &Path,
        branch: &str,
        discard: bool,
    ) -> Result<(), String> {
        super::remove(data_dir, repo, dest, branch, discard, &|| false)
            .map_err(|refusal| refusal.to_string())
    }

    fn settle(
        data_dir: &Path,
        repo: &Path,
        dest: &Path,
        branch: &str,
        discard: bool,
        in_use: bool,
    ) -> Settled {
        super::settle(data_dir, repo, dest, branch, discard, &|| in_use)
    }

    #[test]
    fn porcelain_records_map_to_paths_and_statuses() {
        let output = b" M src/lib.rs\0?? notes.md\0R  new.rs\0old.rs\0?? spa ce -> x.txt\0";
        assert_eq!(
            parse_porcelain_z(output),
            vec![
                SubagentFileChange {
                    path: "src/lib.rs".into(),
                    status: "M".into(),
                },
                SubagentFileChange {
                    path: "notes.md".into(),
                    status: "??".into(),
                },
                SubagentFileChange {
                    path: "new.rs".into(),
                    status: "R".into(),
                },
                SubagentFileChange {
                    path: "spa ce -> x.txt".into(),
                    status: "??".into(),
                },
            ]
        );
        assert!(parse_porcelain_z(b"").is_empty());
        let distinct = parse_porcelain_z(b"?? note-\xff\0?? note-\xfe\0");
        assert_eq!(distinct.len(), 2);
        assert_ne!(distinct[0].path, distinct[1].path);
        assert_eq!(distinct[0].path, "note-\\xff");
        // A valid name containing the literal text `\xff` does not collide.
        let literal = parse_porcelain_z(b"?? note-\\xff\0");
        assert_eq!(literal[0].path, "note-\\\\xff");
        assert_ne!(literal[0].path, distinct[0].path);
    }

    #[test]
    fn worktree_paths_live_under_the_subagent_directory() {
        let id = "sa_0192ab3c-1d2e-7f00-8a1b-2c3d4e5f6a7b";
        let path = worktree_path(Path::new("/data"), id).expect("a canonical id");
        assert_eq!(
            path,
            Path::new("/data")
                .join("subagents")
                .join(id)
                .join("worktree")
        );
    }

    #[test]
    fn only_a_canonical_id_names_a_worktree() {
        for id in [
            "sa_123",
            "../../etc",
            "sa_../../etc",
            "sa_0192ab3c-1d2e-7f00-8a1b-2c3d4e5f6a7b/../x",
            "sa_0192ab3c-1d2e-7f00-8a1b-2c3d4e5f6a7b\\..\\x",
            "sa_C:\\Windows",
            "sa_0192AB3C-1D2E-7F00-8A1B-2C3D4E5F6A7B",
            "sa_0192ab3c1d2e7f008a1b2c3d4e5f6a7b",
            "sa_{0192ab3c-1d2e-7f00-8a1b-2c3d4e5f6a7b}",
            "",
        ] {
            assert!(
                worktree_path(Path::new("/data"), id).is_err(),
                "{id:?} named a path"
            );
        }
    }

    #[test]
    fn a_path_must_stay_inside_its_folder() {
        let base = Path::new("/data/subagents");
        assert!(contained(base, &base.join("sa_x").join("worktree")).is_ok());
        assert!(contained(base, base).is_err());
        assert!(contained(base, &base.join("..").join("x")).is_err());
        assert!(contained(base, Path::new("/elsewhere/x")).is_err());
        #[cfg(windows)]
        assert!(contained(Path::new(r"C:\data\subagents"), Path::new(r"D:\x")).is_err());
    }

    fn git(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .status()
            .expect("git");
        assert!(status.success(), "git {args:?}");
    }

    fn repo_with_a_commit() -> tempfile::TempDir {
        let repo = tempfile::tempdir().expect("repo");
        git(repo.path(), &["init", "-q"]);
        git(repo.path(), &["config", "user.email", "t@rein.invalid"]);
        git(repo.path(), &["config", "user.name", "t"]);
        std::fs::write(repo.path().join("a"), "a").expect("file");
        git(repo.path(), &["add", "a"]);
        git(repo.path(), &["commit", "-q", "-m", "init"]);
        repo
    }

    const ONE: &str = "sa_0192ab3c-1d2e-7f00-8a1b-2c3d4e5f6a7b";
    const TWO: &str = "sa_0192ab3c-1d2e-7f00-8a1b-2c3d4e5f6a7c";

    /// A checkout moved aside while git still lists it, with something else
    /// put at its path: that is not the child's checkout, so it is neither
    /// reused nor deleted.
    #[test]
    fn a_moved_checkout_leaves_a_stranger_at_its_path_alone() {
        let repo = repo_with_a_commit();
        let data = tempfile::tempdir().expect("data");
        let dest = worktree_path(data.path(), ONE).expect("path");
        create(repo.path(), &dest, "rein/sa-one", false).expect("create");
        verify(data.path(), repo.path(), &dest).expect("the child's own checkout");

        let moved = data.path().join("moved");
        std::fs::rename(&dest, &moved).expect("move it aside");
        std::fs::create_dir_all(&dest).expect("stranger");
        std::fs::write(dest.join("keep.txt"), "mine").expect("keep");
        // Git still lists the path, on the child's branch.
        let listed = crate::worktrees::git::list_worktrees(repo.path()).expect("list");
        assert!(listed.iter().any(|worktree| {
            crate::worktrees::git::norm(&worktree.path) == crate::worktrees::git::norm(&dest)
                && worktree.branch.as_deref() == Some("rein/sa-one")
        }));
        assert!(verify(data.path(), repo.path(), &dest).is_err());
        assert!(remove(data.path(), repo.path(), &dest, "rein/sa-one", false).is_err());
        let settled = settle(data.path(), repo.path(), &dest, "rein/sa-one", false, false);
        let kept = settled.kept.expect("the parent is told");
        assert!(kept.contains("could not be confirmed"), "{kept}");
        assert_eq!(settled.on, None, "nothing is claimed about a stranger's");
        assert!(
            dest.join("keep.txt").exists(),
            "a stranger's folder is kept"
        );
        assert!(moved.join("a").exists(), "the moved checkout is untouched");

        // A repository of its own at the path, which git would not call
        // stale: still not this repository's checkout.
        let other = worktree_path(data.path(), TWO).expect("path");
        create(repo.path(), &other, "rein/sa-two", false).expect("create");
        std::fs::rename(&other, data.path().join("moved-two")).expect("move");
        std::fs::create_dir_all(&other).expect("dir");
        git(&other, &["init", "-q"]);
        std::fs::write(other.join("keep.txt"), "mine").expect("keep");
        let refused = verify(data.path(), repo.path(), &other).expect_err("another repository");
        assert!(refused.contains("not a worktree of its own"), "{refused}");
        assert!(remove(data.path(), repo.path(), &other, "rein/sa-two", true).is_err());
        assert!(other.join("keep.txt").exists());
    }

    /// Another worktree of the same repository that took the child's place is
    /// not the child's, not even on the child's own branch: a cancel that
    /// discards the child's work leaves it and its files, and says so.
    #[test]
    fn another_worktree_of_the_repository_in_its_place_is_left_alone() {
        for (discard, same_branch) in [(true, false), (true, true), (false, false), (false, true)] {
            let case = format!("discard {discard}, same branch {same_branch}");
            let repo = repo_with_a_commit();
            let data = tempfile::tempdir().expect("data");
            let dest = worktree_path(data.path(), ONE).expect("path");
            let at = dest.to_str().expect("utf-8");
            let branch = "rein/sa-one";
            create(repo.path(), &dest, branch, false).expect("create");
            let moved = data.path().join("moved");
            git(
                repo.path(),
                &["worktree", "move", at, moved.to_str().expect("utf-8")],
            );
            if same_branch {
                git(&moved, &["checkout", "-q", "--detach"]);
                git(repo.path(), &["worktree", "add", "-q", at, branch]);
            } else {
                git(repo.path(), &["worktree", "add", "-q", "-b", "mine", at]);
            }
            // A clean one is not the child's either.
            let settled = settle(data.path(), repo.path(), &dest, branch, discard, false);
            let kept = settled.kept.expect(&case);
            assert!(kept.contains("could not be confirmed"), "{case}: {kept}");
            assert!(settled.changes.is_empty(), "{case}");
            assert!(dest.join("a").exists(), "{case}");

            std::fs::write(dest.join("new.txt"), "mine").expect("work");
            assert!(
                remove(data.path(), repo.path(), &dest, branch, discard).is_err(),
                "{case}"
            );
            assert!(dest.join("new.txt").exists(), "{case}");
            assert!(moved.join("a").exists(), "{case}");
            git(repo.path(), &["rev-parse", "--verify", "-q", branch]);
        }
    }

    /// A checkout without the mark, as older versions made them, goes on with a
    /// follow-up on the child's branch and is the child's from then on. Until
    /// then, and on another branch, it is not rein's to delete.
    #[test]
    fn a_checkout_without_the_mark_is_taken_only_on_the_childs_branch() {
        let repo = repo_with_a_commit();
        let data = tempfile::tempdir().expect("data");
        let dest = worktree_path(data.path(), ONE).expect("path");
        let branch = "rein/sa-one";
        create(repo.path(), &dest, branch, false).expect("create");
        let admin = crate::worktrees::git::checkout_at(&dest)
            .expect("a checkout")
            .admin;
        std::fs::remove_file(admin.join("rein-owner")).expect("as before the mark");
        let settle = || settle(data.path(), repo.path(), &dest, branch, false, false).kept;
        assert!(settle().expect("kept").contains("mark"));
        // The parent still hears what the child wrote there.
        std::fs::write(dest.join("new.txt"), "work").expect("work");
        for discard in [false, true] {
            let settled =
                super::settle(data.path(), repo.path(), &dest, branch, discard, &|| false);
            assert!(settled.kept.expect("kept").contains("mark"));
            assert_eq!(settled.changes.len(), 1);
            assert_eq!(settled.on.as_deref(), Some("branch rein/sa-one"));
        }
        std::fs::remove_file(dest.join("new.txt")).expect("remove");

        git(&dest, &["checkout", "-q", "-b", "elsewhere"]);
        take(data.path(), repo.path(), &dest, branch).expect_err("another branch");
        git(&dest, &["checkout", "-q", branch]);
        take(data.path(), repo.path(), &dest, branch).expect("the child's branch");
        git(&dest, &["checkout", "-q", "elsewhere"]);
        take(data.path(), repo.path(), &dest, branch).expect("the child's own by now");
        assert_eq!(settle(), None);
        assert!(!dest.exists());
    }

    /// The child's checkout is its own on any branch: switched or detached,
    /// its changes are read and it is removed.
    #[test]
    fn a_child_that_switched_branch_keeps_its_checkout() {
        let repo = repo_with_a_commit();
        let data = tempfile::tempdir().expect("data");
        for (id, branch, switch, on) in [
            (
                ONE,
                "rein/sa-one",
                &["checkout", "-q", "-b", "feature/x"][..],
                "branch feature/x",
            ),
            (
                TWO,
                "rein/sa-two",
                &["checkout", "-q", "--detach"][..],
                "detached HEAD",
            ),
        ] {
            let dest = worktree_path(data.path(), id).expect("path");
            create(repo.path(), &dest, branch, false).expect("create");
            git(&dest, switch);
            std::fs::write(dest.join("new.txt"), "work").expect("work");
            verify(data.path(), repo.path(), &dest).expect("still the child's checkout");
            assert!(
                changes(&dest)
                    .expect("git status")
                    .iter()
                    .any(|change| change.path == "new.txt"),
                "{switch:?}"
            );
            let settled = settle(data.path(), repo.path(), &dest, branch, false, false);
            assert!(settled.kept.is_some(), "{switch:?}");
            assert_eq!(settled.on.as_deref(), Some(on));
            remove(data.path(), repo.path(), &dest, branch, true).expect("removed");
            assert!(!dest.exists(), "{switch:?}");
        }
    }

    /// A clean `git status` is not enough: commits made on a detached `HEAD`
    /// and an unfinished git operation live only in the checkout.
    #[test]
    fn a_clean_checkout_that_still_holds_work_is_kept() {
        let repo = repo_with_a_commit();
        let data = tempfile::tempdir().expect("data");
        let dest = worktree_path(data.path(), ONE).expect("path");
        let branch = "rein/sa-one";
        create(repo.path(), &dest, branch, false).expect("create");
        let settle = || settle(data.path(), repo.path(), &dest, branch, false, false);

        git(&dest, &["checkout", "-q", "--detach"]);
        std::fs::write(dest.join("loose.txt"), "work").expect("work");
        git(&dest, &["add", "loose.txt"]);
        git(&dest, &["commit", "-q", "-m", "on no branch"]);
        let kept = settle().kept.expect("kept");
        assert!(kept.contains("commits on no branch"), "{kept}");
        assert!(dest.join("loose.txt").exists());

        git(&dest, &["branch", "found"]);
        git(&dest, &["bisect", "start"]);
        let kept = settle().kept.expect("kept");
        assert!(kept.contains("operation in progress"), "{kept}");
        assert!(dest.join("loose.txt").exists());

        git(&dest, &["bisect", "reset"]);
        assert!(settle().kept.is_none());
        assert!(!dest.exists(), "its commit is on a branch now");
    }

    /// A repository of its own in a folder git ignores is seen by no `git
    /// status`. Its commits may be nowhere else, so neither a child that finished
    /// nor one that was cancelled takes it along, and the parent hears why.
    #[test]
    fn a_repository_in_an_ignored_folder_keeps_the_checkout() {
        let repo = repo_with_a_commit();
        std::fs::write(repo.path().join(".gitignore"), "scratch/\n").expect("ignore");
        git(repo.path(), &["add", ".gitignore"]);
        git(repo.path(), &["commit", "-q", "-m", "ignore"]);
        let data = tempfile::tempdir().expect("data");
        let dest = worktree_path(data.path(), ONE).expect("path");
        let branch = "rein/sa-one";
        create(repo.path(), &dest, branch, false).expect("create");
        std::fs::create_dir_all(dest.join("scratch/out")).expect("build output");
        let clone = dest.join("scratch/clone");
        let at = clone.to_str().expect("utf-8");
        git(repo.path(), &["clone", "-q", ".", at]);
        git(&clone, &["config", "user.email", "t@rein.invalid"]);
        git(&clone, &["config", "user.name", "t"]);
        git(
            &clone,
            &["commit", "-q", "--allow-empty", "-m", "only here"],
        );
        for discard in [false, true] {
            let settled = settle(data.path(), repo.path(), &dest, branch, discard, false);
            let kept = settled.kept.expect("kept");
            assert!(
                kept.contains(&format!("another git checkout at {at}")),
                "{kept}"
            );
            let last = crate::worktrees::git::run(&clone, ["log", "-1", "--format=%s"]);
            assert_eq!(last.expect("log"), "only here");
            git(repo.path(), &["rev-parse", "--verify", "-q", branch]);
        }
        // What a build left there does not keep it.
        std::fs::remove_dir_all(&clone).expect("remove");
        let settled = settle(data.path(), repo.path(), &dest, branch, false, false);
        assert_eq!(settled.kept, None);
        assert!(!dest.exists());
    }

    /// A file written after the look, or a lock, keeps the checkout.
    #[test]
    fn a_checkout_git_refuses_to_remove_is_reported_as_kept() {
        let repo = repo_with_a_commit();
        let data = tempfile::tempdir().expect("data");
        let dest = worktree_path(data.path(), ONE).expect("path");
        create(repo.path(), &dest, "rein/sa-one", false).expect("create");
        std::fs::write(dest.join("late.txt"), "written after the look").expect("work");
        let refused = remove(data.path(), repo.path(), &dest, "rein/sa-one", false)
            .expect_err("git finds the file");
        assert!(
            refused.contains("has uncommitted changes (late.txt)"),
            "{refused}"
        );
        assert!(dest.join("late.txt").exists());

        std::fs::remove_file(dest.join("late.txt")).expect("clean again");
        git(
            repo.path(),
            &["worktree", "lock", dest.to_str().expect("utf-8")],
        );
        let settled = settle(data.path(), repo.path(), &dest, "rein/sa-one", false, false);
        let kept = settled.kept.expect("the parent is told");
        assert!(kept.contains("git has it locked"), "{kept}");
        assert!(dest.join("a").exists());
    }

    /// Settling a child and checking its branch out again touch only its own
    /// registration: another worktree whose folder is away keeps its one.
    #[test]
    fn another_worktrees_registration_is_never_dropped() {
        let repo = repo_with_a_commit();
        let data = tempfile::tempdir().expect("data");
        let other = data.path().join("other");
        create(repo.path(), &other, "feat/other", false).expect("another thread's worktree");
        let away = data.path().join("away");
        std::fs::rename(&other, &away).expect("its folder is away");
        let listed = |path: &Path| {
            let path = crate::worktrees::git::norm_listed(path);
            crate::worktrees::git::registrations(repo.path())
                .expect("list")
                .iter()
                .any(|registration| registration.path == path)
        };
        assert!(listed(&other));

        let dest = worktree_path(data.path(), ONE).expect("path");
        create(repo.path(), &dest, "rein/sa-one", false).expect("create");
        assert!(
            settle(data.path(), repo.path(), &dest, "rein/sa-one", false, false)
                .kept
                .is_none()
        );
        assert!(!dest.exists());
        assert!(listed(&other), "after the settle");

        reattach(repo.path(), &dest, "rein/sa-one", false).expect("again");
        std::fs::remove_dir_all(&dest).expect("deleted by hand");
        assert!(listed(&dest));
        reattach(repo.path(), &dest, "rein/sa-one", false)
            .expect("its own stale record is dropped");
        assert!(dest.join("a").exists());
        assert!(listed(&other), "after the follow-up");

        std::fs::remove_dir_all(&dest).expect("deleted by hand");
        settle(data.path(), repo.path(), &dest, "rein/sa-one", true, false);
        assert!(!listed(&dest), "a discarded child leaves no record");
        assert!(listed(&other), "after a discard");
    }

    /// A stranger's checkout hook does not run for a child either, not even
    /// when a follow-up checks its branch out again (ADR-266).
    #[cfg(unix)]
    #[test]
    fn a_child_on_a_forks_code_runs_no_hook() {
        use std::os::unix::fs::PermissionsExt;
        let repo = repo_with_a_commit();
        std::fs::create_dir(repo.path().join("hooks")).expect("hooks");
        let hook = repo.path().join("hooks/post-checkout");
        std::fs::write(&hook, "#!/bin/sh\ntouch hook-ran\n").expect("hook");
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).expect("mode");
        git(repo.path(), &["add", "hooks"]);
        git(repo.path(), &["commit", "-q", "-m", "hook"]);
        git(repo.path(), &["config", "core.hooksPath", "hooks"]);
        let data = tempfile::tempdir().expect("data");
        for (id, branch, foreign) in [(ONE, "rein/sa-one", true), (TWO, "rein/sa-two", false)] {
            let dest = worktree_path(data.path(), id).expect("path");
            create(repo.path(), &dest, branch, foreign).expect("create");
            assert_eq!(dest.join("hook-ran").exists(), !foreign);
            std::fs::remove_dir_all(&dest).expect("deleted by hand");
            reattach(repo.path(), &dest, branch, foreign).expect("again");
            assert!(dest.join("a").exists());
            assert_eq!(dest.join("hook-ran").exists(), !foreign);
        }
    }

    /// Staged work outlives a folder deleted by hand, so a follow-up does not
    /// throw it away.
    #[test]
    fn a_follow_up_leaves_a_registration_that_holds_work() {
        let repo = repo_with_a_commit();
        let data = tempfile::tempdir().expect("data");
        let dest = worktree_path(data.path(), ONE).expect("path");
        create(repo.path(), &dest, "rein/sa-one", false).expect("create");
        std::fs::write(dest.join("staged.txt"), "staged").expect("work");
        git(&dest, &["add", "staged.txt"]);
        std::fs::remove_dir_all(&dest).expect("deleted by hand");
        let refused =
            reattach(repo.path(), &dest, "rein/sa-one", false).expect_err("holds staged work");
        assert!(refused.contains("has staged changes"), "{refused}");
    }

    /// A finished child's checkout goes only when nothing in it can be lost:
    /// uncommitted files, a status git cannot read, and work still running in
    /// it each keep it. A discarded child's goes with its branch unless work
    /// still runs there.
    #[test]
    fn a_finished_checkout_goes_only_when_nothing_in_it_can_be_lost() {
        let repo = repo_with_a_commit();
        let data = tempfile::tempdir().expect("data");
        let dest = worktree_path(data.path(), ONE).expect("path");
        let branch = "rein/sa-one";
        let settle =
            |discard, in_use| settle(data.path(), repo.path(), &dest, branch, discard, in_use);
        let has_branch = || {
            crate::worktrees::git::run_with_timeout(
                repo.path(),
                ["rev-parse", "--verify", "--quiet", branch],
                GIT_TIMEOUT,
            )
            .is_ok()
        };

        create(repo.path(), &dest, branch, false).expect("create");
        std::fs::write(dest.join("new.txt"), "work").expect("work");
        let dirty = settle(false, false);
        assert_eq!(dirty.kept.as_deref(), Some("it has uncommitted changes"));
        assert_eq!(dirty.changes.len(), 1);
        assert!(dest.join("new.txt").exists());

        git(&dest, &["add", "new.txt"]);
        git(&dest, &["commit", "-q", "-m", "work"]);
        assert!(settle(false, true).kept.is_some(), "work still runs in it");
        assert!(dest.join("new.txt").exists());

        // An index git cannot read: nothing says the checkout is clean.
        let index = crate::worktrees::git::run_path_with_timeout(
            &dest,
            ["rev-parse", "--path-format=absolute", "--git-path", "index"],
            GIT_TIMEOUT,
        )
        .expect("index path");
        let readable = std::fs::read(&index).expect("index");
        std::fs::write(&index, b"not an index").expect("break the index");
        assert!(changes(&dest).is_err());
        assert!(settle(false, false).kept.is_some());
        assert!(dest.join("new.txt").exists());

        std::fs::write(&index, readable).expect("mend the index");
        assert!(settle(false, false).kept.is_none());
        assert!(!dest.exists(), "a clean checkout is removed");
        assert!(has_branch(), "and its branch is kept");

        reattach(repo.path(), &dest, branch, false).expect("again");
        std::fs::write(dest.join("more.txt"), "unwanted").expect("work");
        assert!(settle(true, true).kept.is_some(), "work still runs in it");
        assert!(dest.join("more.txt").exists() && has_branch());
        assert!(settle(true, false).kept.is_none());
        assert!(!dest.exists());
        assert!(!has_branch(), "a discarded child's branch goes too");
    }

    /// When git refuses to remove the checkout, the folder stays: nothing
    /// deletes it another way.
    #[test]
    fn a_checkout_git_will_not_remove_is_left_in_place() {
        let repo = repo_with_a_commit();
        let data = tempfile::tempdir().expect("data");
        let dest = worktree_path(data.path(), ONE).expect("path");
        create(repo.path(), &dest, "rein/sa-one", false).expect("create");
        git(
            repo.path(),
            &["worktree", "lock", dest.to_str().expect("utf-8")],
        );
        let left = remove(data.path(), repo.path(), &dest, "rein/sa-one", false)
            .expect_err("git refuses a locked checkout");
        assert!(left.contains("git has it locked"), "{left}");
        assert!(dest.join("a").exists(), "the checkout is left as it was");
    }

    #[cfg(unix)]
    fn post_checkout_hook(repo: &Path, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        let hook = repo.join(".git/hooks/post-checkout");
        std::fs::create_dir_all(hook.parent().expect("hooks")).expect("hooks");
        std::fs::write(&hook, format!("#!/bin/sh\n{body}\n")).expect("hook");
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    /// The project's hook sees what `git worktree add` shows it: a new worktree, the
    /// first time and when the child goes on, though rein marks it in between.
    #[cfg(unix)]
    #[test]
    fn the_checkout_hook_sees_a_new_worktree() {
        let repo = repo_with_a_commit();
        let data = tempfile::tempdir().expect("data");
        let log = data.path().join("log");
        post_checkout_hook(
            repo.path(),
            &format!(
                "echo \"$* $(pwd -P) ${{GIT_DIR-none}} ${{GIT_WORK_TREE-none}}\" >> '{}'",
                log.display()
            ),
        );
        let native = data.path().join("native");
        git(
            repo.path(),
            &["worktree", "add", "-q", native.to_str().expect("utf-8")],
        );
        let dest = worktree_path(data.path(), ONE).expect("path");
        create(repo.path(), &dest, "rein/sa-one", false).expect("create");
        remove(data.path(), repo.path(), &dest, "rein/sa-one", false).expect("clean");
        reattach(repo.path(), &dest, "rein/sa-one", false).expect("again");
        let log = std::fs::read_to_string(&log).expect("the hook ran");
        let [by_git, made, again] = log.lines().collect::<Vec<_>>()[..] else {
            panic!("once each: {log}");
        };
        assert!(by_git.starts_with(&"0".repeat(40)), "{by_git}");
        let real = |path: &Path| std::fs::canonicalize(path).expect("path");
        let there = |path: &Path| real(path).display().to_string();
        let expected = by_git.replace(&there(&native), &there(&dest));
        assert_eq!([made, again], [expected.as_str(); 2]);
    }

    /// A start that fails leaves nothing, the branch it made included. What a
    /// follow-up's failure leaves is the child's, so no start takes it away once
    /// it is clean, and neither does one take what a thread works in by now.
    #[cfg(unix)]
    #[test]
    fn a_failed_start_leaves_no_branch_and_a_failed_follow_up_no_note() {
        use crate::worktrees::create::{branch_exists, left_behind, sweep_pending};
        let repo = repo_with_a_commit();
        let data = tempfile::tempdir().expect("data");
        let dest = worktree_path(data.path(), ONE).expect("path");
        let branch = "rein/sa-one";
        post_checkout_hook(repo.path(), "exit 1");
        create(repo.path(), &dest, branch, false).expect_err("the hook fails");
        assert!(!dest.exists() && !branch_exists(repo.path(), branch));
        git(repo.path(), &["branch", branch]);
        create(repo.path(), &dest, branch, false).expect_err("it is somebody's");
        assert!(branch_exists(repo.path(), branch));
        git(repo.path(), &["branch", "-D", branch]);

        // A note goes with what it is about, and its branch.
        post_checkout_hook(repo.path(), "echo mine > notes.md; exit 1");
        create(repo.path(), &dest, branch, false).expect_err("the hook fails");
        assert_eq!(left_behind(data.path()).len(), 1);
        std::fs::remove_file(dest.join("notes.md")).expect("moved out");
        assert_eq!(sweep_pending(data.path(), &[]), std::slice::from_ref(&dest));
        assert!(!dest.exists() && !branch_exists(repo.path(), branch));
        assert!(left_behind(data.path()).is_empty());

        // The same, but a thread works there, or in a folder inside.
        for inside in [&dest, &dest.join("src")] {
            create(repo.path(), &dest, branch, false).expect_err("the hook fails");
            std::fs::remove_file(dest.join("notes.md")).expect("clean");
            let in_use = [inside.display().to_string()];
            assert!(sweep_pending(data.path(), &in_use).is_empty());
            assert!(dest.join("a").is_file() && left_behind(data.path()).is_empty());
            super::super::worktree::remove(data.path(), repo.path(), &dest, branch, true, &|| {
                false
            })
            .expect("remove");
        }

        // Its thread never started, and a file keeps the checkout: the same.
        post_checkout_hook(repo.path(), "exit 0");
        create(repo.path(), &dest, branch, false).expect("create");
        std::fs::write(dest.join("notes.md"), "mine").expect("save");
        git(
            repo.path(),
            &["worktree", "lock", dest.to_str().expect("path")],
        );
        abandon(data.path(), repo.path(), &dest, branch, true);
        assert!(branch_exists(repo.path(), branch));
        git(
            repo.path(),
            &["worktree", "unlock", dest.to_str().expect("path")],
        );
        std::fs::remove_file(dest.join("notes.md")).expect("moved out");
        assert_eq!(sweep_pending(data.path(), &[]), std::slice::from_ref(&dest));
        assert!(!dest.exists() && !branch_exists(repo.path(), branch));

        post_checkout_hook(repo.path(), "echo mine > notes.md; exit 1");
        git(repo.path(), &["branch", branch]);
        reattach(repo.path(), &dest, branch, false).expect_err("the hook fails");
        assert!(dest.join("notes.md").is_file());
        assert!(left_behind(data.path()).is_empty(), "its record lists it");
        std::fs::remove_file(dest.join("notes.md")).expect("clean");
        assert!(sweep_pending(data.path(), &[]).is_empty());
        assert!(dest.join("a").is_file());
    }

    /// Another worktree that takes the child's place while its checkout hook runs
    /// does not get the child's mark, and the child does not start in it.
    #[cfg(unix)]
    #[test]
    fn what_takes_the_place_during_the_hook_is_not_the_childs() {
        let repo = repo_with_a_commit();
        let data = tempfile::tempdir().expect("data");
        let dest = worktree_path(data.path(), ONE).expect("path");
        let moved = data.path().join("moved");
        let script = format!(
            "cd '{repo}' || exit 1\n\
             [ -e .git/swapped ] && exit 0\n: > .git/swapped\n\
             git worktree move '{dest}' '{moved}' && git worktree add -q -b mine '{dest}'",
            repo = repo.path().display(),
            dest = dest.display(),
            moved = moved.display()
        );
        post_checkout_hook(repo.path(), &script);
        let error = create(repo.path(), &dest, "rein/sa-one", false).expect_err("not the child's");
        assert!(error.contains("took its place"), "{error}");
        let token_at = |path: &Path| {
            let found = crate::worktrees::git::checkout_at(path).expect("a checkout");
            ownership::token_of(&found.admin)
        };
        assert_eq!(token_at(&dest), None);
        assert_eq!(token_at(&moved).as_deref(), Some(ONE));
        assert!(dest.join("a").is_file() && moved.join("a").is_file());
    }

    /// Only a folder in rein's subagents folder is ever the child's.
    #[test]
    fn a_checkout_outside_the_subagents_folder_is_not_the_childs() {
        let repo = repo_with_a_commit();
        let data = tempfile::tempdir().expect("data");
        let elsewhere = data.path().join("elsewhere").join("worktree");
        create(repo.path(), &elsewhere, "rein/sa-one", false).expect("create");
        assert!(verify(data.path(), repo.path(), &elsewhere).is_err());
        assert!(remove(data.path(), repo.path(), &elsewhere, "rein/sa-one", false).is_err());
        assert!(elsewhere.join("a").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_inside_the_folder_cannot_lead_out() {
        let data = tempfile::tempdir().expect("data");
        let outside = tempfile::tempdir().expect("outside");
        let base = data.path().join("subagents");
        std::fs::create_dir_all(&base).expect("base");
        std::os::unix::fs::symlink(outside.path(), base.join("sa_link")).expect("link");
        assert!(contained(&base, &base.join("sa_link").join("worktree")).is_err());
    }

    /// A link to another child's checkout, at the folder or above it, is
    /// never taken for this child's: not reused, not read, not removed.
    #[cfg(unix)]
    #[test]
    fn a_link_to_another_childs_checkout_is_not_the_childs() {
        use std::os::unix::fs::symlink;

        for above in [false, true] {
            let repo = repo_with_a_commit();
            let data = tempfile::tempdir().expect("data");
            let one = worktree_path(data.path(), ONE).expect("path");
            let two = worktree_path(data.path(), TWO).expect("path");
            create(repo.path(), &two, "rein/sa-two", false).expect("create");
            if above {
                symlink(two.parent().unwrap(), one.parent().unwrap()).expect("link");
            } else {
                std::fs::create_dir_all(one.parent().unwrap()).expect("folder");
                symlink(&two, &one).expect("link");
            }

            worktree_path(data.path(), ONE).expect_err("the path");
            let reason = verify(data.path(), repo.path(), &one).expect_err("the link");
            assert!(reason.contains("is a link to"), "{reason}");
            let settled = settle(data.path(), repo.path(), &one, "rein/sa-one", false, false);
            assert!(settled.kept.is_some());
            assert_eq!(settled.on, None);
            remove(data.path(), repo.path(), &one, "rein/sa-one", true).expect_err("kept");
            verify(data.path(), repo.path(), &two).expect("the other child's is untouched");
            assert!(one.symlink_metadata().is_ok());

            // Nor is the other child's record dropped through it.
            if above {
                std::fs::remove_dir_all(&two).expect("remove");
                let _ = remove(data.path(), repo.path(), &one, "rein/sa-one", false);
                let snapshot = crate::worktrees::git::registrations(repo.path()).expect("list");
                assert!(
                    snapshot
                        .iter()
                        .any(|entry| entry.branch() == Some("rein/sa-two"))
                );
            }
        }
    }

    /// The data folder may be reached through a link.
    #[cfg(unix)]
    #[test]
    fn a_checkout_in_a_linked_data_folder_is_the_childs() {
        let repo = repo_with_a_commit();
        let data = tempfile::tempdir().expect("data");
        let real = data.path().join("real");
        std::fs::create_dir(&real).expect("folder");
        let linked = data.path().join("linked");
        std::os::unix::fs::symlink(&real, &linked).expect("link");
        let dest = worktree_path(&linked, ONE).expect("path");
        create(repo.path(), &dest, "rein/sa-one", false).expect("create");
        verify(&linked, repo.path(), &dest).expect("the child's");
        remove(&linked, repo.path(), &dest, "rein/sa-one", false).expect("removed");
        assert!(!dest.exists());
    }
}
