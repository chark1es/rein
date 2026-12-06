//! Stable project identity (ADR-083).
//!
//! A project key must be the same for every worktree and clone of one
//! repository on every machine, and must not depend on a path or on a remote
//! URL nobody verified. The repository's root commit has both properties:
//! `git:<sha of the root commit>`, read through the git common dir so linked
//! worktrees resolve to the same key. A folder that is not a repository (or a
//! repository with no commit yet) gets `path:<blake3(host, canonical path)>`,
//! which is machine-local and never synced.
//!
//! Forks share a root commit and therefore share project memory; the
//! per-project exclusion switch is the escape hatch.
//!
//! Resolution runs `git`, so callers keep it off the turn path: the daemon
//! resolves when a thread is created and caches by workspace path.

use std::path::{Path, PathBuf};
use std::process::Command;

/// What one workspace path resolved to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectIdentity {
    /// `git:<sha>` or `path:<hash>`.
    pub key: String,
    /// The repository (or folder) name.
    pub display_name: String,
    /// The workspace path that was resolved.
    pub path: String,
    /// The root commit, for a repository with one.
    pub root_commit: Option<String>,
    /// Whether this is a path key for a repository that has no commit yet:
    /// it is re-keyed once the first commit exists.
    pub provisional: bool,
}

impl ProjectIdentity {
    /// Whether the key is a repository key.
    pub fn is_git(&self) -> bool {
        self.key.starts_with("git:")
    }
}

/// Resolves `workspace` on `host`.
pub fn resolve(workspace: &Path, host: &str) -> ProjectIdentity {
    let canonical = std::fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    let path = workspace.display().to_string();
    let Some(common_dir) = git_common_dir(&canonical) else {
        return ProjectIdentity {
            key: path_key(host, &canonical),
            display_name: folder_name(&canonical),
            path,
            root_commit: None,
            provisional: false,
        };
    };
    // The main worktree is the common dir's parent for an ordinary
    // repository; a bare repository's common dir is the repository itself.
    let main = if common_dir.file_name().is_some_and(|name| name == ".git") {
        common_dir
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| canonical.clone())
    } else {
        common_dir.clone()
    };
    let display_name = folder_name(&main);
    match root_commit(&canonical) {
        Some(root) => ProjectIdentity {
            key: format!("git:{root}"),
            display_name,
            path,
            root_commit: Some(root),
            provisional: false,
        },
        None => ProjectIdentity {
            key: path_key(host, &main),
            display_name,
            path,
            root_commit: None,
            provisional: true,
        },
    }
}

/// The machine-local key for a folder.
pub fn path_key(host: &str, canonical: &Path) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(host.as_bytes());
    hasher.update(b"\0");
    hasher.update(canonical.display().to_string().as_bytes());
    format!("path:{}", &hasher.finalize().to_hex()[..32])
}

fn folder_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

fn git(dir: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(std::process::Stdio::null());
    command
}

fn git_common_dir(dir: &Path) -> Option<PathBuf> {
    let output = git(dir)
        .args(["rev-parse", "--git-common-dir"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if raw.is_empty() {
        return None;
    }
    let common = PathBuf::from(&raw);
    let common = if common.is_absolute() {
        common
    } else {
        dir.join(common)
    };
    Some(std::fs::canonicalize(&common).unwrap_or(common))
}

/// The lowest root commit reachable from `HEAD`, so a repository with
/// several roots (a merged history) still has one stable answer.
fn root_commit(dir: &Path) -> Option<String> {
    let output = git(dir)
        .args(["rev-list", "--max-parents=0", "HEAD"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| line.len() >= 40 && line.chars().all(|c| c.is_ascii_hexdigit()))
        .map(str::to_owned)
        .min()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@rein.invalid")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@rein.invalid")
            .status()
            .expect("git");
        assert!(status.success(), "git {args:?}");
    }

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        run(dir.path(), &["init", "-q"]);
        std::fs::write(dir.path().join("a"), "a").unwrap();
        run(dir.path(), &["add", "a"]);
        run(dir.path(), &["commit", "-q", "-m", "init"]);
        dir
    }

    #[test]
    fn a_repository_is_keyed_by_its_root_commit() {
        let dir = repo();
        let identity = resolve(dir.path(), "host_a");
        assert!(identity.key.starts_with("git:"), "{identity:?}");
        assert!(!identity.provisional);
        // Another machine resolves the same repository to the same key.
        assert_eq!(resolve(dir.path(), "host_b").key, identity.key);
        // A later commit does not change it.
        std::fs::write(dir.path().join("b"), "b").unwrap();
        run(dir.path(), &["add", "b"]);
        run(dir.path(), &["commit", "-q", "-m", "two"]);
        assert_eq!(resolve(dir.path(), "host_a").key, identity.key);
    }

    #[test]
    fn worktrees_and_clones_share_the_key() {
        let dir = repo();
        let key = resolve(dir.path(), "host").key;
        let worktree = dir.path().join("wt");
        run(
            dir.path(),
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "side",
                worktree.to_str().unwrap(),
            ],
        );
        assert_eq!(resolve(&worktree, "host").key, key);
        let clone_parent = tempfile::tempdir().unwrap();
        let clone = clone_parent.path().join("clone");
        run(
            clone_parent.path(),
            &[
                "clone",
                "-q",
                dir.path().to_str().unwrap(),
                clone.to_str().unwrap(),
            ],
        );
        assert_eq!(resolve(&clone, "host").key, key);
    }

    #[test]
    fn a_plain_folder_gets_a_machine_local_path_key() {
        let dir = tempfile::tempdir().unwrap();
        let a = resolve(dir.path(), "host_a");
        let b = resolve(dir.path(), "host_b");
        assert!(a.key.starts_with("path:"));
        assert_ne!(a.key, b.key, "a path key is per machine");
        assert!(!a.provisional);
    }

    #[test]
    fn an_empty_repository_is_provisional_until_its_first_commit() {
        let dir = tempfile::tempdir().unwrap();
        run(dir.path(), &["init", "-q"]);
        let before = resolve(dir.path(), "host");
        assert!(before.key.starts_with("path:"));
        assert!(before.provisional);
        std::fs::write(dir.path().join("a"), "a").unwrap();
        run(dir.path(), &["add", "a"]);
        run(dir.path(), &["commit", "-q", "-m", "init"]);
        let after = resolve(dir.path(), "host");
        assert!(after.key.starts_with("git:"));
        assert!(!after.provisional);
    }
}
