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

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use chrono::Utc;
use rein_protocol::{
    MemoryId, MemoryProjectHint, MemoryProjectHintKind, MemoryScopeKind, MemoryStatus,
};
use sqlx::sqlite::SqliteConnection;
use sqlx::{QueryBuilder, Row, Sqlite};
use tokio::process::Command;

use crate::store::{Actor, Change, live_duplicate, store_error, tombstoned, ts};
use crate::{MemoryError, MemoryStore};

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
    /// `git:<sha>`, `git:<sha>#<host/owner/repo>` (a fork kept apart) or
    /// `path:<hash>`. For a repository this is the registry's answer
    /// ([`assign`]); [`identify`] alone gives the first-sighting key.
    pub key: String,
    /// The repository (or folder) name.
    pub display_name: String,
    /// The workspace path that was resolved.
    pub path: String,
    /// The root commit the key names, for a `git:` key.
    pub root_commit: Option<String>,
    /// Every root reachable from `HEAD`, sorted (empty for a `path:` key).
    pub roots: Vec<String>,
    /// The normalised `origin` remote (`host/owner/repo`), when known.
    pub remote: Option<String>,
    /// The checkout's machine-local key: the anchor its bindings are kept
    /// under (`path:<hash>` of the folder, or of the repository's main
    /// checkout and common dir). For a folder it equals `key` until linked.
    pub anchor_key: String,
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

/// Builds the identity of `path` from its probe. `roots` is the root set
/// for [`Probe::root_key`] (ignored when the probe needs none); `None` (or
/// an empty set) for a probe that needs one means the identity cannot be
/// made. The key is the first-sighting key (`git:` + the lowest root); the
/// registry ([`assign`]) may answer another one that never moves.
pub fn identify(
    host: &str,
    path: &str,
    probe: Probe,
    roots: Option<&[String]>,
) -> Option<ProjectIdentity> {
    match &probe {
        Probe::Folder { canonical, anchor } => {
            let key = path_key(host, canonical, *anchor);
            Some(ProjectIdentity {
                anchor_key: key.clone(),
                key,
                display_name: folder_name(canonical),
                path: path.to_owned(),
                root_commit: None,
                roots: Vec::new(),
                remote: None,
                fallback: None,
                probe,
            })
        }
        Probe::Repo(repo) => {
            let main = main_checkout(repo);
            let display_name = folder_name(&main);
            let anchor_key = path_key(host, &main, repo.anchor);
            let (key, root_commit, roots, fallback) = match (&repo.head, repo.shallow) {
                (None, _) => (
                    anchor_key.clone(),
                    None,
                    Vec::new(),
                    Some("the repository has no commit yet"),
                ),
                (Some(_), true) => (
                    anchor_key.clone(),
                    None,
                    Vec::new(),
                    Some("a shallow clone has no root commit to name it by"),
                ),
                (Some(_), false) => {
                    let mut roots: Vec<String> = roots?
                        .iter()
                        .filter(|root| is_hash(root))
                        .map(|root| root.to_ascii_lowercase())
                        .collect();
                    roots.sort();
                    roots.dedup();
                    let root = roots.first()?.clone();
                    (format!("git:{root}"), Some(root), roots, None)
                }
            };
            Some(ProjectIdentity {
                key,
                display_name,
                path: path.to_owned(),
                root_commit,
                roots,
                remote: None,
                anchor_key,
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

/// Resolves `workspace` on `host` from scratch, without the registry: one
/// probe and, for a repository key, one root-set walk. The key is the
/// first-sighting key. No cache and no deadline; the daemon's resolver adds
/// both, and the registry ([`assign`]).
pub async fn resolve(
    program: &Path,
    workspace: &Path,
    host: &str,
) -> Result<ProjectIdentity, Unresolved> {
    let probe = probe(program, workspace).await?;
    let roots = match probe.root_key() {
        Some(key) => Some(root_set(program, &key, None).await?),
        None => None,
    };
    identify(
        host,
        &workspace.display().to_string(),
        probe,
        roots.as_deref(),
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

/// The root set already known for an earlier `HEAD` of the same repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnownRoots {
    /// The earlier `HEAD` commit.
    pub head: String,
    /// Every root reachable from it, sorted.
    pub roots: Vec<String>,
}

/// Every root commit reachable from `key.head` in `key.common_dir`, sorted
/// and without duplicates (ADR-247: a merge of unrelated histories has
/// several, and the registry keeps all of them). Read from the common dir
/// itself, not from wherever the workspace points now, and refused if the
/// repository turned shallow meanwhile (a shallow boundary looks like a
/// root).
///
/// With `since` (the roots of an earlier `HEAD` of the same repository)
/// only the new commits are walked when that `HEAD` is an ancestor of this
/// one. The answer is the same as a full walk: every commit reachable from
/// the new `HEAD` is reachable from the old one or among the new ones, so
/// the roots are the old roots plus the new ones' roots.
pub async fn root_set(
    program: &Path,
    key: &RootKey,
    since: Option<&KnownRoots>,
) -> Result<Vec<String>, Unresolved> {
    let failed = Unresolved::Failed("git could not read the repository's history");
    let in_repo = |args: &[&str]| {
        let mut command = git(program, &key.common_dir);
        command.arg("--git-dir").arg(&key.common_dir).args(args);
        command
    };
    let hashes = |stdout: &[u8]| -> Vec<String> {
        String::from_utf8_lossy(stdout)
            .lines()
            .map(str::trim)
            .filter(|line| is_hash(line))
            .map(str::to_ascii_lowercase)
            .collect()
    };
    let mut roots: Option<Vec<String>> = None;
    if let Some(known) = since.filter(|known| {
        is_hash(&known.head) && !known.roots.is_empty() && known.roots.iter().all(|r| is_hash(r))
    }) {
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
            let mut all = known.roots.clone();
            all.extend(hashes(&output.stdout));
            roots = Some(all);
        }
    }
    let mut roots = match roots {
        Some(roots) => roots,
        None => {
            let output = in_repo(&["rev-list", "--max-parents=0", &key.head, "--"])
                .output()
                .await
                .map_err(|_| failed)?;
            if !output.status.success() {
                return Err(failed);
            }
            hashes(&output.stdout)
        }
    };
    roots.sort();
    roots.dedup();
    if roots.is_empty() {
        return Err(failed);
    }
    let shallow = in_repo(&["rev-parse", "--is-shallow-repository"])
        .output()
        .await
        .map_err(|_| failed)?;
    if !shallow.status.success() || String::from_utf8_lossy(&shallow.stdout).trim() != "false" {
        return Err(failed);
    }
    Ok(roots)
}

/// The repository's `origin` remote URL, else its only remote's, exactly
/// as configured (the daemon normalises it to `host/owner/repo`, ADR-134).
/// Only the repository's own config is read, through the same hardened git;
/// `None` when it has no remote, or several and none named `origin`.
pub async fn remote_url(program: &Path, common_dir: &Path) -> Result<Option<String>, Unresolved> {
    let failed = Unresolved::Failed("git could not read the repository's remotes");
    let output = git(program, common_dir)
        .arg("--git-dir")
        .arg(common_dir)
        .args([
            "config",
            "--local",
            "-z",
            "--get-regexp",
            r"^remote\..*\.url$",
        ])
        .output()
        .await
        .map_err(|_| failed)?;
    match output.status.code() {
        Some(0) => {}
        // 1: no such key, so no remote.
        Some(1) => return Ok(None),
        _ => return Err(failed),
    }
    // `-z`: each entry is `key\nvalue\0`.
    let mut urls: Vec<(String, String)> = Vec::new();
    for entry in output.stdout.split(|byte| *byte == 0) {
        let Ok(entry) = std::str::from_utf8(entry) else {
            continue;
        };
        let Some((key, value)) = entry.split_once('\n') else {
            continue;
        };
        let Some(name) = key
            .strip_prefix("remote.")
            .and_then(|rest| rest.strip_suffix(".url"))
        else {
            continue;
        };
        if !urls.iter().any(|(known, _)| known == name) {
            urls.push((name.to_owned(), value.to_owned()));
        }
    }
    if let Some((_, url)) = urls.iter().find(|(name, _)| name == "origin") {
        return Ok(Some(url.clone()));
    }
    Ok(match urls.as_slice() {
        [(_, url)] => Some(url.clone()),
        _ => None,
    })
}

// ----- the registry (ADR-247) ----------------------------------------------

/// One repository project in the registry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegistryProject {
    /// `git:<root at first sighting>` or `git:<root>#<host/owner/repo>`.
    pub project_id: String,
    /// The repository name.
    pub display_name: String,
    /// Normalised remotes, first seen first.
    pub remotes: Vec<String>,
    /// The project this one is a read-through alias of.
    pub merged_into: Option<String>,
    /// A fork kept apart.
    pub split_by_remote: bool,
    /// When it was first registered (RFC 3339, micros, UTC): the duplicate
    /// winner's first key.
    pub created_at: String,
    /// The last edit.
    pub updated_at: String,
    /// The record's revision (an edit bumps it; WP10 syncs it).
    pub revision: u32,
    /// Every root commit it owns.
    pub roots: Vec<String>,
}

/// What one checkout is seen as, for [`MemoryStore::assign_project`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sighting<'a> {
    /// The checkout's machine-local key ([`ProjectIdentity::anchor_key`]).
    pub anchor: &'a str,
    /// Every root reachable from `HEAD`, sorted, not empty.
    pub roots: &'a [String],
    /// The normalised `origin` remote.
    pub remote: Option<&'a str>,
    /// The name a new project gets.
    pub display_name: &'a str,
}

/// What a [`MemoryStore::move_notes`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MoveOutcome {
    /// Notes now in the target.
    pub moved: u32,
    /// Notes the target already held, superseded by its copy.
    pub merged: u32,
    /// Notes not moved because they were deleted from the target before.
    pub skipped: u32,
}

/// The duplicate winner (ADR-247): of two projects that turn out to be one,
/// the one with the lower `(created_at, project_id)`. Every computer computes
/// the same answer from the same records.
pub fn duplicate_winner<'a>(a: (&'a str, &'a str), b: (&'a str, &'a str)) -> &'a str {
    if a <= b { a.1 } else { b.1 }
}

/// The fork key of `root` for `remote`.
pub fn fork_key(root: &str, remote: &str) -> String {
    format!("git:{root}#{remote}")
}

/// The root a `git:` key names (a fork key's base root too).
pub fn key_root(key: &str) -> Option<&str> {
    let rest = key.strip_prefix("git:")?;
    let root = rest.split_once('#').map_or(rest, |(root, _)| root);
    is_hash(root).then_some(root)
}

/// Applies the registry to a freshly identified checkout: a repository gets
/// the key its root set is registered under (never a moved one); a folder,
/// shallow clone or unborn repository gets the project it was linked to, if
/// any. `identity.remote` should be filled in first.
pub async fn assign(
    store: &MemoryStore,
    identity: &mut ProjectIdentity,
) -> Result<(), MemoryError> {
    if identity.is_git() && !identity.roots.is_empty() {
        let key = store
            .assign_project(&Sighting {
                anchor: &identity.anchor_key,
                roots: &identity.roots,
                remote: identity.remote.as_deref(),
                display_name: &identity.display_name,
            })
            .await?;
        identity.key = key;
    } else if let Some(key) = store.manual_binding(&identity.anchor_key).await? {
        identity.key = key;
    }
    identity.root_commit = key_root(&identity.key).map(str::to_owned);
    Ok(())
}

/// Every registry project's alias head, by id (itself when not merged).
pub fn alias_heads(projects: &[RegistryProject]) -> HashMap<String, String> {
    let registry = Registry {
        rows: projects
            .iter()
            .map(|project| (project.project_id.clone(), project.clone()))
            .collect(),
    };
    projects
        .iter()
        .map(|project| {
            (
                project.project_id.clone(),
                registry.head(&project.project_id),
            )
        })
        .collect()
}

const ALIAS_DEPTH: usize = 64;

/// The registry rows, without their roots.
#[derive(Default)]
struct Registry {
    rows: HashMap<String, RegistryProject>,
}

impl Registry {
    /// Follows `merged_into` to the project that is not an alias. A target
    /// this computer does not know yet ends the walk at the last known one;
    /// a cycle (two computers merged each way) ends at its lowest id.
    fn head(&self, id: &str) -> String {
        let mut seen: Vec<String> = vec![id.to_owned()];
        let mut current = id.to_owned();
        for _ in 0..ALIAS_DEPTH {
            let Some(next) = self
                .rows
                .get(&current)
                .and_then(|row| row.merged_into.clone())
                .filter(|next| self.rows.contains_key(next))
            else {
                return current;
            };
            if let Some(at) = seen.iter().position(|known| *known == next) {
                return seen[at..].iter().min().cloned().unwrap_or(next);
            }
            seen.push(next.clone());
            current = next;
        }
        current
    }

    /// Every project whose head is `head`, other than `head`, sorted.
    fn aliases(&self, head: &str) -> Vec<String> {
        let mut out: Vec<String> = self
            .rows
            .keys()
            .filter(|id| id.as_str() != head && self.head(id) == head)
            .cloned()
            .collect();
        out.sort();
        out
    }

    fn rank<'a>(&'a self, id: &'a str) -> (&'a str, &'a str) {
        let created = self.rows.get(id).map_or("", |row| row.created_at.as_str());
        (created, id)
    }
}

async fn load_registry(conn: &mut SqliteConnection) -> Result<Registry, MemoryError> {
    load_registry_of(conn, None).await
}

/// The registry rows of one vault account (`Some`: its rows and the rows
/// never synced with any account), or every row (`None`). A pulled record's
/// winner and alias heads are decided among its own account's projects
/// only (final council round 2, C6).
async fn load_registry_of(
    conn: &mut SqliteConnection,
    account: Option<&str>,
) -> Result<Registry, MemoryError> {
    let rows = sqlx::query(
        "SELECT project_id, display_name, remotes_json, merged_into, split_by_remote, \
         created_at, updated_at, revision FROM memory_project_registry \
         WHERE ?1 IS NULL OR vault_account IS NULL OR vault_account = ?1",
    )
    .bind(account)
    .fetch_all(&mut *conn)
    .await
    .map_err(store_error)?;
    let mut registry = Registry::default();
    for row in rows {
        let project = RegistryProject {
            project_id: row.get("project_id"),
            display_name: row.get("display_name"),
            remotes: serde_json::from_str(&row.get::<String, _>("remotes_json"))
                .unwrap_or_default(),
            merged_into: row.get("merged_into"),
            split_by_remote: row.get::<i64, _>("split_by_remote") != 0,
            created_at: row.get("created_at"),
            updated_at: row.get("updated_at"),
            revision: u32::try_from(row.get::<i64, _>("revision")).unwrap_or(1),
            roots: Vec::new(),
        };
        registry.rows.insert(project.project_id.clone(), project);
    }
    Ok(registry)
}

async fn root_owners(
    conn: &mut SqliteConnection,
    roots: &[String],
) -> Result<HashMap<String, String>, MemoryError> {
    let mut owners = HashMap::new();
    for chunk in roots.chunks(500) {
        let mut builder: QueryBuilder<'_, Sqlite> =
            QueryBuilder::new("SELECT root, project_id FROM memory_project_roots WHERE root IN (");
        let mut separated = builder.separated(", ");
        for root in chunk {
            separated.push_bind(root.clone());
        }
        separated.push_unseparated(")");
        for row in builder
            .build()
            .fetch_all(&mut *conn)
            .await
            .map_err(store_error)?
        {
            owners.insert(row.get("root"), row.get("project_id"));
        }
    }
    Ok(owners)
}

/// The roots among `roots` that a project of another vault account than
/// `account` owns (the project rows never synced with any account count as
/// `account`'s).
pub(crate) async fn roots_owned_elsewhere(
    conn: &mut SqliteConnection,
    roots: &[String],
    account: &str,
) -> Result<Vec<String>, MemoryError> {
    let mut found = Vec::new();
    for chunk in roots.chunks(500) {
        let mut builder: QueryBuilder<'_, Sqlite> = QueryBuilder::new(
            "SELECT r.root FROM memory_project_roots r JOIN memory_project_registry p \
             ON p.project_id = r.project_id WHERE p.vault_account IS NOT NULL \
             AND p.vault_account <> ",
        );
        builder.push_bind(account.to_owned());
        builder.push(" AND r.root IN (");
        let mut separated = builder.separated(", ");
        for root in chunk {
            separated.push_bind(root.clone());
        }
        separated.push_unseparated(")");
        for row in builder
            .build()
            .fetch_all(&mut *conn)
            .await
            .map_err(store_error)?
        {
            found.push(row.get("root"));
        }
    }
    Ok(found)
}

