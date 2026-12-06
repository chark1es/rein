//! Stable project identity (ADR-084).
//!
//! A repository is keyed by its root commit, `git:<sha>`, read through the
//! git common dir so every worktree and clone of it, on every machine, has
//! the same key. Everything else (a plain folder, a repository with no commit
//! yet, a shallow clone, a repository git cannot read) gets a machine-local
//! `path:<blake3(host, canonical path, anchor)>`, where the anchor is the file
//! identity (device, inode, birth time) of the folder or of the repository's
//! common dir. A different folder or repository put at the same path is
//! therefore a different project, and no key is ever moved to another: a
//! repository's first commit makes it its `git:` project, and the notes saved
//! before stay on the folder's key.
//!
//! Forks share a root commit and therefore share project memory; the
//! per-project exclusion switch is the escape hatch.
//!
//! The key decides which project's memory a thread receives, so git is run
//! the way rein's worktree tracker runs it: inherited variables that point
//! git at another repository, object store or config are removed, and
//! replacement refs and grafts (which can splice another history under
//! `HEAD`) are ignored.
//!
//! An identity carries a [`Fingerprint`] of what it was derived from: the
//! workspace's and its `.git` entry's file identities, the common dir's, the
//! commit `HEAD` named and whether the repository was shallow. Checking it
//! reads files only (no git, except for a repository whose refs are not
//! plain files). The daemon checks it before every use and again right before
//! a block is sent.

use std::path::{Path, PathBuf};
use std::process::Command;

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

/// What a repository looked like when an identity was made.
#[derive(Clone, Debug, PartialEq, Eq)]
struct RepoMark {
    /// The workspace's own git dir, where its `HEAD` lives.
    git_dir: PathBuf,
    /// The common dir, where branches, `packed-refs` and `shallow` live.
    common_dir: PathBuf,
    /// The common dir's file identity: the repository's anchor.
    common_id: FileId,
    /// The commit `HEAD` named; `None` before the first commit.
    head: Option<String>,
    /// Whether the repository was shallow.
    shallow: bool,
}

/// What an identity was derived from, cheap to check again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fingerprint {
    workspace: FileId,
    dot_git: Option<FileId>,
    repo: Option<RepoMark>,
}

/// How a fingerprint compares with the file system now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Check {
    /// Nothing it depends on changed.
    Holds,
    /// The same repository, with `HEAD` on another commit: the key holds
    /// while the old root is still an ancestor of it.
    HeadMoved(String),
    /// Something else changed, or could not be read.
    Broken,
}

impl Fingerprint {
    /// Takes a fingerprint of `workspace`, with `repo` the repository's git
    /// dir and common dir when it is one. `None` when anything it needs
    /// cannot be read.
    fn take(workspace: &Path, repo: Option<(&Path, &Path)>) -> Option<Self> {
        let workspace_id = FileId::of(workspace)?;
        let dot_git = FileId::of(&workspace.join(".git"));
        let repo = match repo {
            None => None,
            Some((git_dir, common_dir)) => Some(RepoMark {
                git_dir: git_dir.to_path_buf(),
                common_dir: common_dir.to_path_buf(),
                common_id: FileId::of(common_dir)?,
                head: head_commit(git_dir, common_dir).ok()?,
                shallow: common_dir.join("shallow").exists(),
            }),
        };
        Some(Self {
            workspace: workspace_id,
            dot_git,
            repo,
        })
    }

    /// Compares with what `workspace` looks like now.
    pub fn check(&self, workspace: &Path) -> Check {
        if FileId::of(workspace) != Some(self.workspace)
            || FileId::of(&workspace.join(".git")) != self.dot_git
        {
            return Check::Broken;
        }
        let Some(repo) = &self.repo else {
            return Check::Holds;
        };
        if FileId::of(&repo.common_dir) != Some(repo.common_id)
            || repo.common_dir.join("shallow").exists() != repo.shallow
        {
            return Check::Broken;
        }
        match head_commit(&repo.git_dir, &repo.common_dir) {
            Ok(head) if head == repo.head => Check::Holds,
            // A first commit, or a branch that went away: resolve again.
            Ok(Some(head)) if repo.head.is_some() => Check::HeadMoved(head),
            _ => Check::Broken,
        }
    }

