//! Stable project identity (ADR-086).
//!
//! A repository is keyed by its root commit, `git:<sha>`, so every worktree
//! and clone of it, on every machine, has the same key. Everything else (a
//! plain folder, a repository with no commit yet, a shallow clone) gets a
//! machine-local `path:<blake3(host, canonical path, anchor)>`, where the
//! anchor is the file identity (device, inode, birth time) of the folder or
//! of the repository's common dir. A different folder or repository put at
//! the same path is therefore a different project, and no key is ever moved
//! to another: a repository's first commit makes it its `git:` project, and
//! the notes saved before stay on the folder's key.
//!
//! Forks share a root commit and therefore share project memory; the
//! per-project exclusion switch is the escape hatch.
//!
//! **rein asks git; it never reads git's files itself.** One hardened
//! `git rev-parse` per use (a [`Probe`]) answers where the workspace's
//! repository is, which commit `HEAD` names and whether it is shallow, with
//! git's own discovery and ref backends (loose, packed, reftable), so a
//! nearer repository appearing, a `.git` file pointed elsewhere or a new
//! ref format are all git's answer, not a second implementation of it. The
//! only expensive part, the root commit, is computed once per (common dir,
//! `HEAD`, shallow) by the caller and cached there.
//!
//! Git runs the way rein's worktree tracker runs it: inherited variables
//! that point git at another repository, object store or config are removed,
//! and replacement refs and grafts (which can splice another history under
//! `HEAD`) are ignored. Every git process is killed when its caller stops
//! waiting for it.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use tokio::process::Command;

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

/// Why a workspace's project could not be established. The caller gets no
/// memory for that use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unresolved {
    /// Git did not answer in time (its process was killed).
    TimedOut,
    /// Git answered with something other than a repository or "not a
    /// repository", the workspace is missing, or it changed while git read
    /// it. A fixed phrase: it is shown in Settings → Memory, so it never
    /// carries a path.
    Failed(&'static str),
}

impl std::fmt::Display for Unresolved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TimedOut => f.write_str("git did not answer in time"),
            Self::Failed(why) => f.write_str(why),
        }
    }
}

/// What git said about a repository workspace at one moment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoProbe {
    /// The work tree's top level.
    pub toplevel: PathBuf,
    /// The workspace's own git dir, where its `HEAD` lives.
    pub git_dir: PathBuf,
    /// The common dir, shared by every worktree of the repository.
    pub common_dir: PathBuf,
    /// The common dir's file identity: the repository's anchor.
    pub anchor: FileId,
    /// The commit `HEAD` names; `None` before the first commit.
    pub head: Option<String>,
    /// Whether the repository is shallow.
    pub shallow: bool,
}

/// What git said about a workspace at one moment. Two probes of the same
/// workspace are equal exactly when nothing the key depends on changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Probe {
    /// Not inside a repository: a plain folder.
    Folder {
        /// The canonical workspace path.
        canonical: PathBuf,
        /// The folder's file identity.
        anchor: FileId,
    },
    /// Inside a repository.
    Repo(RepoProbe),
}

/// The cache key of a root commit: the repository and the commit `HEAD`
/// named (and whether it was shallow, which changes what "root" means).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RootKey {
    /// The canonical common dir.
    pub common_dir: PathBuf,
    /// The commit `HEAD` named.
    pub head: String,
    /// Whether the repository was shallow.
    pub shallow: bool,
}

impl Probe {
    /// The root commit this probe's key needs, when it is a repository key.
    /// A folder, an unborn repository and a shallow clone need none.
    pub fn root_key(&self) -> Option<RootKey> {
        match self {
            Self::Repo(RepoProbe {
                common_dir,
                head: Some(head),
                shallow: false,
                ..
            }) => Some(RootKey {
                common_dir: common_dir.clone(),
                head: head.clone(),
                shallow: false,
            }),
            _ => None,
        }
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
    /// (no commit yet, a shallow clone), for the log.
    pub fallback: Option<&'static str>,
    /// What git said when the identity was made. A later probe of the same
    /// workspace that differs means the identity no longer describes it.
    pub probe: Probe,
}

impl ProjectIdentity {
    /// Whether the key is a repository key.
    pub fn is_git(&self) -> bool {
        self.key.starts_with("git:")
    }

