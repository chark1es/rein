//! Removing a checkout by moving it aside first (ADR-208).
//!
//! `git worktree remove` deletes in place: it stops at the first entry it
//! cannot delete (a locked file on Windows, a read-only folder, a dev server
//! still writing) and then deletes the registration anyway, leaving a
//! half-deleted folder whose tracked files look like edits and whose ignored
//! files (`.env.local`) are already gone (t3code #53508, #44406).
//!
//! A clear instead renames the whole checkout into `<root>/.rein-trash/<id>`,
//! where `<root>` is the worktree location or the daemon's data directory
//! holding it. The rename is atomic on one filesystem and fails up front when
//! the folder is in use, so either nothing moved or everything did. Only then
//! is the registration dropped, and the folder is deleted in the background,
//! with no deadline. A startup sweep finishes what a stopped daemon left.

use std::io;
use std::path::{Path, PathBuf};

use super::git;

/// The folder, inside a worktree location or the data directory, that holds
/// checkouts on their way out. Watchers and the file search skip it.
pub(crate) const TRASH_DIR: &str = ".rein-trash";

/// The trash folder for a checkout at `path`: `<root>/.rein-trash` for the
/// deepest of `roots` that holds `path` (strictly), or `None` when none does.
/// A checkout outside rein's folders (a person's own worktree) is never
/// given a trash folder beside it.
pub(crate) fn trash_dir_for(path: &Path, roots: &[PathBuf]) -> Option<PathBuf> {
    let normal = git::norm(path);
    roots
        .iter()
        .filter(|root| {
            let root = git::norm(root);
            normal != root && normal.starts_with(&root)
        })
        .max_by_key(|root| git::norm(root).components().count())
        .map(|root| root.join(TRASH_DIR))
}

/// How a move into the trash went.
#[derive(Debug)]
pub(crate) enum MoveAside {
    /// Everything is now at this path.
    Moved(PathBuf),
    /// The trash is on another filesystem: nothing moved, and the caller
    /// removes the checkout the old way.
    CrossDevice,
    /// Something holds the folder open (Windows) or it is a mount point:
    /// nothing moved.
    InUse(io::Error),
    /// Any other failure: nothing moved.
    Failed(io::Error),
}

/// Renames the checkout at `path` into `trash` under a fresh name.
pub(crate) fn move_aside(path: &Path, trash: &Path) -> MoveAside {
    if let Err(error) = create_private_dir(trash) {
        return MoveAside::Failed(error);
    }
    let moved = trash.join(uuid::Uuid::now_v7().simple().to_string());
    match std::fs::rename(path, &moved) {
        Ok(()) => MoveAside::Moved(moved),
        Err(error) if crosses_devices(&error) => MoveAside::CrossDevice,
        Err(error) if in_use(&error) => MoveAside::InUse(error),
        Err(error) => MoveAside::Failed(error),
    }
}

/// Puts a moved checkout back where it was. Never replaces a folder that
/// has files in it (a rename onto one fails).
pub(crate) fn put_back(moved: &Path, path: &Path) -> io::Result<()> {
    std::fs::rename(moved, path)
}

/// Deletes a moved checkout on its own thread, with no deadline. A failure
/// is logged and left for the next startup's sweep.
pub(crate) fn delete_in_background(moved: PathBuf) -> Option<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("worktree-trash".into())
        .spawn(move || {
            if let Err(error) = remove_tree(&moved) {
                tracing::warn!(
                    %error,
                    path = %moved.display(),
                    "could not delete a removed worktree; the next start tries again"
                );
            }
        })
        .map_err(|error| tracing::warn!(%error, "could not start the worktree trash delete"))
        .ok()
}

