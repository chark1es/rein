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

//!
//! A cached identity is revalidated on every use without running git: it
//! carries a fingerprint of what it was derived from (the workspace folder,
//! its `.git` entry, the git common dir, and for a repository with no commit
//! yet whether `HEAD` now names one). A checkout replaced at the same path,
//! a folder turned into a clone, or a first commit all change the
//! fingerprint, and the daemon withholds project memory until git has
//! answered again.

use std::path::{Path, PathBuf};
use std::process::Command;

/// What a key was derived from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdentityKind {
    /// A folder that is not inside a repository: a path key.
    Folder,
    /// A repository with no commit yet: a provisional path key, re-keyed to
    /// the repository key by its first commit.
    Unborn,
    /// A repository keyed by its root commit.
    Repository,
    /// A repository whose root commit cannot be trusted (shallow,
    /// unreadable): a machine-local path key that is never re-keyed.
    LocalRepository,
}

impl IdentityKind {
    /// The stored word.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Folder => "folder",
            Self::Unborn => "unborn",
            Self::Repository => "repository",
            Self::LocalRepository => "local_repository",
        }
    }

    /// Parses the stored word.
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "folder" => Self::Folder,
            "unborn" => Self::Unborn,
            "repository" => Self::Repository,
            "local_repository" => Self::LocalRepository,
            _ => return None,
        })
    }
}

/// A file system object's identity: device, inode and birth time where the
/// platform has them, so a folder deleted and recreated at the same path is
/// a different object even when the file system hands out the same inode
/// number again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileId {
    dev: u64,
    ino: u64,
    born: Option<u128>,
}

impl FileId {
    /// The identity of what `path` names now, following symlinks.
    pub fn of(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        let born = meta
            .created()
            .ok()
            .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|at| at.as_nanos());
        let (dev, ino) = Self::numbers(&meta);
        Some(Self { dev, ino, born })
    }

    #[cfg(unix)]
    fn numbers(meta: &std::fs::Metadata) -> (u64, u64) {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino())
    }

    #[cfg(not(unix))]
    fn numbers(_meta: &std::fs::Metadata) -> (u64, u64) {
        (0, 0)
    }
}

impl std::fmt::Display for FileId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}:{}", self.dev, self.ino, self.born.unwrap_or(0))
    }
}

/// What an identity was derived from, cheap to check again without git.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fingerprint {
    /// The workspace folder itself.
    workspace: Option<FileId>,
    /// The workspace's own `.git` entry (a directory, or a worktree's file).
    dot_git: Option<FileId>,
    /// The git common dir, for a repository.
    common_dir: Option<(PathBuf, Option<FileId>)>,
    /// For a repository with no commit yet: its `HEAD` file, and whether
    /// `HEAD` named a commit when the identity was made.
    head: Option<(PathBuf, bool)>,
}

impl Fingerprint {
    /// Whether the file system still looks the way it did. `false` when it
    /// changed or cannot be read.
    pub fn still_holds(&self, workspace: &Path) -> bool {
        let Some(now) = FileId::of(workspace) else {
            return false;
        };
        if self.workspace != Some(now) {
            return false;
        }
        if FileId::of(&workspace.join(".git")) != self.dot_git {
            return false;
        }
        if let Some((dir, id)) = &self.common_dir
            && FileId::of(dir) != *id
        {
            return false;
        }
        if let Some((head, born)) = &self.head
            && head_names_a_commit(head) != Some(*born)
        {
            return false;
        }
        true
    }
}