    /// Whether `now`, a later probe of the same workspace, still describes
    /// the checkout this identity was made from.
    pub fn matches(&self, now: &Probe) -> bool {
        self.probe == *now
    }
}

/// Builds the identity of `path` from its probe. `root` is the root commit
/// for [`Probe::root_key`] (ignored when the probe needs none); `None` for a
/// probe that needs one means the identity cannot be made.
pub fn identify(
    host: &str,
    path: &str,
    probe: Probe,
    root: Option<&str>,
) -> Option<ProjectIdentity> {
    match &probe {
        Probe::Folder { canonical, anchor } => Some(ProjectIdentity {
            key: path_key(host, canonical, *anchor),
            display_name: folder_name(canonical),
            path: path.to_owned(),
            root_commit: None,
            fallback: None,
            probe,
        }),
        Probe::Repo(repo) => {
            let main = main_checkout(repo);
            let display_name = folder_name(&main);
            let (key, root_commit, fallback) = match (&repo.head, repo.shallow) {
                (None, _) => (
                    path_key(host, &main, repo.anchor),
                    None,
                    Some("the repository has no commit yet"),
                ),
                (Some(_), true) => (
                    path_key(host, &main, repo.anchor),
                    None,
                    Some("a shallow clone has no root commit to name it by"),
                ),
                (Some(_), false) => {
                    let root = root.filter(|root| is_hash(root))?.to_ascii_lowercase();
                    (format!("git:{root}"), Some(root), None)
                }
            };
            Some(ProjectIdentity {
                key,
                display_name,
                path: path.to_owned(),
                root_commit,
                fallback,
                probe,
            })
        }
    }
}

/// The main checkout: the common dir's parent for an ordinary repository; a
/// repository whose common dir is not named `.git` is named by the common
/// dir itself.
fn main_checkout(repo: &RepoProbe) -> PathBuf {
    if repo
        .common_dir
        .file_name()
        .is_some_and(|name| name == ".git")
    {
        repo.common_dir
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| repo.toplevel.clone())
    } else {
        repo.common_dir.clone()
    }
}

/// Resolves `workspace` on `host` from scratch: one probe and, for a
/// repository key, one root-commit walk. No cache and no deadline; the
/// daemon's resolver adds both.
pub async fn resolve(
    program: &Path,
    workspace: &Path,
    host: &str,
) -> Result<ProjectIdentity, Unresolved> {
    let probe = probe(program, workspace).await?;
    let root = match probe.root_key() {
        Some(key) => Some(root_commit(program, &key, None).await?),
        None => None,
    };
    identify(
        host,
        &workspace.display().to_string(),
        probe,
        root.as_deref(),
    )
    .ok_or(Unresolved::Failed(
        "git could not read the repository's history",
    ))
}

/// The machine-local key for a folder (or a repository without a usable
/// root) at `canonical` whose file identity is `anchor`.
pub fn path_key(host: &str, canonical: &Path, anchor: FileId) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(host.as_bytes());
    hasher.update(b"\0");
    // The path's own bytes: two paths differing only in bytes that do not
    // display (or in trailing spaces) are two projects.
    hasher.update(canonical.as_os_str().as_encoded_bytes());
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

/// A hardened git command run in `dir`, killed when its future is dropped.
fn git(program: &Path, dir: &Path) -> Command {
    let mut command = Command::new(program);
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
        // The empty graft file would otherwise print a deprecation hint
        // whenever git walks a commit.
        .args(["-c", "advice.graftFileDeprecated=false"])
        // A repository's own filesystem monitor is a command git may run; a
        // project probe must never run it (t3code #1873).
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.untrackedCache=false",
        ])
        .arg("-C")
        .arg(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_PAGER", "cat")
        .env("PAGER", "cat")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // A caller that stops waiting (its deadline passed) kills git.
        .kill_on_drop(true);
    command
}

/// A test seam: runs at the start of every blocking file system step of a
/// probe, on the blocking thread that step runs on (tests make it hang, as
/// a stalled network mount would). Production passes none.
pub type FsGate = std::sync::Arc<dyn Fn() + Send + Sync>;

/// Runs one blocking file system step off the async workers, so a stalled
/// mount holds a blocking thread, never a worker: the caller's deadline
/// still fires, and its timeout drops this future (the step finishes, or
/// not, on its own thread; its answer is thrown away).
async fn off_worker<T: Send + 'static>(
    gate: Option<&FsGate>,
    step: impl FnOnce() -> Result<T, Unresolved> + Send + 'static,
) -> Result<T, Unresolved> {
    let gate = gate.cloned();
    tokio::task::spawn_blocking(move || {
        if let Some(gate) = gate {
            gate();
        }
        step()
    })
    .await
    .unwrap_or(Err(Unresolved::Failed(
        "the workspace folder could not be read",
    )))
}

/// Git's answer split into its lines, byte for byte: each answer ends with
/// one `\n` and nothing is trimmed, so a path ending in a space (or any
/// other byte) stays that path. Windows' git may end lines with `\r\n`; only
/// there is one trailing `\r` dropped. Output that does not end with a line
/// end is refused.
fn answer_lines(stdout: &[u8]) -> Option<Vec<&[u8]>> {
    if stdout.is_empty() {
        return Some(Vec::new());
    }
    let body = stdout.strip_suffix(b"\n")?;
    Some(
        body.split(|byte| *byte == b'\n')
            .map(|line| {
                if cfg!(windows) {
                    line.strip_suffix(b"\r").unwrap_or(line)
                } else {
                    line
                }
            })
            .collect(),
    )
}

/// A path git printed, exactly as printed.
fn path_of(line: &[u8]) -> Option<PathBuf> {
    if line.is_empty() {
        return None;
    }
    #[cfg(unix)]
    let path = {
        use std::os::unix::ffi::OsStrExt;
        PathBuf::from(std::ffi::OsStr::from_bytes(line))
    };
    #[cfg(not(unix))]
    let path = PathBuf::from(std::str::from_utf8(line).ok()?);
    path.is_absolute().then_some(path)
}