/// Lists what a stopped daemon left in each root's trash and deals with it on
/// a background thread. The listing is taken now, before any clear can run,
/// so a checkout a clear is moving meanwhile is never touched.
///
/// - An entry whose registration is gone (its `.git` file names an admin dir
///   that no longer exists, or it has no `.git` file left) is deleted.
/// - An entry whose registration is still there was moved by a clear that
///   stopped before dropping it: it is put back where its registration says
///   it lives, when nothing is there now, and kept otherwise.
///
/// Only names this module makes (32 hex digits) are touched, so a project
/// folder that happens to be called `.rein-trash` loses nothing.
pub(crate) fn sweep(roots: &[PathBuf]) -> Option<std::thread::JoinHandle<()>> {
    let entries: Vec<PathBuf> = roots
        .iter()
        .flat_map(|root| {
            std::fs::read_dir(root.join(TRASH_DIR))
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
                .filter(|entry| is_trash_name(&entry.file_name()))
                .map(|entry| entry.path())
                .collect::<Vec<_>>()
        })
        .collect();
    if entries.is_empty() {
        return None;
    }
    std::thread::Builder::new()
        .name("worktree-trash-sweep".into())
        .spawn(move || {
            for entry in entries {
                sweep_entry(&entry);
            }
        })
        .map_err(|error| tracing::warn!(%error, "could not start the worktree trash sweep"))
        .ok()
}

fn sweep_entry(entry: &Path) {
    let admin = git::gitfile_target(&entry.join(".git"));
    if let Some(admin) = admin.filter(|admin| admin.is_dir()) {
        // The registration is still there: this checkout was never removed.
        let home = std::fs::read_to_string(admin.join("gitdir"))
            .ok()
            .map(|line| PathBuf::from(line.trim()))
            .and_then(|gitfile| gitfile.parent().map(Path::to_path_buf));
        match home {
            Some(home) if !home.exists() => match put_back(entry, &home) {
                Ok(()) => tracing::info!(
                    path = %home.display(),
                    "put back a worktree an interrupted clear had moved aside"
                ),
                Err(error) => tracing::warn!(
                    %error,
                    path = %entry.display(),
                    "could not put back a worktree an interrupted clear had moved aside"
                ),
            },
            _ => tracing::warn!(
                path = %entry.display(),
                "kept a worktree an interrupted clear had moved aside: its old folder is taken"
            ),
        }
        return;
    }
    if let Err(error) = remove_tree(entry) {
        tracing::warn!(%error, path = %entry.display(), "could not delete a removed worktree");
    }
}

/// Whether `name` is one this module gives a moved checkout.
fn is_trash_name(name: &std::ffi::OsStr) -> bool {
    name.to_str()
        .is_some_and(|name| name.len() == 32 && name.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Deletes `path` and everything in it, without following symlinks. A first
/// failure (a read-only folder or file) makes the tree writable and tries
/// once more.
pub(crate) fn remove_tree(path: &Path) -> io::Result<()> {
    match std::fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => {
            make_writable(path);
            match std::fs::remove_dir_all(path) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                other => other,
            }
        }
    }
}

/// Lets the owner delete every entry under `path`: folders get owner write
/// and search (Unix), files lose their read-only flag (Windows). Symlinks are
/// never followed.
fn make_writable(path: &Path) {
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(meta) = std::fs::symlink_metadata(&dir) else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }
        writable(&dir, &meta);
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                stack.push(entry.path());
            } else if !file_type.is_symlink()
                && let Ok(meta) = entry.metadata()
            {
                writable(&entry.path(), &meta);
            }
        }
    }
}

#[cfg(unix)]
fn writable(path: &Path, meta: &std::fs::Metadata) {
    use std::os::unix::fs::PermissionsExt;
    // Unlinking needs write and search on the folder; a file's own mode
    // does not matter on Unix.
    if meta.is_dir() {
        let mode = meta.permissions().mode();
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode | 0o700));
    }
}

#[cfg(not(unix))]
fn writable(path: &Path, meta: &std::fs::Metadata) {
    let mut permissions = meta.permissions();
    if permissions.readonly() {
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        let _ = std::fs::set_permissions(path, permissions);
    }
}

/// Creates `dir` (and its parents) readable only by its owner.
fn create_private_dir(dir: &Path) -> io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

/// Whether a rename failed because source and target are on different
/// filesystems (`EXDEV`; `ERROR_NOT_SAME_DEVICE` on Windows).
fn crosses_devices(error: &io::Error) -> bool {
    #[cfg(unix)]
    {
        error.raw_os_error() == Some(libc::EXDEV)
    }
    #[cfg(windows)]
    {
        error.raw_os_error() == Some(17)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = error;
        false
    }
}