type HintKey = (MemoryProjectHintKind, String, String);

async fn load_hints(conn: &mut SqliteConnection) -> Result<Vec<(HintKey, bool)>, MemoryError> {
    let rows = sqlx::query("SELECT kind, subject, target, dismissed FROM memory_project_hints")
        .fetch_all(&mut *conn)
        .await
        .map_err(store_error)?;
    Ok(rows
        .iter()
        .filter_map(|row| {
            let kind = MemoryProjectHintKind::parse(&row.get::<String, _>("kind"))?;
            Some((
                (kind, row.get("subject"), row.get("target")),
                row.get::<i64, _>("dismissed") != 0,
            ))
        })
        .collect())
}

/// What the resolver read, for [`plan`].
///
/// **One ownership rule** (final council round 3, C6): the resolver plans
/// over the signed-in vault account's projects only (its rows and the rows
/// never synced with any account), exactly as a pull does
/// ([`load_registry_of`], [`roots_owned_elsewhere`]). A project row of
/// another account is never written by a local sighting: no root, remote,
/// alias or revision of it changes here, so nothing of this account's
/// checkout is queued under the other account (or sent to it later). A
/// checkout whose roots only another account's projects own resolves to
/// that project's key and records nothing until the person copies the
/// memory into this account.
struct Snapshot {
    /// This account's projects.
    registry: Registry,
    /// Every project (another account's too): only for the key a checkout
    /// that this account does not own resolves to.
    all: Registry,
    /// The sighting's roots this account's projects own.
    owners: HashMap<String, String>,
    /// The sighting's roots another account's projects own.
    foreign_owners: HashMap<String, String>,
    /// The project ids another account owns.
    foreign: BTreeSet<String>,
    /// The projects this checkout was bound to, newest binding first.
    bindings: Vec<String>,
    hints: BTreeSet<HintKey>,
}

impl Snapshot {
    async fn read(
        conn: &mut SqliteConnection,
        sighting: &Sighting<'_>,
    ) -> Result<Self, MemoryError> {
        let account: Option<String> =
            sqlx::query_scalar("SELECT value FROM memory_meta WHERE key = ?")
                .bind(crate::vault::ACCOUNT_KEY)
                .fetch_optional(&mut *conn)
                .await
                .map_err(store_error)?;
        let all = load_registry(conn).await?;
        let foreign: BTreeSet<String> = match &account {
            Some(account) => sqlx::query_scalar(
                "SELECT project_id FROM memory_project_registry \
                 WHERE vault_account IS NOT NULL AND vault_account <> ?",
            )
            .bind(account)
            .fetch_all(&mut *conn)
            .await
            .map_err(store_error)?
            .into_iter()
            .collect(),
            None => BTreeSet::new(),
        };
        let registry = Registry {
            rows: all
                .rows
                .iter()
                .filter(|(id, _)| !foreign.contains(*id))
                .map(|(id, row)| (id.clone(), row.clone()))
                .collect(),
        };
        let (foreign_owners, owners): (HashMap<String, String>, HashMap<String, String>) =
            root_owners(conn, sighting.roots)
                .await?
                .into_iter()
                .partition(|(_, project)| foreign.contains(project));
        let bindings: Vec<String> = sqlx::query_scalar(
            "SELECT project_id FROM memory_bindings WHERE anchor = ? \
             ORDER BY bound_at DESC, rowid DESC",
        )
        .bind(sighting.anchor)
        .fetch_all(&mut *conn)
        .await
        .map_err(store_error)?;
        let hints = load_hints(conn)
            .await?
            .into_iter()
            .map(|(key, _)| key)
            .collect();
        Ok(Self {
            registry,
            all,
            owners,
            foreign_owners,
            foreign,
            bindings,
            hints,
        })
    }
}

/// One registry change the resolver needs.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Write {
    NewProject {
        id: String,
        name: String,
        roots: Vec<String>,
        remote: Option<String>,
    },
    AddRoots {
        id: String,
        roots: Vec<String>,
    },
    AddRemote {
        id: String,
        remote: String,
    },
    Bind {
        anchor: String,
        id: String,
    },
    Hint(HintKey),
}