/// Asks git where `workspace` is: one `git rev-parse` for the top level,
/// the git dir, the common dir, whether it is shallow and the commit `HEAD`
/// names. Git's own discovery and ref backends answer, so a nearer nested
/// repository, a `.git` file pointed elsewhere and a reftable repository are
/// all seen as git sees them.
pub async fn probe(program: &Path, workspace: &Path) -> Result<Probe, Unresolved> {
    probe_gated(program, workspace, None).await
}

/// [`probe`], with `gate` run before each blocking file system step.
pub async fn probe_gated(
    program: &Path,
    workspace: &Path,
    gate: Option<FsGate>,
) -> Result<Probe, Unresolved> {
    let gate = gate.as_ref();
    let (canonical, before) = {
        let workspace = workspace.to_path_buf();
        off_worker(gate, move || {
            let canonical = std::fs::canonicalize(&workspace)
                .map_err(|_| Unresolved::Failed("the workspace folder is missing"))?;
            let before = FileId::of(&canonical)
                .ok_or(Unresolved::Failed("the workspace folder could not be read"))?;
            Ok((canonical, before))
        })
        .await?
    };
    let output = git(program, &canonical)
        .args([
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--absolute-git-dir",
            "--git-common-dir",
            "--is-shallow-repository",
            "--verify",
            "--quiet",
            "HEAD^{commit}",
        ])
        .output()
        .await
        .map_err(|_| Unresolved::Failed("git could not be run"))?;
    // Advice is never an error.
    let stderr: String = String::from_utf8_lossy(&output.stderr)
        .lines()
        .filter(|line| !line.starts_with("hint:"))
        .collect::<Vec<_>>()
        .join("\n");
    let read_failed = Unresolved::Failed("git could not read the workspace");
    // A path with a line end in it changes how many lines there are: that
    // is refused below, never guessed at.
    let lines = answer_lines(&output.stdout).ok_or(read_failed)?;
    let head = match (output.status.code(), lines.len()) {
        (Some(0), 5) => {
            let head = std::str::from_utf8(lines[4]).map_err(|_| read_failed)?;
            if !is_hash(head) {
                return Err(read_failed);
            }
            Some(head.to_ascii_lowercase())
        }
        // `--verify --quiet` fails quietly, after the other answers, when
        // `HEAD` names no commit. That is a repository before its first
        // commit only if git can say so: see [`unborn`].
        (Some(1), 4) if stderr.trim().is_empty() => {
            if !unborn(program, &canonical).await? {
                return Err(Unresolved::Failed(
                    "the repository's HEAD names a commit git cannot read",
                ));
            }
            None
        }
        // Only git's "searched every parent and found none" is a folder; a
        // `.git` file pointing nowhere, an unsafe owner or a corrupt
        // repository is a failure, never a folder.
        (Some(128), 0) if stderr.starts_with("fatal: not a git repository (or any") => {
            return off_worker(gate, move || {
                // A folder swapped while git read it: the answer may
                // describe either.
                if FileId::of(&canonical) != Some(before) {
                    return Err(Unresolved::Failed(
                        "the workspace changed while git read it",
                    ));
                }
                Ok(Probe::Folder {
                    canonical,
                    anchor: before,
                })
            })
            .await;
        }
        _ => return Err(read_failed),
    };
    let shallow = match lines[3] {
        b"true" => true,
        b"false" => false,
        _ => return Err(read_failed),
    };
    let paths = [lines[0], lines[1], lines[2]].map(path_of);
    let [Some(toplevel), Some(git_dir), Some(common_dir)] = paths else {
        return Err(read_failed);
    };
    off_worker(gate, move || {
        // A folder swapped while git read it: the answer may describe
        // either.
        if FileId::of(&canonical) != Some(before) {
            return Err(Unresolved::Failed(
                "the workspace changed while git read it",
            ));
        }
        let absolute = |path: PathBuf| std::fs::canonicalize(path).map_err(|_| read_failed);
        let toplevel = absolute(toplevel)?;
        let git_dir = absolute(git_dir)?;
        let common_dir = absolute(common_dir)?;
        let anchor = FileId::of(&common_dir).ok_or(read_failed)?;
        Ok(Probe::Repo(RepoProbe {
            toplevel,
            git_dir,
            common_dir,
            anchor,
            head,
            shallow,
        }))
    })
    .await
}

