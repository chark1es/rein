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

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use rein_protocol::SubagentFileChange;

/// Whether `path` is inside a git work tree.
pub fn is_git_repo(path: &Path) -> bool {
    crate::worktrees::git::is_git_repo(path)
}

/// Creates a worktree at `dest` on a new `branch` from `repo`'s `HEAD`.
///
/// When the code there is `foreign`, a stranger's, its checkout runs no hook
/// (ADR-266).
pub fn create(repo: &Path, dest: &Path, branch: &str, foreign: bool) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            format!(
                "could not create the subagent worktree directory {}: {error}",
                parent.display()
            )
        })?;
    }
    // Bounded and run as its own process tree (ADR-125): a checkout that
    // never finishes (a hung filter, a stalled mount) fails the start
    // instead of holding it forever, and leaves no git behind.
    let args: [&OsStr; 3] = ["-b".as_ref(), branch.as_ref(), dest.as_os_str()];
    crate::worktrees::git::add_worktree_of(repo, dest, args, CREATE_TIMEOUT, foreign)
        .map_err(|error| format!("git worktree add failed for {}: {error}", dest.display()))
}

/// Checks out the existing `branch` at `dest` again, for a follow-up to a
/// child whose worktree was removed when it finished (its branch was kept).
/// `foreign` is as for [`create`].
pub fn reattach(repo: &Path, dest: &Path, branch: &str, foreign: bool) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            format!(
                "could not create the subagent worktree directory {}: {error}",
                parent.display()
            )
        })?;
    }
    // A folder deleted by hand leaves git's record of it, which refuses the
    // path. Only this child's own goes: another thread's may be what brings
    // its worktree back (ADR-264).
    crate::worktrees::drop_missing_registration(repo, dest, false).map_err(|reason| {
        format!(
            "git's record of the subagent's removed checkout {} was not dropped: {reason}",
            dest.display()
        )
    })?;
    let args: [&OsStr; 2] = [dest.as_os_str(), branch.as_ref()];
    crate::worktrees::git::add_worktree_of(repo, dest, args, CREATE_TIMEOUT, foreign).map_err(
        |error| {
            format!(
                "could not check out the subagent's branch {branch} again at {}: {error}",
                dest.display()
            )
        },
    )
}

/// How long `git worktree add` may take: it checks out every file, so it gets
/// longer than the other calls here.
const CREATE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// Checks that `dest` is this child's checkout of `repo`, from the
/// destination itself (ADR-157). A git registration alone says nothing
/// about what sits at the path now (a checkout moved aside, a stranger's
/// folder put there), so every one of these must hold:
///
/// - `dest` is a worktree folder inside rein's subagents folder of
///   `data_dir` (`<data_dir>/subagents/<id>/worktree`);
/// - git has `dest` registered for `repo`, and not as prunable;
/// - asked from `dest`, git names `dest` as the checkout's top level;
/// - and `repo`'s common git dir as its own.
///
/// The branch is not checked: a child may switch branches (`git checkout
/// -b`) or detach HEAD in its own checkout, and it is still its checkout.
pub fn verify(data_dir: &Path, repo: &Path, dest: &Path) -> Result<(), String> {
    use crate::worktrees::git;
    let base = data_dir.join("subagents");
    contained(&base, dest)?;
    if dest.file_name().is_none_or(|name| name != "worktree") {
        return Err(format!(
            "{} is not a subagent worktree folder",
            dest.display()
        ));
    }
    let wanted = git::norm(dest);
    let snapshot = git::registrations(repo)?;
    let registration = snapshot
        .registrations
        .iter()
        .find(|registration| registration.path == wanted)
        .ok_or_else(|| {
            format!(
                "git has no worktree of {} at {}",
                repo.display(),
                dest.display()
            )
        })?;
    if registration.prunable {
        return Err(format!(
            "git's worktree at {} is stale: its checkout is no longer there",
            dest.display()
        ));
    }
    let top = git::run_path_with_timeout(dest, ["rev-parse", "--show-toplevel"], GIT_TIMEOUT)?;
    if git::norm(&top) != wanted {
        return Err(format!(
            "{} is inside another checkout ({}), not a worktree of its own",
            dest.display(),
            top.display()
        ));
    }
    let theirs = git::common_dir(dest, GIT_TIMEOUT)?;
    let ours = git::common_dir(repo, GIT_TIMEOUT)?;
    if theirs != ours {
        return Err(format!(
            "{} belongs to another repository, not {}",
            dest.display(),
            repo.display()
        ));
    }
    Ok(())
}

