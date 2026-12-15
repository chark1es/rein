//! Git worktrees for isolated subagents (ADR-039).
//!
//! A worktree-isolated child runs in `<data_dir>/subagents/<subagent id>/worktree`
//! on its own branch. The parent workspace keeps its checkout, so the child can
//! build and test without fighting the parent's uncommitted work. On settle the
//! worktree directory is removed but the branch is kept; cancelling removes the
//! branch too, because nobody asked for that work.

use std::path::{Path, PathBuf};

use rein_protocol::SubagentFileChange;

/// Whether `path` is inside a git work tree.
pub fn is_git_repo(path: &Path) -> bool {
    crate::worktrees::git::is_git_repo(path)
}

/// Creates a worktree at `dest` on a new `branch` from `repo`'s `HEAD`.
pub fn create(repo: &Path, dest: &Path, branch: &str) -> Result<(), String> {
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
    let mut command = crate::worktrees::git::git_command();
    command
        .arg("-C")
        .arg(repo)
        .args(["worktree", "add", "-b", branch])
        .arg(dest);
    crate::worktrees::git::run_command(&mut command, CREATE_TIMEOUT)
        .map(drop)
        .map_err(|error| format!("git worktree add failed for {}: {error}", dest.display()))
}

/// Checks out the existing `branch` at `dest` again, for a follow-up to a
/// child whose worktree was removed when it finished (its branch was kept).
pub fn reattach(repo: &Path, dest: &Path, branch: &str) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            format!(
                "could not create the subagent worktree directory {}: {error}",
                parent.display()
            )
        })?;
    }
    // A removed worktree can leave git metadata that refuses the path.
    let _ = crate::worktrees::git::run_with_timeout(repo, ["worktree", "prune"], GIT_TIMEOUT);
    let mut command = crate::worktrees::git::git_command();
    command
        .arg("-C")
        .arg(repo)
        .args(["worktree", "add"])
        .arg(dest)
        .arg(branch);
    crate::worktrees::git::run_command(&mut command, CREATE_TIMEOUT)
        .map(drop)
        .map_err(|error| {
            format!(
                "could not check out the subagent's branch {branch} again at {}: {error}",
                dest.display()
            )
        })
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

/// Removes the child's worktree at `dest`, and its `branch` too when
/// `delete_branch`.
///
/// Only a checkout that passes [`verify`] is removed, and only by `git
/// worktree remove`: if git refuses, the folder is left where it is and the
/// reason is returned, never deleted some other way. Anything else at that
/// path is left as it is too. The caller logs what comes back rather than
/// turning a finished delegation into a failure the user cannot act on.
pub fn remove(
    data_dir: &Path,
    repo: &Path,
    dest: &Path,
    branch: &str,
    delete_branch: bool,
) -> Result<(), String> {
    use crate::worktrees::git::run_with_timeout;
    let verified = verify(data_dir, repo, dest);
    // Each call has the tracker's per-command deadline, so a wedged checkout
    // cannot leave finalize (and the subagent) stuck.
    let removed = match &verified {
        Ok(()) => run_with_timeout(
            repo,
            [
                std::ffi::OsStr::new("worktree"),
                std::ffi::OsStr::new("remove"),
                std::ffi::OsStr::new("--force"),
                dest.as_os_str(),
            ],
            GIT_TIMEOUT,
        )
        .map(drop),
        Err(_) => Ok(()),
    };
    // A worktree directory that was already removed still leaves git metadata;
    // prune keeps the parent repository's `git worktree list` honest.
    let _ = run_with_timeout(repo, ["worktree", "prune"], GIT_TIMEOUT);
    if delete_branch {
        let _ = run_with_timeout(repo, ["branch", "-D", branch], GIT_TIMEOUT);
    }
    if std::fs::symlink_metadata(dest).is_err() {
        return Ok(());
    }
    let reason = match (verified, removed) {
        (Err(reason), _) => format!("it is not the subagent's checkout: {reason}"),
        (Ok(()), Err(reason)) => format!("git would not remove it: {reason}"),
        (Ok(()), Ok(())) => "git left it in place".to_owned(),
    };
    tracing::warn!(path = %dest.display(), %reason, "left a subagent's folder in place");
    Err(format!("left {} in place: {reason}", dest.display()))
}

/// Files changed in a worktree, read from `git status --porcelain`.
///
/// Call this **before** [`remove`]; it is what the parent's result card shows.
pub fn changes(worktree: &Path) -> Vec<SubagentFileChange> {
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
    let Ok(stdout) = git::run_bytes_with_timeout(worktree, args, GIT_TIMEOUT) else {
        return Vec::new();
    };
    parse_porcelain_z(&stdout)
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
/// that exists, after links are resolved.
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
        create(repo.path(), &dest, "rein/sa-one").expect("create");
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
        assert!(
            dest.join("keep.txt").exists(),
            "a stranger's folder is kept"
        );
        assert!(moved.join("a").exists(), "the moved checkout is untouched");

        // A repository of its own at the path, which git would not call
        // stale: still not this repository's checkout.
        let other = worktree_path(data.path(), TWO).expect("path");
        create(repo.path(), &other, "rein/sa-two").expect("create");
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
        for (id, branch, switch) in [
            (
                ONE,
                "rein/sa-one",
                &["checkout", "-q", "-b", "feature/x"][..],
            ),
            (TWO, "rein/sa-two", &["checkout", "-q", "--detach"][..]),
        ] {
            let dest = worktree_path(data.path(), id).expect("path");
            create(repo.path(), &dest, branch).expect("create");
            git(&dest, switch);
            std::fs::write(dest.join("new.txt"), "work").expect("work");
            verify(data.path(), repo.path(), &dest).expect("still the child's checkout");
            assert!(
                changes(&dest).iter().any(|change| change.path == "new.txt"),
                "{switch:?}"
            );
            remove(data.path(), repo.path(), &dest, branch, false).expect("removed");
            assert!(!dest.exists(), "{switch:?}");
        }
    }

    /// When git refuses to remove the checkout, the folder stays: nothing
    /// deletes it another way.
    #[test]
    fn a_checkout_git_will_not_remove_is_left_in_place() {
        let repo = repo_with_a_commit();
        let data = tempfile::tempdir().expect("data");
        let dest = worktree_path(data.path(), ONE).expect("path");
        create(repo.path(), &dest, "rein/sa-one").expect("create");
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
        create(repo.path(), &elsewhere, "rein/sa-one").expect("create");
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
}