/// The resolver's rule (ADR-247, DESIGN §4.1), over what was read: the key
/// and the registry writes it needs. Pure, so the read path can answer
/// without a write when nothing changes.
fn plan(snap: &Snapshot, sighting: &Sighting<'_>) -> (String, Vec<Write>) {
    let registry = &snap.registry;
    let mut writes = Vec::new();
    let hint = |writes: &mut Vec<Write>, key: HintKey| {
        if !snap.hints.contains(&key) && !writes.contains(&Write::Hint(key.clone())) {
            writes.push(Write::Hint(key));
        }
    };
    let bind = |writes: &mut Vec<Write>, key: &str| {
        if !snap.bindings.iter().any(|bound| bound == key) {
            writes.push(Write::Bind {
                anchor: sighting.anchor.to_owned(),
                id: key.to_owned(),
            });
        }
    };
    // A fork kept apart wins over everything: its checkouts share the
    // upstream's roots, and a binding made before the split names the
    // upstream.
    if let Some(remote) = sighting.remote {
        for root in sighting.roots {
            let id = fork_key(root, remote);
            if registry
                .rows
                .get(&id)
                .is_some_and(|row| row.split_by_remote)
            {
                let key = registry.head(&id);
                bind(&mut writes, &key);
                return (key, writes);
            }
        }
    }
    let heads: BTreeSet<String> = sighting
        .roots
        .iter()
        .filter_map(|root| snap.owners.get(root))
        .map(|owner| registry.head(owner))
        .collect();
    // Roots another account's projects own are neither this account's nor
    // free to record (C6).
    let unowned: Vec<String> = sighting
        .roots
        .iter()
        .filter(|root| !snap.owners.contains_key(*root) && !snap.foreign_owners.contains_key(*root))
        .cloned()
        .collect();
    // Only another account's projects know this checkout (or its first
    // key is another account's row): it is that project, and nothing is
    // recorded here until the memory is copied into this account (C6).
    if heads.is_empty() {
        let first_key = format!("git:{}", sighting.roots[0]);
        let foreign_head = sighting
            .roots
            .iter()
            .filter_map(|root| snap.foreign_owners.get(root))
            .map(|owner| snap.all.head(owner))
            .min_by(|a, b| snap.all.rank(a).cmp(&snap.all.rank(b)))
            .or_else(|| {
                snap.foreign
                    .contains(&first_key)
                    .then(|| snap.all.head(&first_key))
            });
        if let Some(key) = foreign_head {
            return (key, Vec::new());
        }
    }
    // The newest binding whose project is still among the checkout's: a
    // binding to another root set (an orphan branch) never replaces it.
    let sticky = snap
        .bindings
        .iter()
        .filter(|bound| registry.rows.contains_key(*bound))
        .map(|bound| registry.head(bound))
        .find(|head| heads.contains(head));
    let key = match (sticky, heads.len()) {
        (Some(key), _) => key,
        (None, 0) => {
            let id = format!("git:{}", sighting.roots[0]);
            if !registry.rows.contains_key(&id) {
                writes.push(Write::NewProject {
                    id: id.clone(),
                    name: sighting.display_name.to_owned(),
                    roots: unowned.clone(),
                    remote: sighting.remote.map(str::to_owned),
                });
                // A rewritten history: a new project whose remote an
                // existing one already had.
                if let Some(remote) = sighting.remote {
                    let mut matches: Vec<&RegistryProject> = registry
                        .rows
                        .values()
                        .filter(|row| {
                            row.merged_into.is_none()
                                && !row.split_by_remote
                                && row.remotes.iter().any(|known| known == remote)
                        })
                        .collect();
                    matches.sort_by(|a, b| {
                        registry
                            .rank(&a.project_id)
                            .cmp(&registry.rank(&b.project_id))
                    });
                    if let Some(existing) = matches.first() {
                        hint(
                            &mut writes,
                            (
                                MemoryProjectHintKind::Link,
                                id.clone(),
                                existing.project_id.clone(),
                            ),
                        );
                    }
                }
            }
            id
        }
        (None, 1) => heads.iter().next().cloned().unwrap_or_default(),
        (None, _) => heads
            .iter()
            .min_by(|a, b| registry.rank(a).cmp(&registry.rank(b)))
            .cloned()
            .unwrap_or_default(),
    };
    if heads.len() >= 2 {
        // Two projects in one checkout: suggested, never joined here.
        for other in heads.iter().filter(|head| **head != key) {
            hint(
                &mut writes,
                (MemoryProjectHintKind::Merge, other.clone(), key.clone()),
            );
        }
    } else if !unowned.is_empty() && registry.rows.contains_key(&key) {
        // A new root (a merged unrelated history) is an alias of the
        // project, never a new key.
        writes.push(Write::AddRoots {
            id: key.clone(),
            roots: unowned,
        });
    }
    if let (Some(remote), Some(row)) = (sighting.remote, registry.rows.get(&key))
        && !row.remotes.iter().any(|known| known == remote)
    {
        // Only a remote under another owner than the first one seen is a
        // fork; a renamed or moved repository is not.
        let owner = |remote: &str| remote.split('/').nth(1).map(str::to_ascii_lowercase);
        if row
            .remotes
            .first()
            .is_some_and(|first| owner(first) != owner(remote))
            && !row.split_by_remote
        {
            hint(
                &mut writes,
                (MemoryProjectHintKind::Split, key.clone(), remote.to_owned()),
            );
        }
        writes.push(Write::AddRemote {
            id: key.clone(),
            remote: remote.to_owned(),
        });
    }
    bind(&mut writes, &key);
    (key, writes)
}

async fn bump(conn: &mut SqliteConnection, id: &str, now: &str) -> Result<(), MemoryError> {
    sqlx::query(
        "UPDATE memory_project_registry SET revision = revision + 1, updated_at = ? \
         WHERE project_id = ?",
    )
    .bind(now)
    .bind(id)
    .execute(&mut *conn)
    .await
    .map_err(store_error)?;
    Ok(())
}

async fn insert_hint(
    conn: &mut SqliteConnection,
    key: &HintKey,
    now: &str,
) -> Result<(), MemoryError> {
    sqlx::query(
        "INSERT OR IGNORE INTO memory_project_hints (kind, subject, target, created_at) \
         VALUES (?, ?, ?, ?)",
    )
    .bind(key.0.as_str())
    .bind(&key.1)
    .bind(&key.2)
    .bind(now)
    .execute(&mut *conn)
    .await
    .map_err(store_error)?;
    Ok(())
}

async fn apply(conn: &mut SqliteConnection, writes: Vec<Write>) -> Result<(), MemoryError> {
    let now = ts(Utc::now());
    for write in writes {
        match write {
            Write::NewProject {
                id,
                name,
                roots,
                remote,
            } => {
                let remotes: Vec<String> = remote.into_iter().collect();
                sqlx::query(
                    "INSERT OR IGNORE INTO memory_project_registry (project_id, display_name, \
                     remotes_json, created_at, updated_at) VALUES (?, ?, ?, ?, ?)",
                )
                .bind(&id)
                .bind(&name)
                .bind(serde_json::to_string(&remotes).unwrap_or_else(|_| "[]".into()))
                .bind(&now)
                .bind(&now)
                .execute(&mut *conn)
                .await
                .map_err(store_error)?;
                add_roots(conn, &id, &roots).await?;
            }
            Write::AddRoots { id, roots } => {
                add_roots(conn, &id, &roots).await?;
                bump(conn, &id, &now).await?;
            }
            Write::AddRemote { id, remote } => {
                let current: Option<String> = sqlx::query_scalar(
                    "SELECT remotes_json FROM memory_project_registry WHERE project_id = ?",
                )
                .bind(&id)
                .fetch_optional(&mut *conn)
                .await
                .map_err(store_error)?;
                let mut remotes: Vec<String> = current
                    .and_then(|json| serde_json::from_str(&json).ok())
                    .unwrap_or_default();
                if !remotes.contains(&remote) {
                    remotes.push(remote);
                    sqlx::query(
                        "UPDATE memory_project_registry SET remotes_json = ? WHERE project_id = ?",
                    )
                    .bind(serde_json::to_string(&remotes).unwrap_or_else(|_| "[]".into()))
                    .bind(&id)
                    .execute(&mut *conn)
                    .await
                    .map_err(store_error)?;
                    bump(conn, &id, &now).await?;
                }
            }
            Write::Bind { anchor, id } => {
                sqlx::query(
                    "INSERT OR IGNORE INTO memory_bindings (anchor, project_id, kind, bound_at) \
                     VALUES (?, ?, 'sticky', ?)",
                )
                .bind(&anchor)
                .bind(&id)
                .bind(&now)
                .execute(&mut *conn)
                .await
                .map_err(store_error)?;
            }
            Write::Hint(key) => insert_hint(conn, &key, &now).await?,
        }
    }
    Ok(())
}

async fn add_roots(
    conn: &mut SqliteConnection,
    id: &str,
    roots: &[String],
) -> Result<(), MemoryError> {
    for root in roots {
        sqlx::query("INSERT OR IGNORE INTO memory_project_roots (root, project_id) VALUES (?, ?)")
            .bind(root)
            .bind(id)
            .execute(&mut *conn)
            .await
            .map_err(store_error)?;
    }
    Ok(())
}

/// Memory off for any project that joins `head` keeps it off for the head:
/// a merge never turns a privacy switch back on (ADR-247).
async fn carry_exclusion(
    conn: &mut SqliteConnection,
    members: &[String],
    head: &str,
) -> Result<(), MemoryError> {
    let mut builder: QueryBuilder<'_, Sqlite> =
        QueryBuilder::new("UPDATE memory_projects SET excluded = 1 WHERE project_key = ");
    builder.push_bind(head.to_owned());
    builder
        .push(" AND EXISTS (SELECT 1 FROM memory_projects WHERE excluded = 1 AND project_key IN (");
    let mut separated = builder.separated(", ");
    for member in members {
        separated.push_bind(member.clone());
    }
    separated.push_unseparated("))");
    builder
        .build()
        .execute(&mut *conn)
        .await
        .map_err(store_error)?;
    Ok(())
}

fn refuse(message: &str) -> MemoryError {
    MemoryError::Invalid(message.to_owned())
}

impl MemoryStore {
    /// The project a repository checkout belongs to (ADR-247): the
    /// resolver's rule over the registry. Answers from a read when nothing
    /// needs recording (the usual case: a known checkout), so a turn costs a
    /// few indexed reads; a first sighting, a new root, a new remote or a new
    /// suggestion takes one write.
    pub async fn assign_project(&self, sighting: &Sighting<'_>) -> Result<String, MemoryError> {
        if sighting.roots.is_empty() {
            return Err(refuse("a repository project needs a root commit"));
        }
        {
            let mut conn = self.pool().acquire().await.map_err(store_error)?;
            let snap = Snapshot::read(&mut conn, sighting).await?;
            let (key, writes) = plan(&snap, sighting);
            if writes.is_empty() {
                return Ok(key);
            }
        }
        let mut tx = self.begin_write().await?;
        let snap = Snapshot::read(&mut tx, sighting).await?;
        let (key, writes) = plan(&snap, sighting);
        apply(&mut tx, writes).await?;
        // Assigning a key or recording a root changes which project a
        // checkout is, not what any project's notes hold.
        tx.commit_bookkeeping().await?;
        Ok(key)
    }