    fn repo(&self) -> Option<&RepoMark> {
        self.repo.as_ref()
    }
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
    /// The root commit the key names, for a `git:` key.
    pub root_commit: Option<String>,
    /// Why a repository got a machine-local key instead of its root commit
    /// (no commit yet, a shallow clone, unreadable history), for the log.
    pub fallback: Option<&'static str>,
    /// What to check before the identity is used again.
    pub fingerprint: Fingerprint,
}

impl ProjectIdentity {
    /// Whether the key is a repository key.
    pub fn is_git(&self) -> bool {
        self.key.starts_with("git:")
    }

    /// Compares the identity's fingerprint with the workspace now. Cheap:
    /// a few `stat` calls and ref reads.
    pub fn check(&self) -> Check {
        self.fingerprint.check(Path::new(&self.path))
    }

    /// Whether the workspace was inside a repository.
    pub fn in_repository(&self) -> bool {
        self.fingerprint.repo.is_some()
    }

    /// Whether nothing the identity depends on changed.
    pub fn still_current(&self) -> bool {
        self.check() == Check::Holds
    }
}

/// Resolves `workspace` on `host` from scratch. `None` when it cannot be
/// established (the folder is gone or unreadable, or it changed while it was
/// being read): the caller gets no memory at all.
pub fn resolve(workspace: &Path, host: &str) -> Option<ProjectIdentity> {
    // A checkout swapped while git reads it makes the fingerprint taken
    // before git disagree with the one after: try again, then give up.
    for _ in 0..3 {
        let identity = resolve_once(workspace, host)?;
        if identity.still_current() {
            return Some(identity);
        }
    }
    None
}

/// Resolves `workspace` again after `HEAD` moved to `head` in the same
/// repository: the cached root still names the project while it is an
/// ancestor of the new `HEAD`, which costs one `merge-base`, not a walk of
/// the whole history. Anything else resolves from scratch.
pub fn revalidate(previous: &ProjectIdentity, head: &str, host: &str) -> Option<ProjectIdentity> {
    let workspace = Path::new(&previous.path);
    if let (Some(root), Some(repo)) = (&previous.root_commit, previous.fingerprint.repo()) {
        let fingerprint = Fingerprint::take(workspace, Some((&repo.git_dir, &repo.common_dir)))?;
        let same_repo = fingerprint.repo().is_some_and(|now| {
            now.common_id == repo.common_id && !now.shallow && now.head.as_deref() == Some(head)
        });
        if same_repo
            && fingerprint.workspace == previous.fingerprint.workspace
            && fingerprint.dot_git == previous.fingerprint.dot_git
            && is_ancestor(workspace, root, head)
        {
            let identity = ProjectIdentity {
                fingerprint,
                ..previous.clone()
            };
            if identity.still_current() {
                return Some(identity);
            }
        }
    }
    resolve(workspace, host)
}

fn resolve_once(workspace: &Path, host: &str) -> Option<ProjectIdentity> {
    let canonical = std::fs::canonicalize(workspace).ok()?;
    let path = workspace.display().to_string();
    let Some((git_dir, common_dir)) = git_dirs(&canonical) else {
        let fingerprint = Fingerprint::take(workspace, None)?;
        return Some(ProjectIdentity {
            key: path_key(host, &canonical, fingerprint.workspace),
            display_name: folder_name(&canonical),
            path,
            root_commit: None,
            fallback: None,
            fingerprint,
        });
    };
    let fingerprint = Fingerprint::take(workspace, Some((&git_dir, &common_dir)))?;
    let repo = fingerprint.repo()?.clone();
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
    // The root is read from the commit the fingerprint names, so the two
    // always describe the same history.
    let (root, fallback) = match (&repo.head, repo.shallow) {
        (None, _) => (None, Some("the repository has no commit yet")),
        (Some(_), true) => (
            None,
            Some("a shallow clone has no root commit to name it by"),
        ),
        (Some(head), false) => match root_commit(&canonical, head) {
            Some(root) => (Some(root), None),
            None => (None, Some("git could not read the repository's history")),
        },
    };
    Some(ProjectIdentity {
        key: match &root {
            Some(root) => format!("git:{root}"),
            None => path_key(host, &main, repo.common_id),
        },
        display_name,
        path,
        root_commit: root,
        fallback,
        fingerprint,
    })
}

