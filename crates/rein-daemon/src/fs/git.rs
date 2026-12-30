//! Git status via the `git` executable.
//!
//! Why shell out to `git` rather than link `git2`:
//!
//! - the user's repository is the source of truth, including its index,
//!   worktrees, sparse checkouts, `.gitignore` layering and hooks; the CLI and
//!   libgit2 differ on edge cases, and IDE mode should agree with what the
//!   user's terminal shows;
//! - rein already requires git for checkpoints and worktrees (ADR-022), so the
//!   binary is present wherever this feature is useful;
//! - it keeps the daemon binary small and avoids a second TLS/SSH stack.
//!
//! Failure is always soft: a missing repository, a detached `HEAD` or a bare
//! checkout yields no git status rather than breaking the editor.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rein_protocol::GitFileStatus;

/// Git statuses keyed by workspace-relative path.
#[derive(Clone, Debug, Default)]
pub struct StatusMap {
    statuses: BTreeMap<String, GitFileStatus>,
    repo_root: Option<PathBuf>,
}

impl StatusMap {
    /// Status of one file, if git calls it dirty.
    pub fn for_path(&self, rel: &str) -> Option<GitFileStatus> {
        self.statuses.get(rel).copied()
    }

    /// Aggregate status for a directory: the most significant child state.
    ///
    /// A collapsed folder must still show that something under it changed, so
    /// the badge is the loudest status in the subtree, not a synthetic "dirty".
    pub fn for_directory(&self, rel: &str) -> Option<GitFileStatus> {
        self.aggregate_directory(rel, || {})
    }

    fn aggregate_directory(&self, rel: &str, mut visited: impl FnMut()) -> Option<GitFileStatus> {
        let prefix = format!("{}/", rel.trim_end_matches('/'));
        let mut best: Option<GitFileStatus> = None;
        for (path, status) in self.statuses.range(prefix.clone()..) {
            visited();
            if !path.starts_with(&prefix) {
                break;
            }
            if *status == GitFileStatus::Conflicted {
                return Some(*status);
            }
            if best.map(|current| priority(*status) > priority(current)) != Some(false) {
                best = Some(*status);
            }
        }
        best
    }

    /// Repository root git reported, when the workspace is a repository.
    pub fn repo_root(&self) -> Option<&Path> {
        self.repo_root.as_deref()
    }

    /// Whether any dirty path was found.
    pub fn is_dirty(&self) -> bool {
        !self.statuses.is_empty()
    }

    /// Number of dirty paths.
    pub fn len(&self) -> usize {
        self.statuses.len()
    }

    /// Whether git reported nothing.
    pub fn is_empty(&self) -> bool {
        self.statuses.is_empty()
    }
}

fn priority(status: GitFileStatus) -> u8 {
    match status {
        GitFileStatus::Untracked => 0,
        GitFileStatus::TypeChanged => 1,
        GitFileStatus::Renamed => 2,
        GitFileStatus::Added => 3,
        GitFileStatus::Deleted => 4,
        GitFileStatus::Modified => 5,
        GitFileStatus::Conflicted => 6,
    }
}

// Only skip discovery on a definite miss. Check again on every listing so
// git init, nested checkouts and .git files take effect immediately.
pub(super) fn may_have_repo(workspace: &Path) -> bool {
    if !workspace.is_absolute()
        || ["GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR"]
            .iter()
            .any(|key| std::env::var_os(key).is_some())
    {
        return true;
    }
    workspace.ancestors().any(|dir| {
        if dir
            .symlink_metadata()
            .map_or(true, |meta| meta.is_symlink())
        {
            return true;
        }
        [".git", "HEAD"].iter().any(|name| {
            !matches!(dir.join(name).symlink_metadata(),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound)
        })
    })
}

