//! Branch and commit review on top of the `git` executable.
//!
//! `git diff` answers what changed since `HEAD`; this module answers the two
//! wider questions a review asks:
//!
//! - **What changed on this branch?** Work (commits and the working tree)
//!   against the merge base with a base branch, so commits made on the base
//!   after the fork stay out of the review.
//! - **What did this commit change?** One commit against its first parent, a
//!   root commit against the empty tree. A merge commit is never compared with
//!   both parents, because that would show work the merge did not author.
//!
//! Every list is built from real git output. Requests that name a ref or a
//! commit are validated here and passed after `--end-of-options`, so user text
//! can never become a git option. Both sides of a file diff are read with a
//! size cap; an oversized side is reported as such instead of being loaded.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::time::Duration;

use chrono::{DateTime, Utc};
use rein_protocol::{FsDiffCommit, FsDiffCommitList, FsDiffFile, GitFileStatus};

use super::git::repository_root;
use super::line_count::{self, count_lines};
use super::paths::{FsError, MAX_READ_BYTES, TreeEntry, tree_entry};
use super::text;
use crate::process_tree::{ChildTree, Watchdog};
use crate::worktrees::git;

/// The most files one range list returns.
pub const MAX_DIFF_FILES: usize = 2_000;
/// The most commits the commit list returns.
pub const MAX_DIFF_COMMITS: usize = 100;
/// The most bytes the untracked-file pass reads to count lines.
///
/// Untracked files have no `git diff` numstat to ask, so the daemon reads them.
/// One person's build output can be many gigabytes; past this budget files are
/// still listed, just without line counts.
pub const MAX_UNTRACKED_BYTES: u64 = 2 * 1024 * 1024;
/// Git's well-known empty tree, used as the base of a root commit.
pub const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// A resolved base ref and the commit the working tree is compared with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BaseInfo {
    /// The name shown to the person (`main`, `origin/main`).
    pub name: String,
    /// The merge-base commit.
    pub merge_base: String,
}

/// The files a range changed.
#[derive(Clone, Debug)]
pub struct RangeFiles {
    /// Files, path-sorted and capped.
    pub files: Vec<FsDiffFile>,
    /// True when the cap was reached.
    pub truncated: bool,
}

/// One side of a file read from a git object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Blob {
    /// The path does not exist on that side.
    Missing,
    /// The blob is larger than the read cap and was not loaded.
    TooLarge,
    /// The bytes.
    Bytes(Vec<u8>),
}

/// How long one review git call may take before it and everything it
/// started is ended (ADR-125). Long enough for a large branch diff; a git
/// that never answers fails the review read instead of holding a thread.
const REVIEW_GIT_TIMEOUT: Duration = Duration::from_secs(60);

/// The review deadline, or a test's shorter one.
fn review_timeout() -> Duration {
    #[cfg(test)]
    if let Some(limit) = REVIEW_LIMIT.with(std::cell::Cell::get) {
        return limit;
    }
    REVIEW_GIT_TIMEOUT
}

#[cfg(test)]
thread_local! {
    /// Test-only: a shorter [`REVIEW_GIT_TIMEOUT`] on this thread.
    static REVIEW_LIMIT: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
}

/// A read-only git in `dir` (see [`git::read_command`]).
fn git_in(dir: &Path) -> Command {
    git::read_command(dir)
}

fn run_git(dir: &Path, args: &[&str]) -> Result<Vec<u8>, FsError> {
    run_git_through(dir, None, args)
}

/// [`run_git`] reading the working tree through a refreshed private index
/// when there is one (ADR-207, see [`range_diff`]).
fn run_git_through(
    dir: &Path,
    index: Option<&git::ReadIndex>,
    args: &[&str],
) -> Result<Vec<u8>, FsError> {
    let mut command = git_in(dir);
    if let Some(index) = index {
        command.env("GIT_INDEX_FILE", index.path());
    }
    let (status, stdout, stderr) =
        git::run_raw_command_with_input(command.args(args), None, review_timeout()).map_err(
            |error| {
                if git::timed_out(&error) {
                    FsError::Io(format!("git {} took too long: {error}", args.join(" ")))
                } else {
                    FsError::Io(format!("run git: {error}"))
                }
            },
        )?;
    if status.success() {
        Ok(stdout)
    } else {
        let message = String::from_utf8_lossy(&stderr).trim().to_owned();
        Err(FsError::Invalid(if message.is_empty() {
            format!("git {} failed", args.join(" "))
        } else {
            message
        }))
    }
}

fn run_git_ok(dir: &Path, args: &[&str]) -> Option<Vec<u8>> {
    git::run_command(git_in(dir).args(args), review_timeout()).ok()
}

fn text_of(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).trim().to_owned()
}

/// A branch name that is safe to pass to git as a value, never an option.
pub fn valid_base_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.starts_with('-')
        && !name.contains("..")
        && !name.contains("@{")
        && !name.ends_with('/')
        && !name.ends_with(".lock")
        && !name.bytes().any(|byte| {
            byte < 0x20
                || byte == b'\\'
                || byte == b' '
                || byte == b'~'
                || byte == b'^'
                || byte == b':'
                || byte == b'?'
                || byte == b'*'
                || byte == b'['
                || byte == 0x7f
        })
}

fn valid_sha(sha: &str) -> bool {
    (4..=64).contains(&sha.len()) && sha.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Resolves a full or abbreviated commit id to its full object id.
///
/// Rejects anything that is not hex of at least four characters before git
/// sees it, so a request can never smuggle an option or an expression.
pub fn resolve_commit(repo: &Path, sha: &str) -> Result<String, FsError> {
    if !valid_sha(sha) {
        return Err(FsError::Invalid(format!(
            "`{sha}` is not a commit object id. Use a hex sha of at least 4 characters."
        )));
    }
    let spec = format!("{sha}^{{commit}}");
    let out = run_git_ok(
        repo,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &spec,
        ],
    )
    .ok_or_else(|| FsError::Invalid(format!("`{sha}` is not a commit in this repository.")))?;
    let full = text_of(&out);
    if full.is_empty() {
        Err(FsError::Invalid(format!(
            "`{sha}` is not a commit in this repository."
        )))
    } else {
        Ok(full)
    }
}

fn resolves_commit(repo: &Path, spec: &str) -> Option<String> {
    let qualified = format!("{spec}^{{commit}}");
    run_git_ok(
        repo,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &qualified,
        ],
    )
    .map(|out| text_of(&out))
    .filter(|sha| !sha.is_empty())
}

/// The remote whose default branch a review compares with: the one the
/// checked-out branch tracks (`branch.<name>.remote`), else `origin`, else
/// the first by name. A branch cut with `--no-track` tracks nothing until its
/// first push, and `git remote` lists by name, so a fork's remote would
/// otherwise win over `origin` (t3code #42176).
fn review_remote(workspace: &Path) -> Option<String> {
    let listed = text_of(&run_git_ok(workspace, &["remote"])?);
    let remotes: Vec<&str> = listed
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let tracked = super::git::branch(workspace).and_then(|branch| {
        run_git_ok(
            workspace,
            &["config", "--get", &format!("branch.{branch}.remote")],
        )
        .map(|out| text_of(&out))
    });
    // `.` (a local branch is tracked) and a plain URL name no remote here.
    tracked
        .filter(|remote| remotes.contains(&remote.as_str()))
        .or_else(|| {
            remotes
                .iter()
                .find(|remote| **remote == "origin")
                .or_else(|| remotes.first())
                .map(|remote| (*remote).to_owned())
        })
}

/// The base name a request without an explicit base would use.
///
/// Order: the default branch of [`review_remote`]
/// (`refs/remotes/<remote>/HEAD`), then its `main`, its `master`, a local
/// `main`, a local `master`. A repository with none of those has no base; the
/// caller says so instead of guessing.
pub fn default_base_name(workspace: &Path) -> Option<String> {
    repository_root(workspace)?;
    if let Some(remote) = review_remote(workspace) {
        let head_ref = format!("refs/remotes/{remote}/HEAD");
        if let Some(out) = run_git_ok(workspace, &["symbolic-ref", "--quiet", &head_ref]) {
            let target = text_of(&out);
            let name = target
                .strip_prefix("refs/remotes/")
                .unwrap_or(&target)
                .to_owned();
            // A symbolic ref outlives the branch it points at. A `HEAD` left
            // dangling by a deleted or never-fetched branch is not a base; fall
            // through to the remote's main or master instead of failing later.
            if !name.is_empty() && name != "HEAD" && resolves_commit(workspace, &name).is_some() {
                return Some(name);
            }
        }
        for branch in ["main", "master"] {
            if resolves_commit(workspace, &format!("refs/remotes/{remote}/{branch}")).is_some() {
                return Some(format!("{remote}/{branch}"));
            }
        }
    }
    for branch in ["main", "master"] {
        if resolves_commit(workspace, &format!("refs/heads/{branch}")).is_some() {
            return Some(branch.to_owned());
        }
    }
    None
}

/// Resolves a requested base (or the default) to its merge base with `HEAD`.
pub fn resolve_base(workspace: &Path, requested: Option<&str>) -> Result<BaseInfo, FsError> {
    if repository_root(workspace).is_none() {
        return Err(FsError::NotFound(
            "This workspace is not a git repository.".into(),
        ));
    }
    resolve_base_in_repo(workspace, requested)
}

pub(super) fn resolve_base_in_repo(
    workspace: &Path,
    requested: Option<&str>,
) -> Result<BaseInfo, FsError> {
    let name = match requested.map(str::trim).filter(|name| !name.is_empty()) {
        Some(raw) => {
            if !valid_base_name(raw) {
                return Err(FsError::Invalid(format!(
                    "`{raw}` is not a branch name rein can compare against."
                )));
            }
            raw.to_owned()
        }
        None => default_base_name(workspace).ok_or_else(|| {
            FsError::Invalid(
                "No base branch: this repository has no remote default branch and no main or master branch."
                    .into(),
            )
        })?,
    };
    let spec = format!("{name}^{{commit}}");
    let base_sha = run_git_ok(
        workspace,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &spec,
        ],
    )
    .map(|out| text_of(&out))
    .filter(|sha| !sha.is_empty())
    .ok_or_else(|| FsError::Invalid(format!("`{name}` is not a commit in this repository.")))?;
    let merge_base = run_git_ok(workspace, &["merge-base", &base_sha, "HEAD"])
        .map(|out| text_of(&out))
        .filter(|sha| !sha.is_empty())
        .ok_or_else(|| {
            FsError::Invalid(format!(
                "`{name}` and HEAD have no common history to review."
            ))
        })?;
    Ok(BaseInfo { name, merge_base })
}