/// The machine-local key for a folder (or a repository without a usable
/// root) at `canonical` whose file identity is `anchor`.
pub fn path_key(host: &str, canonical: &Path, anchor: FileId) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(host.as_bytes());
    hasher.update(b"\0");
    hasher.update(canonical.display().to_string().as_bytes());
    hasher.update(b"\0");
    hasher.update(anchor.to_string().as_bytes());
    format!("path:{}", &hasher.finalize().to_hex()[..32])
}

fn folder_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

fn is_hash(text: &str) -> bool {
    (text.len() == 40 || text.len() == 64) && text.chars().all(|c| c.is_ascii_hexdigit())
}

/// The commit `HEAD` names: `Ok(None)` before the first commit, `Err` when
/// it cannot be read. Read from the ref files; a repository whose refs are
/// not plain files (reftable) asks git.
fn head_commit(git_dir: &Path, common_dir: &Path) -> Result<Option<String>, ()> {
    match head_from_files(git_dir, common_dir) {
        Some(head) => Ok(head),
        None => head_from_git(git_dir),
    }
}

/// `None` when the files do not answer.
fn head_from_files(git_dir: &Path, common_dir: &Path) -> Option<Option<String>> {
    let mut text = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
    // A symbolic ref can name another symbolic ref; a few hops at most.
    for _ in 0..5 {
        let trimmed = text.trim();
        let Some(reference) = trimmed.strip_prefix("ref:") else {
            return is_hash(trimmed).then(|| Some(trimmed.to_ascii_lowercase()));
        };
        let reference = reference.trim();
        if !reference.starts_with("refs/") || reference.contains("..") {
            return None;
        }
        // Per-worktree refs live in the worktree's git dir, branches in the
        // common dir.
        let loose = [git_dir.join(reference), common_dir.join(reference)]
            .into_iter()
            .find_map(|file| std::fs::read_to_string(file).ok());
        if let Some(next) = loose {
            text = next;
            continue;
        }
        let packed = match std::fs::read_to_string(common_dir.join("packed-refs")) {
            Ok(packed) => packed,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(_) => return None,
        };
        let found = packed
            .lines()
            .filter(|line| !line.starts_with('#') && !line.starts_with('^'))
            .find_map(|line| {
                let (oid, name) = line.split_once(' ')?;
                (name.trim() == reference && is_hash(oid)).then(|| oid.to_ascii_lowercase())
            });
        // A branch nobody has committed to yet.
        return Some(found);
    }
    None
}

