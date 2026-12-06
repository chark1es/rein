//! Stable project identity (ADR-084).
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
//!
//! The key decides which project's memory a thread receives, so git is run
//! the way rein's worktree tracker runs it: inherited variables that point
//! git at another repository, object store or config are removed, and
//! replacement refs and grafts (which can splice another history under
//! `HEAD`) are ignored. A shallow clone has no true root commit, so it gets
//! a machine-local path key instead of a guess; so does a repository whose
//! history git cannot read.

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
    /// Why a repository got a machine-local path key instead of its root
    /// commit (a shallow clone, unreadable history), for the log.
    pub fallback: Option<&'static str>,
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
            fallback: None,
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
    let local = |provisional: bool, fallback: Option<&'static str>| ProjectIdentity {
        key: path_key(host, &main),
        display_name: display_name.clone(),
        path: path.clone(),
        root_commit: None,
        provisional,
        fallback,
    };
    match root_commit(&canonical) {
        Root::Commit(root) => ProjectIdentity {
            key: format!("git:{root}"),
            display_name: display_name.clone(),
            path: path.clone(),
            root_commit: Some(root),
            provisional: false,
            fallback: None,
        },
        Root::Unborn => local(true, None),
        Root::Shallow => local(
            false,
            Some("a shallow clone has no root commit to name it by"),
        ),
        Root::Unreadable => local(false, Some("git could not read the repository's history")),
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

/// Inherited variables that would make git read another repository, index,
/// object store, namespace or config than the workspace's own.
const REDIRECTING_VARS: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_CEILING_DIRECTORIES",
    "GIT_DISCOVERY_ACROSS_FILESYSTEM",
    "GIT_REPLACE_REF_BASE",
    "GIT_SHALLOW_FILE",
    "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_NOSYSTEM",
];

/// A path that always reads as an empty file.
#[cfg(not(windows))]
const EMPTY_FILE: &str = "/dev/null";
#[cfg(windows)]
const EMPTY_FILE: &str = "NUL";