fn workspace_prefix(repo: &Path, workspace: &Path) -> String {
    workspace
        .strip_prefix(repo)
        .ok()
        .map(|path| {
            path.components()
                .map(|component| component.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/")
        })
        .unwrap_or_default()
}

fn in_scope(path: &str, prefix: &str) -> bool {
    prefix.is_empty() || path == prefix || path.starts_with(&format!("{prefix}/"))
}

fn workspace_relative(path: &str, prefix: &str) -> String {
    if prefix.is_empty() {
        path.to_owned()
    } else {
        path.strip_prefix(prefix)
            .map(|rest| rest.trim_start_matches('/').to_owned())
            .unwrap_or_else(|| path.to_owned())
    }
}

fn status_for(code: char) -> Option<GitFileStatus> {
    match code {
        'A' | 'C' => Some(GitFileStatus::Added),
        'D' => Some(GitFileStatus::Deleted),
        'M' => Some(GitFileStatus::Modified),
        'R' => Some(GitFileStatus::Renamed),
        'T' => Some(GitFileStatus::TypeChanged),
        'U' => Some(GitFileStatus::Conflicted),
        _ => None,
    }
}

/// One tracked change parsed from `--name-status` and merged with `--numstat`.
#[derive(Clone, Debug)]
struct RawChange {
    path: String,
    old_path: Option<String>,
    status: GitFileStatus,
    added: u32,
    removed: u32,
    binary: bool,
    counts_omitted: bool,
}

/// A refreshed private index for a read of `range`, when it reads the
/// working tree (one revision, the branch review). A commit review compares
/// two commits and never looks at the index.
fn read_index_for(repo: &Path, range: &[&str]) -> Option<git::ReadIndex> {
    (range.len() == 1)
        .then(|| git::refreshed_index(repo, review_timeout()))
        .flatten()
}

/// The diff command for `range`. Against the working tree it is plumbing
/// `diff-index` through `index`: porcelain `git diff` saves its stat refresh
/// to the checkout's index under `index.lock`, even with optional locks off,
/// and an agent's `git add` or `commit` then fails on that lock (ADR-207,
/// t3code #35770). Without a private index, or between two commits, it is
/// porcelain `diff`, which then writes nothing.
fn range_diff(range: &[&str], index: Option<&git::ReadIndex>) -> &'static str {
    if range.len() == 1 && index.is_some() {
        "diff-index"
    } else {
        "diff"
    }
}

/// Committed pointers are always reviewable. A working-tree comparison
/// includes changed pointers but skips edits inside the nested repository.
fn submodule_args(range: &[&str]) -> &'static [&'static str] {
    if range.len() == 1 {
        &["--ignore-submodules=dirty", "--submodule=short"]
    } else {
        &["--ignore-submodules=none", "--submodule=short"]
    }
}

fn name_status(
    repo: &Path,
    range: &[&str],
    index: Option<&git::ReadIndex>,
) -> Result<Vec<(String, GitFileStatus, Option<String>)>, FsError> {
    let mut args = vec![
        range_diff(range, index),
        "--name-status",
        "-z",
        "--find-renames",
    ];
    args.extend_from_slice(submodule_args(range));
    args.extend_from_slice(range);
    args.push("--");
    let out = run_git_through(repo, index, &args)?;
    Ok(parse_name_status(&out))
}

/// `--name-status -z` output as (path, status, old path).
fn parse_name_status(out: &[u8]) -> Vec<(String, GitFileStatus, Option<String>)> {
    let parts: Vec<&[u8]> = out.split(|byte| *byte == 0).collect();
    let mut parsed = Vec::new();
    let mut index = 0;
    while index < parts.len() {
        let code = parts[index];
        if code.is_empty() {
            index += 1;
            continue;
        }
        let letter = code.first().map(|byte| *byte as char).unwrap_or(' ');
        if letter == 'R' || letter == 'C' {
            if index + 2 >= parts.len() {
                break;
            }
            let old = String::from_utf8_lossy(parts[index + 1]).into_owned();
            let new = String::from_utf8_lossy(parts[index + 2]).into_owned();
            if let Some(status) = status_for(letter) {
                parsed.push((new, status, Some(old)));
            }
            index += 3;
        } else {
            if index + 1 >= parts.len() {
                break;
            }
            let path = String::from_utf8_lossy(parts[index + 1]).into_owned();
            if let Some(status) = status_for(letter) {
                parsed.push((path, status, None));
            }
            index += 2;
        }
    }
    parsed
}

/// `git diff --numstat`, as git counts (`ignore_cr: false`) or ignoring a CR
/// before the newline (`ignore_cr: true`).
fn num_stat(
    repo: &Path,
    range: &[&str],
    ignore_cr: bool,
    index: Option<&git::ReadIndex>,
) -> Result<BTreeMap<String, (u32, u32, bool)>, FsError> {
    // The pane counts a shortest diff; git's own algorithm (or one the user
    // configured, such as histogram) may not find one, so ask for it.
    let mut args = vec![
        range_diff(range, index),
        "--numstat",
        "-z",
        "--find-renames",
        "--diff-algorithm=minimal",
    ];
    if ignore_cr {
        args.push("--ignore-cr-at-eol");
    }
    args.extend_from_slice(submodule_args(range));
    args.extend_from_slice(range);
    args.push("--");
    let out = run_git_through(repo, index, &args)?;
    let parts: Vec<&[u8]> = out.split(|byte| *byte == 0).collect();
    let mut parsed = BTreeMap::new();
    let mut index = 0;
    while index < parts.len() {
        // `<added>\t<removed>\t<path>`: only the first two tabs separate
        // fields, since a path may contain a tab itself.
        let fields: Vec<&[u8]> = parts[index].splitn(3, |byte| *byte == b'\t').collect();
        if fields.len() < 3 {
            index += 1;
            continue;
        }
        let added = String::from_utf8_lossy(fields[0]).into_owned();
        let removed = String::from_utf8_lossy(fields[1]).into_owned();
        let binary = added == "-" || removed == "-";
        let count = |value: &str| value.parse::<u32>().unwrap_or(0);
        let path_field = String::from_utf8_lossy(fields[2]).into_owned();
        if path_field.is_empty() {
            // A rename or copy: the path field is empty and the old and new
            // names follow as their own NUL-terminated records.
            if index + 2 >= parts.len() {
                break;
            }
            let new = String::from_utf8_lossy(parts[index + 2]).into_owned();
            parsed.insert(new, (count(&added), count(&removed), binary));
            index += 3;
        } else {
            parsed.insert(path_field, (count(&added), count(&removed), binary));
            index += 1;
        }
    }
    Ok(parsed)
}

/// Most files one listing re-counts from their contents. Past it a file keeps
/// git's count (`--ignore-cr-at-eol`), which can differ from the pane's for a
/// final-newline change or an edit past the pane's budget.
pub const MAX_RECOUNTS: usize = 200;

/// Most bytes one listing reads to re-count files, summed over both sides of
/// every re-counted file. Past it a file keeps git's count, as past the cap.
pub const MAX_RECOUNT_BYTES: u64 = 32 * 1024 * 1024;

/// One tracked change before it is counted.
struct Pending {
    path: String,
    status: GitFileStatus,
    /// Workspace-relative old path, for a rename inside the workspace.
    old_path: Option<String>,
    /// The repository path of the earlier side; `None` for a file moved in
    /// from outside the workspace, which counts as new.
    earlier: Option<String>,
}

/// A side's size: absent (the side does not exist), known, or unknown (a path
/// `cat-file --batch` cannot name, a symlink, an unreadable file).
#[derive(Clone, Copy, PartialEq)]
enum Size {
    Absent,
    Bytes(u64),
    Unknown,
}