/// Whether the repository at `dir` is really before its first commit:
/// `HEAD` is a symbolic ref (`refs/...`) and git says the ref it names does
/// not exist. A `HEAD` naming a commit that is missing (a ref written by
/// hand, a broken clone), a detached `HEAD` that does not resolve and a
/// ref git cannot read all answer `false`; so does a git too old for
/// `show-ref --exists` (before 2.43), which leaves such a repository
/// without memory until its first commit.
async fn unborn(program: &Path, dir: &Path) -> Result<bool, Unresolved> {
    let failed = Unresolved::Failed("git could not read the workspace");
    let symbolic = git(program, dir)
        .args(["symbolic-ref", "-q", "HEAD"])
        .output()
        .await
        .map_err(|_| failed)?;
    if symbolic.status.code() != Some(0) {
        return Ok(false);
    }
    let target = match answer_lines(&symbolic.stdout).as_deref() {
        Some([target]) => std::str::from_utf8(target).map_err(|_| failed)?.to_owned(),
        _ => return Ok(false),
    };
    if !target.starts_with("refs/") {
        return Ok(false);
    }
    let exists = git(program, dir)
        .args(["show-ref", "--exists", &target])
        .output()
        .await
        .map_err(|_| failed)?;
    // 2 is git's "the reference does not exist"; 0 (it exists, so its
    // commit is missing) and 1 (it could not be read) are not unborn.
    Ok(exists.status.code() == Some(2))
}

/// A root commit already known for an earlier `HEAD` of the same
/// repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnownRoot {
    /// The earlier `HEAD` commit.
    pub head: String,
    /// The lowest root reachable from it.
    pub root: String,
}