fn git(dir: &Path) -> Command {
    let mut command = Command::new("git");
    for name in REDIRECTING_VARS {
        command.env_remove(name);
    }
    command
        // Replacement refs and grafts rewrite parent links: either could
        // splice another project's history under `HEAD` and hand this
        // workspace that project's key.
        .arg("--no-replace-objects")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_GRAFT_FILE", EMPTY_FILE)
        .arg("-C")
        .arg(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C")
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

enum Root {
    /// The lowest root commit reachable from `HEAD`.
    Commit(String),
    /// No commit yet.
    Unborn,
    /// A shallow clone: its oldest commit is not the root.
    Shallow,
    /// git failed for another reason.
    Unreadable,
}

/// The lowest root commit reachable from `HEAD`, so a repository with
/// several roots (a merged history) still has one stable answer.
fn root_commit(dir: &Path) -> Root {
    let Ok(head) = git(dir)
        .args(["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])
        .output()
    else {
        return Root::Unreadable;
    };
    if !head.status.success() {
        // `--verify --quiet` fails quietly for an unborn branch; anything
        // else (a corrupt repository) is unreadable.
        return if head.stderr.is_empty() {
            Root::Unborn
        } else {
            Root::Unreadable
        };
    }
    match git(dir)
        .args(["rev-parse", "--is-shallow-repository"])
        .output()
    {
        Ok(output) if output.status.success() => {
            if String::from_utf8_lossy(&output.stdout).trim() != "false" {
                return Root::Shallow;
            }
        }
        _ => return Root::Unreadable,
    }
    let Ok(output) = git(dir)
        .args(["rev-list", "--max-parents=0", "HEAD"])
        .output()
    else {
        return Root::Unreadable;
    };
    if !output.status.success() {
        return Root::Unreadable;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| line.len() >= 40 && line.chars().all(|c| c.is_ascii_hexdigit()))
        .map(str::to_owned)
        .min()
        .map_or(Root::Unreadable, Root::Commit)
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

    fn head(dir: &Path) -> String {
        let output = Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(dir)
            .output()
            .expect("git");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    #[test]
    fn replacement_refs_and_grafts_cannot_borrow_another_projects_key() {
        let own = repo();
        let own_key = resolve(own.path(), "host").key;
        let other = tempfile::tempdir().unwrap();
        run(other.path(), &["init", "-q"]);
        std::fs::write(other.path().join("b"), "b").unwrap();
        run(other.path(), &["add", "b"]);
        run(other.path(), &["commit", "-q", "-m", "other root"]);
        std::fs::write(other.path().join("c"), "c").unwrap();
        run(other.path(), &["add", "c"]);
        run(other.path(), &["commit", "-q", "-m", "other second"]);
        let other_key = resolve(other.path(), "host").key;
        assert_ne!(own_key, other_key);
        let own_root = head(own.path());
        let other_head = head(other.path());
        // Bring the other history's objects in, then splice it under our root.
        run(
            own.path(),
            &[
                "fetch",
                "-q",
                other.path().to_str().unwrap(),
                "HEAD:refs/other",
            ],
        );
        run(own.path(), &["replace", &own_root, &other_head]);
        let plain = Command::new("git")
            .args(["rev-list", "--max-parents=0", "HEAD"])
            .current_dir(own.path())
            .output()
            .unwrap();
        assert!(
            String::from_utf8_lossy(&plain.stdout).contains(&other_key["git:".len()..]),
            "the replacement really redirects an unprotected git"
        );
        assert_eq!(resolve(own.path(), "host").key, own_key);
        run(own.path(), &["replace", "-d", &own_root]);
        // A graft file does the same through another door.
        let grafts = own.path().join(".git/info/grafts");
        std::fs::create_dir_all(grafts.parent().unwrap()).unwrap();
        std::fs::write(&grafts, format!("{own_root} {other_head}\n")).unwrap();
        let plain = Command::new("git")
            .args(["rev-list", "--max-parents=0", "HEAD"])
            .current_dir(own.path())
            .output()
            .unwrap();
        assert!(
            String::from_utf8_lossy(&plain.stdout).contains(&other_key["git:".len()..]),
            "the graft really redirects an unprotected git"
        );
        assert_eq!(resolve(own.path(), "host").key, own_key);
    }

    #[test]
    fn inherited_variables_that_point_git_elsewhere_are_dropped() {
        let command = git(Path::new("/tmp"));
        let envs: Vec<(String, Option<String>)> = command
            .get_envs()
            .map(|(key, value)| {
                (
                    key.to_string_lossy().into_owned(),
                    value.map(|value| value.to_string_lossy().into_owned()),
                )
            })
            .collect();
        for name in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_COMMON_DIR",
            "GIT_INDEX_FILE",
            "GIT_OBJECT_DIRECTORY",
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            "GIT_NAMESPACE",
            "GIT_CEILING_DIRECTORIES",
            "GIT_REPLACE_REF_BASE",
            "GIT_CONFIG_PARAMETERS",
        ] {
            assert!(
                envs.contains(&(name.to_owned(), None)),
                "{name} is not removed: {envs:?}"
            );
        }
        assert!(envs.contains(&("GIT_NO_REPLACE_OBJECTS".to_owned(), Some("1".to_owned()))));
        assert!(
            envs.iter()
                .any(|(key, value)| key == "GIT_GRAFT_FILE" && value.is_some())
        );
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(args[0], "--no-replace-objects");
    }

    #[test]
    fn a_shallow_clone_gets_a_machine_local_key_and_says_why() {
        let dir = repo();
        std::fs::write(dir.path().join("b"), "b").unwrap();
        run(dir.path(), &["add", "b"]);
        run(dir.path(), &["commit", "-q", "-m", "two"]);
        let full = resolve(dir.path(), "host").key;
        let parent = tempfile::tempdir().unwrap();
        let shallow = parent.path().join("shallow");
        run(
            parent.path(),
            &[
                "clone",
                "-q",
                "--depth",
                "1",
                &format!("file://{}", dir.path().display()),
                shallow.to_str().unwrap(),
            ],
        );
        let identity = resolve(&shallow, "host");
        assert!(identity.key.starts_with("path:"), "{identity:?}");
        assert_ne!(identity.key, full);
        assert!(!identity.provisional);
        assert!(identity.fallback.is_some());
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