/// Whether a rename failed because something holds the folder: an open
/// handle on Windows (sharing or lock violation, or access denied, which is
/// what renaming a folder with an open file in it reports), or a mount point
/// on Unix (`EBUSY`).
fn in_use(error: &io::Error) -> bool {
    #[cfg(unix)]
    {
        error.raw_os_error() == Some(libc::EBUSY)
    }
    #[cfg(windows)]
    {
        matches!(error.raw_os_error(), Some(5 | 32 | 33))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = error;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_deepest_holding_root_gets_the_trash_and_outside_paths_none() {
        let base = tempfile::tempdir().expect("base");
        let data = base.path().join("data");
        let location = data.join("worktrees");
        std::fs::create_dir_all(location.join("proj/branch")).expect("dirs");
        let roots = vec![data.clone(), location.clone()];
        assert_eq!(
            trash_dir_for(&location.join("proj/branch"), &roots),
            Some(location.join(TRASH_DIR))
        );
        assert_eq!(
            trash_dir_for(&data.join("subagents/sa/x"), &roots),
            Some(data.join(TRASH_DIR))
        );
        assert_eq!(trash_dir_for(&location, &roots), Some(data.join(TRASH_DIR)));
        assert_eq!(trash_dir_for(&data, &roots), None, "a root itself");
        assert_eq!(
            trash_dir_for(&base.path().join("elsewhere/wt"), &roots),
            None,
            "a person's own worktree gets no trash beside it"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_tree_with_a_read_only_folder_is_still_deleted() {
        use std::os::unix::fs::PermissionsExt;
        let base = tempfile::tempdir().expect("base");
        let tree = base.path().join("tree");
        let locked = tree.join("locked");
        std::fs::create_dir_all(&locked).expect("dirs");
        std::fs::write(locked.join("file"), "x").expect("file");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).expect("chmod");
        remove_tree(&tree).expect("removed");
        assert!(!tree.exists());
    }

    #[test]
    fn the_sweep_deletes_unregistered_entries_and_leaves_other_names() {
        let base = tempfile::tempdir().expect("base");
        let trash = base.path().join(TRASH_DIR);
        let gone = trash.join("0123456789abcdef0123456789abcdef");
        std::fs::create_dir_all(gone.join("src")).expect("entry");
        std::fs::write(
            gone.join(".git"),
            format!("gitdir: {}\n", base.path().join("missing-admin").display()),
        )
        .expect("gitfile");
        let other = trash.join("my-branch");
        std::fs::create_dir_all(&other).expect("other");
        if let Some(sweep) = sweep(&[base.path().to_path_buf()]) {
            sweep.join().expect("sweep");
        }
        assert!(!gone.exists(), "an unregistered entry is deleted");
        assert!(other.is_dir(), "a name rein never makes is left alone");
    }

    #[test]
    fn the_sweep_puts_back_an_entry_whose_registration_is_still_there() {
        let base = tempfile::tempdir().expect("base");
        let home = base.path().join("wt");
        let admin = base.path().join("admin");
        std::fs::create_dir_all(&admin).expect("admin");
        std::fs::write(
            admin.join("gitdir"),
            format!("{}\n", home.join(".git").display()),
        )
        .expect("admin gitdir");
        let moved = base
            .path()
            .join(TRASH_DIR)
            .join("fedcba9876543210fedcba9876543210");
        std::fs::create_dir_all(&moved).expect("moved");
        std::fs::write(moved.join(".git"), format!("gitdir: {}\n", admin.display()))
            .expect("gitfile");
        std::fs::write(moved.join(".env.local"), "SECRET=kept").expect("ignored file");
        if let Some(sweep) = sweep(&[base.path().to_path_buf()]) {
            sweep.join().expect("sweep");
        }
        assert!(!moved.exists());
        assert!(
            home.join(".env.local").is_file(),
            "the checkout is back where its registration says"
        );
    }
}