/// The tracked files a range changed, each counted as the review pane will
/// count it (`line_count::count_lines`).
///
/// git's numstat is the pane's count only when it provably is: the run that
/// counts a CR change and the run that ignores it agree (so neither a CR nor a
/// final-newline change is involved), and the total stays within the pane's
/// edit budget for the file's size (`line_count::within_budget`), past which
/// the pane may count every middle line. Any other text file is re-counted from
/// its two sides, read with one `git cat-file --batch` per listing, for at
/// most `MAX_RECOUNTS` files; past that cap a file keeps git's count.
fn tracked_changes(repo: &Path, range: &[&str], prefix: &str) -> Result<Vec<RawChange>, FsError> {
    let read_index = read_index_for(repo, range);
    let mut statuses = name_status(repo, range, read_index.as_ref())?;
    let exact = num_stat(repo, range, false, read_index.as_ref())?;
    let loose = num_stat(repo, range, true, read_index.as_ref())?;
    if range_diff(range, read_index.as_ref()) == "diff-index" {
        // A refresh keeps a file whose size changed but whose content, once
        // git's conversion is applied, did not (LF rewritten as CRLF under
        // `text=auto`). Porcelain re-reads such a file and drops it; numstat
        // compares content too and leaves it out (a mode change or a binary
        // edit is still listed), so the same file is dropped here.
        statuses.retain(|(path, status, old)| {
            *status != GitFileStatus::Modified || old.is_some() || exact.contains_key(path)
        });
    }
    drop(read_index);
    let base = range.first().copied().unwrap_or("HEAD");
    let commit = range.get(1).copied();
    let mut pending = Vec::new();
    for (path, mut status, old_path) in statuses {
        if !in_scope(&path, prefix) {
            continue;
        }
        // The shared rename rule: a file moved in from outside the workspace
        // is listed as added, with no old path, and counted as a new file.
        let (earlier, old_path) = match old_path {
            Some(old) => match bounded_old_path(&old, prefix) {
                Some(shown) => (Some(old), Some(shown)),
                None => {
                    if status == GitFileStatus::Renamed {
                        status = GitFileStatus::Added;
                    }
                    (None, None)
                }
            },
            None => (Some(path.clone()), None),
        };
        pending.push(Pending {
            path,
            status,
            old_path,
            earlier,
        });
    }

    // One size check for every blob side in the listing.
    let spec = |rev: &str, path: &str| (!path.contains('\n')).then(|| format!("{rev}:{path}"));
    let before_specs: Vec<Option<String>> = pending
        .iter()
        .map(|item| item.earlier.as_deref().and_then(|old| spec(base, old)))
        .collect();
    let after_specs: Vec<Option<String>> = pending
        .iter()
        .map(|item| commit.and_then(|commit| spec(commit, &item.path)))
        .collect();
    let before_sizes = blob_sizes(repo, &before_specs);
    let after_sizes = match commit {
        Some(_) => blob_sizes(repo, &after_specs),
        None => pending
            .iter()
            .map(|item| working_size(repo, &item.path))
            .collect(),
    };
    let before_sizes: Vec<Size> = pending
        .iter()
        .zip(before_sizes)
        .map(|(item, size)| {
            if item.earlier.is_none() {
                Size::Absent
            } else {
                size
            }
        })
        .collect();

    // git counts a byte-order mark as part of the first line; the pane decodes
    // it away, so a file with one on either side is re-counted. Only changed
    // files the re-count could read are checked, each counted once, within the
    // BOM scan's own budget (larger than the re-count's: ordinary edits must
    // not use up the scan before a BOM-only change is reached), so a listing
    // never scans unchanged or oversized files.
    let readable_size = |size: Size| match size {
        Size::Absent => Some(0),
        Size::Bytes(bytes) if bytes <= MAX_READ_BYTES => Some(bytes),
        _ => None,
    };
    let mut bom_before: Vec<&str> = Vec::new();
    let mut bom_after: Vec<&str> = Vec::new();
    let mut checked_bytes = 0u64;
    let mut checked_files = 0usize;
    for (index, item) in pending.iter().enumerate() {
        if checked_files >= MAX_BOM_SCAN_FILES {
            break;
        }
        let (Some(before), Some(after)) = (
            readable_size(before_sizes[index]),
            readable_size(after_sizes[index]),
        ) else {
            continue;
        };
        if checked_bytes + before + after > MAX_BOM_SCAN_BYTES {
            continue;
        }
        checked_bytes += before + after;
        checked_files += 1;
        if let Some(old) = item.earlier.as_deref()
            && before_sizes[index] != Size::Absent
        {
            bom_before.push(old);
        }
        if after_sizes[index] != Size::Absent {
            bom_after.push(&item.path);
        }
    }
    let mut with_bom = bom_paths(repo, Some(base), &bom_before);
    with_bom.extend(bom_paths(repo, commit, &bom_after));

    // Decide which counts git already has right, and which to re-count.
    let mut counts: Vec<Option<(u32, u32, bool)>> = Vec::with_capacity(pending.len());
    let mut recounts: Vec<usize> = Vec::new();
    let mut recount_bytes = 0u64;
    for (index, item) in pending.iter().enumerate() {
        let sizes = (before_sizes[index], after_sizes[index]);
        let git = match (exact.get(&item.path), loose.get(&item.path)) {
            (Some(exact), _) if exact.2 => Some(*exact),
            (Some(exact), Some(loose))
                if exact == loose
                    && item.earlier.is_some()
                    && !with_bom.contains(&item.path)
                    && !item
                        .earlier
                        .as_ref()
                        .is_some_and(|old| with_bom.contains(old)) =>
            {
                match sizes {
                    (Size::Absent | Size::Bytes(_), Size::Absent | Size::Bytes(_)) => {
                        let bytes = |size: Size| match size {
                            Size::Bytes(bytes) => bytes,
                            _ => 0,
                        };
                        let edits = u64::from(exact.0) + u64::from(exact.1);
                        // A new or deleted file is one-sided: the pane counts its
                        // lines without aligning, so no budget applies.
                        let one_sided = sizes.0 == Size::Absent || sizes.1 == Size::Absent;
                        (one_sided
                            || line_count::within_budget(edits, bytes(sizes.0), bytes(sizes.1)))
                        .then_some(*exact)
                    }
                    _ => None,
                }
            }
            _ => None,
        };
        let readable = |size: Size| match size {
            Size::Absent => true,
            Size::Bytes(bytes) => bytes <= MAX_READ_BYTES,
            Size::Unknown => false,
        };
        let cost = |size: Size| match size {
            Size::Bytes(bytes) => bytes,
            _ => 0,
        };
        let bytes = cost(sizes.0) + cost(sizes.1);
        if git.is_none()
            && readable(sizes.0)
            && readable(sizes.1)
            && recounts.len() < MAX_RECOUNTS
            && recount_bytes + bytes <= MAX_RECOUNT_BYTES
        {
            recount_bytes += bytes;
            recounts.push(index);
        }
        counts.push(git);
    }

    // One streamed `--batch` read for every blob the re-counts need, in file
    // order, so at most one file's two sides are held at a time.
    let mut wanted: Vec<String> = Vec::new();
    for &index in &recounts {
        if before_sizes[index] != Size::Absent {
            wanted.extend(before_specs[index].clone());
        }
        if commit.is_some() && after_sizes[index] != Size::Absent {
            wanted.extend(after_specs[index].clone());
        }
    }
    let mut stream = BlobStream::open(repo, &wanted);
    for &index in &recounts {
        let item = &pending[index];
        let mut take = |size: Size| -> Result<Option<String>, ()> {
            if size == Size::Absent {
                return Ok(None);
            }
            let bytes = stream.as_mut().and_then(BlobStream::next).ok_or(())?;
            text::decode(&bytes)
                .map(|decoded| Some(decoded.text))
                .ok_or(())
        };
        let before = take(before_sizes[index]);
        let after = match commit {
            Some(_) => take(after_sizes[index]),
            None => working_text(repo, &item.path),
        };
        if let (Ok(before), Ok(after)) = (before, after) {
            let (added, removed) = count_lines(before.as_deref(), after.as_deref());
            counts[index] = Some((added, removed, false));
        }
    }
    drop(stream);

    Ok(pending
        .into_iter()
        .zip(counts)
        .map(|(item, counted)| {
            // Past the cap (or for a side that cannot be read here) the count
            // is git's with a CR before the newline ignored. A file that run
            // leaves out has no changed lines by that measure.
            let binary_only = exact.get(&item.path).filter(|stat| stat.2).copied();
            let (added, removed, binary) = counted
                .or_else(|| loose.get(&item.path).copied())
                .or(binary_only)
                .unwrap_or((0, 0, false));
            RawChange {
                path: workspace_relative(&item.path, prefix),
                old_path: item.old_path,
                status: item.status,
                added,
                removed,
                binary,
                counts_omitted: false,
            }
        })
        .collect())
}

/// The given paths (at `rev`, or in the work tree) whose text holds a UTF-8
/// byte-order mark. Paths are passed literally, in chunks, so a name with
/// glob or pathspec-magic characters is never read as a pattern.
fn bom_paths(repo: &Path, rev: Option<&str>, paths: &[&str]) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let strip = rev.map(|rev| format!("{rev}:"));
    for chunk in paths.chunks(BOM_PATHSPEC_CHUNK) {
        let literal: Vec<String> = chunk
            .iter()
            .map(|path| format!(":(literal){path}"))
            .collect();
        // Anchored to a line start: a mark in the middle of a line is text the
        // pane keeps, so only one that can open the file is a candidate.
        let mut args = vec!["grep", "-l", "-z", "-I", "-e", "^\u{feff}"];
        args.extend(rev);
        args.push("--");
        args.extend(literal.iter().map(String::as_str));
        // `git grep` exits 1 when nothing matches; either way no file is listed.
        let Some(out) = run_git_ok(repo, &args) else {
            continue;
        };
        found.extend(
            out.split(|byte| *byte == 0)
                .filter(|entry| !entry.is_empty())
                .map(|entry| {
                    let entry = String::from_utf8_lossy(entry).into_owned();
                    match &strip {
                        Some(strip) => entry
                            .strip_prefix(strip.as_str())
                            .map(str::to_owned)
                            .unwrap_or(entry),
                        None => entry,
                    }
                }),
        );
    }
    found
}

/// At most this many changed files are checked for a byte-order mark per
/// listing, each counted once whichever sides it has.
const MAX_BOM_SCAN_FILES: usize = 2_000;

/// At most this many bytes, both sides together, are read by the byte-order
/// mark check per listing.
const MAX_BOM_SCAN_BYTES: u64 = 128 * 1024 * 1024;

/// How many literal paths one `git grep` call for byte-order marks names.
const BOM_PATHSPEC_CHUNK: usize = 200;

/// Runs one `git cat-file` batch over `specs`, one per line.
fn cat_file_batch(repo: &Path, mode: &str, specs: &[&str]) -> Option<Vec<u8>> {
    if specs.is_empty() {
        return Some(Vec::new());
    }
    let input: String = specs.iter().map(|spec| format!("{spec}\n")).collect();
    let (status, stdout, _) = git::run_raw_command_with_input(
        git_in(repo).args(["cat-file", mode]),
        Some(input.as_bytes()),
        review_timeout(),
    )
    .ok()?;
    status.success().then_some(stdout)
}