/// Whether a `HEAD` file names an existing commit, read without git: a
/// detached `HEAD` does; a symbolic one does once its branch exists as a
/// loose ref or in `packed-refs`. `None` when it cannot be read.
fn head_names_a_commit(head: &Path) -> Option<bool> {
    let text = std::fs::read_to_string(head).ok()?;
    let text = text.trim();
    let Some(reference) = text.strip_prefix("ref:") else {
        return Some(!text.is_empty());
    };
    let reference = reference.trim();
    let git_dir = head.parent()?;
    // A linked worktree's HEAD lives in its own git dir; its branches live
    // in the common dir that `commondir` names.
    let common = std::fs::read_to_string(git_dir.join("commondir"))
        .ok()
        .map(|relative| git_dir.join(relative.trim()))
        .unwrap_or_else(|| git_dir.to_path_buf());
    for dir in [git_dir, common.as_path()] {
        if dir.join(reference).is_file() {
            return Some(true);
        }
        if let Ok(packed) = std::fs::read_to_string(dir.join("packed-refs"))
            && packed.lines().any(|line| {
                line.split_once(' ')
                    .is_some_and(|(_, name)| name == reference)
            })
        {
            return Some(true);
        }
    }
    Some(false)
}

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
    /// What the key was derived from.
    pub kind: IdentityKind,
    /// The repository's git common dir and its file identity
    /// (`<path>\0<dev:ino:birth>`), for a repository: a provisional key is moved
    /// to the repository key only when the repository that got its first
    /// commit is this same one.
    pub anchor: Option<String>,
    /// Why a repository got a machine-local path key instead of its root
    /// commit (a shallow clone, unreadable history), for the log.
    pub fallback: Option<&'static str>,
    /// What to check before the identity is used again.
    pub fingerprint: Fingerprint,
}

impl ProjectIdentity {
    /// Whether the key is a repository key.
    pub fn is_git(&self) -> bool {
        self.key.starts_with("git:")
    }

    /// Whether this is a path key for a repository that has no commit yet:
    /// it is re-keyed once the first commit exists.
    pub fn provisional(&self) -> bool {
        self.kind == IdentityKind::Unborn
    }

    /// Whether the file system still looks the way it did when this was
    /// resolved. Cheap (a few `stat` calls, no git).
    pub fn still_current(&self) -> bool {
        self.fingerprint.still_holds(Path::new(&self.path))
    }
}

fn anchor(common_dir: &Path, id: Option<FileId>) -> Option<String> {
    id.map(|id| format!("{}\0{id}", common_dir.display()))
}