    /// The project a machine-local key was linked to, as its alias head.
    pub async fn manual_binding(&self, anchor: &str) -> Result<Option<String>, MemoryError> {
        let mut conn = self.pool().acquire().await.map_err(store_error)?;
        let bound: Option<String> = sqlx::query_scalar(
            "SELECT project_id FROM memory_bindings WHERE anchor = ? AND kind = 'manual' \
             ORDER BY bound_at DESC LIMIT 1",
        )
        .bind(anchor)
        .fetch_optional(&mut *conn)
        .await
        .map_err(store_error)?;
        let Some(bound) = bound else { return Ok(None) };
        let registry = load_registry(&mut conn).await?;
        Ok(registry
            .rows
            .contains_key(&bound)
            .then(|| registry.head(&bound)))
    }

    /// Every registry project with its roots, by id.
    pub async fn registry_projects(&self) -> Result<Vec<RegistryProject>, MemoryError> {
        let mut conn = self.pool().acquire().await.map_err(store_error)?;
        let mut registry = load_registry(&mut conn).await?;
        for row in sqlx::query("SELECT root, project_id FROM memory_project_roots ORDER BY root")
            .fetch_all(&mut *conn)
            .await
            .map_err(store_error)?
        {
            let id: String = row.get("project_id");
            if let Some(project) = registry.rows.get_mut(&id) {
                project.roots.push(row.get("root"));
            }
        }
        let mut out: Vec<RegistryProject> = registry.rows.into_values().collect();
        out.sort_by(|a, b| a.project_id.cmp(&b.project_id));
        Ok(out)
    }

    /// `key`'s alias head and the projects merged into it: what a scope set
    /// for `key` reads (ADR-247). A key the registry does not know (a
    /// `path:` key) is its own head with no aliases.
    pub async fn project_alias_set(&self, key: &str) -> Result<(String, Vec<String>), MemoryError> {
        let mut conn = self.pool().acquire().await.map_err(store_error)?;
        let registry = load_registry(&mut conn).await?;
        if !registry.rows.contains_key(key) {
            return Ok((key.to_owned(), Vec::new()));
        }
        let head = registry.head(key);
        let aliases = registry.aliases(&head);
        Ok((head, aliases))
    }

    /// Whether memory is off for any of `keys` (ADR-247: a checkout's own
    /// key, its linked folder, its project and every project merged into
    /// it; one switched off keeps memory off for the checkout).
    pub async fn any_excluded(&self, keys: &[String]) -> Result<bool, MemoryError> {
        if keys.is_empty() {
            return Ok(false);
        }
        let mut builder: QueryBuilder<'_, Sqlite> = QueryBuilder::new(
            "SELECT 1 FROM memory_projects WHERE excluded = 1 AND project_key IN (",
        );
        let mut separated = builder.separated(", ");
        for key in keys {
            separated.push_bind(key.clone());
        }
        separated.push_unseparated(") LIMIT 1");
        Ok(builder
            .build()
            .fetch_optional(self.pool())
            .await
            .map_err(store_error)?
            .is_some())
    }

    /// Machine-local keys linked to a project, as (local key, project).
    pub async fn project_links(&self) -> Result<Vec<(String, String)>, MemoryError> {
        let rows = sqlx::query(
            "SELECT anchor, project_id FROM memory_bindings WHERE kind = 'manual' ORDER BY anchor",
        )
        .fetch_all(self.pool())
        .await
        .map_err(store_error)?;
        Ok(rows
            .iter()
            .map(|row| (row.get("anchor"), row.get("project_id")))
            .collect())
    }

    /// The suggestions still worth showing: not dismissed, and not already
    /// settled (the two projects joined, the folder linked, the fork split).
    pub async fn project_hints(&self) -> Result<Vec<MemoryProjectHint>, MemoryError> {
        let mut conn = self.pool().acquire().await.map_err(store_error)?;
        let registry = load_registry(&mut conn).await?;
        let linked: BTreeSet<String> =
            sqlx::query_scalar("SELECT anchor FROM memory_bindings WHERE kind = 'manual'")
                .fetch_all(&mut *conn)
                .await
                .map_err(store_error)?
                .into_iter()
                .collect();
        let mut out = Vec::new();
        for ((kind, subject, target), dismissed) in load_hints(&mut conn).await? {
            if dismissed {
                continue;
            }
            let live = match kind {
                MemoryProjectHintKind::Merge => {
                    registry.rows.contains_key(&subject)
                        && registry.rows.contains_key(&target)
                        && registry.head(&subject) != registry.head(&target)
                }
                MemoryProjectHintKind::Link => {
                    registry.rows.contains_key(&target)
                        && if subject.starts_with("path:") {
                            !linked.contains(&subject)
                        } else {
                            registry.rows.contains_key(&subject)
                                && registry.head(&subject) != registry.head(&target)
                        }
                }
                MemoryProjectHintKind::Split => key_root(&subject).is_some_and(|root| {
                    registry.rows.contains_key(&subject)
                        && !registry
                            .rows
                            .get(&fork_key(root, &target))
                            .is_some_and(|row| row.split_by_remote)
                }),
            };
            if live {
                out.push(MemoryProjectHint {
                    kind,
                    subject,
                    target,
                });
            }
        }
        Ok(out)
    }

    /// Stops suggesting `hint`.
    pub async fn dismiss_project_hint(&self, hint: &MemoryProjectHint) -> Result<(), MemoryError> {
        let mut tx = self.begin_write().await?;
        sqlx::query(
            "INSERT INTO memory_project_hints (kind, subject, target, dismissed, created_at) \
             VALUES (?, ?, ?, 1, ?) ON CONFLICT (kind, subject, target) DO UPDATE SET dismissed = 1",
        )
        .bind(hint.kind.as_str())
        .bind(&hint.subject)
        .bind(&hint.target)
        .bind(ts(Utc::now()))
        .execute(&mut **tx)
        .await
        .map_err(store_error)?;
        tx.commit_bookkeeping().await
    }

    /// A shallow clone or a folder whose remote is an existing project's:
    /// suggests "Link to <name>" for its machine-local key, unless it is
    /// linked already.
    pub async fn suggest_local_link(&self, anchor: &str, remote: &str) -> Result<(), MemoryError> {
        let mut conn = self.pool().acquire().await.map_err(store_error)?;
        let registry = load_registry(&mut conn).await?;
        let linked: Option<String> = sqlx::query_scalar(
            "SELECT project_id FROM memory_bindings WHERE anchor = ? AND kind = 'manual' \
                 LIMIT 1",
        )
        .bind(anchor)
        .fetch_optional(&mut *conn)
        .await
        .map_err(store_error)?;
        if linked.is_some() {
            return Ok(());
        }
        let mut matches: Vec<&RegistryProject> = registry
            .rows
            .values()
            .filter(|row| {
                row.merged_into.is_none()
                    && !row.split_by_remote
                    && row.remotes.iter().any(|known| known == remote)
            })
            .collect();
        matches.sort_by(|a, b| {
            registry
                .rank(&a.project_id)
                .cmp(&registry.rank(&b.project_id))
        });
        let Some(target) = matches.first() else {
            return Ok(());
        };
        let key = (
            MemoryProjectHintKind::Link,
            anchor.to_owned(),
            target.project_id.clone(),
        );
        if load_hints(&mut conn)
            .await?
            .iter()
            .any(|(known, _)| *known == key)
        {
            return Ok(());
        }
        drop(conn);
        let mut tx = self.begin_write().await?;
        insert_hint(&mut tx, &key, &ts(Utc::now())).await?;
        tx.commit_bookkeeping().await
    }

    /// Links a machine-local key (a folder, shallow clone or unborn
    /// repository) to a repository project: the checkout reads and writes
    /// that project's notes from now on.
    pub async fn link_project(&self, anchor: &str, project_id: &str) -> Result<(), MemoryError> {
        if !anchor.starts_with("path:") {
            return Err(refuse(
                "only a folder, a shallow clone or a repository without commits is linked; \
                 merge two repository projects instead",
            ));
        }
        let mut tx = self.begin_write().await?;
        let registry = load_registry(&mut tx).await?;
        if !registry.rows.contains_key(project_id) {
            return Err(refuse("rein does not know that project"));
        }
        let head = registry.head(project_id);
        // One link per checkout.
        sqlx::query("DELETE FROM memory_bindings WHERE anchor = ? AND kind = 'manual'")
            .bind(anchor)
            .execute(&mut **tx)
            .await
            .map_err(store_error)?;
        sqlx::query(
            "INSERT INTO memory_bindings (anchor, project_id, kind, bound_at) \
             VALUES (?, ?, 'manual', ?) ON CONFLICT (anchor, project_id) DO UPDATE SET \
             kind = 'manual', bound_at = excluded.bound_at",
        )
        .bind(anchor)
        .bind(&head)
        .bind(ts(Utc::now()))
        .execute(&mut **tx)
        .await
        .map_err(store_error)?;
        // Which notes a checkout reads changed.
        tx.commit().await
    }

    /// Makes `from` a read-through alias of `into` (its head). No note is
    /// rewritten; `from`'s notes are read as the head's from now on.
    pub async fn merge_projects(&self, from: &str, into: &str) -> Result<String, MemoryError> {
        let mut tx = self.begin_write().await?;
        let registry = load_registry(&mut tx).await?;
        if !registry.rows.contains_key(from) || !registry.rows.contains_key(into) {
            return Err(refuse(
                "only repository projects are merged; link a folder or a shallow clone instead",
            ));
        }
        let head = registry.head(into);
        if registry.head(from) == head {
            return Err(refuse("those are one project already"));
        }
        let now = ts(Utc::now());
        sqlx::query(
            "UPDATE memory_project_registry SET merged_into = ?, revision = revision + 1, \
             updated_at = ? WHERE project_id = ?",
        )
        .bind(&head)
        .bind(&now)
        .bind(from)
        .execute(&mut **tx)
        .await
        .map_err(store_error)?;
        let mut members = registry.aliases(&registry.head(from));
        members.push(registry.head(from));
        carry_exclusion(&mut tx, &members, &head).await?;
        tx.commit().await?;
        Ok(head)
    }

    /// Keeps a fork's notes apart: checkouts of `project_id` whose remote is
    /// `remote` resolve to `git:<root>#<remote>` from now on, on every
    /// computer that has the record. Returns the fork's key.
    pub async fn split_fork(&self, project_id: &str, remote: &str) -> Result<String, MemoryError> {
        let remote = remote.trim();
        if remote.is_empty() || remote.contains(char::is_whitespace) || remote.contains('#') {
            return Err(refuse("that is not a remote rein can name a fork by"));
        }
        let mut tx = self.begin_write().await?;
        let registry = load_registry(&mut tx).await?;
        let Some(project) = registry.rows.get(project_id) else {
            return Err(refuse("rein does not know that project"));
        };
        if project.split_by_remote || project_id.contains('#') {
            return Err(refuse("that project is a fork already"));
        }
        let Some(root) = key_root(project_id) else {
            return Err(refuse("rein does not know that project"));
        };
        let id = fork_key(root, remote);
        let name = remote.rsplit('/').next().unwrap_or(remote).to_owned();
        let now = ts(Utc::now());
        sqlx::query(
            "INSERT INTO memory_project_registry (project_id, display_name, remotes_json, \
             split_by_remote, created_at, updated_at) VALUES (?, ?, ?, 1, ?, ?) \
             ON CONFLICT (project_id) DO UPDATE SET split_by_remote = 1, merged_into = NULL, \
             revision = revision + 1, updated_at = excluded.updated_at",
        )
        .bind(&id)
        .bind(&name)
        .bind(serde_json::to_string(&[remote]).unwrap_or_else(|_| "[]".into()))
        .bind(&now)
        .bind(&now)
        .execute(&mut **tx)
        .await
        .map_err(store_error)?;
        // Which notes the fork's checkouts read changed.
        tx.commit().await?;
        Ok(id)
    }

    /// Moves notes from one project to another through the write path: a
    /// note the target (or one of its aliases) already holds is superseded
    /// by that copy instead of copied; one deleted from the target stays
    /// deleted. `to` is resolved to its alias head; two projects of one
    /// alias set are one project already, so a move between them is
    /// refused (a note never supersedes itself).
    ///
    /// A conflict pair never spans two projects: when one side moves and
    /// the other stays (not selected, skipped as deleted in the target,
    /// merged into a copy there), both sides are unlinked in the same
    /// transaction, so no later write in one project follows the link into
    /// the other.
    pub async fn move_notes(
        &self,
        from: &str,
        to: &str,
        ids: Option<&[MemoryId]>,
        actor: &Actor,
    ) -> Result<MoveOutcome, MemoryError> {
        let valid = |key: &str| key.starts_with("git:") || key.starts_with("path:");
        if !valid(from) || !valid(to) {
            return Err(refuse("notes move between projects"));
        }
        let mut tx = self.begin_write().await?;
        let registry = load_registry(&mut tx).await?;
        let to = if registry.rows.contains_key(to) {
            registry.head(to)
        } else {
            to.to_owned()
        };
        let from_head = if registry.rows.contains_key(from) {
            registry.head(from)
        } else {
            from.to_owned()
        };
        let targets: Vec<String> = std::iter::once(to.clone())
            .chain(registry.aliases(&to))
            .collect();
        if from == to || from_head == to || targets.iter().any(|target| target == from) {
            return Err(refuse("those are one project already"));
        }
        let found: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM memories WHERE scope_kind = 'project' AND scope_id = ? \
             AND status IN ('active', 'suggested', 'archived') ORDER BY created_at, id",
        )
        .bind(from)
        .fetch_all(&mut **tx)
        .await
        .map_err(store_error)?;
        let wanted: Option<BTreeSet<&str>> =
            ids.map(|ids| ids.iter().map(MemoryId::as_str).collect());
        let mut outcome = MoveOutcome::default();
        let now = Utc::now();
        let reason = format!("moved from project {from}");
        let mut moved_ids: Vec<MemoryId> = Vec::new();
        for id in found {
            if wanted
                .as_ref()
                .is_some_and(|wanted| !wanted.contains(id.as_str()))
            {
                continue;
            }
            let id = MemoryId::new(id);
            let Some(memory) = Self::read_in(&mut tx, &id).await? else {
                continue;
            };
            let hash = crate::model::content_hash(&memory.title, &memory.body);
            let mut deleted = false;
            let mut duplicate = None;
            for target in &targets {
                deleted |= tombstoned(&mut tx, &hash, MemoryScopeKind::Project, target).await?;
                if duplicate.is_none() && memory.status != MemoryStatus::Archived {
                    duplicate =
                        live_duplicate(&mut tx, &hash, MemoryScopeKind::Project, target, Some(&id))
                            .await?
                            .filter(|found| found.id != id);
                }
            }
            if deleted {
                outcome.skipped += 1;
                continue;
            }
            if let Some(duplicate) = duplicate {
                Self::update_in(
                    &mut tx,
                    &id,
                    Change {
                        status: Some(MemoryStatus::Superseded),
                        superseded_by: Some(Some(duplicate.id.clone())),
                        valid_to: Some(Some(now)),
                        ..Change::default()
                    },
                    actor,
                    &reason,
                    None,
                )
                .await?;
                outcome.merged += 1;
                continue;
            }
            sqlx::query(
                "UPDATE memories SET scope_id = ?, revision = revision + 1, updated_at = ? \
                 WHERE id = ?",
            )
            .bind(&to)
            .bind(ts(now))
            .bind(id.as_str())
            .execute(&mut **tx)
            .await
            .map_err(store_error)?;
            if let Some(moved) = Self::read_in(&mut tx, &id).await? {
                Self::write_revision(&mut tx, &moved, actor, &reason, now).await?;
                // Both scopes' term statistics change (the raw update
                // records no delta of its own).
                tx.note_changed(Some(&memory), Some(&moved));
            }
            moved_ids.push(id);
            outcome.moved += 1;
        }
        // No pair spans two projects: unlink a moved note from a partner
        // that stayed behind, both sides, in this transaction.
        for id in &moved_ids {
            let Some(moved) = Self::read_in(&mut tx, id).await? else {
                continue;
            };
            let Some(other_id) = moved.conflicts_with.clone() else {
                continue;
            };
            let other = Self::read_in(&mut tx, &other_id).await?;
            let same_scope = other.as_ref().is_some_and(|other| {
                other.scope.kind == moved.scope.kind && other.scope.id == moved.scope.id
            });
            if same_scope {
                continue;
            }
            let unlink = || Change {
                conflicts_with: Some(None),
                ..Change::default()
            };
            Self::update_in(&mut tx, id, unlink(), actor, &reason, None).await?;
            if let Some(other) = other
                && other.conflicts_with.as_ref() == Some(id)
            {
                Self::update_in(&mut tx, &other.id, unlink(), actor, &reason, None).await?;
            }
        }
        tx.commit().await?;
        Ok(outcome)
    }

    /// Applies a project record another computer sent (WP10's pull path),
    /// already merged with any local edit. **Runs the duplicate winner before
    /// inserting roots**: a root another live project owns stays with it, and
    /// of the two projects the one with the lower `(created_at, project_id)`
    /// wins and the other gets `merged_into` (a CAS edit for WP10 to push).
    /// Returns the projects whose `merged_into` changed.
    pub async fn apply_project_record(
        &self,
        record: &RegistryProject,
    ) -> Result<Vec<String>, MemoryError> {
        let mut tx = self.begin_write().await?;
        let changed = apply_project_record_in(&mut tx, record, None).await?;
        // A merge changes which notes a project reads.
        tx.commit().await?;
        Ok(changed)
    }
}