/// Blob sizes for `rev:path` specs, in order, from one `--batch-check`.
fn blob_sizes(repo: &Path, specs: &[Option<String>]) -> Vec<Size> {
    let asked: Vec<&str> = specs.iter().flatten().map(String::as_str).collect();
    let answers = cat_file_batch(repo, "--batch-check=%(objecttype) %(objectsize)", &asked);
    let mut lines = answers
        .as_deref()
        .map(|out| out.split(|byte| *byte == b'\n').collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter();
    specs
        .iter()
        .map(|spec| {
            if spec.is_none() {
                return Size::Unknown;
            }
            let Some(line) = lines.next() else {
                return Size::Unknown;
            };
            let line = String::from_utf8_lossy(line);
            if line.ends_with(" missing") {
                return Size::Absent;
            }
            match line.split_once(' ') {
                Some(("blob", size)) => size.parse().map(Size::Bytes).unwrap_or(Size::Unknown),
                _ => Size::Unknown,
            }
        })
        .collect()
}

/// Blob contents for `rev:path` specs, read one at a time from a single
/// `git cat-file --batch`: only the blob being counted is in memory.
struct BlobStream {
    /// Ends the stream at its deadline. [`Drop`] for the stream ends the tree
    /// first (`tree.kill()` leaves the registry), so if the watchdog fires
    /// in between it finds nothing registered; then the fields drop and this
    /// disarms it.
    _deadline: Watchdog,
    tree: ChildTree,
    reader: std::io::BufReader<std::process::ChildStdout>,
    broken: bool,
}

impl BlobStream {
    fn open(repo: &Path, specs: &[String]) -> Option<Self> {
        use std::io::Write;
        if specs.is_empty() || specs.iter().any(|spec| spec.contains('\n')) {
            return None;
        }
        let mut tree = git::spawn_tree(
            git_in(repo)
                .args(["cat-file", "--batch"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null()),
        )
        .ok()?;
        // The whole stream shares one deadline: a git that stops answering
        // ends, the blocked read sees end-of-file, and the rest is unknown.
        let deadline = tree.watchdog(review_timeout());
        let child = tree.child();
        let mut stdin = child.stdin.take()?;
        let stdout = child.stdout.take()?;
        let input: String = specs.iter().map(|spec| format!("{spec}\n")).collect();
        // Written from another thread: git answers while it reads.
        // A helper may inherit stdin. Never wait for its reader on drop.
        std::thread::spawn(move || {
            let _ = stdin.write_all(input.as_bytes());
        });
        Some(Self {
            _deadline: deadline,
            tree,
            reader: std::io::BufReader::new(stdout),
            broken: false,
        })
    }

    fn read_blob(&mut self, spec: &str) -> Result<Blob, FsError> {
        use std::io::BufRead;
        let invalid = || FsError::Io("incomplete or invalid git cat-file reply".into());
        let mut header = Vec::new();
        let size_limit = (spec.len() + 128) as u64;
        self.reader
            .by_ref()
            .take(size_limit)
            .read_until(b'\n', &mut header)
            .map_err(|_| invalid())?;
        let missing = format!("{spec} missing\n");
        if missing.as_bytes().starts_with(&header) && !header.is_empty() {
            let read = header.len();
            header.resize(missing.len(), 0);
            self.reader
                .read_exact(&mut header[read..])
                .map_err(|_| invalid())?;
            if header == missing.as_bytes() {
                return Ok(Blob::Missing);
            }
            return Err(invalid());
        }
        let header = std::str::from_utf8(&header)
            .ok()
            .and_then(|s| s.strip_suffix('\n'))
            .ok_or_else(invalid)?;
        // Older Git reports "spec missing" for a gitlink whose object
        // is outside the parent repository. Newer Git supplies the ID
        // directly, with no payload or extra newline to consume.
        if let Some(oid) = header.strip_suffix(" submodule") {
            if !matches!(oid.len(), 40 | 64) || !valid_sha(oid) {
                return Err(invalid());
            }
            return Ok(Blob::Bytes(subproject(oid).into_bytes()));
        }
        if let Some((oid, size)) = header
            .split_once(" tree ")
            .or_else(|| header.split_once(" commit "))
        {
            if !matches!(oid.len(), 40 | 64) || !valid_sha(oid) || size.parse::<u64>().is_err() {
                return Err(invalid());
            }
            // A gitlink can name a commit the parent repository also
            // happens to store. Never drain a directory or commit to reach
            // the next reply. Confirm the mode and ID with ls-tree.
            self.broken = true;
            return Ok(Blob::Missing);
        }
        let (oid, size) = header.split_once(" blob ").ok_or_else(invalid)?;
        if !matches!(oid.len(), 40 | 64) || !valid_sha(oid) {
            return Err(invalid());
        }
        let size = size.parse::<u64>().map_err(|_| invalid())?;
        if size > MAX_READ_BYTES {
            return Ok(Blob::TooLarge);
        }
        let mut bytes = vec![0; size as usize];
        let mut newline = [0];
        self.reader.read_exact(&mut bytes).map_err(|_| invalid())?;
        self.reader
            .read_exact(&mut newline)
            .map_err(|_| invalid())?;
        if newline != *b"\n" {
            return Err(invalid());
        }
        Ok(Blob::Bytes(bytes))
    }

    /// The next spec's bytes, or `None` when it is missing or the stream broke.
    fn next(&mut self) -> Option<Vec<u8>> {
        use std::io::{BufRead, Read};
        if self.broken {
            return None;
        }
        let mut header = Vec::new();
        if self.reader.read_until(b'\n', &mut header).ok()? == 0 {
            self.broken = true;
            return None;
        }
        let header = String::from_utf8_lossy(&header).trim_end().to_owned();
        if let Some(oid) = header.strip_suffix(" submodule") {
            return (matches!(oid.len(), 40 | 64) && valid_sha(oid))
                .then(|| subproject(oid).into_bytes());
        }
        if header.ends_with(" missing") || header.ends_with(" ambiguous") {
            return None;
        }
        let Some(size) = header
            .rsplit(' ')
            .next()
            .and_then(|size| size.parse::<u64>().ok())
            .filter(|size| *size <= MAX_READ_BYTES)
        else {
            // An answer this reader cannot frame ends the stream.
            self.broken = true;
            return None;
        };
        let mut bytes = vec![0; size as usize];
        let mut newline = [0u8; 1];
        if self.reader.read_exact(&mut bytes).is_err()
            || self.reader.read_exact(&mut newline).is_err()
        {
            self.broken = true;
            return None;
        }
        Some(bytes)
    }
}

impl Drop for BlobStream {
    fn drop(&mut self) {
        self.tree.kill();
    }
}

fn working_size(repo: &Path, path: &str) -> Size {
    match tree_entry(repo, path) {
        TreeEntry::Absent => Size::Absent,
        TreeEntry::File { len, .. } => Size::Bytes(len),
        TreeEntry::Other => Size::Unknown,
    }
}

/// The working tree's text of one path: `Ok(None)` when it does not exist,
/// `Err(())` when it cannot be counted here (binary, oversized, reached through
/// a symlink).
fn working_text(repo: &Path, path: &str) -> Result<Option<String>, ()> {
    match tree_entry(repo, path) {
        TreeEntry::Absent => Ok(None),
        TreeEntry::File { path, len } if len <= MAX_READ_BYTES => {
            let bytes = std::fs::read(&path).map_err(|_| ())?;
            text::decode(&bytes)
                .map(|decoded| Some(decoded.text))
                .ok_or(())
        }
        _ => Err(()),
    }
}

/// Reads NUL-separated untracked paths, stopping as soon as one more than the
/// cap is known.
///
/// `git ls-files --others` on a tree full of build output can be millions of
/// entries long. Reading the whole listing into memory before noticing the cap
/// spends the daemon's time and RAM on a list nobody will see, so the scan reads
/// the stream in chunks and returns at the first entry past the cap; the caller
/// then kills git instead of letting it finish.
fn take_untracked_paths<R: Read>(
    mut reader: R,
    prefix: &str,
) -> std::io::Result<(Vec<String>, bool)> {
    let mut paths: Vec<String> = Vec::new();
    let mut pending: Vec<u8> = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            return Ok((paths, false));
        }
        for byte in &buffer[..read] {
            if *byte != 0 {
                pending.push(*byte);
                continue;
            }
            if pending.is_empty() {
                continue;
            }
            let path = String::from_utf8_lossy(&pending).into_owned();
            pending.clear();
            if !in_scope(&path, prefix) {
                continue;
            }
            if paths.len() == MAX_DIFF_FILES {
                // One entry past the cap is enough to know the list was cut.
                return Ok((paths, true));
            }
            paths.push(path);
        }
    }
}

/// Ends `git ls-files` and reaps it, killing it only when the list was cut.
///
/// Git may close stdout a moment before it exits. Killing a process that is
/// already finishing would report a signal death for a listing that succeeded,
/// so a complete listing is always waited for (its watchdog bounds the wait).
fn finish_listing(tree: &mut ChildTree, truncated: bool) -> std::io::Result<ExitStatus> {
    if truncated {
        tree.kill();
    }
    tree.wait()
}