/// Resolves `workspace` on `host`.
///
/// The fingerprint is taken before git runs, so a checkout swapped while git
/// reads it leaves a fingerprint that no longer holds, and the next use
/// resolves again instead of trusting what git saw halfway.
pub fn resolve(workspace: &Path, host: &str) -> ProjectIdentity {
    let canonical = std::fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    let path = workspace.display().to_string();
    let mut fingerprint = Fingerprint {
        workspace: FileId::of(workspace),
        dot_git: FileId::of(&workspace.join(".git")),
        common_dir: None,
        head: None,
    };
    let Some(common_dir) = git_common_dir(&canonical) else {
        return ProjectIdentity {
            key: path_key(host, &canonical),
            display_name: folder_name(&canonical),
            path,
            root_commit: None,
            kind: IdentityKind::Folder,
            anchor: None,
            fallback: None,
            fingerprint,
        };
    };
    let common_id = FileId::of(&common_dir);
    fingerprint.common_dir = Some((common_dir.clone(), common_id));
    let anchor = anchor(&common_dir, common_id);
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
    let local = |kind: IdentityKind, fallback: Option<&'static str>, fingerprint: Fingerprint| {
        ProjectIdentity {
            key: path_key(host, &main),
            display_name: display_name.clone(),
            path: path.clone(),
            root_commit: None,
            kind,
            anchor: anchor.clone(),
            fallback,
            fingerprint,
        }
    };
    match root_commit(&canonical) {
        Root::Commit(root) => ProjectIdentity {
            key: format!("git:{root}"),
            display_name: display_name.clone(),
            path: path.clone(),
            root_commit: Some(root),
            kind: IdentityKind::Repository,
            anchor: anchor.clone(),
            fallback: None,
            fingerprint,
        },
        Root::Unborn => {
            // The first commit is noticed without git: HEAD's branch appears.
            fingerprint.head = git_dir(&canonical).map(|dir| {
                let head = dir.join("HEAD");
                let born = head_names_a_commit(&head).unwrap_or(false);
                (head, born)
            });
            local(IdentityKind::Unborn, None, fingerprint)
        }
        Root::Shallow => local(
            IdentityKind::LocalRepository,
            Some("a shallow clone has no root commit to name it by"),
            fingerprint,
        ),
        Root::Unreadable => local(
            IdentityKind::LocalRepository,
            Some("git could not read the repository's history"),
            fingerprint,
        ),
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

fn git_dir(dir: &Path) -> Option<PathBuf> {
    let output = git(dir)
        .args(["rev-parse", "--absolute-git-dir"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!raw.is_empty()).then(|| PathBuf::from(raw))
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
        assert!(!identity.provisional());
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
        assert!(!a.provisional());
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
        assert!(!identity.provisional());
        assert!(identity.fallback.is_some());
    }

    #[test]
    fn an_empty_repository_is_provisional_until_its_first_commit() {
        let dir = tempfile::tempdir().unwrap();
        run(dir.path(), &["init", "-q"]);
        let before = resolve(dir.path(), "host");
        assert!(before.key.starts_with("path:"));
        assert!(before.provisional());
        std::fs::write(dir.path().join("a"), "a").unwrap();
        run(dir.path(), &["add", "a"]);
        run(dir.path(), &["commit", "-q", "-m", "init"]);
        let after = resolve(dir.path(), "host");
        assert!(after.key.starts_with("git:"));
        assert!(!after.provisional());
    }

    fn commit_in(dir: &Path, file: &str) {
        std::fs::write(dir.join(file), file).unwrap();
        run(dir, &["add", file]);
        run(dir, &["commit", "-q", "-m", file]);
    }

    #[test]
    fn a_checkout_replaced_at_the_same_path_breaks_the_fingerprint() {
        let parent = tempfile::tempdir().unwrap();
        let path = parent.path().join("work");
        std::fs::create_dir(&path).unwrap();
        run(&path, &["init", "-q"]);
        commit_in(&path, "a");
        let identity = resolve(&path, "host");
        assert!(identity.still_current());
        // Another, unrelated repository at the same path (the old checkout
        // moved aside, as a re-clone does).
        std::fs::rename(&path, parent.path().join("old")).unwrap();
        std::fs::create_dir(&path).unwrap();
        run(&path, &["init", "-q"]);
        commit_in(&path, "b");
        assert!(!identity.still_current());
        assert_ne!(resolve(&path, "host").key, identity.key);
    }

    #[test]
    fn a_folder_that_becomes_a_repository_breaks_the_fingerprint() {
        let dir = tempfile::tempdir().unwrap();
        let identity = resolve(dir.path(), "host");
        assert_eq!(identity.kind, IdentityKind::Folder);
        assert!(identity.still_current());
        run(dir.path(), &["init", "-q"]);
        assert!(!identity.still_current());
    }

    #[test]
    fn a_first_commit_breaks_an_unborn_fingerprint_and_later_commits_do_not() {
        let dir = tempfile::tempdir().unwrap();
        run(dir.path(), &["init", "-q"]);
        let unborn = resolve(dir.path(), "host");
        assert_eq!(unborn.kind, IdentityKind::Unborn);
        assert!(unborn.still_current());
        commit_in(dir.path(), "a");
        assert!(!unborn.still_current());
        let born = resolve(dir.path(), "host");
        assert_eq!(born.kind, IdentityKind::Repository);
        assert_eq!(born.anchor, unborn.anchor, "the same repository");
        commit_in(dir.path(), "b");
        assert!(born.still_current());
    }

    #[test]
    fn a_missing_workspace_does_not_hold() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gone");
        std::fs::create_dir(&path).unwrap();
        let identity = resolve(&path, "host");
        std::fs::remove_dir(&path).unwrap();
        assert!(!identity.still_current());
    }
}