/// Removes the child's worktree at `dest`. With `discard`, whatever it holds
/// goes, and its `branch` too; otherwise git checks once more that it is clean.
///
/// Only a checkout that passes [`verify`] is removed, and only by `git
/// worktree remove`: if git refuses, the folder is left where it is and the
/// reason is returned, never deleted some other way. Anything else at that
/// path is left as it is too. A refusal never turns a finished delegation into
/// a failure the user cannot act on.
pub fn remove(
    data_dir: &Path,
    repo: &Path,
    dest: &Path,
    branch: &str,
    discard: bool,
) -> Result<(), String> {
    use crate::worktrees::git::run_with_timeout;
    let verified = verify(data_dir, repo, dest);
    // Bounded, so a wedged checkout cannot leave finalize (and the subagent)
    // stuck.
    let removed = match &verified {
        Ok(()) => crate::worktrees::worktree_remove_within(repo, dest, discard, GIT_TIMEOUT),
        Err(_) => Ok(()),
    };
    let gone = std::fs::symlink_metadata(dest).is_err();
    // A folder that was already gone leaves git's record of it. Only this
    // child's own is dropped, never another worktree's.
    if verified.is_err()
        && gone
        && contained(&data_dir.join("subagents"), dest).is_ok()
        && let Err(reason) = crate::worktrees::drop_missing_registration(repo, dest, discard)
    {
        tracing::warn!(path = %dest.display(), %reason, "left a subagent's worktree registration in place");
    }
    if discard {
        let _ = run_with_timeout(repo, ["branch", "-D", branch], GIT_TIMEOUT);
    }
    if gone {
        return Ok(());
    }
    let reason = match (verified, removed) {
        (Err(reason), _) => format!("it is not the subagent's checkout: {reason}"),
        (Ok(()), Err(reason)) => format!("git would not remove it: {reason}"),
        (Ok(()), Ok(())) => "git left it in place".to_owned(),
    };
    tracing::warn!(path = %dest.display(), %reason, "left a subagent's folder in place");
    Err(reason)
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
/// While something the child started may still run there (`in_use`), checkout
/// and branch both stay, whatever else holds: its work would go on in a
/// deleted folder. Otherwise `discard` (a child stopped before any of its
/// turns completed) removes the checkout and its branch whatever they hold.
/// Without it the branch stays, and the checkout goes only when nothing in it
/// can be lost: git says it is clean, no git operation is unfinished, and its
/// commits are on a branch. Git's own refusal to remove it is the last word.
pub fn settle(
    data_dir: &Path,
    repo: &Path,
    dest: &Path,
    branch: &str,
    discard: bool,
    in_use: bool,
) -> Settled {
    let mut settled = Settled::default();
    match verify(data_dir, repo, dest) {
        Ok(()) => {
            let changes = changes(dest);
            if in_use {
                settled.kept = Some("work it started may still be using it".into());
            } else if !discard {
                settled.kept = match &changes {
                    Ok(changes) if changes.is_empty() => {
                        crate::worktrees::verify_holds_no_loose_work(repo, dest)
                            .err()
                            .map(|reason| format!("removing it could lose work ({reason})"))
                    }
                    Ok(_) => Some("it has uncommitted changes".into()),
                    Err(error) => Some(format!(
                        "git could not say whether it has uncommitted changes ({error})"
                    )),
                };
            }
            settled.changes = changes.unwrap_or_default();
        }
        // What is there could not be confirmed as the child's checkout, so
        // its files were not read either: it stays as it is, and the parent
        // hears that they may be there.
        Err(reason) if (!discard || in_use) && std::fs::symlink_metadata(dest).is_ok() => {
            tracing::warn!(worktree = %dest.display(), %reason, "left a subagent's folder in place");
            settled.kept = Some(format!(
                "it could not be confirmed as the subagent's checkout, so its files were not read ({reason})"
            ));
            return settled;
        }
        // Nothing there, or nothing to keep: `remove` checks again and tidies
        // git's own records.
        Err(_) => {}
    }
    if settled.kept.is_none()
        && let Err(reason) = remove(data_dir, repo, dest, branch, discard)
        && !discard
    {
        settled.kept = Some(reason);
    }
    if settled.kept.is_some() && verify(data_dir, repo, dest).is_ok() {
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
        assert!(refused.contains("another repository"), "{refused}");
        assert!(remove(data.path(), repo.path(), &other, "rein/sa-two", true).is_err());
        assert!(other.join("keep.txt").exists());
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

    /// Git refuses what rein's own look missed, and that keeps the checkout.
    #[test]
    fn a_checkout_git_refuses_to_remove_is_reported_as_kept() {
        let repo = repo_with_a_commit();
        let data = tempfile::tempdir().expect("data");
        let dest = worktree_path(data.path(), ONE).expect("path");
        create(repo.path(), &dest, "rein/sa-one", false).expect("create");
        std::fs::write(dest.join("late.txt"), "written after the look").expect("work");
        let refused = remove(data.path(), repo.path(), &dest, "rein/sa-one", false)
            .expect_err("git finds the file");
        assert!(refused.contains("git would not remove it"), "{refused}");
        assert!(dest.join("late.txt").exists());

        std::fs::remove_file(dest.join("late.txt")).expect("clean again");
        git(
            repo.path(),
            &["worktree", "lock", dest.to_str().expect("utf-8")],
        );
        let settled = settle(data.path(), repo.path(), &dest, "rein/sa-one", false, false);
        let kept = settled.kept.expect("the parent is told");
        assert!(kept.contains("git would not remove it"), "{kept}");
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
        assert!(left.contains("git would not remove it"), "{left}");
        assert!(dest.join("a").exists(), "the checkout is left as it was");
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