/// Reads `git status --porcelain=v1 -z` for a workspace.
///
/// Outside a repository (or with git missing) this returns an empty map; the
/// editor still works, it just shows no badges.
pub fn status_map(workspace: &Path) -> StatusMap {
    if !may_have_repo(workspace) {
        return StatusMap::default();
    }
    let repo_root = match repository_root(workspace) {
        Some(root) => root,
        None => return StatusMap::default(),
    };
    let Some(stdout) = run_git_within(
        workspace,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
        status_timeout(),
    ) else {
        return StatusMap::default();
    };
    let prefix = workspace
        .strip_prefix(&repo_root)
        .ok()
        .map(|path| {
            path.components()
                .map(|component| component.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/")
        })
        .unwrap_or_default();

    let mut statuses = BTreeMap::new();
    let mut parts = stdout
        .split(|byte| *byte == 0)
        .filter(|part| !part.is_empty())
        .peekable();
    while let Some(part) = parts.next() {
        if part.len() < 4 {
            continue;
        }
        let x = part[0] as char;
        let y = part[1] as char;
        let rel = String::from_utf8_lossy(&part[3..]).into_owned();
        let rel = strip_prefix(&rel, &prefix);
        if (x == 'R' || x == 'C') && parts.peek().is_some() {
            // `-z` puts the original path next; the current path is the one we
            // key the badge on.
            let _original = parts.next();
        }
        if rel.is_empty() {
            continue;
        }
        if let Some(status) = parse_xy(x, y) {
            statuses.insert(rel, status);
        }
    }
    StatusMap {
        statuses,
        repo_root: Some(repo_root),
    }
}

/// The repository root that contains `workspace`, if any.
pub fn repository_root(workspace: &Path) -> Option<PathBuf> {
    let stdout = run_git(workspace, &["rev-parse", "--show-toplevel"])?;
    let stdout = stdout.strip_suffix(b"\n").unwrap_or(&stdout);
    let root = std::str::from_utf8(stdout).ok()?;
    if root.is_empty() {
        None
    } else {
        Some(PathBuf::from(root))
    }
}

/// The current branch, or `None` for a detached `HEAD`.
///
/// `symbolic-ref`, so an unborn branch (a fresh `git init` with no commits
/// yet, which is what a new worktree looks like) still reports its name. The
/// full ref is read: git's short form is not the branch's name while a tag
/// shares it (see [`crate::worktrees::git::current_branch`]).
pub fn branch(workspace: &Path) -> Option<String> {
    let head = run_git(workspace, &["symbolic-ref", "--quiet", "HEAD"])?;
    crate::worktrees::git::branch_of_ref(&String::from_utf8_lossy(&head))
}

/// What a workspace's git files say without running git: the current branch
/// (`None` when detached) and whether the checkout is a linked worktree.
///
/// Reads `.git` (a folder, or a file naming the git dir) in the workspace or
/// the nearest folder above it, then that git dir's `HEAD`, the way git finds
/// them; a git dir holding a `commondir` file is a linked worktree's. Reads
/// are bounded and never block on a FIFO. `None` when the files do not
/// settle it (no `HEAD` to read, a reftable repository whose `HEAD` is a
/// placeholder, an unreadable `.git` file): the caller asks git then.
/// Outside any repository, or for a workspace that no longer exists: no
/// branch, not linked.
pub fn head_facts(workspace: &Path) -> Option<(Option<String>, bool)> {
    use crate::worktrees::git::{Head, read_bounded, read_head};
    // A workspace that is gone has no branch, as `git -C` would say; walking
    // up from it would report whatever repository holds its old parent
    // (`~/.git`, say).
    if !workspace.is_dir() {
        return Some((None, false));
    }
    for dir in workspace.ancestors() {
        let dot_git = dir.join(".git");
        let Ok(meta) = dot_git.symlink_metadata() else {
            continue;
        };
        let git_dir = if meta.is_dir() {
            dot_git
        } else if meta.is_file() {
            let text = String::from_utf8(read_bounded(&dot_git)?).ok()?;
            let target = text
                .trim_end_matches(['\n', '\r'])
                .strip_prefix("gitdir: ")?;
            dir.join(target)
        } else {
            return None;
        };
        let linked = git_dir.join("commondir").is_file();
        return match read_head(&git_dir.join("HEAD")) {
            // Reftable keeps the real `HEAD` elsewhere; this is a placeholder.
            Head::Branch(name) if name == ".invalid" => None,
            Head::Branch(name) => Some((Some(name), linked)),
            Head::Detached(_) => Some((None, linked)),
            Head::Unknown => None,
        };
    }
    Some((None, false))
}

/// [`head_facts`], asking git (bounded) when the files do not settle it.
pub fn branch_and_linked(workspace: &Path) -> (Option<String>, bool) {
    head_facts(workspace).unwrap_or_else(|| {
        (
            branch(workspace),
            crate::worktrees::git::is_linked_worktree(workspace),
        )
    })
}

/// Runs `git` in `workspace` and returns its stdout when it succeeds.
///
/// Bounded (ADR-125): git runs as its own process tree with an empty stdin
/// and no optional locks, and a call that outlives the observation deadline
/// is ended with everything it started and reads as no answer.
fn run_git(workspace: &Path, args: &[&str]) -> Option<Vec<u8>> {
    run_git_within(
        workspace,
        args,
        crate::worktrees::git::observation_timeout(),
    )
}

fn run_git_within(workspace: &Path, args: &[&str], limit: Duration) -> Option<Vec<u8>> {
    let mut command = crate::worktrees::git::read_command(workspace);
    command.args(args);
    crate::worktrees::git::run_command(&mut command, limit).ok()
}

/// How long the status behind a folder listing's badges may take. A large
/// repository can need a while to list every untracked file; past this the
/// listing has no badges.
pub const STATUS_TIMEOUT: Duration = Duration::from_secs(30);

fn status_timeout() -> Duration {
    #[cfg(test)]
    if let Some(limit) = crate::worktrees::git::OBSERVATION_LIMIT.with(std::cell::Cell::get) {
        return limit;
    }
    STATUS_TIMEOUT
}

fn strip_prefix(path: &str, prefix: &str) -> String {
    if prefix.is_empty() {
        return path.to_owned();
    }
    path.strip_prefix(prefix)
        .and_then(|rest| rest.strip_prefix('/'))
        .map(str::to_owned)
        .unwrap_or_default()
}

fn parse_xy(x: char, y: char) -> Option<GitFileStatus> {
    if x == '?' && y == '?' {
        return Some(GitFileStatus::Untracked);
    }
    if x == 'U' || y == 'U' || (x == 'A' && y == 'A') || (x == 'D' && y == 'D') {
        return Some(GitFileStatus::Conflicted);
    }
    let from_worktree = match y {
        'M' => Some(GitFileStatus::Modified),
        'D' => Some(GitFileStatus::Deleted),
        'A' => Some(GitFileStatus::Added),
        'R' => Some(GitFileStatus::Renamed),
        'T' => Some(GitFileStatus::TypeChanged),
        _ => None,
    };
    if from_worktree.is_some() {
        return from_worktree;
    }
    match x {
        'M' => Some(GitFileStatus::Modified),
        'D' => Some(GitFileStatus::Deleted),
        'A' => Some(GitFileStatus::Added),
        'R' => Some(GitFileStatus::Renamed),
        'C' => Some(GitFileStatus::Added),
        'T' => Some(GitFileStatus::TypeChanged),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .expect("git");
        assert!(status.success(), "git {args:?}");
    }

    #[test]
    fn listing_discovers_a_new_repo_in_an_ancestor() {
        let dir = tempfile::tempdir().unwrap();
        let child = dir.path().join("child");
        std::fs::create_dir(&child).unwrap();
        let child = child.canonicalize().unwrap();
        let before = crate::worktrees::git::spawns_under(&child);
        for _ in 0..2 {
            assert!(status_map(&child).is_empty());
        }
        assert_eq!(before, crate::worktrees::git::spawns_under(&child));
        git(dir.path(), &["init", "-q"]);
        std::fs::write(child.join("new"), "").unwrap();
        assert_eq!(
            status_map(&child).for_path("new"),
            Some(GitFileStatus::Untracked)
        );
    }

    #[test]
    #[cfg(unix)]
    fn checkout_names_keep_trailing_spaces() {
        let parent = tempfile::tempdir().unwrap();
        let repo = parent.path().join("project ");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        assert_eq!(repository_root(&repo), Some(repo.canonicalize().unwrap()));
    }

    /// The files answer what `git` answers, with no git run.
    #[test]
    fn head_files_answer_branch_and_linked_without_git() {
        let root = tempfile::tempdir().expect("dir");
        let repo = root.path().join("repo");
        std::fs::create_dir_all(repo.join("src")).expect("mkdir");
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.email", "t@rein.invalid"]);
        git(&repo, &["config", "user.name", "t"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "init"]);
        let linked = root.path().join("wt");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "other",
                linked.to_str().unwrap(),
            ],
        );

        let before = crate::worktrees::git::spawns_under(root.path());
        assert_eq!(head_facts(&repo), Some((Some("main".into()), false)));
        assert_eq!(
            head_facts(&repo.join("src")),
            Some((Some("main".into()), false))
        );
        assert_eq!(head_facts(&linked), Some((Some("other".into()), true)));
        let elsewhere = tempfile::tempdir().expect("dir");
        assert_eq!(head_facts(elsewhere.path()), Some((None, false)));
        assert_eq!(
            crate::worktrees::git::spawns_under(root.path()),
            before,
            "no git ran"
        );

        // They agree with git.
        assert_eq!(branch(&repo).as_deref(), Some("main"));
        assert_eq!(branch(&linked).as_deref(), Some("other"));
        assert!(crate::worktrees::git::is_linked_worktree(&linked));
        assert!(!crate::worktrees::git::is_linked_worktree(&repo));

        git(&linked, &["checkout", "-q", "--detach"]);
        assert_eq!(head_facts(&linked), Some((None, true)));

        // A workspace that was deleted is not its parent's repository.
        let gone = repo.join("removed-folder");
        assert_eq!(head_facts(&gone), Some((None, false)));
        assert_eq!(branch_and_linked(&gone), (None, false));
    }

    /// A `HEAD` that is a FIFO answers at once instead of blocking.
    #[cfg(unix)]
    #[test]
    fn a_fifo_head_is_unknown_at_once() {
        let root = tempfile::tempdir().expect("dir");
        std::fs::create_dir_all(root.path().join(".git")).expect("mkdir");
        let head = root.path().join(".git/HEAD");
        let made = std::process::Command::new("mkfifo")
            .arg(&head)
            .status()
            .expect("mkfifo");
        assert!(made.success());
        let started = std::time::Instant::now();
        assert_eq!(head_facts(root.path()), None);
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn badges_belong_only_to_the_exact_workspace_subdirectory() {
        assert_eq!(strip_prefix("appfoo", "app"), "");
        assert_eq!(strip_prefix("app2/foo", "app"), "");
        assert_eq!(strip_prefix("app/foo", "app"), "foo");
        assert_eq!(strip_prefix("app/foo", ""), "app/foo");
    }

    #[test]
    fn porcelain_letters_map_to_badges() {
        assert_eq!(parse_xy(' ', 'M'), Some(GitFileStatus::Modified));
        assert_eq!(parse_xy('A', ' '), Some(GitFileStatus::Added));
        assert_eq!(parse_xy('?', '?'), Some(GitFileStatus::Untracked));
        assert_eq!(parse_xy('U', 'U'), Some(GitFileStatus::Conflicted));
        assert_eq!(parse_xy(' ', ' '), None);
    }

    #[test]
    fn a_sibling_costs_at_most_one_nonmatching_entry() {
        let statuses = (0..1000)
            .map(|index| (format!("folder-{index}/one"), GitFileStatus::Added))
            .collect();
        let map = StatusMap {
            statuses,
            repo_root: None,
        };
        let mut count = 0;
        for index in 0..1000 {
            assert_eq!(
                map.aggregate_directory(&format!("folder-{index}"), || count += 1),
                Some(GitFileStatus::Added)
            );
        }
        assert!(count <= 2000);
    }

    #[test]
    fn directory_badges_use_the_loudest_child() {
        let mut statuses = BTreeMap::new();
        statuses.insert("src/a.ts".to_owned(), GitFileStatus::Untracked);
        statuses.insert("src/b.ts".to_owned(), GitFileStatus::Modified);
        statuses.insert("docs/readme.md".to_owned(), GitFileStatus::Added);
        statuses.insert("apple/x".to_owned(), GitFileStatus::Conflicted);
        statuses.insert("app/sub/x".to_owned(), GitFileStatus::Deleted);
        statuses.insert("apple/a".to_owned(), GitFileStatus::Untracked);
        let map = StatusMap {
            statuses,
            repo_root: None,
        };
        assert_eq!(map.for_directory("src"), Some(GitFileStatus::Modified));
        assert_eq!(map.for_directory("docs"), Some(GitFileStatus::Added));
        assert_eq!(map.for_directory("other"), None);
        assert_eq!(map.for_directory("app"), Some(GitFileStatus::Deleted));
        assert_eq!(map.for_directory("app/sub/"), Some(GitFileStatus::Deleted));
        assert_eq!(map.for_directory("apple"), Some(GitFileStatus::Conflicted));
    }
}