/// [`MemoryStore::apply_project_record`] inside the caller's write
/// transaction (the vault applies a pulled page in one, ADR-249).
///
/// The winner function runs for **every** incoming record, before any root
/// is inserted (`memory_project_roots.root` is a primary key): the record's
/// project and every project owning one of its roots are one project, and of
/// their alias heads the lowest `(created_at, project_id)` wins; every other
/// head becomes its alias. A record that arrives without the alias a
/// computer decided (`merged_into = NULL`) is decided again the same way.
///
/// With `account` (the vault's pull), the winner and the alias heads are
/// decided among that account's projects only: another account's project is
/// never a winner, a loser or a head here, so neither its id nor its roots
/// reach this account's records (final council round 2, C6). The vault
/// defers a record whose roots another account's project owns before it
/// gets here.
pub(crate) async fn apply_project_record_in(
    tx: &mut crate::store::WriteTx<'_>,
    record: &RegistryProject,
    account: Option<&str>,
) -> Result<Vec<String>, MemoryError> {
    if key_root(&record.project_id).is_none() {
        return Err(refuse("a project record names a repository project"));
    }
    let before = load_registry_of(tx, account).await?;
    let existing = before.rows.get(&record.project_id);
    let remotes = {
        let mut remotes = existing.map(|row| row.remotes.clone()).unwrap_or_default();
        for remote in &record.remotes {
            if !remotes.contains(remote) {
                remotes.push(remote.clone());
            }
        }
        remotes
    };
    let created_at = match existing {
        Some(row) if row.created_at < record.created_at => row.created_at.clone(),
        _ => record.created_at.clone(),
    };
    let revision = existing.map_or(record.revision, |row| row.revision.max(record.revision));
    sqlx::query(
        "INSERT INTO memory_project_registry (project_id, display_name, remotes_json, \
         merged_into, split_by_remote, created_at, updated_at, revision) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT (project_id) DO UPDATE SET \
         display_name = excluded.display_name, remotes_json = excluded.remotes_json, \
         merged_into = excluded.merged_into, split_by_remote = excluded.split_by_remote, \
         created_at = excluded.created_at, updated_at = excluded.updated_at, \
         revision = excluded.revision",
    )
    .bind(&record.project_id)
    .bind(&record.display_name)
    .bind(serde_json::to_string(&remotes).unwrap_or_else(|_| "[]".into()))
    .bind(record.merged_into.as_deref())
    .bind(i64::from(record.split_by_remote))
    .bind(&created_at)
    .bind(&record.updated_at)
    .bind(i64::from(revision))
    .execute(&mut ***tx)
    .await
    .map_err(store_error)?;
    let roots: Vec<String> = record
        .roots
        .iter()
        .filter(|root| is_hash(root))
        .cloned()
        .collect();
    let owners = root_owners(tx, &roots).await?;
    let registry = load_registry_of(tx, account).await?;
    // The winner first, over every head that shares a root with the record
    // (of the same account, when one is named).
    let mut heads: BTreeSet<String> = owners
        .values()
        .filter(|owner| **owner != record.project_id)
        .filter(|owner| account.is_none() || registry.rows.contains_key(*owner))
        .map(|owner| registry.head(owner))
        .collect();
    heads.insert(registry.head(&record.project_id));
    let mut changed: Vec<String> = Vec::new();
    if heads.len() > 1 {
        let mut ordered = heads.iter();
        let first = ordered.next().cloned().unwrap_or_default();
        let winner = ordered.fold(first, |winner, head| {
            duplicate_winner(registry.rank(&winner), registry.rank(head)).to_owned()
        });
        let now = ts(Utc::now());
        for loser in heads.iter().filter(|head| **head != winner) {
            sqlx::query(
                "UPDATE memory_project_registry SET merged_into = ?, \
                 revision = revision + 1, updated_at = ? WHERE project_id = ?",
            )
            .bind(&winner)
            .bind(&now)
            .bind(loser)
            .execute(&mut ***tx)
            .await
            .map_err(store_error)?;
            let mut members = registry.aliases(loser);
            members.push(loser.clone());
            carry_exclusion(tx, &members, &winner).await?;
            changed.push(loser.clone());
        }
    }
    // Then the roots nobody owns join the record's project.
    let unowned: Vec<String> = roots
        .into_iter()
        .filter(|root| !owners.contains_key(root))
        .collect();
    add_roots(tx, &record.project_id, &unowned).await?;
    Ok(changed)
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
    /// an earlier HEAD gives exactly the root set a full walk gives, and the
    /// set grows by one root per merged history.
    #[tokio::test]
    async fn the_incremental_root_walk_matches_a_full_walk() {
        let dir = repo();
        let mut known = {
            let identity = resolved(dir.path(), "host").await;
            KnownRoots {
                head: head(dir.path()),
                roots: identity.roots.clone(),
            }
        };
        assert_eq!(known.roots.len(), 1);
        let branch = std::process::Command::new("git")
            .args(["symbolic-ref", "--short", "HEAD"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        let branch = String::from_utf8_lossy(&branch.stdout).trim().to_owned();
        for round in 0..4 {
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
            let full = root_set(git_program(), &key, None).await.unwrap();
            let incremental = root_set(git_program(), &key, Some(&known)).await.unwrap();
            assert_eq!(incremental, full, "round {round}");
            assert_eq!(full.len(), round + 2, "one more root per merged history");
            known = KnownRoots {
                head: key.head,
                roots: full,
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
        let lonely = root_set(git_program(), &key, Some(&known)).await.unwrap();
        assert_eq!(lonely, root_set(git_program(), &key, None).await.unwrap());
        assert_eq!(lonely.len(), 1);
    }

    #[tokio::test]
    async fn the_remote_is_origin_else_the_only_one() {
        let dir = repo();
        let Probe::Repo(repo) = probed(dir.path()).await else {
            panic!("a repository");
        };
        let remote = |common: &Path| {
            let common = common.to_path_buf();
            async move { remote_url(git_program(), &common).await.unwrap() }
        };
        assert_eq!(remote(&repo.common_dir).await, None);
        run(
            dir.path(),
            &["remote", "add", "fork", "git@example.com:me/app.git"],
        );
        assert_eq!(
            remote(&repo.common_dir).await.as_deref(),
            Some("git@example.com:me/app.git")
        );
        run(
            dir.path(),
            &["remote", "add", "upstream", "https://example.com/up/app"],
        );
        assert_eq!(remote(&repo.common_dir).await, None, "two, neither origin");
        run(
            dir.path(),
            &[
                "remote",
                "add",
                "origin",
                "https://example.com/team/app.git",
            ],
        );
        assert_eq!(
            remote(&repo.common_dir).await.as_deref(),
            Some("https://example.com/team/app.git")
        );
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

/// The registry (ADR-247): keys never move, aliases, forks, links.
#[cfg(test)]
mod registry_tests {
    use rein_protocol::{MemoryFilter, MemoryKind, MemoryOrigin};

    use super::*;
    use crate::store::NewMemory;
    use crate::{Access, ScopeSet};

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

    fn out(dir: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    fn commit_in(dir: &Path, file: &str) {
        std::fs::write(dir.join(file), file).unwrap();
        run(dir, &["add", file]);
        run(dir, &["commit", "-q", "-m", file]);
    }

    /// Resolves `path` through the registry, as the daemon does.
    async fn key(store: &MemoryStore, path: &Path, remote: Option<&str>) -> ProjectIdentity {
        let mut identity = resolve(Path::new("git"), path, "host")
            .await
            .expect("resolves");
        identity.remote = remote.map(str::to_owned);
        assign(store, &mut identity).await.expect("assigns");
        identity
    }

    fn note(key: &str, title: &str, body: &str) -> NewMemory {
        NewMemory {
            kind: Some(MemoryKind::Fact),
            scope_kind: MemoryScopeKind::Project,
            scope_id: key.to_owned(),
            title: title.to_owned(),
            body: body.to_owned(),
            details: None,
            tags: Vec::new(),
            origin: MemoryOrigin::UserAuthored,
            status: MemoryStatus::Active,
            pinned: false,
            accepted: true,
            local_only: false,
            external_ctx: false,
            origin_model: None,
            proposal: None,
            source_harness: None,
            source_thread_id: None,
            source_turn_id: None,
            expires_at: None,
        }
    }

    async fn scoped_titles(store: &MemoryStore, key: &str) -> Vec<String> {
        let (head, aliases) = store.project_alias_set(key).await.unwrap();
        let access = Access::Scoped(ScopeSet {
            global: false,
            project: Some(head),
            aliases,
            threads: Vec::new(),
        });
        let (memories, _) = store
            .list(&access, &MemoryFilter::default(), None, 50)
            .await
            .unwrap();
        let mut titles: Vec<String> = memories.into_iter().map(|memory| memory.title).collect();
        titles.sort();
        titles
    }

    fn record(id: &str, created_at: &str, roots: &[&str]) -> RegistryProject {
        RegistryProject {
            project_id: id.to_owned(),
            display_name: "app".into(),
            remotes: Vec::new(),
            merged_into: None,
            split_by_remote: false,
            created_at: created_at.to_owned(),
            updated_at: created_at.to_owned(),
            revision: 1,
            roots: roots.iter().map(|root| (*root).to_owned()).collect(),
        }
    }

    fn sha(fill: char) -> String {
        std::iter::repeat_n(fill, 40).collect()
    }

    /// An unrelated history in `dir` on branch `name` whose root sorts below
    /// `below`; tries fresh orphan commits until one does.
    fn lower_root(dir: &Path, name: &str, below: &str) -> String {
        // Commit ids are random: one below a very low `below` can take long.
        for attempt in 0..5_000 {
            let branch = format!("{name}{attempt}");
            run(dir, &["checkout", "-q", "--orphan", &branch]);
            run(dir, &["rm", "-q", "-r", "-f", "--cached", "."]);
            commit_in(dir, &format!("{branch}.txt"));
            let root = out(dir, &["rev-parse", "HEAD"]);
            if root.as_str() < below {
                return branch;
            }
        }
        panic!("no root below {below}");
    }

    /// F-ID1: a branch merges an unrelated history whose root sorts lower.
    /// A worktree on `main` and one on the branch agree before and after the
    /// merge, a fresh clone of the merged history agrees too, and the lower
    /// root is recorded as an alias of the project.
    #[tokio::test]
    async fn a_merged_unrelated_history_never_moves_the_key() {
        let store = MemoryStore::in_memory().await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("main");
        std::fs::create_dir(&main).unwrap();
        run(&main, &["init", "-q", "-b", "main"]);
        commit_in(&main, "a");
        let root_a = out(&main, &["rev-parse", "HEAD"]);
        // Make sure a lower root exists to merge, on a side branch.
        let other = lower_root(&main, "other", &root_a);
        let root_low = out(&main, &["rev-parse", &other]);
        run(&main, &["checkout", "-q", "-f", "main"]);
        let worktree = dir.path().join("feature");
        run(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature",
                worktree.to_str().unwrap(),
            ],
        );
        let before_main = key(&store, &main, None).await;
        let before_branch = key(&store, &worktree, None).await;
        assert_eq!(before_main.key, format!("git:{root_a}"));
        assert_eq!(before_branch.key, before_main.key);
        // The branch merges the unrelated history.
        run(
            &worktree,
            &[
                "merge",
                "-q",
                "--allow-unrelated-histories",
                "-m",
                "merge",
                &other,
            ],
        );
        let merged = key(&store, &worktree, None).await;
        assert_eq!(merged.roots.len(), 2);
        assert_eq!(merged.roots[0], root_low, "the merged root sorts lower");
        assert_eq!(
            identify("host", "x", merged.probe.clone(), Some(&merged.roots))
                .unwrap()
                .key,
            format!("git:{root_low}"),
            "the old lowest-root rule would have moved the key"
        );
        assert_eq!(merged.key, format!("git:{root_a}"), "the key never moves");
        assert_eq!(key(&store, &main, None).await.key, merged.key);
        // A fresh clone of the merged history, with no binding of its own.
        let clone = dir.path().join("clone");
        run(
            dir.path(),
            &[
                "clone",
                "-q",
                "-b",
                "feature",
                main.to_str().unwrap(),
                clone.to_str().unwrap(),
            ],
        );
        assert_eq!(key(&store, &clone, None).await.key, merged.key);
        let registry = store.registry_projects().await.unwrap();
        assert_eq!(registry.len(), 1, "{registry:?}");
        let mut roots = vec![root_a.clone(), root_low.clone()];
        roots.sort();
        assert_eq!(registry[0].roots, roots, "the lower root is an alias");
        assert_eq!(registry[0].project_id, format!("git:{root_a}"));
    }

    /// Two worktrees of one repository on unrelated branches: the branch's
    /// own history is another project, and switching back is the first
    /// again. The sticky binding never hands one the other's key.
    #[tokio::test]
    async fn two_worktrees_on_different_branches_resolve_by_their_own_roots() {
        let store = MemoryStore::in_memory().await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("main");
        std::fs::create_dir(&main).unwrap();
        run(&main, &["init", "-q", "-b", "main"]);
        commit_in(&main, "a");
        commit_in(&main, "b");
        let worktree = dir.path().join("side");
        run(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "side",
                worktree.to_str().unwrap(),
            ],
        );
        commit_in(&worktree, "c");
        let first = key(&store, &main, None).await;
        let side = key(&store, &worktree, None).await;
        assert_eq!(first.key, side.key, "shared history, one project");
        assert_eq!(
            first.anchor_key, side.anchor_key,
            "one repository, one anchor"
        );
        // The side worktree switches to an unrelated orphan branch.
        run(&worktree, &["checkout", "-q", "--orphan", "lonely"]);
        run(&worktree, &["rm", "-q", "-r", "-f", "--cached", "."]);
        commit_in(&worktree, "z");
        let lonely = key(&store, &worktree, None).await;
        assert_ne!(lonely.key, first.key);
        assert_eq!(key(&store, &main, None).await.key, first.key);
        run(&worktree, &["checkout", "-q", "-f", "side"]);
        assert_eq!(key(&store, &worktree, None).await.key, first.key);
    }

    /// P1-1: a checkout that reaches two projects (an older subtree's and
    /// its own) keeps its own key across a visit to an orphan branch, and two
    /// worktrees alternating between them settle without a write per turn.
    #[tokio::test]
    async fn an_orphan_branch_never_moves_a_checkout_that_reaches_two_projects() {
        let store = MemoryStore::in_memory().await.unwrap();
        let (a, c, z) = (sha('a'), sha('c'), sha('9'));
        let leak =
            |roots: Vec<String>| -> &'static [String] { Box::leak(roots.into_boxed_slice()) };
        let sight = |anchor: &'static str, roots: &'static [String]| Sighting {
            anchor,
            roots,
            remote: None,
            display_name: "app",
        };
        // The subtree's repository is registered first (older).
        let subtree = store
            .assign_project(&sight("path:subtree", leak(vec![c.clone()])))
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        let main = store
            .assign_project(&sight("path:main", leak(vec![a.clone()])))
            .await
            .unwrap();
        let merged = leak(vec![a.clone(), c.clone()]);
        let orphan = leak(vec![z.clone()]);
        assert_eq!(
            store
                .assign_project(&sight("path:main", merged))
                .await
                .unwrap(),
            main
        );
        let pages = store
            .assign_project(&sight("path:main", orphan))
            .await
            .unwrap();
        assert_ne!(pages, main);
        assert_eq!(
            store
                .assign_project(&sight("path:main", merged))
                .await
                .unwrap(),
            main,
            "back on main, the key has not moved to the older subtree"
        );
        // Two worktrees of one repository (one anchor), alternating.
        for _ in 0..3 {
            assert_eq!(
                store
                    .assign_project(&sight("path:main", orphan))
                    .await
                    .unwrap(),
                pages
            );
            assert_eq!(
                store
                    .assign_project(&sight("path:main", merged))
                    .await
                    .unwrap(),
                main
            );
        }
        let rows: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM memory_bindings WHERE anchor = 'path:main'")
                .fetch_one(store.pool())
                .await
                .unwrap();
        assert_eq!(
            rows, 2,
            "one binding per project, nothing rewritten per turn"
        );
        // A fresh clone (no binding) in the two-project case takes the winner.
        assert_eq!(
            store
                .assign_project(&sight("path:fresh", merged))
                .await
                .unwrap(),
            subtree
        );
    }

    #[tokio::test]
    async fn a_checkout_reaching_two_projects_keeps_the_older_and_suggests_a_merge() {
        let store = MemoryStore::in_memory().await.unwrap();
        let (a, b) = (sha('a'), sha('b'));
        let roots_a = [a.clone()];
        let roots_b = [b.clone()];
        let sight = |roots: &'static [String]| Sighting {
            anchor: "path:x",
            roots,
            remote: None,
            display_name: "app",
        };
        // Leak for the 'static the closure wants; test only.
        let roots_a: &'static [String] = Box::leak(Box::new(roots_a));
        let roots_b: &'static [String] = Box::leak(Box::new(roots_b));
        let first = store
            .assign_project(&Sighting {
                anchor: "path:one",
                ..sight(roots_a)
            })
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        let second = store
            .assign_project(&Sighting {
                anchor: "path:two",
                ..sight(roots_b)
            })
            .await
            .unwrap();
        let both: &'static [String] = Box::leak(Box::new([a.clone(), b.clone()]));
        let joined = store
            .assign_project(&Sighting {
                anchor: "path:three",
                ..sight(both)
            })
            .await
            .unwrap();
        assert_eq!(joined, first, "the older project");
        let hints = store.project_hints().await.unwrap();
        assert_eq!(
            hints,
            vec![MemoryProjectHint {
                kind: MemoryProjectHintKind::Merge,
                subject: second.clone(),
                target: first.clone(),
            }]
        );
        // No roots were added to either.
        let registry = store.registry_projects().await.unwrap();
        assert!(registry.iter().all(|project| project.roots.len() == 1));
        // Merging settles the hint and joins the notes.
        store
            .insert(note(&first, "One", "first body"), &Actor::User, "t")
            .await
            .unwrap();
        store
            .insert(note(&second, "Two", "second body"), &Actor::User, "t")
            .await
            .unwrap();
        assert_eq!(store.merge_projects(&second, &first).await.unwrap(), first);
        assert!(store.project_hints().await.unwrap().is_empty());
        assert_eq!(scoped_titles(&store, &second).await, ["One", "Two"]);
        assert!(
            store.merge_projects(&first, &second).await.is_err(),
            "no cycle"
        );
    }

    /// Two registry projects that share a root: every computer picks the
    /// same winner, whichever record it sees first. The winner's notes view
    /// includes the loser's, equal text shown once, and no note row moves.
    #[tokio::test]
    async fn two_projects_sharing_a_root_converge_on_one_winner_everywhere() {
        let (x, y, z) = (sha('1'), sha('2'), sha('3'));
        let older = record(
            &format!("git:{x}"),
            "2026-01-01T00:00:00.000000Z",
            &[&x, &z],
        );
        let newer = record(
            &format!("git:{y}"),
            "2026-02-01T00:00:00.000000Z",
            &[&y, &z],
        );
        let mut heads = Vec::new();
        for order in [[&older, &newer], [&newer, &older]] {
            let store = MemoryStore::in_memory().await.unwrap();
            assert!(
                store
                    .apply_project_record(order[0])
                    .await
                    .unwrap()
                    .is_empty()
            );
            let changed = store.apply_project_record(order[1]).await.unwrap();
            assert_eq!(changed, vec![newer.project_id.clone()]);
            let (head, aliases) = store.project_alias_set(&newer.project_id).await.unwrap();
            heads.push((head, aliases));
            // Notes: equal text in both collapses to the winner's copy.
            let kept = store
                .insert(
                    note(&older.project_id, "Build", "run make"),
                    &Actor::User,
                    "t",
                )
                .await
                .unwrap();
            let twin = store
                .insert(
                    note(&newer.project_id, "Build", "run make"),
                    &Actor::User,
                    "t",
                )
                .await
                .unwrap();
            store
                .insert(
                    note(&newer.project_id, "Only here", "loser note"),
                    &Actor::User,
                    "t",
                )
                .await
                .unwrap();
            assert_eq!(
                scoped_titles(&store, &older.project_id).await,
                ["Build", "Only here"]
            );
            let (head, aliases) = store.project_alias_set(&older.project_id).await.unwrap();
            let access = Access::Scoped(ScopeSet {
                global: false,
                project: Some(head),
                aliases,
                threads: Vec::new(),
            });
            let (memories, _) = store
                .list(&access, &MemoryFilter::default(), None, 50)
                .await
                .unwrap();
            assert!(memories.iter().any(|memory| memory.id == kept.id));
            assert!(
                !memories.iter().any(|memory| memory.id == twin.id),
                "collapsed"
            );
            let stored = store
                .get(&twin.id, &Access::Everything)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(stored.scope.id, newer.project_id, "no note is rewritten");
            assert_eq!(stored.revision, 1);
        }
        assert_eq!(heads[0], heads[1]);
        assert_eq!(
            heads[0],
            (older.project_id.clone(), vec![newer.project_id.clone()])
        );
    }

    /// A fork kept apart resolves to `git:<root>#<remote>`; the upstream
    /// checkout stays on `git:<root>`; and a second computer that has the
    /// record answers the same.
    #[tokio::test]
    async fn a_split_fork_has_its_own_key_on_every_computer() {
        let (root, extra) = (sha('a'), sha('e'));
        let roots = vec![root.clone()];
        let upstream_remote = "github.com/team/app";
        let fork_remote = "github.com/me/app";
        let machine_a = MemoryStore::in_memory().await.unwrap();
        let sight =
            |anchor: &'static str, remote: &'static str, roots: &'static [String]| Sighting {
                anchor,
                roots,
                remote: Some(remote),
                display_name: "app",
            };
        let roots: &'static [String] = Box::leak(Box::new(roots));
        let upstream = machine_a
            .assign_project(&sight("path:up", upstream_remote, roots))
            .await
            .unwrap();
        assert_eq!(upstream, format!("git:{root}"));
        // The fork's checkout shares the roots, so it shares the project,
        // and rein suggests keeping it apart.
        let fork_first = machine_a
            .assign_project(&sight("path:fork", fork_remote, roots))
            .await
            .unwrap();
        assert_eq!(fork_first, upstream);
        let hints = machine_a.project_hints().await.unwrap();
        assert!(hints.contains(&MemoryProjectHint {
            kind: MemoryProjectHintKind::Split,
            subject: upstream.clone(),
            target: fork_remote.into(),
        }));
        let fork = machine_a.split_fork(&upstream, fork_remote).await.unwrap();
        assert_eq!(fork, format!("git:{root}#{fork_remote}"));
        assert!(machine_a.project_hints().await.unwrap().is_empty());
        // The binding made before the split does not hold the fork back.
        assert_eq!(
            machine_a
                .assign_project(&sight("path:fork", fork_remote, roots))
                .await
                .unwrap(),
            fork
        );
        assert_eq!(
            machine_a
                .assign_project(&sight("path:up", upstream_remote, roots))
                .await
                .unwrap(),
            upstream
        );
        // A fork checkout that merged another history still is the fork.
        let more: &'static [String] = Box::leak(Box::new(vec![root.clone(), extra.clone()]));
        assert_eq!(
            machine_a
                .assign_project(&sight("path:fork2", fork_remote, more))
                .await
                .unwrap(),
            fork
        );
        // Machine B gets both records and agrees.
        let machine_b = MemoryStore::in_memory().await.unwrap();
        for project in machine_a.registry_projects().await.unwrap() {
            machine_b.apply_project_record(&project).await.unwrap();
        }
        assert_eq!(
            machine_b
                .assign_project(&sight("path:b-fork", fork_remote, roots))
                .await
                .unwrap(),
            fork
        );
        assert_eq!(
            machine_b
                .assign_project(&sight("path:b-up", upstream_remote, roots))
                .await
                .unwrap(),
            upstream
        );
    }

    /// A shallow clone has a machine-local key; a manual link makes it use
    /// the chosen project, and "Link to <name>" is suggested first when its
    /// remote matches.
    #[tokio::test]
    async fn a_shallow_clone_is_local_until_linked() {
        let store = MemoryStore::in_memory().await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        std::fs::create_dir(&source).unwrap();
        run(&source, &["init", "-q"]);
        commit_in(&source, "a");
        commit_in(&source, "b");
        let full = key(&store, &source, Some("example.com/team/app")).await;
        assert!(full.is_git());
        let shallow = dir.path().join("shallow");
        run(
            dir.path(),
            &[
                "clone",
                "-q",
                "--depth",
                "1",
                &format!("file://{}", source.display()),
                shallow.to_str().unwrap(),
            ],
        );
        let local = key(&store, &shallow, None).await;
        assert!(local.key.starts_with("path:"), "{local:?}");
        assert_eq!(local.key, local.anchor_key);
        store
            .suggest_local_link(&local.anchor_key, "example.com/team/app")
            .await
            .unwrap();
        assert_eq!(
            store.project_hints().await.unwrap(),
            vec![MemoryProjectHint {
                kind: MemoryProjectHintKind::Link,
                subject: local.anchor_key.clone(),
                target: full.key.clone(),
            }]
        );
        store
            .link_project(&local.anchor_key, &full.key)
            .await
            .unwrap();
        let linked = key(&store, &shallow, None).await;
        assert_eq!(linked.key, full.key);
        assert!(store.project_hints().await.unwrap().is_empty());
        assert!(
            store.link_project(&full.key, &full.key).await.is_err(),
            "a repository project is merged, not linked"
        );
    }

    /// A rewritten history (a new root set) is a new project; a matching
    /// remote suggests "Link to <name>".
    #[tokio::test]
    async fn a_rewritten_history_with_a_known_remote_suggests_a_link() {
        let store = MemoryStore::in_memory().await.unwrap();
        let old: &'static [String] = Box::leak(Box::new(vec![sha('a')]));
        let new: &'static [String] = Box::leak(Box::new(vec![sha('b')]));
        let first = store
            .assign_project(&Sighting {
                anchor: "path:a",
                roots: old,
                remote: Some("h/o/r"),
                display_name: "r",
            })
            .await
            .unwrap();
        let rewritten = store
            .assign_project(&Sighting {
                anchor: "path:b",
                roots: new,
                remote: Some("h/o/r"),
                display_name: "r",
            })
            .await
            .unwrap();
        assert_ne!(first, rewritten);
        let hint = MemoryProjectHint {
            kind: MemoryProjectHintKind::Link,
            subject: rewritten.clone(),
            target: first.clone(),
        };
        assert_eq!(store.project_hints().await.unwrap(), vec![hint.clone()]);
        store.dismiss_project_hint(&hint).await.unwrap();
        assert!(store.project_hints().await.unwrap().is_empty());
        // Dismissed stays dismissed when the checkout is seen again.
        store
            .assign_project(&Sighting {
                anchor: "path:b",
                roots: new,
                remote: Some("h/o/r"),
                display_name: "r",
            })
            .await
            .unwrap();
        assert!(store.project_hints().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn moving_notes_goes_through_the_write_path() {
        let store = MemoryStore::in_memory().await.unwrap();
        let (from, to) = ("path:local".to_owned(), format!("git:{}", sha('c')));
        let moved = store
            .insert(note(&from, "Moved", "unique"), &Actor::User, "t")
            .await
            .unwrap();
        let twin = store
            .insert(note(&from, "Twin", "same text"), &Actor::User, "t")
            .await
            .unwrap();
        let held = store
            .insert(note(&to, "Twin", "same text"), &Actor::User, "t")
            .await
            .unwrap();
        let gone = store
            .insert(note(&to, "Gone", "deleted there"), &Actor::User, "t")
            .await
            .unwrap();
        store.delete(&gone.id, &Actor::User).await.unwrap();
        let again = store
            .insert(note(&from, "Gone", "deleted there"), &Actor::User, "t")
            .await
            .unwrap();
        let stay = store
            .insert(note(&from, "Stays", "not chosen"), &Actor::User, "t")
            .await
            .unwrap();
        let ids = [moved.id.clone(), twin.id.clone(), again.id.clone()];
        let outcome = store
            .move_notes(&from, &to, Some(&ids), &Actor::User)
            .await
            .unwrap();
        assert_eq!(
            outcome,
            MoveOutcome {
                moved: 1,
                merged: 1,
                skipped: 1
            }
        );
        let get = |id: MemoryId| {
            let store = store.clone();
            async move { store.get(&id, &Access::Everything).await.unwrap().unwrap() }
        };
        let moved = get(moved.id).await;
        assert_eq!(moved.scope.id, to);
        assert_eq!(moved.revision, 2, "a revision like any edit");
        let twin = get(twin.id).await;
        assert_eq!(twin.status, MemoryStatus::Superseded);
        assert_eq!(twin.superseded_by.as_ref(), Some(&held.id));
        assert_eq!(
            get(again.id).await.scope.id,
            from,
            "deleted there, so not moved"
        );
        assert_eq!(get(stay.id).await.scope.id, from);
        assert!(
            store
                .move_notes(&to, &to, None, &Actor::User)
                .await
                .is_err()
        );
    }

    /// After a merge both keys stay selectable, but a move between them is
    /// refused: the only copy is never superseded by itself (B4).
    #[tokio::test]
    async fn a_move_inside_one_alias_set_is_refused() {
        let store = MemoryStore::in_memory().await.unwrap();
        let p_roots: &'static [String] = Box::leak(Box::new(vec![sha('d')]));
        let q_roots: &'static [String] = Box::leak(Box::new(vec![sha('e')]));
        let p = store
            .assign_project(&Sighting {
                anchor: "path:p",
                roots: p_roots,
                remote: None,
                display_name: "p",
            })
            .await
            .unwrap();
        let q = store
            .assign_project(&Sighting {
                anchor: "path:q",
                roots: q_roots,
                remote: None,
                display_name: "q",
            })
            .await
            .unwrap();
        store.merge_projects(&q, &p).await.unwrap();
        let only = store
            .insert(note(&q, "Only copy", "lives in q"), &Actor::User, "t")
            .await
            .unwrap();
        for (from, to) in [(&q, &p), (&p, &q)] {
            assert!(
                store
                    .move_notes(from, to, Some(std::slice::from_ref(&only.id)), &Actor::User)
                    .await
                    .is_err(),
                "{from} -> {to}"
            );
        }
        let after = store
            .get(&only.id, &Access::Everything)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.status, MemoryStatus::Active);
        assert_eq!(after.superseded_by, None);
    }

    /// Moving one side of an open pair unlinks both sides in the same
    /// transaction: no pair spans two projects (B5).
    #[tokio::test]
    async fn moving_one_side_of_a_pair_unlinks_both() {
        let store = MemoryStore::in_memory().await.unwrap();
        let (from, to) = ("path:pair".to_owned(), format!("git:{}", sha('f')));
        let older = store
            .insert(note(&from, "Deploy on Friday", "older"), &Actor::User, "t")
            .await
            .unwrap();
        let newer = store
            .insert(note(&from, "Deploy on Monday", "newer"), &Actor::User, "t")
            .await
            .unwrap();
        for (a, b) in [(&older, &newer), (&newer, &older)] {
            sqlx::query("UPDATE memories SET conflicts_with = ? WHERE id = ?")
                .bind(b.id.as_str())
                .bind(a.id.as_str())
                .execute(store.pool())
                .await
                .unwrap();
        }
        let outcome = store
            .move_notes(
                &from,
                &to,
                Some(std::slice::from_ref(&newer.id)),
                &Actor::User,
            )
            .await
            .unwrap();
        assert_eq!(outcome.moved, 1);
        for id in [&older.id, &newer.id] {
            let memory = store.get(id, &Access::Everything).await.unwrap().unwrap();
            assert_eq!(memory.conflicts_with, None, "{}", memory.title);
            assert_eq!(memory.status, MemoryStatus::Active);
        }
        // Keeping one side is refused: there is no pair any more.
        assert!(
            store
                .resolve_conflict(&older.id, &Actor::User)
                .await
                .is_err()
        );
    }

    /// P1 keys survive the migration: every `git:` key P1 knew becomes a
    /// registry project with that root, no key is rewritten, and resolving
    /// the same repository answers the same key.
    #[tokio::test]
    async fn phase_one_keys_are_unchanged_by_the_migration() {
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
        let early = tempfile::tempdir().unwrap();
        for entry in std::fs::read_dir(&source).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.as_str() < "0006" {
                std::fs::copy(entry.path(), early.path().join(&name)).unwrap();
            }
        }
        let db = tempfile::tempdir().unwrap();
        let path = db.path().join("memory.db");
        let url = format!("sqlite://{}?mode=rwc", path.display());
        let pool = sqlx::SqlitePool::connect(&url).await.unwrap();
        sqlx::migrate::Migrator::new(early.path())
            .await
            .unwrap()
            .run(&pool)
            .await
            .unwrap();
        let root = sha('d');
        let p1 = format!("git:{root}");
        let now = ts(Utc::now());
        sqlx::query(
            "INSERT INTO memory_projects (project_key, display_name, last_path, root_commit, host, \
             updated_at) VALUES (?, 'app', '/w/app', ?, 'host', ?)",
        )
        .bind(&p1)
        .bind(&root)
        .bind(&now)
        .execute(&pool)
        .await
        .unwrap();
        let layer_only = format!("git:{}", sha('f'));
        sqlx::query(
            "INSERT INTO prompt_layers (layer_id, scope, project_id, body, content_hash, \
             updated_at, updated_by) VALUES (?, 'project', ?, 'be terse', 'h', ?, 'you')",
        )
        .bind(format!("project:{layer_only}"))
        .bind(&layer_only)
        .bind(&now)
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;
        let store = MemoryStore::open(&path).await.unwrap();
        let registry = store.registry_projects().await.unwrap();
        let ids: Vec<&str> = registry.iter().map(|p| p.project_id.as_str()).collect();
        assert_eq!(ids, [p1.as_str(), layer_only.as_str()]);
        assert_eq!(registry[0].roots, std::slice::from_ref(&root));
        assert_eq!(registry[0].display_name, "app");
        let roots: &'static [String] = Box::leak(Box::new(vec![root.clone()]));
        assert_eq!(
            store
                .assign_project(&Sighting {
                    anchor: "path:w",
                    roots,
                    remote: None,
                    display_name: "app"
                })
                .await
                .unwrap(),
            p1
        );
        let (_, key): (String, String) =
            sqlx::query_as("SELECT layer_id, project_id FROM prompt_layers")
                .fetch_one(store.pool())
                .await
                .unwrap();
        assert_eq!(key, layer_only, "layer keys are not rewritten");
        store.close().await;
    }

    #[test]
    fn the_duplicate_winner_is_the_lower_created_at_then_id() {
        assert_eq!(
            duplicate_winner(("2026-01", "git:b"), ("2026-02", "git:a")),
            "git:b"
        );
        assert_eq!(
            duplicate_winner(("2026-01", "git:b"), ("2026-01", "git:a")),
            "git:a"
        );
        assert_eq!(
            key_root(&format!("git:{}#h/o/r", sha('a'))),
            Some(sha('a').as_str())
        );
        assert_eq!(key_root("path:abc"), None);
    }

    #[tokio::test]
    async fn an_alias_cycle_from_two_computers_ends_at_one_head() {
        let store = MemoryStore::in_memory().await.unwrap();
        let (a, b) = (format!("git:{}", sha('a')), format!("git:{}", sha('b')));
        let mut one = record(&a, "2026-01-01T00:00:00.000000Z", &[]);
        one.merged_into = Some(b.clone());
        let mut two = record(&b, "2026-01-01T00:00:00.000000Z", &[]);
        two.merged_into = Some(a.clone());
        one.roots = vec![sha('a')];
        two.roots = vec![sha('b')];
        store.apply_project_record(&one).await.unwrap();
        store.apply_project_record(&two).await.unwrap();
        assert_eq!(store.project_alias_set(&a).await.unwrap().0, a);
        assert_eq!(store.project_alias_set(&b).await.unwrap().0, a);
    }
}