fn head_from_git(git_dir: &Path) -> Result<Option<String>, ()> {
    let output = git(git_dir)
        .args(["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])
        .output()
        .map_err(|_| ())?;
    if output.status.success() {
        let head = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        return if is_hash(&head) {
            Ok(Some(head))
        } else {
            Err(())
        };
    }
    // `--verify --quiet` fails quietly for an unborn branch; anything else
    // (a corrupt repository) cannot be read.
    if output.stderr.is_empty() {
        Ok(None)
    } else {
        Err(())
    }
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

/// The workspace's git dir and the repository's common dir, both absolute
/// and canonical; `None` outside a repository.
fn git_dirs(dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let output = git(dir)
        .args(["rev-parse", "--absolute-git-dir", "--git-common-dir"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut lines = text.lines().map(str::trim);
    let git_dir = PathBuf::from(lines.next().filter(|line| !line.is_empty())?);
    let common = PathBuf::from(lines.next().filter(|line| !line.is_empty())?);
    let common = if common.is_absolute() {
        common
    } else {
        dir.join(common)
    };
    Some((
        std::fs::canonicalize(&git_dir).ok()?,
        std::fs::canonicalize(&common).ok()?,
    ))
}

/// The lowest root commit reachable from `head`, so a history with several
/// roots (a merge of unrelated histories) still has one answer.
fn root_commit(dir: &Path, head: &str) -> Option<String> {
    let output = git(dir)
        .args(["rev-list", "--max-parents=0", head, "--"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| is_hash(line))
        .map(str::to_owned)
        .min()
}

/// Whether `root` is an ancestor of `head`. Any failure answers no, which
/// resolves from scratch.
fn is_ancestor(dir: &Path, root: &str, head: &str) -> bool {
    git(dir)
        .args(["merge-base", "--is-ancestor", root, head])
        .output()
        .is_ok_and(|output| output.status.success())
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

    fn commit_in(dir: &Path, file: &str) {
        std::fs::write(dir.join(file), file).unwrap();
        run(dir, &["add", file]);
        run(dir, &["commit", "-q", "-m", file]);
    }

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        run(dir.path(), &["init", "-q"]);
        commit_in(dir.path(), "a");
        dir
    }

    fn key(path: &Path, host: &str) -> String {
        resolve(path, host).expect("resolves").key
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
    fn a_repository_is_keyed_by_its_root_commit() {
        let dir = repo();
        let identity = resolve(dir.path(), "host_a").unwrap();
        assert!(identity.is_git(), "{identity:?}");
        // Another machine resolves the same repository to the same key.
        assert_eq!(key(dir.path(), "host_b"), identity.key);
        // A later commit does not change it.
        commit_in(dir.path(), "b");
        assert_eq!(key(dir.path(), "host_a"), identity.key);
    }

    #[test]
    fn worktrees_and_clones_share_the_key() {
        let dir = repo();
        let key_main = key(dir.path(), "host");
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
        assert_eq!(key(&worktree, "host"), key_main);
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
        assert_eq!(key(&clone, "host"), key_main);
    }

    #[test]
    fn a_plain_folder_gets_a_machine_local_path_key() {
        let dir = tempfile::tempdir().unwrap();
        let a = key(dir.path(), "host_a");
        assert!(a.starts_with("path:"));
        assert_ne!(a, key(dir.path(), "host_b"), "a path key is per machine");
        assert_eq!(a, key(dir.path(), "host_a"), "and stable");
    }

    #[test]
    fn a_missing_workspace_is_not_resolved() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(resolve(&dir.path().join("gone"), "host"), None);
    }

    #[test]
    fn replacement_refs_and_grafts_cannot_borrow_another_projects_key() {
        let own = repo();
        let own_key = key(own.path(), "host");
        let other = tempfile::tempdir().unwrap();
        run(other.path(), &["init", "-q"]);
        commit_in(other.path(), "b");
        commit_in(other.path(), "c");
        let other_key = key(other.path(), "host");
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
        assert_eq!(key(own.path(), "host"), own_key);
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
        assert_eq!(key(own.path(), "host"), own_key);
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
        commit_in(dir.path(), "b");
        let full = key(dir.path(), "host");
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
        let identity = resolve(&shallow, "host").unwrap();
        assert!(identity.key.starts_with("path:"), "{identity:?}");
        assert_ne!(identity.key, full);
        assert!(identity.fallback.is_some());
        // Deepening it changes what the key depends on.
        run(&shallow, &["fetch", "-q", "--unshallow"]);
        assert_eq!(identity.check(), Check::Broken);
        assert_eq!(key(&shallow, "host"), full);
    }

    /// Moves the checkout at `path` aside and runs `make` to put another one
    /// there.
    fn replace(path: &Path, make: impl FnOnce(&Path)) {
        let aside = path.with_extension(format!(
            "old{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::rename(path, aside).unwrap();
        make(path);
    }

    #[test]
    fn a_checkout_replaced_at_the_same_path_is_another_project() {
        let parent = tempfile::tempdir().unwrap();
        let path = parent.path().join("work");
        // git → unrelated git.
        std::fs::create_dir(&path).unwrap();
        run(&path, &["init", "-q"]);
        commit_in(&path, "a");
        let first = resolve(&path, "host").unwrap();
        replace(&path, |path| {
            std::fs::create_dir(path).unwrap();
            run(path, &["init", "-q"]);
            commit_in(path, "b");
        });
        assert_eq!(first.check(), Check::Broken);
        assert_ne!(key(&path, "host"), first.key);
    }

    #[test]
    fn an_unborn_repository_replaced_by_another_is_another_project() {
        let parent = tempfile::tempdir().unwrap();
        let path = parent.path().join("work");
        std::fs::create_dir(&path).unwrap();
        run(&path, &["init", "-q"]);
        let first = resolve(&path, "host").unwrap();
        assert!(first.key.starts_with("path:"));
        assert!(first.fallback.is_some());
        replace(&path, |path| {
            std::fs::create_dir(path).unwrap();
            run(path, &["init", "-q"]);
        });
        assert_eq!(first.check(), Check::Broken);
        let second = resolve(&path, "host").unwrap();
        assert!(second.key.starts_with("path:"));
        assert_ne!(second.key, first.key, "same path, another repository");
    }

    #[test]
    fn a_folder_replaced_by_another_folder_is_another_project() {
        let parent = tempfile::tempdir().unwrap();
        let path = parent.path().join("work");
        std::fs::create_dir(&path).unwrap();
        let first = resolve(&path, "host").unwrap();
        replace(&path, |path| std::fs::create_dir(path).unwrap());
        assert_eq!(first.check(), Check::Broken);
        assert_ne!(key(&path, "host"), first.key);
    }

    #[test]
    fn a_folder_that_becomes_a_repository_breaks_the_fingerprint() {
        let dir = tempfile::tempdir().unwrap();
        let identity = resolve(dir.path(), "host").unwrap();
        assert!(identity.still_current());
        run(dir.path(), &["init", "-q"]);
        assert_eq!(identity.check(), Check::Broken);
    }

    #[test]
    fn a_first_commit_makes_a_new_git_key_and_later_commits_move_head() {
        let dir = tempfile::tempdir().unwrap();
        run(dir.path(), &["init", "-q"]);
        let unborn = resolve(dir.path(), "host").unwrap();
        assert!(unborn.still_current());
        commit_in(dir.path(), "a");
        assert_eq!(unborn.check(), Check::Broken, "resolved from scratch");
        let born = resolve(dir.path(), "host").unwrap();
        assert!(born.is_git());
        assert_ne!(born.key, unborn.key);
        commit_in(dir.path(), "b");
        let Check::HeadMoved(moved) = born.check() else {
            panic!("{:?}", born.check());
        };
        assert_eq!(moved, head(dir.path()));
        let again = revalidate(&born, &moved, "host").unwrap();
        assert_eq!(again.key, born.key);
        assert!(again.still_current());
    }

    #[test]
    fn a_branch_with_unrelated_history_changes_the_key() {
        let dir = repo();
        let first = resolve(dir.path(), "host").unwrap();
        let branch = Command::new("git")
            .args(["symbolic-ref", "--short", "HEAD"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        let branch = String::from_utf8_lossy(&branch.stdout).trim().to_owned();
        run(dir.path(), &["checkout", "-q", "--orphan", "other"]);
        run(dir.path(), &["rm", "-q", "-r", "-f", "--cached", "."]);
        commit_in(dir.path(), "z");
        let Check::HeadMoved(moved) = first.check() else {
            panic!("{:?}", first.check());
        };
        let second = revalidate(&first, &moved, "host").unwrap();
        assert!(second.is_git());
        assert_ne!(second.key, first.key);
        // Switching back is the first project again.
        run(dir.path(), &["checkout", "-q", "-f", &branch]);
        let third = revalidate(&second, &head(dir.path()), "host").unwrap();
        assert_eq!(third.key, first.key);
    }

    #[test]
    fn head_is_read_from_loose_and_packed_refs_and_worktrees() {
        let dir = repo();
        let identity = resolve(dir.path(), "host").unwrap();
        let repo = identity.fingerprint.repo().unwrap();
        assert_eq!(repo.head.as_deref(), Some(head(dir.path()).as_str()));
        run(dir.path(), &["pack-refs", "--all", "--prune"]);
        assert!(identity.still_current(), "packed refs read the same");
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
        let linked = resolve(&worktree, "host").unwrap();
        assert_eq!(linked.key, identity.key);
        commit_in(&worktree, "w");
        assert!(matches!(linked.check(), Check::HeadMoved(_)));
        assert!(identity.still_current(), "another worktree's commit");
    }
}