/// The untracked files inside `prefix`, and whether the cap cut the list.
fn untracked_changes(repo: &Path, prefix: &str) -> Result<(Vec<RawChange>, bool), FsError> {
    let mut tree = git::spawn_tree(
        git_in(repo)
            .args(["ls-files", "--others", "--exclude-standard", "-z"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null()),
    )
    .map_err(|error| FsError::Io(format!("run git: {error}")))?;
    // A listing that never ends is cut at the deadline (ADR-125).
    let deadline = tree.watchdog(review_timeout());
    let scanned = tree
        .child()
        .stdout
        .take()
        .ok_or_else(|| FsError::Io("git ls-files produced no output to read".into()))
        .and_then(|stdout| {
            take_untracked_paths(stdout, prefix)
                .map_err(|error| FsError::Io(format!("read git ls-files: {error}")))
        });
    let truncated = matches!(&scanned, Ok((_, true)));
    let status = finish_listing(&mut tree, truncated);
    if deadline.fired() {
        return Err(FsError::Io(
            "git ls-files --others took too long in this repository.".into(),
        ));
    }
    drop(deadline);
    let (paths, truncated) = scanned?;
    if !truncated {
        if let Ok(status) = status {
            if !status.success() {
                return Err(FsError::Invalid(
                    "git ls-files --others failed in this repository.".into(),
                ));
            }
        }
    }

    let mut changes = Vec::new();
    let mut budget = MAX_UNTRACKED_BYTES;
    for path in paths {
        // Never follow a symlink, as the leaf or any parent: an untracked link
        // can point outside the workspace, and only its existence, not its
        // target's bytes, is ours to report. It reads as binary with no counts.
        let (absolute, regular, size) = match tree_entry(repo, &path) {
            TreeEntry::File { path, len } => (Some(path), true, len),
            _ => (None, false, 0),
        };
        let oversized = size > MAX_READ_BYTES;
        let mut binary = false;
        let mut counts_omitted = false;
        let mut added = 0;
        if !regular {
            binary = true;
        } else if oversized || size > budget {
            // Do not read a file the line count does not need, and do not spend
            // the whole pass on one large new file. The list says the count was
            // not read instead of pretending the file is empty.
            counts_omitted = true;
        } else {
            match absolute
                .as_deref()
                .map(std::fs::read)
                .unwrap_or_else(|| Err(std::io::Error::from(std::io::ErrorKind::NotFound)))
            {
                Ok(bytes) => {
                    budget = budget.saturating_sub(bytes.len() as u64);
                    match text::decode(&bytes) {
                        Some(decoded) => added = count_lines(None, Some(&decoded.text)).0,
                        None => binary = true,
                    }
                }
                Err(_) => binary = true,
            }
        }
        changes.push(RawChange {
            path: workspace_relative(&path, prefix),
            old_path: None,
            status: GitFileStatus::Untracked,
            added,
            removed: 0,
            binary,
            counts_omitted,
        });
    }
    Ok((changes, truncated))
}

fn finish(mut changes: Vec<RawChange>, truncated_by_cap: bool) -> RangeFiles {
    changes.sort_by(|left, right| left.path.cmp(&right.path));
    let truncated = truncated_by_cap || changes.len() > MAX_DIFF_FILES;
    changes.truncate(MAX_DIFF_FILES);
    RangeFiles {
        files: changes
            .into_iter()
            .map(|change| FsDiffFile {
                path: change.path,
                old_path: change.old_path,
                status: change.status,
                added: change.added,
                removed: change.removed,
                binary: change.binary,
                counts_omitted: change.counts_omitted,
            })
            .collect(),
        truncated,
    }
}

/// The files the working tree changed against the base's merge base.
pub fn branch_files(
    workspace: &Path,
    requested: Option<&str>,
) -> Result<(BaseInfo, RangeFiles), FsError> {
    let repo = repository_root(workspace)
        .ok_or_else(|| FsError::NotFound("This workspace is not a git repository.".into()))?;
    let base = resolve_base_in_repo(&repo, requested)?;
    let prefix = workspace_prefix(&repo, workspace);
    let range = [&base.merge_base[..]];
    let mut changes = tracked_changes(&repo, &range, &prefix)?;
    let capped;
    if changes.len() < MAX_DIFF_FILES {
        let (untracked, untracked_truncated) = untracked_changes(&repo, &prefix)?;
        capped = untracked_truncated || changes.len() + untracked.len() > MAX_DIFF_FILES;
        changes.extend(untracked);
    } else {
        capped = true;
    }
    Ok((base, finish(changes, capped)))
}

/// The files one commit changed against its first parent.
pub fn commit_files(workspace: &Path, sha: &str) -> Result<(String, RangeFiles), FsError> {
    let repo = repository_root(workspace)
        .ok_or_else(|| FsError::NotFound("This workspace is not a git repository.".into()))?;
    let (full, short, parent) = commit_range(&repo, sha)?;
    let prefix = workspace_prefix(&repo, workspace);
    let range = [&parent[..], &full[..]];
    let changes = tracked_changes(&repo, &range, &prefix)?;
    Ok((short, finish(changes, false)))
}

/// The newest commits in `merge-base..HEAD`, newest first.
pub fn commits(workspace: &Path, requested: Option<&str>) -> Result<FsDiffCommitList, FsError> {
    let base = resolve_base(workspace, requested)?;
    let range = format!("{}..HEAD", base.merge_base);
    let [log, no_signatures, utf8] = git::LOG;
    let out = run_git(
        workspace,
        &[
            log,
            no_signatures,
            utf8,
            "--max-count=101",
            "--format=%H%x1f%h%x1f%aI%x1f%an%x1f%s",
            &range,
            "--",
        ],
    )?;
    let mut commits = Vec::new();
    let mut truncated = false;
    for line in text_of(&out).lines() {
        if line.is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split('\x1f').collect();
        if fields.len() < 5 {
            continue;
        }
        let Ok(authored_at) = DateTime::parse_from_rfc3339(fields[2]) else {
            continue;
        };
        if commits.len() == MAX_DIFF_COMMITS {
            truncated = true;
            break;
        }
        commits.push(FsDiffCommit {
            sha: fields[0].to_owned(),
            short_sha: fields[1].to_owned(),
            authored_at: authored_at.with_timezone(&Utc),
            author: fields[3].to_owned(),
            subject: fields[4].to_owned(),
        });
    }
    Ok(FsDiffCommitList {
        base: base.name,
        merge_base: base.merge_base,
        commits,
        truncated,
    })
}

/// Local and remote-tracking branch names, plus the default base when one resolves.
pub fn branches(workspace: &Path) -> Result<rein_protocol::FsBranchList, FsError> {
    branch_list(workspace, false)
}

pub(super) fn branch_list(
    workspace: &Path,
    paged: bool,
) -> Result<rein_protocol::FsBranchList, FsError> {
    let repo = repository_root(workspace)
        .ok_or_else(|| FsError::NotFound("This workspace is not a git repository.".into()))?;
    let out = if paged {
        indexed_refs(&repo, 8 * 1024 * 1024)?
    } else {
        run_git(
            &repo,
            &[
                "for-each-ref",
                "--format=%(refname)",
                "refs/heads",
                "refs/remotes",
            ],
        )?
    };
    let current = if paged {
        run_git_ok(&repo, &["symbolic-ref", "--quiet", "HEAD"])
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .and_then(|name| crate::worktrees::git::branch_of_ref(&name))
            .filter(|name| valid_base_name(name))
    } else {
        None
    };
    Ok(rein_protocol::FsBranchList {
        branches: branch_names(&out),
        default_base: default_base_name(workspace),
        current,
        next_cursor: None,
    })
}

fn indexed_refs(repo: &Path, bytes: u64) -> Result<Vec<u8>, FsError> {
    let output = crate::process_tree::limited_output(
        git_in(repo).args([
            "for-each-ref",
            "--format=%(refname)",
            "--count=100001",
            "refs/heads",
            "refs/remotes",
        ]),
        review_timeout(),
        bytes,
        git::spawn,
    )
    .map_err(|error| {
        FsError::Io(format!(
            "Could not list branches within the time and output limits: {error:?}"
        ))
    })?;
    if !output.status.success() {
        return Err(FsError::Invalid(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ));
    }
    if output.stdout.iter().filter(|b| **b == b'\n').count() > 100_000 {
        return Err(FsError::TooLarge(
            "This repository has too many branches to index.".into(),
        ));
    }
    Ok(output.stdout)
}

fn branch_names(out: &[u8]) -> Vec<String> {
    let mut local = BTreeSet::new();
    let mut remote = BTreeSet::new();
    for bytes in out.split(|b| *b == b'\n') {
        let Ok(line) = std::str::from_utf8(bytes) else {
            continue;
        };
        let line = line.trim_end_matches('\r');
        if let Some(name) = line.strip_prefix("refs/heads/") {
            if !name.is_empty() {
                local.insert(name.to_owned());
            }
        } else if let Some(name) = line.strip_prefix("refs/remotes/")
            && !name.is_empty()
            && !name.ends_with("/HEAD")
        {
            remote.insert(name.to_owned());
        }
    }
    remote.retain(|name| !local.contains(name));
    local.into_iter().chain(remote).collect()
}

#[cfg(test)]
#[test]
fn branches_deduplicate_local_names_and_skip_malformed_refs() {
    let names=branch_names(b"refs/remotes/origin/topic\nrefs/heads/origin/topic\nrefs/remotes/origin/HEAD\nrefs/heads/bad\xff\nrefs/heads/main\n");
    assert_eq!(names, ["main", "origin/topic"]);
}

/// Pin HEAD for both the path lookup and any rename detection. Only an
/// unborn branch has no baseline inside a repository.
pub(super) fn head(repo: &Path) -> Result<Option<String>, FsError> {
    let (status, out, _) = git::run_raw_command_with_input(
        git_in(repo).args(["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]),
        None,
        review_timeout(),
    )
    .map_err(FsError::Io)?;
    if status.success() && valid_sha(&text_of(&out)) {
        return Ok(Some(text_of(&out)));
    }
    if status.code() == Some(1) && super::git::branch(repo).is_some() {
        let (status, _, _) = git::run_raw_command_with_input(
            git_in(repo).args(["show-ref", "--verify", "--quiet", "HEAD"]),
            None,
            review_timeout(),
        )
        .map_err(FsError::Io)?;
        if status.code() == Some(1) {
            return Ok(None);
        }
    }
    Err(FsError::Io("could not resolve HEAD".into()))
}

/// One log record resolves an abbreviation and names its first parent.
/// A shallow boundary also prints no parents, so inspect its stored object.
pub(super) fn commit_range(repo: &Path, sha: &str) -> Result<(String, String, String), FsError> {
    if !valid_sha(sha) {
        return Err(FsError::Invalid(format!(
            "`{sha}` is not a commit object id. Use a hex sha of at least 4 characters."
        )));
    }
    let [log, no_signatures, utf8] = git::LOG;
    let out = run_git(
        repo,
        &[
            log,
            no_signatures,
            utf8,
            "-1",
            "--format=%H%x00%h%x00%P",
            &format!("{sha}^{{commit}}"),
            "--",
        ],
    )?;
    let record = text_of(&out);
    let mut fields = record.split('\0');
    let invalid = || FsError::Invalid("could not read the commit and its parent".into());
    let full = fields.next().filter(|s| valid_sha(s)).ok_or_else(invalid)?;
    let short = fields.next().filter(|s| valid_sha(s)).ok_or_else(invalid)?;
    let parent = match fields.next().ok_or_else(invalid)?.split_whitespace().next() {
        Some(parent) if valid_sha(parent) => parent.to_owned(),
        Some(_) => return Err(invalid()),
        None => first_parent(repo, full)?,
    };
    Ok((full.to_owned(), short.to_owned(), parent))
}

fn tree_record(repo: &Path, rev: &str, path: &str) -> Result<Vec<u8>, FsError> {
    if rev == EMPTY_TREE {
        return Ok(Vec::new());
    }
    run_git(
        repo,
        &[
            "ls-tree",
            "-z",
            "--full-tree",
            rev,
            "--",
            &format!(":(literal){path}"),
        ],
    )
}

// A gitlink stores a commit ID, not a blob. The commit usually exists
// only in the submodule. Validate the exact path as well as the mode.
fn gitlink<'a>(entry: &'a [u8], path: &str) -> Result<Option<&'a str>, FsError> {
    let Some(rest) = entry.strip_prefix(b"160000 ") else {
        return Ok(None);
    };
    let invalid = || FsError::Io("invalid gitlink entry".into());
    let (header, name) = std::str::from_utf8(rest)
        .map_err(|_| invalid())?
        .split_once('\t')
        .ok_or_else(invalid)?;
    if name.strip_suffix('\0') != Some(path) {
        return Err(invalid());
    }
    let oid = header
        .strip_prefix("commit ")
        .or_else(|| header.strip_suffix(" 0"));
    oid.filter(|oid| matches!(oid.len(), 40 | 64) && valid_sha(oid))
        .map(Some)
        .ok_or_else(invalid)
}

fn subproject(oid: &str) -> String {
    format!("Subproject commit {oid}\n")
}

/// A checked-out submodule can be ahead of the index. A deinitialised
/// submodule is an empty directory and keeps the recorded index ID.
pub(super) fn working_gitlink(
    workspace: &Path,
    rel: &str,
    path: &Path,
) -> Result<Option<String>, FsError> {
    if path != workspace.join(rel) || !path.is_dir() {
        return Ok(None);
    }
    // A directory pathspec alone could list the entire subtree. First
    // establish that the index contains an entry at this exact path.
    let (status, _, _) = git::run_raw_command_with_input(
        git_in(workspace).args(["rev-parse", "--verify", "--quiet", &format!(":./{rel}")]),
        None,
        review_timeout(),
    )
    .map_err(FsError::Io)?;
    if status.code() == Some(1) {
        return Ok(None);
    }
    if !status.success() {
        return Err(FsError::Io(
            "could not read the submodule index entry".into(),
        ));
    }
    let entry = run_git(
        workspace,
        &[
            "ls-files",
            "--stage",
            "-z",
            "--",
            &format!(":(literal){rel}"),
        ],
    )?;
    let Some(index) = gitlink(&entry, rel)? else {
        return Ok(None);
    };
    if !path
        .join(".git")
        .try_exists()
        .map_err(|e| FsError::Io(e.to_string()))?
    {
        return Ok(Some(subproject(index)));
    }
    let oid =
        head(path)?.ok_or_else(|| FsError::Io("could not read the submodule commit".into()))?;
    Ok(Some(subproject(&oid)))
}

/// One bounded stream for both sides of a review. If the first blob is
/// oversized, close its pipe without draining it and ask for the second alone.
pub(super) fn blobs<const N: usize>(
    repo: &Path,
    specs: [(&str, &str); N],
) -> Result<[Blob; N], FsError> {
    let mut result = std::array::from_fn(|_| Blob::Missing);
    let requested = specs;
    // Line mode works before Git 2.38. Resolve exceptional path names
    // individually so a newline cannot inject a second batch request.
    let mut specs = Vec::new();
    let mut indices = Vec::new();
    for (index, (rev, path)) in requested.iter().copied().enumerate() {
        let mut spec = format!("{rev}:{path}");
        if spec.contains('\n') {
            let entry = tree_record(repo, rev, path)?;
            if entry.is_empty() {
                continue;
            }
            spec = std::str::from_utf8(entry.split(|b| *b == b'\t').next().unwrap_or_default())
                .ok()
                .and_then(|header| header.split_whitespace().nth(2))
                .filter(|oid| valid_sha(oid))
                .ok_or_else(|| FsError::Io("invalid git tree record".into()))?
                .to_owned();
        }
        indices.push(index);
        specs.push(spec);
    }
    let mut offset = 0;
    while offset < specs.len() {
        let mut stream = BlobStream::open(repo, &specs[offset..])
            .ok_or_else(|| FsError::Io("could not start git cat-file".into()))?;
        while offset < specs.len() {
            let blob = stream.read_blob(&specs[offset])?;
            let oversized = blob == Blob::TooLarge;
            result[indices[offset]] = blob;
            offset += 1;
            if oversized || stream.broken {
                break;
            }
        }
        if !stream.broken && result[indices[offset - 1]] != Blob::TooLarge {
            let status = loop {
                if stream._deadline.fired() {
                    return Err(FsError::Io("git cat-file timed out".into()));
                }
                if let Some(status) = stream
                    .tree
                    .try_wait()
                    .map_err(|e| FsError::Io(e.to_string()))?
                {
                    break status;
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            };
            if !status.success() {
                return Err(FsError::Io("git cat-file failed or timed out".into()));
            }
        }
    }
    // Batch mode also prints "missing" for an unknown revision or a
    // missing object in a damaged checkout, even if Git exits successfully.
    // Confirm only negative answers against the pinned tree.
    for (blob, (rev, path)) in result.iter_mut().zip(requested) {
        if *blob == Blob::Missing && rev != EMPTY_TREE {
            let entry = tree_record(repo, rev, path)?;
            if let Some(oid) = gitlink(&entry, path)? {
                *blob = Blob::Bytes(subproject(oid).into_bytes());
            } else if !entry.is_empty() && !entry.starts_with(b"040000 tree ") {
                return Err(FsError::Io(
                    "git could not read a blob named by the tree".into(),
                ));
            }
        }
    }
    Ok(result)
}

/// Reads one path from a git object, bounded by the read cap.
pub fn blob_at(repo: &Path, rev: &str, path: &str) -> Result<Blob, FsError> {
    let [blob] = blobs(repo, [(rev, path)])?;
    Ok(blob)
}

/// Maps a workspace-relative path to the repository-relative path git expects.
pub fn repo_path(workspace: &Path, repo: &Path, rel: &str) -> String {
    let prefix = workspace_prefix(repo, workspace);
    if prefix.is_empty() {
        rel.to_owned()
    } else {
        format!("{prefix}/{rel}")
    }
}

/// The rename rule every comparison shares, for the file list and the diff
/// alike: a rename's old path is followed only when it lies inside the
/// workspace (which can be a subdirectory of its repository), and is then
/// named workspace-relative. A file moved in from outside reads as added, so
/// neither the list nor the diff reads or names a path outside the workspace.
pub fn bounded_rename(workspace: &Path, repo: &Path, old_repo_path: &str) -> Option<String> {
    bounded_old_path(old_repo_path, &workspace_prefix(repo, workspace))
}

fn bounded_old_path(old_repo_path: &str, prefix: &str) -> Option<String> {
    in_scope(old_repo_path, prefix).then(|| workspace_relative(old_repo_path, prefix))
}

/// The old path of a rename in `range`, as `git diff --name-status` sees it.
///
/// The branch review passes one revision (working tree against the merge base);
/// a commit review passes parent and commit.
pub fn renamed_from_range(
    repo: &Path,
    range: &[&str],
    new_path: &str,
) -> Result<Option<String>, FsError> {
    let read_index = read_index_for(repo, range);
    let mut args = vec![
        range_diff(range, read_index.as_ref()),
        "--name-status",
        "-z",
        "--find-renames",
    ];
    args.extend_from_slice(submodule_args(range));
    args.extend_from_slice(range);
    args.push("--");
    let out = run_git_through(repo, read_index.as_ref(), &args)?;
    let parts: Vec<&[u8]> = out.split(|byte| *byte == 0).collect();
    let mut index = 0;
    while index + 2 < parts.len() {
        let code = parts[index]
            .first()
            .map(|byte| *byte as char)
            .unwrap_or(' ');
        if code == 'R' {
            let old = String::from_utf8_lossy(parts[index + 1]).into_owned();
            let new = String::from_utf8_lossy(parts[index + 2]).into_owned();
            if new == new_path {
                return Ok(Some(old));
            }
        }
        index += if code == 'R' || code == 'C' { 3 } else { 2 };
    }
    Ok(None)
}

/// True when the stored commit object names a parent.
///
/// `git rev-parse <sha>^` respects shallow grafts and finds no parent for a
/// shallow boundary, so the raw object is the only way to tell a boundary
/// commit from a root commit.
fn stored_parent_count(repo: &Path, sha: &str) -> Option<usize> {
    let spec = format!("{sha}^{{commit}}");
    let out = run_git_ok(repo, &["cat-file", "-p", &spec])?;
    Some(
        text_of(&out)
            .lines()
            .take_while(|line| !line.is_empty())
            .filter(|line| line.starts_with("parent "))
            .count(),
    )
}

/// The first parent of a commit, or the empty tree for a root commit.
///
/// A shallow clone carries a boundary commit whose parent object is absent. Its
/// stored object still names the parent, so reporting it as a root commit would
/// invent an "everything was added" review. Say what is missing instead.
pub fn first_parent(repo: &Path, sha: &str) -> Result<String, FsError> {
    if let Some(parent) = run_git_ok(
        repo,
        &["rev-parse", "--verify", "--quiet", &format!("{sha}^")],
    )
    .map(|out| text_of(&out))
    .filter(|parent| !parent.is_empty())
    {
        return Ok(parent);
    }
    match stored_parent_count(repo, sha) {
        Some(count) if count > 0 => Err(FsError::Invalid(format!(
            "This commit's parent isn't in this shallow clone, so there is nothing to compare `{sha}` with. Fetch more history and try again."
        ))),
        Some(_) => Ok(EMPTY_TREE.to_owned()),
        None => Err(FsError::Io("could not read the stored commit".into())),
    }
}

/// Git's abbreviated form of a full commit id.
pub fn short_sha(repo: &Path, full: &str) -> String {
    run_git_ok(repo, &["rev-parse", "--short", full])
        .map(|out| text_of(&out))
        .unwrap_or_else(|| full[..7.min(full.len())].to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Counts the bytes the scan actually pulled out of the stream.
    struct CountingReader {
        inner: std::io::Cursor<Vec<u8>>,
        read: std::rc::Rc<std::cell::Cell<usize>>,
    }

    impl Read for CountingReader {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            let read = self.inner.read(buffer)?;
            self.read.set(self.read.get() + read);
            Ok(read)
        }
    }

    /// A repository whose `main` was fetched from each of `remotes`.
    fn repo_with_remotes(remotes: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        let run = |args: &[&str]| git::run(dir.path(), args).expect("git");
        run(&["init", "-b", "feature"]);
        run(&["config", "user.name", "rein test"]);
        run(&["config", "user.email", "test@example.invalid"]);
        run(&["commit", "--allow-empty", "--no-gpg-sign", "-m", "Initial"]);
        for remote in remotes {
            run(&["remote", "add", remote, "https://example.invalid/r.git"]);
            run(&["update-ref", &format!("refs/remotes/{remote}/main"), "HEAD"]);
        }
        dir
    }

    #[test]
    fn a_branch_index_never_parses_an_over_budget_prefix() {
        let dir = repo_with_remotes(&["origin"]);
        let refs = indexed_refs(dir.path(), 1024).unwrap();
        assert!(refs.len() > 10);
        assert!(indexed_refs(dir.path(), refs.len() as u64 - 1).is_err());
        assert_eq!(indexed_refs(dir.path(), refs.len() as u64).unwrap(), refs);
    }

    /// `git remote` lists by name, so `fork` comes before `origin`; a branch
    /// that tracks nothing is still reviewed against `origin` (t3code #42176).
    #[test]
    fn a_review_compares_with_origin_unless_the_branch_tracks_another_remote() {
        let base = |dir: &tempfile::TempDir| default_base_name(dir.path());
        let dir = repo_with_remotes(&["fork", "origin"]);
        assert_eq!(base(&dir).as_deref(), Some("origin/main"));

        git::run(dir.path(), ["config", "branch.feature.remote", "fork"]).expect("track");
        assert_eq!(base(&dir).as_deref(), Some("fork/main"));
        // A local branch as upstream names no remote.
        git::run(dir.path(), ["config", "branch.feature.remote", "."]).expect("track");
        assert_eq!(base(&dir).as_deref(), Some("origin/main"));

        assert_eq!(
            base(&repo_with_remotes(&["upstream"])).as_deref(),
            Some("upstream/main")
        );
        assert_eq!(
            base(&repo_with_remotes(&["team/fork"])).as_deref(),
            Some("team/fork/main")
        );
    }

    #[test]
    fn the_untracked_scan_stops_reading_one_entry_past_the_cap() {
        let total = MAX_DIFF_FILES + 20_000;
        let mut data = Vec::new();
        for index in 0..total {
            data.extend_from_slice(format!("loose/file-{index:05}.txt\0").as_bytes());
        }
        let read = std::rc::Rc::new(std::cell::Cell::new(0));
        let reader = CountingReader {
            inner: std::io::Cursor::new(data.clone()),
            read: std::rc::Rc::clone(&read),
        };

        let (paths, truncated) = take_untracked_paths(reader, "").expect("scan");

        // Reading the whole listing before noticing the cap is the bug this
        // guards: the scan must stop at the first entry past it.
        assert!(
            read.get() < data.len(),
            "the scan read {} of {} bytes instead of stopping at the cap",
            read.get(),
            data.len()
        );
        assert_eq!(paths.len(), MAX_DIFF_FILES);
        assert!(truncated);
    }

    #[test]
    fn the_untracked_scan_counts_only_paths_inside_the_workspace() {
        let mut data = Vec::new();
        for path in ["sub/a.txt", "other/b.txt", "sub/c.txt"] {
            data.extend_from_slice(format!("{path}\0").as_bytes());
        }
        let reader = std::io::Cursor::new(data);
        let (paths, truncated) = take_untracked_paths(reader, "sub").expect("scan");
        assert_eq!(paths, vec!["sub/a.txt".to_owned(), "sub/c.txt".to_owned()]);
        assert!(!truncated);
    }

    #[test]
    fn the_untracked_cap_counts_only_paths_inside_the_workspace() {
        // A workspace below the repository root sees a listing full of paths
        // it will never show. Those are skipped, so the scan keeps reading
        // until it has one entry past the cap that is actually in scope.
        let mut data = Vec::new();
        for index in 0..500 {
            data.extend_from_slice(format!("other/build-{index:05}.o\0").as_bytes());
        }
        for index in 0..=MAX_DIFF_FILES {
            data.extend_from_slice(format!("sub/file-{index:05}.txt\0").as_bytes());
        }
        let reader = std::io::Cursor::new(data);
        let (paths, truncated) = take_untracked_paths(reader, "sub").expect("scan");
        assert_eq!(paths.len(), MAX_DIFF_FILES);
        assert!(paths.iter().all(|path| path.starts_with("sub/")));
        assert!(truncated);
    }

    #[cfg(unix)]
    #[test]
    fn a_listing_that_ended_by_itself_is_not_killed() {
        use std::process::{Command, Stdio};

        // Stands in for git: writes its list, closes stdout, then takes a
        // moment to exit. Killing it in that gap would report a signal death
        // for a listing that was already complete.
        let mut tree = ChildTree::spawn(
            Command::new("sh")
                .arg("-c")
                .arg("printf 'a\\000b\\000'; exec 1>&-; sleep 0.2; exit 0")
                .stdin(Stdio::null())
                .stdout(Stdio::piped()),
            Command::spawn,
        )
        .expect("spawn a stand-in for git");
        let stdout = tree.child().stdout.take().expect("stdout");
        let (paths, truncated) = take_untracked_paths(stdout, "").expect("scan");
        assert_eq!(paths, vec!["a".to_owned(), "b".to_owned()]);
        assert!(!truncated);

        let status = finish_listing(&mut tree, truncated).expect("reap");
        assert!(
            status.success(),
            "a listing that closed its own stdout was killed: {status:?}"
        );
    }

    /// Points this thread's git at a script that never answers, with a short
    /// review deadline, for the length of `body`.
    #[cfg(unix)]
    fn with_hung_git<T>(body: impl FnOnce(&Path) -> T) -> T {
        use std::io::Write as _;
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("dir");
        let program = dir.path().join("hung-git");
        {
            let mut file = std::fs::File::create(&program).expect("script");
            file.write_all(b"#!/bin/sh\nexec sleep 30\n")
                .expect("write");
            file.sync_all().expect("sync");
        }
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        git::GIT_PROGRAM.with(|slot| *slot.borrow_mut() = Some(program));
        REVIEW_LIMIT.with(|limit| limit.set(Some(Duration::from_millis(200))));
        let out = body(dir.path());
        REVIEW_LIMIT.with(|limit| limit.set(None));
        git::GIT_PROGRAM.with(|slot| *slot.borrow_mut() = None);
        out
    }

    #[cfg(unix)]
    #[test]
    fn every_review_git_call_ends_at_its_deadline() {
        with_hung_git(|dir| {
            let started = std::time::Instant::now();
            let error = run_git(dir, &["rev-parse", "HEAD"]).expect_err("no answer");
            assert!(format!("{error:?}").contains("took too long"), "{error:?}");
            assert_eq!(run_git_ok(dir, &["rev-parse", "HEAD"]), None);
            assert_eq!(cat_file_batch(dir, "--batch-check", &["HEAD"]), None);
            assert!(blob_at(dir, "HEAD", "a").is_err());
            let mut stream = BlobStream::open(dir, &["HEAD:a".to_owned()]).expect("spawned");
            assert_eq!(stream.next(), None, "the stream ends at its deadline");
            drop(stream);
            let listing = untracked_changes(dir, "").expect_err("cut at the deadline");
            assert!(
                format!("{listing:?}").contains("took too long"),
                "{listing:?}"
            );
            let elapsed = started.elapsed();
            assert!(elapsed < Duration::from_secs(10), "took {elapsed:?}");
        });
    }

    #[test]
    fn branch_names_and_shas_are_validated_before_git_sees_them() {
        assert!(valid_base_name("main"));
        assert!(valid_base_name("origin/feature-x"));
        assert!(!valid_base_name("--output=/tmp/x"));
        assert!(!valid_base_name("-D"));
        assert!(!valid_base_name("a..b"));
        assert!(!valid_base_name("main "));
        assert!(valid_sha("1a2b3c4"));
        assert!(valid_sha("0123456789abcdef0123456789abcdef01234567"));
        assert!(!valid_sha("--help"));
        assert!(!valid_sha("zzzzzz"));
        assert!(!valid_sha("abc"));
    }

    #[test]
    fn status_letters_map_to_the_file_badge() {
        assert_eq!(status_for('A'), Some(GitFileStatus::Added));
        assert_eq!(status_for('M'), Some(GitFileStatus::Modified));
        assert_eq!(status_for('R'), Some(GitFileStatus::Renamed));
        assert_eq!(status_for('?'), None);
    }

    fn plain_git(repo: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .expect("git");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    /// The branch review reads the working tree through plumbing and a
    /// private index (ADR-207): it never writes the checkout's index, and it
    /// lists what porcelain `git diff` listed (a staged rename with an edit,
    /// a CRLF checkout of an LF blob, touched but unchanged files, deletions).
    #[test]
    fn the_branch_review_matches_porcelain_and_never_writes_the_index() {
        let dir = tempfile::tempdir().expect("dir");
        let repo = dir.path();
        plain_git(repo, &["init", "-q", "-b", "main"]);
        plain_git(repo, &["config", "user.name", "rein test"]);
        plain_git(repo, &["config", "user.email", "test@example.invalid"]);
        plain_git(repo, &["config", "commit.gpgsign", "false"]);
        let write = |name: &str, text: &str| {
            let path = repo.join(name);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
            std::fs::write(path, text).expect("write");
        };
        let touch = |name: &str| {
            std::fs::File::options()
                .write(true)
                .open(repo.join(name))
                .expect("open")
                .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000))
                .expect("mtime");
        };
        write(".gitattributes", "*.txt text=auto\n");
        let body: String = (0..40).map(|n| format!("line {n}\n")).collect();
        write("moved.txt", &body);
        write("crlf.txt", "one\ntwo\n");
        write("same.txt", "same\n");
        write("docs/edit.txt", "before\n");
        write("gone.txt", "gone\n");
        plain_git(repo, &["add", "."]);
        plain_git(repo, &["commit", "-q", "-m", "init"]);
        let base = plain_git(repo, &["rev-parse", "HEAD"]);

        plain_git(repo, &["mv", "moved.txt", "renamed.txt"]);
        write("renamed.txt", &format!("{body}one more\n"));
        write("crlf.txt", "one\r\ntwo\r\n");
        touch("crlf.txt");
        touch("same.txt");
        write("docs/edit.txt", "after\n");
        std::fs::remove_file(repo.join("gone.txt")).expect("remove");
        git::hold_swaps(repo);
        let index = repo.join(".git/index");
        let before = std::fs::read(&index).expect("index");
        let range = [base.as_str()];

        let mut listed: Vec<(String, String, Option<String>)> = tracked_changes(repo, &range, "")
            .expect("changes")
            .into_iter()
            .map(|change| (change.path, format!("{:?}", change.status), change.old_path))
            .collect();
        listed.sort();
        let exact = {
            let read = read_index_for(repo, &range);
            assert!(read.is_some(), "no private index");
            num_stat(repo, &range, false, read.as_ref()).expect("numstat")
        };
        let renamed = renamed_from_range(repo, &range, "renamed.txt").unwrap();
        assert_eq!(
            std::fs::read(&index).expect("index"),
            before,
            "the branch review wrote the index"
        );

        // Porcelain last: it rewrites the index.
        let mut porcelain: Vec<(String, String, Option<String>)> = name_status(repo, &range, None)
            .expect("porcelain")
            .into_iter()
            .map(|(path, status, old)| (path, format!("{status:?}"), old))
            .collect();
        porcelain.sort();
        assert_eq!(listed, porcelain);
        assert_eq!(
            exact,
            num_stat(repo, &range, false, None).expect("porcelain numstat")
        );
        assert_eq!(renamed.as_deref(), Some("moved.txt"));
        let paths: Vec<&str> = listed.iter().map(|(path, ..)| path.as_str()).collect();
        assert_eq!(paths, ["docs/edit.txt", "gone.txt", "renamed.txt"]);
    }

    #[cfg(unix)]
    #[test]
    fn git_without_batch_z_reads_even_a_path_with_newlines() {
        use std::os::unix::fs::PermissionsExt;
        let dir = review_repo();
        let repo = dir.path();
        let path = "odd\nHEAD:other";
        std::fs::write(repo.join(path), "text").unwrap();
        plain_git(repo, &["add", "."]);
        plain_git(repo, &["commit", "-qm", "one"]);
        let fake = repo.join("older");
        std::fs::write(&fake,"#!/bin/sh\ncase \" $* \" in *' cat-file --batch -z '*) exit 129;; esac\nexec git \"$@\"\n").unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        git::network_unix_tests::with_git(fake, || {
            assert_eq!(
                blobs(repo, [("HEAD", path), ("HEAD", "other")]).unwrap(),
                [Blob::Bytes(b"text".to_vec()), Blob::Missing]
            );
        });
    }

    #[test]
    fn a_directory_replaced_by_a_file_has_no_before_blob() {
        let dir = review_repo();
        let repo = dir.path();
        std::fs::create_dir(repo.join("item")).unwrap();
        std::fs::write(repo.join("item/child"), "nested").unwrap();
        plain_git(repo, &["add", "."]);
        plain_git(repo, &["commit", "-qm", "directory"]);
        std::fs::remove_dir_all(repo.join("item")).unwrap();
        std::fs::write(repo.join("item"), "flat").unwrap();
        plain_git(repo, &["add", "-A"]);
        plain_git(repo, &["commit", "-qm", "file"]);
        assert_eq!(
            blobs(repo, [("HEAD^", "item"), ("HEAD", "item")]).unwrap(),
            [Blob::Missing, Blob::Bytes(b"flat".to_vec())]
        );
    }

    #[test]
    fn one_batch_reads_both_sides_and_only_an_explicit_miss_is_absent() {
        let dir = review_repo();
        let repo = dir.path();
        std::fs::write(repo.join("small"), "old").unwrap();
        std::fs::write(repo.join("big"), vec![0; MAX_READ_BYTES as usize + 1]).unwrap();
        plain_git(repo, &["add", "."]);
        plain_git(repo, &["commit", "-qm", "one"]);
        let pinned = head(repo).unwrap().unwrap();
        std::fs::write(repo.join("small"), "new").unwrap();
        plain_git(repo, &["commit", "-qam", "two"]);
        let before = git::spawns_under(repo);
        assert_eq!(
            blobs(repo, [(&pinned, "small"), ("HEAD", "small")]).unwrap(),
            [Blob::Bytes(b"old".to_vec()), Blob::Bytes(b"new".to_vec())]
        );
        assert_eq!(git::spawns_under(repo) - before, 1);
        assert_eq!(blob_at(repo, "HEAD", "big").unwrap(), Blob::TooLarge);
        assert_eq!(blob_at(repo, "HEAD", "missing").unwrap(), Blob::Missing);
        assert!(blob_at(repo, "1234567890abcdef", "small").is_err());
    }

    fn review_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("dir");
        let repo = dir.path();
        plain_git(repo, &["init", "-q", "-b", "main"]);
        plain_git(repo, &["config", "user.name", "rein test"]);
        plain_git(repo, &["config", "user.email", "test@example.invalid"]);
        plain_git(repo, &["config", "commit.gpgsign", "false"]);
        dir
    }

    fn listed_paths(repo: &Path, range: &[&str]) -> Vec<String> {
        let mut paths: Vec<String> = tracked_changes(repo, range, "")
            .expect("changes")
            .into_iter()
            .map(|change| change.path)
            .collect();
        paths.sort();
        paths
    }

    /// Numstat separates its fields with tabs, and a path may hold one: a
    /// modified `tab<TAB>file` is keyed by its whole name, so the branch
    /// review keeps it.
    #[cfg(unix)]
    #[test]
    fn a_modified_file_with_a_tab_in_its_name_is_listed() {
        let dir = review_repo();
        let repo = dir.path();
        std::fs::write(repo.join("tab\tfile"), "one\n").expect("write");
        plain_git(repo, &["add", "."]);
        plain_git(repo, &["commit", "-q", "-m", "init"]);
        let base = plain_git(repo, &["rev-parse", "HEAD"]);
        std::fs::write(repo.join("tab\tfile"), "two\n").expect("write");
        git::hold_swaps(repo);

        assert_eq!(listed_paths(repo, &[base.as_str()]), ["tab\tfile"]);
        let counts = num_stat(repo, &[base.as_str()], false, None).expect("numstat");
        assert_eq!(counts.get("tab\tfile"), Some(&(1, 1, false)));
    }

    #[cfg(unix)]
    #[test]
    fn both_gitlink_batch_formats_leave_the_next_blob_aligned() {
        use std::os::unix::fs::PermissionsExt;
        let dir = review_repo();
        let repo = dir.path();
        let oid = "a".repeat(40);
        plain_git(
            repo,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                "160000",
                &oid,
                "nested",
            ],
        );
        plain_git(repo, &["commit", "-m", "Gitlink"]);
        for line in ["HEAD:nested missing".to_owned(), format!("{oid} submodule")] {
            let fake = repo.join("mock-git");
            std::fs::write(&fake,format!("#!/bin/sh\ncase \" $* \" in *' cat-file '*) cat >/dev/null; printf '{line}\n{oid} blob 2\nok\n';; *) exec git \"$@\";; esac\n")).unwrap();
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
            git::GIT_PROGRAM.with(|slot| *slot.borrow_mut() = Some(fake));
            let result = blobs(repo, [("HEAD", "nested"), ("HEAD", "other")]);
            git::GIT_PROGRAM.with(|slot| *slot.borrow_mut() = None);
            assert_eq!(
                result.unwrap(),
                [
                    Blob::Bytes(subproject(&oid).into_bytes()),
                    Blob::Bytes(b"ok".to_vec())
                ]
            );
        }
    }

    #[test]
    fn the_branch_review_keeps_recorded_submodule_changes() {
        let dir = review_repo();
        let repo = dir.path();
        let nested = repo.join("nested");
        std::fs::create_dir(&nested).expect("nested");
        plain_git(&nested, &["init", "-q"]);
        plain_git(&nested, &["config", "user.name", "rein test"]);
        plain_git(&nested, &["config", "user.email", "test@example.invalid"]);
        plain_git(&nested, &["config", "commit.gpgsign", "false"]);
        std::fs::write(nested.join("n.txt"), "one\n").expect("write");
        plain_git(&nested, &["add", "."]);
        plain_git(&nested, &["commit", "-q", "-m", "one"]);
        std::fs::write(repo.join("a.txt"), "a\n").expect("write");
        plain_git(repo, &["add", "."]);
        plain_git(repo, &["commit", "-q", "-m", "init"]);
        let base = plain_git(repo, &["rev-parse", "HEAD"]);
        let first = plain_git(&nested, &["rev-parse", "HEAD"]);
        std::fs::write(nested.join("n.txt"), "two\n").expect("write");
        plain_git(&nested, &["commit", "-q", "-a", "-m", "two"]);
        std::fs::write(repo.join("a.txt"), "changed\n").expect("write");
        git::hold_swaps(repo);
        let range = [base.as_str()];
        let porcelain = |repo: &Path| {
            let mut paths: Vec<String> = name_status(repo, &range, None)
                .expect("porcelain")
                .into_iter()
                .map(|(path, ..)| path)
                .collect();
            paths.sort();
            paths
        };

        assert_eq!(listed_paths(repo, &range), ["a.txt", "nested"]);
        plain_git(repo, &["config", "diff.ignoreSubmodules", "all"]);
        let listed = listed_paths(repo, &range);
        assert_eq!(listed, porcelain(repo));
        assert_eq!(listed, ["a.txt", "nested"]);
        let second = plain_git(&nested, &["rev-parse", "HEAD"]);
        let data = tempfile::tempdir().unwrap();
        let service = crate::fs::FsService::new(data.path()).unwrap();
        let root = service.allow_root(repo).unwrap();
        let review = |against| {
            let diff = service
                .diff(root.to_str().unwrap(), "nested", &against)
                .unwrap();
            assert_eq!(diff.before, Some(format!("Subproject commit {first}\n")));
            assert_eq!(diff.after, Some(format!("Subproject commit {second}\n")));
        };
        review(rein_protocol::DiffAgainst::Head);
        review(rein_protocol::DiffAgainst::Base {
            base: Some("main".into()),
        });
        plain_git(repo, &["add", "nested"]);
        plain_git(repo, &["commit", "-m", "Update submodule"]);
        let sha = plain_git(repo, &["rev-parse", "HEAD"]);
        review(rein_protocol::DiffAgainst::Commit { sha });
        // Also cover a commit object present in the parent repository.
        plain_git(
            repo,
            &["update-index", "--cacheinfo", "160000", &base, "nested"],
        );
        plain_git(repo, &["commit", "-m", "Known commit"]);
        assert_eq!(
            blob_at(repo, "HEAD", "nested").unwrap(),
            Blob::Bytes(subproject(&base).into_bytes())
        );
        assert_eq!(listed_paths(repo, &[base.as_str(), "HEAD"]), ["nested"]);
    }
}