/// The lowest root commit reachable from `key.head` in `key.common_dir`, so
/// a history with several roots (a merge of unrelated histories) still has
/// one answer. Read from the common dir itself, not from wherever the
/// workspace points now, and refused if the repository turned shallow
/// meanwhile (a shallow boundary looks like a root).
///
/// With `since` (the root of an earlier `HEAD` of the same repository) only
/// the new commits are walked when that `HEAD` is an ancestor of this one.
/// The answer is the same as a full walk: every commit reachable from the
/// new `HEAD` is reachable from the old one or among the new ones, so the
/// roots are the old roots plus the new ones' roots, and the lowest of
/// them is the lower of the old lowest and the new ones' lowest.
pub async fn root_commit(
    program: &Path,
    key: &RootKey,
    since: Option<&KnownRoot>,
) -> Result<String, Unresolved> {
    let failed = Unresolved::Failed("git could not read the repository's history");
    let in_repo = |args: &[&str]| {
        let mut command = git(program, &key.common_dir);
        command.arg("--git-dir").arg(&key.common_dir).args(args);
        command
    };
    let lowest = |stdout: &[u8]| {
        String::from_utf8_lossy(stdout)
            .lines()
            .map(str::trim)
            .filter(|line| is_hash(line))
            .map(str::to_ascii_lowercase)
            .min()
    };
    let mut root = None;
    if let Some(known) = since.filter(|known| is_hash(&known.head) && is_hash(&known.root)) {
        let ancestor = in_repo(&["merge-base", "--is-ancestor", &known.head, &key.head])
            .output()
            .await
            .map_err(|_| failed)?;
        // Only "an ancestor" takes the short walk; anything else (not one,
        // or a commit this repository does not have because another one was
        // put at the same path) walks everything.
        if ancestor.status.success() {
            let exclude = format!("^{}", known.head);
            let output = in_repo(&["rev-list", "--max-parents=0", &key.head, &exclude, "--"])
                .output()
                .await
                .map_err(|_| failed)?;
            if !output.status.success() {
                return Err(failed);
            }
            let old = known.root.to_ascii_lowercase();
            root = Some(match lowest(&output.stdout) {
                Some(new) if new < old => new,
                _ => old,
            });
        }
    }
    let root = match root {
        Some(root) => root,
        None => {
            let output = in_repo(&["rev-list", "--max-parents=0", &key.head, "--"])
                .output()
                .await
                .map_err(|_| failed)?;
            if !output.status.success() {
                return Err(failed);
            }
            lowest(&output.stdout).ok_or(failed)?
        }
    };
    let shallow = in_repo(&["rev-parse", "--is-shallow-repository"])
        .output()
        .await
        .map_err(|_| failed)?;
    if !shallow.status.success() || String::from_utf8_lossy(&shallow.stdout).trim() != "false" {
        return Err(failed);
    }
    Ok(root)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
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

    fn git_program() -> &'static Path {
        Path::new("git")
    }

    async fn resolved(path: &Path, host: &str) -> ProjectIdentity {
        resolve(git_program(), path, host).await.expect("resolves")
    }

    async fn key(path: &Path, host: &str) -> String {
        resolved(path, host).await.key
    }

    async fn probed(path: &Path) -> Probe {
        probe(git_program(), path).await.expect("probes")
    }

    fn head(dir: &Path) -> String {
        let output = std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(dir)
            .output()
            .expect("git");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    #[tokio::test]
    async fn a_repository_is_keyed_by_its_root_commit() {
        let dir = repo();
        let identity = resolved(dir.path(), "host_a").await;
        assert!(identity.is_git(), "{identity:?}");
        assert_eq!(
            identity.root_commit.as_deref(),
            Some(head(dir.path()).as_str())
        );
        // Another machine resolves the same repository to the same key.
        assert_eq!(key(dir.path(), "host_b").await, identity.key);
        // A later commit does not change it, but the probe sees HEAD move.
        commit_in(dir.path(), "b");
        assert_eq!(key(dir.path(), "host_a").await, identity.key);
        assert!(!identity.matches(&probed(dir.path()).await));
    }

    #[tokio::test]
    async fn a_subdirectory_resolves_to_its_repository() {
        let dir = repo();
        let sub = dir.path().join("src/deep");
        std::fs::create_dir_all(&sub).unwrap();
        assert_eq!(key(&sub, "host").await, key(dir.path(), "host").await);
    }

    #[tokio::test]
    async fn worktrees_and_clones_share_the_key() {
        let dir = repo();
        let key_main = key(dir.path(), "host").await;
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
        let linked = resolved(&worktree, "host").await;
        assert_eq!(linked.key, key_main);
        let Probe::Repo(repo) = &linked.probe else {
            panic!("{linked:?}")
        };
        assert_ne!(repo.git_dir, repo.common_dir, "a linked worktree");
        // A commit in the linked worktree moves its HEAD, not the main one's.
        let main_identity = resolved(dir.path(), "host").await;
        commit_in(&worktree, "w");
        assert!(!linked.matches(&probed(&worktree).await));
        assert!(main_identity.matches(&probed(dir.path()).await));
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
        assert_eq!(key(&clone, "host").await, key_main);
    }

    #[tokio::test]
    async fn a_reftable_repository_is_keyed_by_its_root_commit() {
        let dir = tempfile::tempdir().unwrap();
        let init = std::process::Command::new("git")
            .args(["init", "-q", "--ref-format=reftable"])
            .current_dir(dir.path())
            .output()
            .expect("git");
        if !init.status.success() {
            eprintln!(
                "SKIPPED: the installed git cannot make a reftable repository: {}",
                String::from_utf8_lossy(&init.stderr).trim()
            );
            return;
        }
        // Reftable leaves a placeholder `HEAD` that names no real branch:
        // only git itself can say which commit HEAD names.
        let raw_head = std::fs::read_to_string(dir.path().join(".git/HEAD")).unwrap();
        assert!(raw_head.contains(".invalid"), "{raw_head}");
        let unborn = resolved(dir.path(), "host").await;
        assert!(unborn.key.starts_with("path:"));
        commit_in(dir.path(), "a");
        let root = head(dir.path());
        commit_in(dir.path(), "b");
        let identity = resolved(dir.path(), "host").await;
        assert_eq!(identity.key, format!("git:{root}"));
        assert_ne!(identity.key, unborn.key);
    }

    #[tokio::test]
    async fn a_nested_repository_between_the_workspace_and_its_root_changes_the_key() {
        let outer = repo();
        let middle = outer.path().join("middle");
        let workspace = middle.join("work");
        std::fs::create_dir_all(&workspace).unwrap();
        let before = resolved(&workspace, "host").await;
        assert_eq!(before.key, key(outer.path(), "host").await);
        // A nearer repository appears above the workspace.
        run(&middle, &["init", "-q"]);
        commit_in(&middle, "m");
        let now = probed(&workspace).await;
        assert!(!before.matches(&now), "git finds the nearer repository");
        let after = resolved(&workspace, "host").await;
        assert!(after.is_git());
        assert_ne!(after.key, before.key);
        assert_eq!(after.root_commit.as_deref(), Some(head(&middle).as_str()));
    }

    #[tokio::test]
    async fn a_dot_git_file_pointed_at_another_repository_changes_the_key() {
        let first = repo();
        let second = tempfile::tempdir().unwrap();
        run(second.path(), &["init", "-q"]);
        commit_in(second.path(), "other");
        let workspace = tempfile::tempdir().unwrap();
        let point = |at: &Path| {
            std::fs::write(
                workspace.path().join(".git"),
                format!("gitdir: {}\n", at.join(".git").display()),
            )
            .unwrap();
        };
        point(first.path());
        let before = resolved(workspace.path(), "host").await;
        assert_eq!(before.key, key(first.path(), "host").await);
        // Rewritten in place: same file, another repository.
        point(second.path());
        assert!(!before.matches(&probed(workspace.path()).await));
        assert_eq!(
            key(workspace.path(), "host").await,
            key(second.path(), "host").await
        );
        // Pointed at nothing: a failure, never a folder key.
        point(&workspace.path().join("missing"));
        assert!(matches!(
            probe(git_program(), workspace.path()).await,
            Err(Unresolved::Failed(_))
        ));
    }

    #[tokio::test]
    async fn a_plain_folder_gets_a_machine_local_path_key() {
        let dir = tempfile::tempdir().unwrap();
        let a = key(dir.path(), "host_a").await;
        assert!(a.starts_with("path:"));
        assert_ne!(
            a,
            key(dir.path(), "host_b").await,
            "a path key is per machine"
        );
        assert_eq!(a, key(dir.path(), "host_a").await, "and stable");
    }

    #[tokio::test]
    async fn a_missing_workspace_is_not_resolved() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            resolve(git_program(), &dir.path().join("gone"), "host").await,
            Err(Unresolved::Failed(_))
        ));
    }

    #[tokio::test]
    async fn a_git_that_cannot_run_is_a_failure() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            probe(&dir.path().join("no-such-git"), dir.path()).await,
            Err(Unresolved::Failed(_))
        ));
    }

    #[tokio::test]
    async fn replacement_refs_and_grafts_cannot_borrow_another_projects_key() {
        let own = repo();
        let own_key = key(own.path(), "host").await;
        let other = tempfile::tempdir().unwrap();
        run(other.path(), &["init", "-q"]);
        commit_in(other.path(), "b");
        commit_in(other.path(), "c");
        let other_key = key(other.path(), "host").await;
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
        let plain = std::process::Command::new("git")
            .args(["rev-list", "--max-parents=0", "HEAD"])
            .current_dir(own.path())
            .output()
            .unwrap();
        assert!(
            String::from_utf8_lossy(&plain.stdout).contains(&other_key["git:".len()..]),
            "the replacement really redirects an unprotected git"
        );
        assert_eq!(key(own.path(), "host").await, own_key);
        run(own.path(), &["replace", "-d", &own_root]);
        // A graft file does the same through another door.
        let grafts = own.path().join(".git/info/grafts");
        std::fs::create_dir_all(grafts.parent().unwrap()).unwrap();
        std::fs::write(&grafts, format!("{own_root} {other_head}\n")).unwrap();
        let plain = std::process::Command::new("git")
            .args(["rev-list", "--max-parents=0", "HEAD"])
            .current_dir(own.path())
            .output()
            .unwrap();
        assert!(
            String::from_utf8_lossy(&plain.stdout).contains(&other_key["git:".len()..]),
            "the graft really redirects an unprotected git"
        );
        assert_eq!(key(own.path(), "host").await, own_key);
    }

    #[test]
    fn inherited_variables_that_point_git_elsewhere_are_dropped() {
        let command = git(Path::new("git"), Path::new("/tmp"));
        let command = command.as_std();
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
            "GIT_SHALLOW_FILE",
            "GIT_CONFIG_PARAMETERS",
        ] {
            assert!(
                envs.contains(&(name.to_owned(), None)),
                "{name} is not removed: {envs:?}"
            );
        }
        assert!(envs.contains(&("GIT_NO_REPLACE_OBJECTS".to_owned(), Some("1".to_owned()))));
        assert!(envs.contains(&("GIT_OPTIONAL_LOCKS".to_owned(), Some("0".to_owned()))));
        assert!(
            envs.iter()
                .any(|(key, value)| key == "GIT_GRAFT_FILE" && value.is_some())
        );
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(args[0], "--no-replace-objects");
        assert!(
            args.windows(2)
                .any(|pair| pair == ["-c", "core.fsmonitor=false"])
        );
    }

    #[tokio::test]
    async fn a_shallow_clone_gets_a_machine_local_key_and_says_why() {
        let dir = repo();
        commit_in(dir.path(), "b");
        let full = key(dir.path(), "host").await;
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
        let identity = resolved(&shallow, "host").await;
        assert!(identity.key.starts_with("path:"), "{identity:?}");
        assert_ne!(identity.key, full);
        assert!(identity.fallback.is_some());
        assert_eq!(identity.probe.root_key(), None, "no root walk for it");
        // Deepening it changes what the key depends on.
        run(&shallow, &["fetch", "-q", "--unshallow"]);
        assert!(!identity.matches(&probed(&shallow).await));
        assert_eq!(key(&shallow, "host").await, full);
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

    #[tokio::test]
    async fn a_checkout_replaced_at_the_same_path_is_another_project() {
        let parent = tempfile::tempdir().unwrap();
        let path = parent.path().join("work");
        std::fs::create_dir(&path).unwrap();
        run(&path, &["init", "-q"]);
        commit_in(&path, "a");
        let first = resolved(&path, "host").await;
        replace(&path, |path| {
            std::fs::create_dir(path).unwrap();
            run(path, &["init", "-q"]);
            commit_in(path, "b");
        });
        assert!(!first.matches(&probed(&path).await));
        assert_ne!(key(&path, "host").await, first.key);
    }

    #[tokio::test]
    async fn an_unborn_repository_replaced_by_another_is_another_project() {
        let parent = tempfile::tempdir().unwrap();
        let path = parent.path().join("work");
        std::fs::create_dir(&path).unwrap();
        run(&path, &["init", "-q"]);
        let first = resolved(&path, "host").await;
        assert!(first.key.starts_with("path:"));
        assert!(first.fallback.is_some());
        replace(&path, |path| {
            std::fs::create_dir(path).unwrap();
            run(path, &["init", "-q"]);
        });
        assert!(!first.matches(&probed(&path).await));
        let second = resolved(&path, "host").await;
        assert!(second.key.starts_with("path:"));
        assert_ne!(second.key, first.key, "same path, another repository");
    }

    #[tokio::test]
    async fn a_folder_replaced_by_another_folder_is_another_project() {
        let parent = tempfile::tempdir().unwrap();
        let path = parent.path().join("work");
        std::fs::create_dir(&path).unwrap();
        let first = resolved(&path, "host").await;
        replace(&path, |path| std::fs::create_dir(path).unwrap());
        assert!(!first.matches(&probed(&path).await));
        assert_ne!(key(&path, "host").await, first.key);
    }

    #[tokio::test]
    async fn a_folder_inside_a_new_repository_is_that_repository() {
        let parent = tempfile::tempdir().unwrap();
        let workspace = parent.path().join("work");
        std::fs::create_dir(&workspace).unwrap();
        let folder = resolved(&workspace, "host").await;
        assert!(folder.key.starts_with("path:"));
        // The parent becomes a repository; nothing at the workspace changed.
        run(parent.path(), &["init", "-q"]);
        commit_in(parent.path(), "p");
        assert!(!folder.matches(&probed(&workspace).await));
        assert_eq!(
            key(&workspace, "host").await,
            format!("git:{}", head(parent.path()))
        );
    }

    #[tokio::test]
    async fn a_first_commit_makes_a_new_git_key() {
        let dir = tempfile::tempdir().unwrap();
        run(dir.path(), &["init", "-q"]);
        let unborn = resolved(dir.path(), "host").await;
        assert!(unborn.matches(&probed(dir.path()).await));
        commit_in(dir.path(), "a");
        assert!(!unborn.matches(&probed(dir.path()).await));
        let born = resolved(dir.path(), "host").await;
        assert!(born.is_git());
        assert_ne!(born.key, unborn.key);
    }

    /// A history that merges in unrelated ones: the incremental walk from
    /// an earlier HEAD gives exactly what a full walk gives, including when
    /// a merged-in root is lower than the one known before.
    #[tokio::test]
    async fn the_incremental_root_walk_matches_a_full_walk() {
        let dir = repo();
        let mut known = {
            let identity = resolved(dir.path(), "host").await;
            KnownRoot {
                head: head(dir.path()),
                root: identity.root_commit.unwrap(),
            }
        };
        let branch = std::process::Command::new("git")
            .args(["symbolic-ref", "--short", "HEAD"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        let branch = String::from_utf8_lossy(&branch.stdout).trim().to_owned();
        let mut lowered = false;
        for round in 0..6 {
            // An unrelated history, merged in.
            let other = format!("other{round}");
            run(dir.path(), &["checkout", "-q", "--orphan", &other]);
            run(dir.path(), &["rm", "-q", "-r", "-f", "--cached", "."]);
            commit_in(dir.path(), &format!("root{round}"));
            run(dir.path(), &["checkout", "-q", "-f", &branch]);
            run(
                dir.path(),
                &[
                    "merge",
                    "-q",
                    "--allow-unrelated-histories",
                    "-m",
                    "merge",
                    &other,
                ],
            );
            commit_in(dir.path(), &format!("after{round}"));
            let Probe::Repo(repo) = probed(dir.path()).await else {
                panic!("a repository");
            };
            let key = RootKey {
                common_dir: repo.common_dir.clone(),
                head: repo.head.clone().unwrap(),
                shallow: false,
            };
            let full = root_commit(git_program(), &key, None).await.unwrap();
            let incremental = root_commit(git_program(), &key, Some(&known))
                .await
                .unwrap();
            assert_eq!(incremental, full, "round {round}");
            lowered |= full != known.root;
            known = KnownRoot {
                head: key.head,
                root: full,
            };
        }
        // Not an ancestor (another branch): a full walk, same answer.
        run(dir.path(), &["checkout", "-q", "--orphan", "lonely"]);
        commit_in(dir.path(), "lonely");
        let Probe::Repo(repo) = probed(dir.path()).await else {
            panic!("a repository");
        };
        let key = RootKey {
            common_dir: repo.common_dir,
            head: repo.head.unwrap(),
            shallow: false,
        };
        assert_eq!(
            root_commit(git_program(), &key, Some(&known))
                .await
                .unwrap(),
            root_commit(git_program(), &key, None).await.unwrap()
        );
        // Six random roots against one: a lower one turns up almost always;
        // when it does, the merge really changed the answer.
        eprintln!("a merged-in root was lower: {lowered}");
    }

    /// Git's answer is read byte for byte: two unborn repositories whose
    /// git dirs differ only by a trailing space are two projects, never one.
    #[tokio::test]
    async fn git_dirs_that_differ_by_a_trailing_space_are_two_projects() {
        let parent = tempfile::tempdir().unwrap();
        let mut keys = Vec::new();
        for (work, meta) in [("one", "metadata"), ("two", "metadata ")] {
            let git_dir = parent.path().join(meta);
            run(
                parent.path(),
                &[
                    "init",
                    "-q",
                    "--separate-git-dir",
                    git_dir.to_str().unwrap(),
                    work,
                ],
            );
            let identity = resolved(&parent.path().join(work), "host").await;
            let Probe::Repo(repo) = &identity.probe else {
                panic!("{identity:?}")
            };
            assert_eq!(repo.common_dir.file_name().unwrap(), meta, "{repo:?}");
            assert_eq!(repo.head, None, "unborn");
            keys.push(identity.key);
        }
        assert_ne!(keys[0], keys[1]);
    }

    /// A top level whose name ends in a space resolves to itself, born or
    /// not.
    #[tokio::test]
    async fn a_top_level_ending_in_a_space_resolves() {
        let parent = tempfile::tempdir().unwrap();
        let path = parent.path().join("proj ");
        std::fs::create_dir(&path).unwrap();
        run(&path, &["init", "-q"]);
        let unborn = resolved(&path, "host").await;
        let Probe::Repo(repo) = &unborn.probe else {
            panic!("{unborn:?}")
        };
        assert_eq!(repo.toplevel.file_name().unwrap(), "proj ");
        commit_in(&path, "a");
        let born = resolved(&path, "host").await;
        assert_eq!(born.key, format!("git:{}", head(&path)));
    }

    /// A path with a line end in it makes git's answer one line longer:
    /// refused, never guessed at.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_path_with_a_line_end_is_refused() {
        let parent = tempfile::tempdir().unwrap();
        let path = parent.path().join("a\nb");
        std::fs::create_dir(&path).unwrap();
        run(&path, &["init", "-q"]);
        commit_in(&path, "a");
        assert!(matches!(
            probe(git_program(), &path).await,
            Err(Unresolved::Failed(_))
        ));
    }

    /// `HEAD` naming a commit that does not exist is not "no commit yet":
    /// such a repository gets no key at all, so it can never fall back to a
    /// fresh folder key that skips its project's exclusion.
    #[tokio::test]
    async fn a_head_naming_a_missing_commit_is_not_unborn() {
        let missing = "0123456789012345678901234567890123456789";
        // A branch ref written by hand.
        let dir = tempfile::tempdir().unwrap();
        run(dir.path(), &["init", "-q"]);
        let branch = std::process::Command::new("git")
            .args(["symbolic-ref", "HEAD"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        let branch = String::from_utf8_lossy(&branch.stdout).trim().to_owned();
        let ref_file = dir.path().join(".git").join(&branch);
        std::fs::create_dir_all(ref_file.parent().unwrap()).unwrap();
        std::fs::write(&ref_file, format!("{missing}\n")).unwrap();
        assert!(matches!(
            probe(git_program(), dir.path()).await,
            Err(Unresolved::Failed(_))
        ));
        // An unreadable ref.
        std::fs::write(&ref_file, "garbage\n").unwrap();
        assert!(matches!(
            probe(git_program(), dir.path()).await,
            Err(Unresolved::Failed(_))
        ));
        // A detached HEAD that does not resolve.
        std::fs::remove_file(&ref_file).unwrap();
        std::fs::write(dir.path().join(".git/HEAD"), format!("{missing}\n")).unwrap();
        assert!(matches!(
            probe(git_program(), dir.path()).await,
            Err(Unresolved::Failed(_))
        ));
        // The same repository, really unborn again, has a key.
        std::fs::write(dir.path().join(".git/HEAD"), format!("ref: {branch}\n")).unwrap();
        assert_eq!(probed(dir.path()).await.root_key(), None);
    }

    /// The probe's file system work runs off the async workers: a step that
    /// hangs (a stalled network mount) does not stop the caller's deadline
    /// from firing, even on a single-threaded runtime.
    #[tokio::test(flavor = "current_thread")]
    async fn a_hung_file_system_step_does_not_hold_the_deadline() {
        let dir = repo();
        let (release, held) = std::sync::mpsc::channel::<()>();
        let held = std::sync::Mutex::new(held);
        let gate: FsGate = std::sync::Arc::new(move || {
            let _ = held
                .lock()
                .unwrap()
                .recv_timeout(std::time::Duration::from_secs(10));
        });
        let started = std::time::Instant::now();
        let answer = tokio::time::timeout(
            std::time::Duration::from_millis(150),
            probe_gated(git_program(), dir.path(), Some(gate)),
        )
        .await;
        let took = started.elapsed();
        let _ = release.send(());
        assert!(answer.is_err(), "the deadline fired: {answer:?}");
        assert!(took < std::time::Duration::from_secs(5), "{took:?}");
    }

    #[tokio::test]
    async fn a_branch_with_unrelated_history_changes_the_key() {
        let dir = repo();
        let first = resolved(dir.path(), "host").await;
        let branch = std::process::Command::new("git")
            .args(["symbolic-ref", "--short", "HEAD"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        let branch = String::from_utf8_lossy(&branch.stdout).trim().to_owned();
        run(dir.path(), &["checkout", "-q", "--orphan", "other"]);
        run(dir.path(), &["rm", "-q", "-r", "-f", "--cached", "."]);
        commit_in(dir.path(), "z");
        let second = resolved(dir.path(), "host").await;
        assert!(second.is_git());
        assert_ne!(second.key, first.key);
        // Switching back is the first project again.
        run(dir.path(), &["checkout", "-q", "-f", &branch]);
        assert_eq!(key(dir.path(), "host").await, first.key);
    }
}
