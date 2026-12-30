//! Git actions for a thread: status, commit, push and the input a model needs
//! to write a commit message or pull request.
//!
//! Every command runs `git` on the host in the thread's workspace. Nothing is
//! inferred: branch, upstream, counts, paths and in-progress operations are
//! git's own answers, and a failure is reported with git's message (or the
//! tail of a hook's output) rather than guessed.
//!
//! Safety rules that hold for every call here:
//!
//! - user text is never a git option: commit messages travel as the value of
//!   `-m`, and paths are validated as workspace-relative, then passed after
//!   `--` with literal pathspec parsing, so a name like `--amend` or `:(top)`
//!   is only ever a path;
//! - the real commit and push run hooks (`--no-verify` is never passed to
//!   them), and a hook's failure is shown; the read-only check that runs
//!   before opening a pull request skips hooks and submodule recursion, so it
//!   has no side effects and cannot block or slow the open;
//! - a push is never forced.

use crate::process_tree::Cancel;
use std::collections::{BTreeSet, HashSet};
use std::ops::Bound;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rein_protocol::{
    ForgeRepoRef, GitChangeSet, GitCommitResult, GitOperation, GitPrCandidate, GitPushResult,
    GitPushTarget, GitRename, GitTarget, GitThreadStatus, MAX_GIT_PATHS, ProtoError,
    ProtoErrorCode, ThreadId,
};

use crate::coalesce::Coalescer;
use crate::threads::ThreadManager;
use crate::worktrees::git;

/// Deadline for one status read.
const STATUS_TIMEOUT: Duration = Duration::from_secs(30);
/// The only bound on a commit request, from its start until the commit has
/// landed: `git add` runs LFS and other clean filters, `git commit` the
/// project's pre-commit and commit-msg hooks (a test suite, lint-staged),
/// which take as long as they take. One budget is shared by the reads, the
/// staging, the commit and their lock retries, so the whole request fits the
/// app's wait (`COMMIT_TIMEOUT_MS`, a little more for the result reads after
/// the commit). A leak guard, not a deadline (ADR-208).
const COMMIT_TIMEOUT: Duration = crate::process_tree::LONG_WRITE_CEILING;

#[cfg(test)]
thread_local! {
    /// Test-only: [`COMMIT_TIMEOUT`] for commits on this thread.
    static COMMIT_BUDGET: std::cell::Cell<Option<Duration>> =
        const { std::cell::Cell::new(None) };
}

/// The deadline every step of one commit request shares (ADR-208).
struct CommitBudget {
    limit: Duration,
    deadline: std::time::Instant,
}

impl CommitBudget {
    /// Starts now, with [`COMMIT_TIMEOUT`] (or a test's shorter budget).
    fn start() -> Self {
        #[cfg(test)]
        let limit = COMMIT_BUDGET
            .with(std::cell::Cell::get)
            .unwrap_or(COMMIT_TIMEOUT);
        #[cfg(not(test))]
        let limit = COMMIT_TIMEOUT;
        Self {
            limit,
            deadline: std::time::Instant::now() + limit,
        }
    }

    /// The time left for a write, or the budget's error once none is.
    fn left(&self) -> Result<Duration, GitActionError> {
        let left = self
            .deadline
            .saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return Err(self.spent());
        }
        Ok(left)
    }

    /// A read's limit: its usual one, never past the budget.
    fn read(&self) -> Result<Duration, GitActionError> {
        self.left().map(|left| left.min(STATUS_TIMEOUT))
    }

    /// A read's failure: the budget's own error when the read timed out
    /// because the budget ran out, git's otherwise.
    fn read_error(&self, error: String) -> GitActionError {
        if git::timed_out(&error) && self.left().is_err() {
            self.spent()
        } else {
            GitActionError::Git(error)
        }
    }

    /// The error of a commit that ran out of its budget.
    fn spent(&self) -> GitActionError {
        GitActionError::Git(format!(
            "git timed out after {}s (the commit's hooks and filters included)",
            self.limit.as_secs()
        ))
    }
}
/// A remote can have a local pre-push hook as long as a commit's.
const PUSH_TIMEOUT: Duration = crate::process_tree::LONG_WRITE_CEILING;
const PR_LOOKUP_TIMEOUT: Duration = Duration::from_secs(30);
/// Opening a PR retains its own bounded forge wait even after a long hook.
pub(crate) const PR_FORGE_RESERVE: Duration = Duration::from_secs(220);
/// Lookup, one real push, and the forge request (ADR-311).
pub const OPEN_PR_BUDGET: Duration = PR_LOOKUP_TIMEOUT
    .saturating_add(PUSH_TIMEOUT)
    .saturating_add(PR_FORGE_RESERVE);
/// Deadline for the reads that build model input.
const INPUT_TIMEOUT: Duration = Duration::from_secs(60);
/// Longest commit message the daemon accepts.
const MESSAGE_MAX_CHARS: usize = 20_000;
/// How much of a git or hook failure is quoted back.
const ERROR_TAIL_CHARS: usize = 2_000;
/// Longest diff sent to a model.
const DIFF_MAX_CHARS: usize = 12_000;
/// Longest commit list sent to a model.
const COMMITS_MAX_CHARS: usize = 8_000;
/// Longest diff stat sent to a model.
const DIFF_STAT_MAX_CHARS: usize = 4_000;
/// How many recent subjects are offered for a commit message.
const RECENT_SUBJECTS: usize = 20;
/// Longest recent subject kept.
const SUBJECT_MAX_CHARS: usize = 120;
/// The empty tree's object id in a SHA-1 repository: the commit a diff starts
/// from in a repository that has no commits yet.
const SHA1_EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
/// The empty tree's object id in a SHA-256 repository.
const SHA256_EMPTY_TREE: &str = "6ef19b41225c5369f1c104d45d8d85efa9b057b53b14b4b9b939dd74decc5321";
/// A path that always reads as an empty file, for `git hash-object`.
#[cfg(not(windows))]
const EMPTY_FILE: &str = "/dev/null";
#[cfg(windows)]
const EMPTY_FILE: &str = "NUL";

/// One deadline shared by the lookup, the push and the forge request that
/// open a pull request, so no step can push the whole request past the
/// budget the client waits for.
#[derive(Clone, Copy, Debug)]
pub struct Deadline {
    at: Instant,
    legacy: bool,
}

impl Deadline {
    /// A deadline `budget` from now.
    pub fn after(budget: Duration) -> Self {
        Self {
            at: Instant::now() + budget,
            legacy: false,
        }
    }

    /// Older dialogs wait 200 seconds for a push, 240 for a PR.
    pub(crate) fn for_client(long_push: bool, pr: bool) -> Self {
        let budget = match (long_push, pr) {
            (false, false) => Duration::from_secs(180),
            (false, true) => Duration::from_secs(220),
            (true, false) => PUSH_TIMEOUT,
            (true, true) => OPEN_PR_BUDGET,
        };
        Self {
            legacy: !long_push,
            ..Self::after(budget)
        }
    }

    /// Time left, never negative.
    pub fn remaining(&self) -> Duration {
        self.at.saturating_duration_since(Instant::now())
    }

    /// Time one step may use: its own cap, or what is left when that is less.
    pub fn step(&self, cap: Duration) -> Duration {
        cap.min(self.remaining())
    }
}

/// What a pre-pull-request push may use: the budget left after the lookup cap
/// and the forge reserve, and never what would eat the forge's own time.
fn pr_push_budget(deadline: &Deadline) -> Duration {
    if deadline.legacy {
        return Duration::from_secs(160)
            .min(deadline.remaining().saturating_sub(Duration::from_secs(30)));
    }
    let cap = OPEN_PR_BUDGET
        .saturating_sub(PR_LOOKUP_TIMEOUT)
        .saturating_sub(PR_FORGE_RESERVE);
    cap.min(deadline.remaining().saturating_sub(PR_FORGE_RESERVE))
}

/// A git action failure at the daemon boundary.
#[derive(Clone, Debug, thiserror::Error)]
pub enum GitActionError {
    /// The request cannot be carried out as asked.
    #[error("{0}")]
    InvalidRequest(String),
    /// The repository is in a state that conflicts with the request.
    #[error("{0}")]
    Conflict(String),
    /// The remote rejected the credential.
    #[error("{0}")]
    Unauthorized(String),
    /// Git started publishing but could not confirm the remote result.
    #[error("{0}")]
    PushUnconfirmed(String),
    /// Git timed out inside commit, possibly after updating the branch.
    #[error("{0}")]
    CommitUnconfirmed(String),
    /// A git command failed.
    #[error("{0}")]
    Git(String),
    /// A local read, write or thread lookup failed.
    #[error("{0}")]
    Local(String),
    /// Another git process holds a lock this write needs, and still did after
    /// a few short retries, or changed a ref this write was updating
    /// (ADR-194). rein never deletes a lock: it is usually an agent's git that
    /// is still running.
    #[error("{}", locked_message(.path, *.ref_changed))]
    Locked {
        /// The lock file git named (`…/index.lock`, `.git/config.lock`), or
        /// the ref when `ref_changed`.
        path: String,
        /// Another git moved the ref meanwhile; no lock file is held.
        ref_changed: bool,
    },
}

/// [`GitActionError::Locked`]'s message: a held lock file, or a ref another
/// git changed. Neither tells anyone to delete anything.
fn locked_message(path: &str, ref_changed: bool) -> String {
    if ref_changed {
        format!(
            "Another git process changed {path} at the same time. Check the workspace, then try again."
        )
    } else {
        format!(
            "Another git process is using this repository: it holds {path}. Wait for it to finish, then try again."
        )
    }
}

impl GitActionError {
    /// Maps the failure onto the protocol error class and a user hint.
    pub fn into_proto(self) -> ProtoError {
        let (code, hint) = match &self {
            Self::InvalidRequest(_) => (
                ProtoErrorCode::InvalidRequest,
                "Fix the field the message names and try again.",
            ),
            Self::Conflict(_) => (
                ProtoErrorCode::Conflict,
                "Finish or abort the operation in the workspace, then try again.",
            ),
            Self::Unauthorized(_) => (
                ProtoErrorCode::Unauthorized,
                "Sign in to the git remote in a terminal, then push again.",
            ),
            Self::PushUnconfirmed(_) => (
                ProtoErrorCode::DeliveryUnclear,
                "Check the remote branch before trying again.",
            ),
            Self::CommitUnconfirmed(_) => (
                ProtoErrorCode::DeliveryUnclear,
                "Check the latest commit before trying again.",
            ),
            Self::Git(_) => (
                ProtoErrorCode::Internal,
                "Read the git message above, fix it in the workspace and try again.",
            ),
            Self::Local(_) => (
                ProtoErrorCode::Internal,
                "Check the workspace path and the daemon log.",
            ),
            Self::Locked {
                ref_changed: false, ..
            } => (
                ProtoErrorCode::Conflict,
                "Wait for the other git process to finish, then try again.",
            ),
            Self::Locked {
                ref_changed: true, ..
            } => (
                ProtoErrorCode::Conflict,
                "Check the workspace, then try again.",
            ),
        };
        ProtoError::new(code, self.to_string(), hint)
    }
}

impl GitActionError {
    /// The same failure with one more sentence about what it left behind.
    fn with_note(self, note: &str) -> Self {
        let add = |message: String| format!("{message}\n{note}");
        match self {
            Self::InvalidRequest(message) => Self::InvalidRequest(add(message)),
            Self::Conflict(message) => Self::Conflict(add(message)),
            Self::Unauthorized(message) => Self::Unauthorized(add(message)),
            Self::PushUnconfirmed(message) => Self::PushUnconfirmed(add(message)),
            Self::CommitUnconfirmed(message) => Self::CommitUnconfirmed(add(message)),
            Self::Git(message) => Self::Git(add(message)),
            Self::Local(message) => Self::Local(add(message)),
            Self::Locked { .. } => Self::Conflict(add(self.to_string())),
        }
    }
}

impl From<GitActionError> for ProtoError {
    fn from(error: GitActionError) -> Self {
        error.into_proto()
    }
}

/// What a commit-message request sends to a model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitInput {
    /// The diff that would be committed, already capped.
    pub diff: String,
    /// Recent commit subjects, newest first.
    pub recent_subjects: Vec<String>,
}

/// What a pull request request sends to a model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestInput {
    /// Commit subjects and bodies on the branch, already capped.
    pub commits: String,
    /// `git diff --stat` for the branch against its base, already capped.
    pub diff_stat: String,
    /// The branch the range was taken against.
    pub base: String,
    /// Commit subjects on the branch, newest first, for a plain fallback.
    pub subjects: Vec<String>,
}

impl PullRequestInput {
    /// A plain title and body from the commits, for when no model can write
    /// them (see [`fallback`]).
    pub fn fallback_text(&self, thread_title: &str) -> (String, String) {
        fallback::pull_request(&self.subjects, &self.diff_stat, thread_title)
    }
}

/// Git needs the thread's current checkout, harness or title, never its log.
pub(crate) async fn thread_info(
    manager: &ThreadManager,
    thread_id: &ThreadId,
) -> Result<crate::journal::ThreadMeta, crate::threads::ManagerError> {
    manager.thread_meta(thread_id).await.ok_or_else(|| {
        crate::threads::ManagerError::NotFound(format!("thread {thread_id} does not exist"))
    })
}

/// The workspace of a thread, refusing a path git could not use.
pub async fn workspace(
    manager: &Arc<ThreadManager>,
    thread_id: &ThreadId,
) -> Result<PathBuf, GitActionError> {
    let meta = thread_info(manager, thread_id)
        .await
        .map_err(|error| GitActionError::Local(error.to_string()))?;
    let path = PathBuf::from(meta.workspace_path);
    if !tokio::fs::metadata(&path)
        .await
        .is_ok_and(|metadata| metadata.is_dir())
    {
        return Err(GitActionError::Local(format!(
            "the thread workspace {} is not a directory on this host",
            path.display()
        )));
    }
    Ok(path)
}

/// Reads a thread workspace's git state.
pub async fn status(
    manager: &Arc<ThreadManager>,
    thread_id: &ThreadId,
) -> Result<GitThreadStatus, GitActionError> {
    let workspace = workspace(manager, thread_id).await?;
    reads::read(true, move || passive_status(&workspace)).await
}

/// What naming a status's push target needs: the forge host table, and
/// whether Settings → Labs → **Open fork pull requests in the main project**
/// is on (only then are fork candidates and unknown counts reported).
#[derive(Clone)]
pub struct RepoNaming {
    /// Hosts that name forge repositories.
    pub hosts: rein_forge::ForgeHosts,
    /// The fork Labs switch.
    pub fork_prs: bool,
    /// The prefix this computer gives a new thread's branch, for the branch
    /// a status suggests ([`suggest_branch`]).
    pub branch_prefix: String,
}

/// [`status`] with the push target's forge repository named, from the
/// forge host table. A thread whose worktree was removed answers how it can
/// come back instead (ADR-264).
pub async fn status_with_repo(
    manager: &Arc<ThreadManager>,
    thread_id: &ThreadId,
    naming: RepoNaming,
) -> Result<GitThreadStatus, GitActionError> {
    if let Some(missing) = manager.missing_worktree(thread_id).await {
        return Ok(GitThreadStatus {
            missing_worktree: Some(missing),
            setup_held: manager.setup_held(thread_id).await,
            ..GitThreadStatus::default()
        });
    }
    let workspace = workspace(manager, thread_id).await?;
    status_for(manager, thread_id, workspace, naming).await
}

/// A fresh, named status of `workspace` with a branch suggested for the
/// thread. The read is shared between the checkout's threads; the suggestion,
/// from this thread's title, is not.
async fn status_for(
    manager: &Arc<ThreadManager>,
    thread_id: &ThreadId,
    workspace: PathBuf,
    naming: RepoNaming,
) -> Result<GitThreadStatus, GitActionError> {
    let prefix = naming.branch_prefix.clone();
    let mut status = status_coalesced(workspace.clone(), naming).await?;
    status.setup_held = manager.setup_held(thread_id).await;
    let title = manager
        .thread_summary(thread_id)
        .await
        .map(|summary| summary.title)
        .unwrap_or_default();
    reads::read(true, move || {
        status.suggested_branch = suggest_branch(&workspace, &status, &prefix, &title);
        Ok(status)
    })
    .await
}

/// A free name for a branch to leave the default branch on: the pull request
/// a push to that branch would skip needs one. `None` anywhere else, so a
/// status on a feature branch costs nothing more.
fn suggest_branch(
    workspace: &Path,
    status: &GitThreadStatus,
    prefix: &str,
    title: &str,
) -> Option<String> {
    let branch = status.branch.as_deref()?;
    let target = status.push_target.as_ref()?;
    let on_default = target.counts_unknown
        || target.default_branch.as_deref() == Some(branch)
        || status.default_branch.as_deref() == Some(branch);
    if !on_default || status.operation.is_some() {
        return None;
    }
    let remote = format!("refs/remotes/{}/", target.remote);
    let refs = git_opt(
        workspace,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/heads/",
            &remote,
        ],
        STATUS_TIMEOUT,
    )?;
    // A name only the remote has is taken too: a push would land on it.
    let taken = refs
        .lines()
        .filter_map(|name| {
            name.strip_prefix("refs/heads/")
                .or_else(|| name.strip_prefix(&remote))
        })
        .collect();
    crate::worktrees::create::suggested_branch(prefix, title, &taken)
}

/// Refuses to move a checkout's files while a turn runs in it: an agent there
/// would go on from files it has not seen. `except` is a thread whose own
/// turn does not count. A turn that starts right after this is not covered.
pub(crate) async fn refuse_busy_checkout(
    manager: &ThreadManager,
    workspace: &Path,
    except: Option<&ThreadId>,
    then: &'static str,
) -> Result<(), GitActionError> {
    // Damaged records reserve paths for cleanup, but cannot run a turn.
    let running = manager.running_workspaces(except).await;
    let manager = manager.clone();
    let workspace = workspace.to_path_buf();
    blocking(move || {
        if let Some(reason) = manager.restore_problem(&workspace) {
            return Err(GitActionError::Conflict(reason));
        }
        if running.is_empty() {
            return Ok(());
        }
        // A held folder can be a sibling of this one in the same checkout.
        // Name that restore even when the two paths don't overlap directly.
        let checkout = |path: &Path| git::toplevel_within(path, STATUS_TIMEOUT);
        if let Some(here) = checkout(&workspace) {
            for path in &running {
                let path = Path::new(path);
                if checkout(path).as_ref() == Some(&here) {
                    let reason = manager.restore_problem(path).unwrap_or_else(|| format!(
                        "an agent is working in this checkout; wait for its turn to end, then {then}"
                    ));
                    return Err(GitActionError::Conflict(reason));
                }
            }
        }
        Ok(())
    })
    .await
}

/// Fetches what a status counts against, when that is due, and reads the
/// status again. A fetch that fails is not an error: the status then says
/// what git last knew, as it always did.
pub async fn fetch(
    manager: &Arc<ThreadManager>,
    thread_id: &ThreadId,
    naming: RepoNaming,
) -> Result<GitThreadStatus, GitActionError> {
    let workspace = workspace(manager, thread_id).await?;
    let dir = workspace.clone();
    blocking(move || {
        fetch_when_due(&dir);
        Ok(())
    })
    .await?;
    status_for(manager, thread_id, workspace, naming).await
}

/// Fast-forwards the current branch to the remote branch it is pushed to.
///
/// With `expect`, nothing is fetched or moved unless the workspace still
/// matches it.
pub async fn pull(
    manager: &Arc<ThreadManager>,
    thread_id: &ThreadId,
    expect: Option<GitTarget>,
    naming: RepoNaming,
) -> Result<GitThreadStatus, GitActionError> {
    let workspace = workspace(manager, thread_id).await?;
    refuse_busy_checkout(manager, &workspace, None, "pull again").await?;
    let dir = workspace.clone();
    blocking(move || pull_blocking(&dir, expect.as_ref())).await?;
    status_for(manager, thread_id, workspace, naming).await
}

/// Switches the workspace to a new branch at `HEAD`, keeping the index and
/// the files.
///
/// With `expect`, nothing changes unless the workspace still matches it.
pub async fn create_branch(
    manager: &Arc<ThreadManager>,
    thread_id: &ThreadId,
    name: String,
    expect: Option<GitTarget>,
    naming: RepoNaming,
) -> Result<GitThreadStatus, GitActionError> {
    let workspace = workspace(manager, thread_id).await?;
    refuse_busy_checkout(manager, &workspace, Some(thread_id), "try again").await?;
    let dir = workspace.clone();
    let branch = name.clone();
    blocking(move || {
        let _writer = Writer::claim(&dir)?;
        create_branch_blocking(&dir, &branch, expect.as_ref())
    })
    .await?;
    status_for(manager, thread_id, workspace, naming)
        .await
        .map_err(|error| {
            error.with_note(&format!(
                "The branch {name} was created; check the current checkout before continuing."
            ))
        })
        .and_then(|status| {
            if status.branch.as_deref() != Some(name.as_str()) {
                return Err(target_changed());
            }
            Ok(status)
        })
}

/// What one shared status read is for: the workspace and how its push target
/// is named (the fork switch and a digest of the forge host table).
type StatusKey = (PathBuf, bool, u64);

/// One status read per workspace at a time (ADR-125). Every panel, dialog
/// and window of a thread asks for its status after each turn and on focus;
/// a burst of them shares a read. Exact (no reuse window): a request never
/// gets a status that began before it arrived, so the read that follows an
/// agent's last write always sees it.
static STATUSES: std::sync::LazyLock<
    Arc<Coalescer<StatusKey, Result<GitThreadStatus, GitActionError>>>,
> = std::sync::LazyLock::new(|| Arc::new(Coalescer::new(Duration::ZERO, 64)));

/// [`status_blocking`] plus the repository naming, shared through
/// [`STATUSES`].
async fn status_coalesced(
    workspace: PathBuf,
    naming: RepoNaming,
) -> Result<GitThreadStatus, GitActionError> {
    let hosts = {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        format!("{:?}", naming.hosts).hash(&mut hasher);
        hasher.finish()
    };
    let key = (workspace.clone(), naming.fork_prs, hosts);
    STATUSES
        .get(key, move || {
            let workspace = workspace.clone();
            let naming = naming.clone();
            async move {
                reads::read(true, move || {
                    with_read_memo(|| {
                        let mut status = passive_status(&workspace)?;
                        name_repo(&workspace, &mut status, Some(&naming));
                        Ok(status)
                    })
                })
                .await
            }
        })
        .await
}

/// Stages what was asked and commits the index.
///
/// With `expect`, nothing is staged or committed unless the workspace still
/// matches it (see [`check_target`]).
#[allow(clippy::too_many_arguments)]
pub async fn commit(
    manager: &Arc<ThreadManager>,
    thread_id: &ThreadId,
    message: String,
    include_unstaged: bool,
    paths: Option<Vec<String>>,
    whole: Option<Vec<String>>,
    expect: Option<GitTarget>,
    naming: Option<RepoNaming>,
    backups: PathBuf,
) -> Result<GitCommitResult, GitActionError> {
    let workspace = workspace(manager, thread_id).await?;
    blocking(move || {
        let mut result = commit_pinned(
            &workspace,
            &message,
            include_unstaged,
            paths.as_deref(),
            whole.as_deref(),
            expect.as_ref(),
            Some(&backups),
        )?;
        name_repo(&workspace, &mut result.status, naming.as_ref());
        Ok(result)
    })
    .await
}

/// Names the forge repository of a status's push target, when the host
/// table is at hand, so every status a client receives carries it.
fn name_repo(workspace: &Path, status: &mut GitThreadStatus, naming: Option<&RepoNaming>) {
    if let (Some(target), Some(naming)) = (status.push_target.as_mut(), naming) {
        // A status already pinned both URLs. Use the same snapshot for naming.
        let push = target.url.clone();
        name_push_target(workspace, target, &naming.hosts, naming.fork_prs, &push);
    }
}

/// Pushes the current branch, optionally creating its upstream on `origin`.
///
/// With `expect`, nothing is pushed unless the workspace still matches it.
pub async fn push(
    manager: &Arc<ThreadManager>,
    thread_id: &ThreadId,
    set_upstream: bool,
    expect: Option<GitTarget>,
    naming: Option<RepoNaming>,
    long_push: bool,
) -> Result<GitPushResult, GitActionError> {
    let workspace = workspace(manager, thread_id).await?;
    let deadline = Deadline::for_client(long_push, false);
    publishing(move |cancel| {
        let mut result = push_until(&workspace, set_upstream, expect.as_ref(), cancel, deadline)?;
        name_repo(&workspace, &mut result.status, naming.as_ref());
        Ok(result)
    })
    .await
}

/// Refuses a write when the workspace no longer matches the branch and push
/// remote a chain was decided from.
///
/// One check for every write in a chain (commit, push, the push before a pull
/// request): a branch switched while a message was being written, or an
/// upstream that now points at another remote, stops the chain before it
/// changes anything, with a message that names what moved. `done` is the past
/// participle of the write ("committed", "pushed") for that message.
pub(crate) fn check_target(
    workspace: &Path,
    expect: &GitTarget,
    done: &str,
) -> Result<(), GitActionError> {
    let target = commit_target(workspace, &CommitBudget::start())?;
    check_captured(workspace, &target, expect, done)
}

// Check the exact snapshot used for the write. Reading HEAD again here
// would let a switch away and back validate a different snapshot.
fn check_captured(
    workspace: &Path,
    target: &CommitTarget,
    expect: &GitTarget,
    done: &str,
) -> Result<(), GitActionError> {
    let current = target.branch.as_deref().and_then(git::branch_of_ref);
    if let Some(head) = &expect.head_commit
        && (target.head.as_deref().unwrap_or_default() != head
            || current.as_deref() != Some(expect.branch.as_str()))
    {
        return Err(target_changed());
    }
    if current.as_deref() != Some(expect.branch.as_str()) {
        return Err(GitActionError::Conflict(format!(
            "the workspace is now on {}, not {}, so nothing was {done}; run the action again if {} is where it should go",
            current.as_deref().unwrap_or("a detached HEAD"),
            expect.branch,
            current.as_deref().unwrap_or("that"),
        )));
    }
    if let Some(remote) = &expect.push_remote {
        validate_remote(remote)?;
        let now = push_remote(workspace, &expect.branch).ok();
        if now.as_deref() != Some(remote.as_str()) {
            return Err(GitActionError::Conflict(format!(
                "a push from {} would now go to {}, not {remote}, so nothing was {done}; run the action again to use the new remote",
                expect.branch,
                now.as_deref().unwrap_or("no remote"),
            )));
        }
        if let Some(url) = &expect.push_url {
            // A client has only the public form. Never echo its input: even
            // a malformed request may have supplied a credential.
            let now = effective_push_url(workspace, remote).map(|url| display_remote(&url));
            if now.as_deref() != Some(url.as_str()) {
                return Err(GitActionError::Conflict(format!(
                    "{remote} now pushes to {}, so nothing was {done}. Run the action again to use the new address.",
                    now.as_deref().unwrap_or("nowhere"),
                )));
            }
        }
    }
    Ok(())
}

// The checkout can move between the Git commands that supply a model.
// Never return the collected text for a target that no longer matches.
fn generation_input<T>(
    workspace: &Path,
    expect: Option<&GitTarget>,
    staged: Option<(&[String], &[String])>,
    collect: impl FnOnce() -> Result<T, GitActionError>,
) -> Result<T, GitActionError> {
    let check = || -> Result<(), GitActionError> {
        if let Some(expect) = expect {
            check_target(workspace, expect, "generated")?;
        }
        if let Some((paths, whole)) = staged {
            let chosen = validate_paths(workspace, paths)?;
            let paths = selection_pathspecs(workspace, &chosen);
            refuse_new_unstaged(workspace, &paths, whole, &CommitBudget::start())?;
        }
        Ok(())
    };
    check()?;
    let input = collect()?;
    check()?;
    Ok(input)
}

/// Builds the model input for a commit message.
pub async fn commit_input(
    manager: &Arc<ThreadManager>,
    thread_id: &ThreadId,
    include_unstaged: bool,
    paths: Option<Vec<String>>,
    whole: Option<Vec<String>>,
    expect: Option<GitTarget>,
) -> Result<CommitInput, GitActionError> {
    let workspace = workspace(manager, thread_id).await?;
    reads::read(false, move || {
        let staged = paths
            .as_deref()
            .zip(whole.as_deref())
            .filter(|_| !include_unstaged);
        generation_input(&workspace, expect.as_ref(), staged, || {
            commit_input_blocking(&workspace, include_unstaged, paths.as_deref())
        })
    })
    .await
}

/// A plain commit message naming what the commit would record, for when no
/// model can write one. `None` when there is nothing to commit.
pub async fn fallback_commit_message(
    manager: &Arc<ThreadManager>,
    thread_id: &ThreadId,
    include_unstaged: bool,
    paths: Option<Vec<String>>,
    whole: Option<Vec<String>>,
    expect: Option<GitTarget>,
) -> Result<Option<String>, GitActionError> {
    let workspace = workspace(manager, thread_id).await?;
    reads::read(false, move || {
        let staged = paths
            .as_deref()
            .zip(whole.as_deref())
            .filter(|_| !include_unstaged);
        generation_input(&workspace, expect.as_ref(), staged, || {
            let changes = commit_changes_blocking(&workspace, include_unstaged, paths.as_deref())?;
            Ok(fallback::commit_message(&changes))
        })
    })
    .await
}

/// What a commit with these options would record, path by path: the same
/// diff the model input describes (index, or `HEAD` against the working tree
/// with unstaged changes or named paths), plus untracked files when they
/// would be staged.
fn commit_changes_blocking(
    workspace: &Path,
    include_unstaged: bool,
    paths: Option<&[String]>,
) -> Result<Vec<(fallback::Change, String)>, GitActionError> {
    let paths = paths
        .map(|paths| validate_paths(workspace, paths))
        .transpose()?;
    let chosen = paths;
    let paths = match &chosen {
        Some(chosen) => {
            let paths = selection_pathspecs(workspace, chosen);
            refuse_replaced_paths(workspace, &paths, include_unstaged, INPUT_TIMEOUT)?;
            Some(paths)
        }
        None => None,
    };
    let base;
    let mut read_index = None;
    let mut args = vec!["--literal-pathspecs"];
    if include_unstaged || paths.is_some() {
        base = diff_base(workspace)?;
        read_index = git::refreshed_index(workspace, INPUT_TIMEOUT);
        args.extend([
            worktree_diff_command(read_index.as_ref(), "diff-index"),
            base.as_str(),
            "--ignore-submodules=dirty",
        ]);
    } else {
        args.extend(["diff", "--cached", "--ignore-submodules=none"]);
    }
    // Plumbing prints `--raw` records, so a stat-only change can be dropped
    // the way porcelain drops it ([`git::content_changes`]).
    let format = if read_index.is_some() {
        "--raw"
    } else {
        "--name-status"
    };
    args.extend([format, "-z", "--no-renames", "--relative"]);
    args.push("--submodule=short");
    // `diff` has no pathspec file: a selection too long for one command line
    // is read in batches, merged back into git's own order with each file
    // once (a folder in one batch and a file under it in another both match
    // that file).
    let mut outputs = Vec::new();
    for batch in path_batches(paths.as_deref()) {
        let mut batch_args = args.clone();
        if let Some(batch) = batch {
            batch_args.push("--");
            batch_args.extend(batch.iter().map(String::as_str));
        }
        outputs.push(worktree_bytes(
            workspace,
            read_index.as_ref(),
            &batch_args,
            INPUT_TIMEOUT,
        )?);
    }
    let output = merge_batched_diffs(outputs, DiffRecords::HeaderThenPath);
    if let Some(chosen) = &chosen {
        let found = diff_records(&output, DiffRecords::HeaderThenPath);
        refuse_unchosen(chosen, found.into_iter().map(|(path, _)| path))?;
    }
    let mut changes = Vec::new();
    if let Some(index) = &read_index {
        for record in git::content_changes(workspace, index, &output) {
            if let Some(path) = utf8_path(&record.path) {
                changes.push((fallback::Change::from_status(record.status), path));
            }
        }
    } else {
        let mut records = output
            .split(|byte| *byte == 0)
            .filter(|record| !record.is_empty());
        while let Some(status) = records.next() {
            if let Some(path) = records.next().and_then(utf8_path) {
                changes.push((
                    fallback::Change::from_status(status.first().copied().unwrap_or(b'M')),
                    path,
                ));
            }
        }
    }
    drop(read_index);
    if include_unstaged {
        let mut untracked = nul_paths(git_bytes(
            workspace,
            &["ls-files", "--others", "--exclude-standard", "-z"],
            INPUT_TIMEOUT,
        )?);
        if let Some(chosen) = &chosen {
            let chosen: HashSet<&String> = chosen.iter().collect();
            untracked.retain(|path| chosen.contains(path));
        }
        changes.extend(
            untracked
                .into_iter()
                .map(|path| (fallback::Change::Added, path)),
        );
    }
    Ok(changes)
}

/// Builds the model input for a pull request's title and body.
///
/// With `base_remote` (a fork's main project, once the forge confirmed it),
/// the branch is compared with that remote's copy of `base`, which is where
/// its pull request merges; otherwise with the push remote's.
pub async fn pull_request_input(
    manager: &Arc<ThreadManager>,
    thread_id: &ThreadId,
    base: Option<String>,
    base_remote: Option<String>,
    expect: Option<GitTarget>,
) -> Result<PullRequestInput, GitActionError> {
    let workspace = workspace(manager, thread_id).await?;
    reads::read(false, move || {
        generation_input(&workspace, expect.as_ref(), None, || {
            pull_request_input_with(&workspace, base.as_deref(), base_remote.as_deref())
        })
    })
    .await
}

/// Pushes a branch before a pull request when the remote needs it.
///
/// Nothing is pushed when every destination's branch already points at
/// `HEAD`. The remote is asked directly, with a dry run of the exact push the
/// real push will run (same remote and refspec, hooks skipped), so a stale
/// remote-tracking ref cannot skip a needed push or hide one that moved. A
/// missing branch is created on `remote`.
pub async fn push_for_pull_request(
    workspace: &Path,
    remote: &str,
    branch: &str,
) -> Result<bool, GitActionError> {
    push_for_pull_request_until(workspace, remote, branch, Deadline::after(OPEN_PR_BUDGET)).await
}

/// [`push_for_pull_request`] inside a deadline shared with the forge request
/// that follows it.
pub async fn push_for_pull_request_until(
    workspace: &Path,
    remote: &str,
    branch: &str,
    deadline: Deadline,
) -> Result<bool, GitActionError> {
    let workspace = workspace.to_path_buf();
    let remote = remote.to_owned();
    let branch = branch.to_owned();
    publishing(move |cancel| {
        push_for_pull_request_blocking(&workspace, &remote, &branch, deadline, cancel)
    })
    .await
}

/// The commit `HEAD` names in `workspace`, or `None` when git cannot say.
///
/// Opening a pull request reads it right after the push: a retry that finds
/// an existing PR reuses it only when that PR's head is this commit.
pub async fn head_commit(workspace: &Path) -> Option<String> {
    let workspace = workspace.to_path_buf();
    reads::read(false, move || {
        git_text(
            &workspace,
            &["rev-parse", "--verify", "HEAD"],
            STATUS_TIMEOUT,
        )
    })
    .await
    .ok()
    .filter(|sha| !sha.is_empty())
}

/// Dropping the caller or revoking its permission also stops a running
/// hook. The worker keeps the checkout writer until the process actually exits.
async fn publishing<T: Send + 'static>(
    work: impl FnOnce(&Cancel) -> Result<T, GitActionError> + Send + 'static,
) -> Result<T, GitActionError> {
    struct Running(Cancel);
    impl Drop for Running {
        fn drop(&mut self) {
            self.0.cancel();
        }
    }
    let running = Running(Cancel::new());
    let cancel = running.0.clone();
    let job = blocking(move || work(&cancel));
    tokio::pin!(job);
    if crate::server::current_permission().is_none() {
        return job.await;
    }
    loop {
        tokio::select! {
            result = &mut job => return result,
            _ = tokio::time::sleep(Duration::from_secs(1)) => {
                if crate::server::check_effect().is_err() {
                    running.0.cancel();
                    return job.await;
                }
            }
        }
    }
}

/// Runs one blocking git action on the blocking pool.
async fn blocking<T, F>(work: F) -> Result<T, GitActionError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, GitActionError> + Send + 'static,
{
    tokio::task::spawn_blocking(crate::server::checked_worker(work))
        .await
        .map_err(|error| GitActionError::Local(format!("git action task failed: {error}")))?
}

thread_local! {
    /// Answers already read during one status, by workspace and arguments
    /// (see [`with_read_memo`]); `None` outside one.
    static READ_MEMO: std::cell::RefCell<Option<ReadMemo>> =
        const { std::cell::RefCell::new(None) };
}

/// Git answers read during one status read.
type ReadMemo = std::collections::HashMap<(PathBuf, Vec<String>), Result<Vec<u8>, String>>;

/// Runs `read` with every git answer it gets remembered for its own length,
/// so a question asked twice (the remotes, the push URL, a remote's `HEAD`:
/// the status and its repository naming each ask) runs git once (ADR-125).
/// Only for reads: nothing in `read` may change the repository, or a later
/// question would get the answer from before the change.
fn with_read_memo<T>(read: impl FnOnce() -> T) -> T {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            if self.0 {
                READ_MEMO.with(|memo| *memo.borrow_mut() = None);
            }
        }
    }
    let started = READ_MEMO.with(|memo| {
        let mut memo = memo.borrow_mut();
        if memo.is_some() {
            return false;
        }
        *memo = Some(ReadMemo::new());
        true
    });
    let _reset = Reset(started);
    read()
}

/// [`git::run_bytes_with_timeout`], answered from the read memo when one is
/// active and the same question was asked.
fn git_read(workspace: &Path, args: &[&str], limit: Duration) -> Result<Vec<u8>, String> {
    let key = || {
        (
            workspace.to_path_buf(),
            args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>(),
        )
    };
    let remembered = READ_MEMO.with(|memo| {
        memo.borrow()
            .as_ref()
            .and_then(|memo| memo.get(&key()).cloned())
    });
    if let Some(answer) = remembered {
        return answer;
    }
    let answer = git::run_bytes_with_timeout(workspace, args, limit);
    READ_MEMO.with(|memo| {
        if let Some(memo) = memo.borrow_mut().as_mut() {
            memo.insert(key(), answer.clone());
        }
    });
    answer
}

/// `git` with the worktree's environment and a deadline, stdout trimmed.
fn git_text(workspace: &Path, args: &[&str], limit: Duration) -> Result<String, GitActionError> {
    git_read(workspace, args, limit)
        .map(|stdout| String::from_utf8_lossy(&stdout).trim().to_owned())
        .map_err(GitActionError::Git)
}

/// `git` as above, but `None` when it fails; for questions git answers with an
/// exit status (`@{upstream}` on a branch that has none).
fn git_opt(workspace: &Path, args: &[&str], limit: Duration) -> Option<String> {
    git_text(workspace, args, limit).ok()
}

/// The checked-out branch, unborn branches included; `None` for a detached
/// `HEAD`. Reads the full ref, never git's short form (see
/// [`git::current_branch`]).
fn current_branch(workspace: &Path) -> Option<String> {
    git_opt(
        workspace,
        &["symbolic-ref", "--quiet", "HEAD"],
        STATUS_TIMEOUT,
    )
    .and_then(|head| git::branch_of_ref(&head))
}

// Decide from one successful enumeration. A failed HEAD query must
// never be taken as permission to try another branch. for-each-ref
// matches descendants too, so keep only the exact names.
fn default_from(workspace: &Path, remote: &str, fallback: &str) -> Option<String> {
    let prefix = format!("refs/remotes/{remote}/");
    let head = format!("{prefix}HEAD");
    let main = format!("{fallback}main");
    let master = format!("{fallback}master");
    let refs = git_bytes(
        workspace,
        &[
            "for-each-ref",
            "--format=%(refname)%00%(symref)",
            &head,
            &main,
            &master,
        ],
        STATUS_TIMEOUT,
    )
    .ok()?;
    let mut found = None;
    for line in std::str::from_utf8(&refs).ok()?.lines() {
        let (name, target) = line.split_once('\0')?;
        if name == head && !target.is_empty() {
            return target
                .strip_prefix(&prefix)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
        }
        if name == main {
            found = Some("main".into());
        }
        if name == master && found.is_none() {
            found = Some("master".into());
        }
    }
    found
}

/// `git` keeping stdout byte-exact, for NUL-delimited paths.
fn git_bytes(workspace: &Path, args: &[&str], limit: Duration) -> Result<Vec<u8>, GitActionError> {
    git_read(workspace, args, limit).map_err(GitActionError::Git)
}

/// The git command for a read of the working tree (ADR-207): the plumbing
/// `plumbing` (`diff-files` or `diff-index`) when it can read through a
/// refreshed private index, which never writes the checkout's own index or
/// takes `index.lock`. Without one ([`git::refreshed_index`] gave up) it is
/// porcelain `diff`, which answers the same question as git itself would.
fn worktree_diff_command(index: Option<&git::ReadIndex>, plumbing: &'static str) -> &'static str {
    if index.is_some() { plumbing } else { "diff" }
}

/// [`git_bytes`] for a read of the working tree: through `index` when there
/// is one (see [`worktree_diff_command`]), within what is left of the budget
/// its refresh was given, so the refresh and the read together take no
/// longer than `limit`.
fn worktree_bytes(
    workspace: &Path,
    index: Option<&git::ReadIndex>,
    args: &[&str],
    limit: Duration,
) -> Result<Vec<u8>, GitActionError> {
    match index {
        Some(index) => git::run_bytes_with_index(workspace, index.path(), args, index.remaining())
            .map_err(GitActionError::Git),
        None => git_bytes(workspace, args, limit),
    }
}

/// Runs a git write, retrying briefly while `retry_on` finds a lock it may
/// wait out ([`git::LockRetry`]), and reports a lock as
/// [`GitActionError::Locked`].
///
/// `recheck` runs before every rerun, after the pause: the lock's holder may
/// have changed the branch, started a rebase or staged other files, and a
/// rerun must write only what was checked before the first try. Its error
/// ends the write.
///
/// `retry_on` is [`git::failed_on_lock`] for commands that run no hooks and
/// [`git::died_on_index_lock`] for `commit`, whose index lock is taken before
/// any hook runs: a hook is never run twice, and a hook's own lock trouble is
/// reported as the hook's failure, with its output.
///
/// A long write (ADR-208): only `budget` bounds it, shared with the rest of
/// the request, and a hook's leftover process holding git's output does not
/// turn a commit that landed into a failure.
///
/// `input`, when given, goes to git's stdin on each try (pathspecs read with
/// `--pathspec-from-file=-`).
fn git_write_input(
    workspace: &Path,
    args: &[&str],
    input: Option<&[u8]>,
    retry_on: impl Fn(&git::RawOutput) -> Option<git::HeldLock>,
    recheck: impl FnMut() -> Result<(), GitActionError>,
    budget: &CommitBudget,
) -> Result<String, GitActionError> {
    let output = git_write_output(workspace, args, input, retry_on, recheck, budget, None)?;
    git::into_text(output).map_err(GitActionError::Git)
}

/// [`git_write_input`] with git's own exit status and output, whatever they
/// are; only a held lock is an error.
fn git_write_output(
    workspace: &Path,
    args: &[&str],
    input: Option<&[u8]>,
    retry_on: impl Fn(&git::RawOutput) -> Option<git::HeldLock>,
    mut recheck: impl FnMut() -> Result<(), GitActionError>,
    budget: &CommitBudget,
    reflog: Option<&str>,
) -> Result<git::RawOutput, GitActionError> {
    let mut retry = git::LockRetry::new(budget.left()?);
    let output = loop {
        // Checked again before every run: a recheck may have used up the
        // budget, and a write is never started past it.
        let limit = budget.left()?.min(retry.remaining());
        let mut command = git::command_in(workspace);
        if let Some(action) = reflog {
            command
                .env("GIT_REFLOG_ACTION", action)
                .args(["-c", "core.logAllRefUpdates=true"]);
        }
        command.args(args);
        crate::server::check_effect().map_err(|e| GitActionError::Conflict(e.message))?;
        let output = git::run_long_write_with_input(
            &mut command,
            input,
            &crate::process_tree::Cancel::new(),
            limit,
        )
        .map_err(|error| {
            if !git::timed_out(&error) {
                GitActionError::Git(error)
            } else if reflog.is_some() {
                GitActionError::CommitUnconfirmed(format!(
                    "{}. Git may have recorded the commit before a hook stopped.",
                    budget.spent()
                ))
            } else {
                budget.spent()
            }
        })?;
        if !retry.again(retry_on(&output).is_some()) {
            break output;
        }
        recheck()?;
    };
    if let Some(lock) = retry_on(&output).or_else(|| git::died_on_lock(&output)) {
        return Err(locked_error(lock));
    }
    Ok(output)
}

fn locked_error(lock: git::HeldLock) -> GitActionError {
    GitActionError::Locked {
        path: lock.path,
        ref_changed: lock.ref_changed,
    }
}

fn target_changed() -> GitActionError {
    GitActionError::Conflict("The branch or its latest commit changed since you looked. Review the changes and try again.".into())
}

// Keep the check, staging and write together across daemon connections. Use
// the checkout's own git directory so subfolders share the same reservation.
static WRITERS: std::sync::LazyLock<std::sync::Mutex<BTreeSet<PathBuf>>> =
    std::sync::LazyLock::new(Default::default);

pub(crate) struct Writer(PathBuf);
impl Writer {
    pub(crate) fn claim(workspace: &Path) -> Result<Self, GitActionError> {
        let path = git::run_path_with_timeout(
            workspace,
            ["rev-parse", "--absolute-git-dir"],
            STATUS_TIMEOUT,
        )
        .map_err(GitActionError::Git)?;
        if !WRITERS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(path.clone())
        {
            return Err(GitActionError::Conflict("Another Git action is running in this checkout. Wait for it to finish and try again.".into()));
        }
        Ok(Self(path))
    }
}
impl Drop for Writer {
    fn drop(&mut self) {
        WRITERS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}

/// The branch and commit a commit was checked against before its first try.
#[derive(Debug, PartialEq, Eq)]
struct CommitTarget {
    /// `HEAD`'s symbolic ref (`refs/heads/main`).
    branch: Option<String>,
    /// `HEAD`'s commit; `None` on an unborn branch.
    head: Option<String>,
}

// Only quiet lookups that document exit 1 for absence belong here.
fn optional_answer(
    workspace: &Path,
    args: &[&str],
    limit: Duration,
) -> Result<Option<String>, String> {
    let output = git::run_raw_command_with_input(git::command(workspace).args(args), None, limit)?;
    if output.0.code() == Some(1) && output.1.is_empty() && output.2.is_empty() {
        return Ok(None);
    }
    if output.0.success() {
        return String::from_utf8(output.1)
            .map(|s| Some(s.trim_end_matches('\n').to_owned()))
            .map_err(|_| "Git returned invalid text".to_owned());
    }
    git::into_text(output).map(Some)
}

/// Reads the [`CommitTarget`] now, never from a read memo, each read within
/// what is left of `budget`. A read that timed out is an error, never an
/// answer to compare.
fn commit_target(workspace: &Path, budget: &CommitBudget) -> Result<CommitTarget, GitActionError> {
    let read = |args: &[&str]| -> Result<Option<String>, GitActionError> {
        let value = optional_answer(workspace, args, budget.read()?)
            .map_err(|error| budget.read_error(error))?;
        if value.as_deref() == Some("") {
            return Err(GitActionError::Git(
                "Git returned an empty reference".into(),
            ));
        }
        Ok(value)
    };
    Ok(CommitTarget {
        branch: read(&["symbolic-ref", "-q", "HEAD"])?,
        head: read(&["rev-parse", "-q", "--verify", "HEAD"])?,
    })
}

/// Before a rerun of a commit's `add` or `commit` (ADR-194), and before
/// every step of a pull after its fetch: the branch and commit are the ones
/// checked before the first try, and no operation started meanwhile. Every
/// probe fits in what is left of `budget`. `action` is what the person can
/// do again (`commit`, `pull`).
fn ensure_commit_target(
    workspace: &Path,
    target: &CommitTarget,
    budget: &CommitBudget,
    action: &str,
) -> Result<(), GitActionError> {
    operation_guard(workspace, action, budget, false)?;
    if commit_target(workspace, budget)? != *target {
        return Err(target_changed());
    }
    Ok(())
}

/// The rebase, merge or cherry-pick in progress in `workspace`, if any,
/// asked within `limit`.
fn operation_in_progress(workspace: &Path, limit: Duration) -> Option<GitOperation> {
    let [rebase_merge, rebase_apply, merge, cherry_pick] = git_paths_exist(
        workspace,
        [
            "rebase-merge",
            "rebase-apply",
            "MERGE_HEAD",
            "CHERRY_PICK_HEAD",
        ],
        limit,
    );
    if rebase_merge || rebase_apply {
        Some(GitOperation::Rebase)
    } else if merge {
        Some(GitOperation::Merge)
    } else if cherry_pick {
        Some(GitOperation::CherryPick)
    } else {
        None
    }
}

/// Whether `path` names an in-progress git operation, resolved by git itself.
fn git_path_exists(workspace: &Path, name: &str, limit: Duration) -> bool {
    git_opt(workspace, &["rev-parse", "--git-path", name], limit)
        .map(|value| workspace.join(value.trim()).exists())
        .unwrap_or(false)
}

/// [`git_path_exists`] for several names in one git call, within `limit`.
/// Git prints one path per line; an answer that is not one line per name (a
/// git directory whose path holds a newline) is asked again one name at a
/// time. A call that timed out is not asked again: one at a time would only
/// spend `limit` once per name.
fn git_paths_exist<const N: usize>(
    workspace: &Path,
    names: [&str; N],
    limit: Duration,
) -> [bool; N] {
    let mut args = vec!["rev-parse"];
    for name in names {
        args.extend(["--git-path", name]);
    }
    let answer = git_read(workspace, &args, limit);
    if answer.as_ref().is_err_and(|error| git::timed_out(error)) {
        return [false; N];
    }
    if let Some(out) = answer.ok().and_then(|bytes| String::from_utf8(bytes).ok()) {
        let lines: Vec<&str> = out.strip_suffix('\n').unwrap_or(&out).split('\n').collect();
        if lines.len() == N {
            return std::array::from_fn(|index| workspace.join(lines[index].trim()).exists());
        }
    }
    names.map(|name| git_path_exists(workspace, name, limit))
}

/// The branch a pull request should target by default.
pub(crate) fn default_branch(workspace: &Path) -> Option<String> {
    default_from(workspace, "origin", "refs/heads/")
}

/// The status of one workspace, blocking.
pub(crate) fn status_blocking(workspace: &Path) -> Result<GitThreadStatus, GitActionError> {
    read_status(workspace, false)
}

fn passive_status(workspace: &Path) -> Result<GitThreadStatus, GitActionError> {
    let lock = match reads::wait_for_index(workspace) {
        Ok(()) => None,
        Err(GitActionError::Locked { path, .. }) => Some(path),
        Err(other) => return Err(other),
    };
    let mut status = read_status(workspace, true)?;
    if lock.is_some() {
        status.index_lock = lock;
        status.can_pull = false;
    }
    Ok(status)
}

fn read_status(workspace: &Path, passive: bool) -> Result<GitThreadStatus, GitActionError> {
    if !workspace.is_dir() {
        return Err(GitActionError::Local(format!(
            "workspace {} is not a directory",
            workspace.display()
        )));
    }
    let inside = git_opt(
        workspace,
        &["rev-parse", "--is-inside-work-tree"],
        STATUS_TIMEOUT,
    );
    if inside.as_deref() != Some("true") {
        return Err(GitActionError::InvalidRequest(format!(
            "{} is not inside a git working tree",
            workspace.display()
        )));
    }
    let start = commit_target(workspace, &CommitBudget::start())?;
    let branch = start.branch.as_deref().and_then(git::branch_of_ref);
    // Keep the checkout reads in one worker and the smaller ref and
    // configuration reads on this thread. The latter share the request's
    // memo with the subsequent forge lookup.
    let status = std::thread::scope(|scope| {
        #[cfg(test)]
        let program = git::GIT_PROGRAM.with(|p| p.borrow().clone());
        let files = std::thread::Builder::new()
            .spawn_scoped(scope, move || {
                #[cfg(test)]
                git::GIT_PROGRAM.with(|p| *p.borrow_mut() = program);
                let staged = git_bytes(
                    workspace,
                    &[
                        "diff",
                        "--cached",
                        "--ignore-submodules=none",
                        "--relative",
                        "--name-status",
                        "-z",
                    ],
                    STATUS_TIMEOUT,
                )?;
                let staged_renames = name_status_renames(&staged);
                let staged = name_status_changes(staged, true);
                // Plumbing through a refreshed private index: porcelain `git diff` saves
                // its stat refresh under `index.lock` even with optional locks off, and
                // an agent's `git add` or `commit` then fails on that lock (ADR-207).
                // Show changed submodule pointers even under ignore=all.
                // Files inside a nested checkout are not part of this commit.
                let read_index = if passive {
                    git::private_index(workspace, STATUS_TIMEOUT)
                } else {
                    git::refreshed_index(workspace, STATUS_TIMEOUT)
                };
                let unstaged = match &read_index {
                    Some(index) => {
                        let mut args = vec!["diff-files", "--relative", "--raw", "-z"];
                        args.extend(index.rename_args());
                        args.push("--ignore-submodules=dirty");
                        let raw = git::run_bytes_with_index(
                            workspace,
                            index.path(),
                            &args,
                            index.remaining(),
                        )
                        .map_err(GitActionError::Git)?;
                        GitChangeSet::from_changes(
                            git::content_changes(workspace, index, &raw)
                                .into_iter()
                                .filter_map(|record| {
                                    Some((record.status, utf8_path(&record.path)?, None))
                                }),
                        )
                    }
                    None => name_status_changes(
                        git_bytes(
                            workspace,
                            &[
                                "-c",
                                "diff.autoRefreshIndex=false",
                                "diff",
                                "--ignore-submodules=dirty",
                                "--relative",
                                "--name-status",
                                "-z",
                            ],
                            STATUS_TIMEOUT,
                        )?,
                        false,
                    ),
                };
                drop(read_index);

                let untracked = nul_paths(git_bytes(
                    workspace,
                    &["ls-files", "--others", "--exclude-standard", "-z"],
                    STATUS_TIMEOUT,
                )?);
                Ok::<_, GitActionError>((staged, staged_renames, unstaged, untracked))
            })
            .map_err(|error| GitActionError::Local(error.to_string()))?;
        let upstream_name = |form: &[&str]| {
            let mut args = vec!["rev-parse"];
            args.extend(form);
            args.push("@{upstream}");
            git_opt(workspace, &args, STATUS_TIMEOUT)
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        };
        let upstream = upstream_name(&["--abbrev-ref", "--symbolic-full-name"]);
        let (ahead, behind) = match &upstream {
            Some(_) => {
                let known = upstream_name(&["--symbolic-full-name"]).map_or_else(
                    || "@{upstream}".to_owned(),
                    |full| last_seen(workspace, full),
                );
                ahead_behind(workspace, &known).unwrap_or((0, 0))
            }
            None => (0, 0),
        };

        let operation = operation_in_progress(workspace, STATUS_TIMEOUT);
        let default_branch = default_branch(workspace);
        let remotes =
            git_opt(workspace, &["remote"], STATUS_TIMEOUT).map(|names| parse_remotes(&names));
        let remote_count = remotes
            .as_ref()
            .map(|names| u32::try_from(names.len()).unwrap_or(u32::MAX));
        let push_target = branch.as_deref().and_then(|branch| {
            let names = remotes.as_ref().filter(|names| !names.is_empty())?;
            let config = push_config(workspace, branch)?;
            let remote = choose_remote(names, branch, config).ok()?;
            push_target_on(workspace, branch, remote)
        });
        let (staged, staged_renames, unstaged, untracked) = files
            .join()
            .map_err(|_| GitActionError::Local("worktree read stopped".into()))??;
        Ok::<_, GitActionError>(GitThreadStatus {
            index_lock: None,
            head_commit: Some(start.head.clone().unwrap_or_default()),
            branch,
            upstream,
            ahead,
            behind,
            staged,
            unstaged,
            untracked: GitChangeSet::new(untracked),
            operation,
            push_target,
            remote_count,
            default_branch,
            staged_renames,
            can_pull: true,
            // These need the thread, and the settings (see [`status_for`]).
            suggested_branch: None,
            missing_worktree: None,
            setup_held: false,
        })
    })?;
    if commit_target(workspace, &CommitBudget::start())? != start {
        return Err(GitActionError::Conflict(
            "HEAD changed while reading git status. Refresh and try again.".into(),
        ));
    }

    Ok(status)
}

/// Where a push of `branch` goes, resolved the way the push resolves it.
///
/// The remote is the one [`push_remote`] picks; its URL is git's own answer
/// for a push (`remote get-url --push`, so `pushurl`, `insteadOf` and
/// `pushInsteadOf` apply); ahead and behind compare `HEAD` with the same-name
/// branch on that remote, which is where the push's refspec lands; and the
/// default branch is that remote's `HEAD`. `repo` is left empty here: naming
/// a forge repository needs the forge host table (see [`resolve_push_repo`]).
pub(crate) fn push_target_blocking(workspace: &Path, branch: &str) -> Option<GitPushTarget> {
    if validate_branch(branch).is_err() {
        return None;
    }
    let remote = push_remote(workspace, branch).ok()?;
    push_target_on(workspace, branch, remote)
}

fn push_target_on(workspace: &Path, branch: &str, remote: String) -> Option<GitPushTarget> {
    validate_branch(branch).ok()?;
    validate_remote(&remote).ok()?;
    let destination = RemotePin::read(workspace, &remote).ok()?;
    let tracking = format!("refs/remotes/{remote}/{branch}");
    let remote_branch_exists = checked_ref(workspace, &tracking).ok()?;
    let (ahead, behind) = if remote_branch_exists {
        ahead_behind(workspace, &last_seen(workspace, tracking)).unwrap_or((0, 0))
    } else {
        (0, 0)
    };
    let default_branch = remote_default_branch(workspace, &remote);
    let ahead_of_default = default_branch
        .as_deref()
        .filter(|base| *base != branch)
        .map(|base| format!("refs/remotes/{remote}/{base}"))
        .filter(|reference| ref_exists(workspace, reference))
        .map(|reference| last_seen(workspace, reference))
        .and_then(|reference| {
            git_opt(
                workspace,
                &["rev-list", "--count", &format!("{reference}..HEAD")],
                STATUS_TIMEOUT,
            )
            .and_then(|value| value.trim().parse().ok())
        });
    Some(GitPushTarget {
        remote,
        url: display_remote(&destination.push),
        fetch_url: destination.split_fetch_url(),
        repo: None,
        branch: branch.to_owned(),
        remote_branch_exists,
        ahead,
        behind,
        default_branch,
        ahead_of_default,
        pr_candidates: Vec::new(),
        counts_unknown: false,
        fetches_elsewhere: false,
    })
}

/// Fills in the forge repository a push target's URL names.
///
/// The effective push URL decides when it names a forge. When a rewrite
/// (`insteadOf`, `pushInsteadOf`) points it at a transport that is not a
/// forge, such as a local mirror path, the configured push URL (`pushurl`,
/// else `url`) names the repository instead: the rewrite only changes how the
/// bytes travel. The fetch URL is never used, so a remote that fetches from
/// the parent and pushes to a fork names the fork.
///
/// Only fork routing uses `counts_unknown` and `pr_candidates`. A request
/// on the push repository can also push first, so report a split remote
/// independently of the Labs switch.
pub(crate) fn resolve_push_repo(
    workspace: &Path,
    target: &mut GitPushTarget,
    hosts: &rein_forge::ForgeHosts,
    fork_prs: bool,
) {
    // A pinned open still verifies the live push destination.
    let Some(push) = effective_push_url(workspace, &target.remote) else {
        target.repo = None;
        target.pr_candidates.clear();
        return;
    };
    name_push_target(workspace, target, hosts, fork_prs, &push);
}

fn name_push_target(
    workspace: &Path,
    target: &mut GitPushTarget,
    hosts: &rein_forge::ForgeHosts,
    fork_prs: bool,
    push: &str,
) {
    let detect = |url: &str| rein_forge::detect_remote(&target.remote, url, hosts);
    target.repo = detect(push)
        .or_else(|| {
            configured_push_url(workspace, &target.remote)
                .as_deref()
                .and_then(detect)
        })
        .map(|remote| remote.repo);
    // RemotePin only supplies a separate fetch URL when the addresses differ.
    // Two transports for one repository (or an unknown host) are not a fork.
    target.fetches_elsewhere = match (&target.repo, target.fetch_url.as_deref()) {
        (Some(push), Some(fetch)) => detect(fetch)
            .or_else(|| {
                configured_fetch_url(workspace, &target.remote)
                    .as_deref()
                    .and_then(detect)
            })
            .is_some_and(|fetched| !same_repo(push, &fetched.repo)),
        _ => false,
    };
    target.counts_unknown = fork_prs && target.fetches_elsewhere;
    target.pr_candidates = match target.repo.as_ref() {
        Some(repo) if fork_prs && repo.forge.opens_pr_from_fork() => {
            pr_candidates(workspace, target, repo, hosts)
        }
        _ => Vec::new(),
    };
}

/// Most remotes read as pull request candidates, so a workspace with many
/// remotes still answers a status quickly.
const MAX_PR_CANDIDATES: usize = 8;

/// Remotes that may hold the main project the push repository was forked
/// from: each whose fetch URL (`remote get-url`, so `insteadOf` applies,
/// else the configured `url` when a rewrite leaves no forge address) names a
/// different repository on the push repository's forge and host. The push
/// remote comes first (a remote that fetches the parent and pushes to the
/// fork through `pushurl`), then the branch's configured remote, then
/// `upstream`, then the rest by name; one entry per repository.
///
/// This is read offline and only nominates. An `upstream` can point at an
/// unrelated project and a branch's remote at a collaborator's fork, so a
/// candidate becomes a pull request's base only when the forge confirms it is
/// the push repository's parent.
fn pr_candidates(
    workspace: &Path,
    target: &GitPushTarget,
    push_repo: &ForgeRepoRef,
    hosts: &rein_forge::ForgeHosts,
) -> Vec<GitPrCandidate> {
    let mut remotes = remote_names(workspace);
    remotes.sort();
    let branch_remote = branch_config(workspace, &target.branch, "remote");
    let mut ordered: Vec<String> = vec![target.remote.clone()];
    ordered.extend(branch_remote);
    ordered.push("upstream".to_owned());
    ordered.extend(remotes.iter().cloned());
    let mut seen: Vec<String> = Vec::new();
    let mut candidates: Vec<GitPrCandidate> = Vec::new();
    for remote in ordered {
        if candidates.len() >= MAX_PR_CANDIDATES {
            break;
        }
        if seen.contains(&remote) || !remotes.contains(&remote) || validate_remote(&remote).is_err()
        {
            continue;
        }
        seen.push(remote.clone());
        let detect = |url: String| rein_forge::detect_remote(&remote, &url, hosts);
        let Some(repo) = fetch_url(workspace, &remote)
            .and_then(|url| {
                detect(url).or_else(|| configured_fetch_url(workspace, &remote).and_then(detect))
            })
            .map(|remote| remote.repo)
        else {
            continue;
        };
        if !same_forge(&repo, push_repo)
            || same_repo(&repo, push_repo)
            || candidates.iter().any(|known| same_repo(&known.repo, &repo))
        {
            continue;
        }
        let default_branch = remote_default_branch(workspace, &remote);
        let ahead_of_default = default_branch
            .as_deref()
            .map(|base| format!("refs/remotes/{remote}/{base}"))
            .filter(|reference| ref_exists(workspace, reference))
            .and_then(|reference| {
                git_opt(
                    workspace,
                    &["rev-list", "--count", &format!("{reference}..HEAD")],
                    STATUS_TIMEOUT,
                )
                .and_then(|value| value.trim().parse().ok())
            });
        candidates.push(GitPrCandidate {
            remote,
            repo,
            default_branch,
            ahead_of_default,
        });
    }
    candidates
}

/// `branch.<branch>.<key>`, trimmed; `None` when unset, empty or `.` (the
/// local repository, which is never a push target).
fn branch_config(workspace: &Path, branch: &str, key: &str) -> Option<String> {
    git_opt(
        workspace,
        &["config", "--get", &format!("branch.{branch}.{key}")],
        STATUS_TIMEOUT,
    )
    .map(|value| value.trim().to_owned())
    .filter(|value| !value.is_empty() && value != ".")
}

/// Whether two repositories are on the same forge instance.
fn same_forge(a: &ForgeRepoRef, b: &ForgeRepoRef) -> bool {
    a.forge == b.forge
        && a.base_url
            .trim_end_matches('/')
            .eq_ignore_ascii_case(b.base_url.trim_end_matches('/'))
}

/// Whether two references name the same repository. Owners and names compare
/// without case, as the forges that open requests from forks treat them, so
/// a URL that differs only in case is not mistaken for a fork.
pub(crate) fn same_repo(a: &ForgeRepoRef, b: &ForgeRepoRef) -> bool {
    same_forge(a, b)
        && a.owner.eq_ignore_ascii_case(&b.owner)
        && a.repo.eq_ignore_ascii_case(&b.repo)
}

/// The workspace's remote names.
fn remote_names(workspace: &Path) -> Vec<String> {
    git_opt(workspace, &["remote"], STATUS_TIMEOUT)
        .map(|value| parse_remotes(&value))
        .unwrap_or_default()
}

fn parse_remotes(value: &str) -> Vec<String> {
    value
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

/// A remote's fetch URL as git resolves it (`insteadOf` applied), unredacted.
fn fetch_url(workspace: &Path, remote: &str) -> Option<String> {
    validate_remote(remote).ok()?;
    let bytes = git_read(workspace, &["remote", "get-url", remote], STATUS_TIMEOUT).ok()?;
    let url = std::str::from_utf8(&bytes).ok()?.strip_suffix('\n')?;
    (!url.is_empty() && !url.chars().any(char::is_control)).then(|| url.to_owned())
}

/// The fetch URL as configured, before any rewrite: `remote.<name>.url`.
fn configured_fetch_url(workspace: &Path, remote: &str) -> Option<String> {
    validate_remote(remote).ok()?;
    git_opt(
        workspace,
        &["config", "--get", &format!("remote.{remote}.url")],
        STATUS_TIMEOUT,
    )
    .map(|value| value.trim().to_owned())
    .filter(|value| !value.is_empty())
}

/// The push URL as configured, before any rewrite: `remote.<name>.pushurl`,
/// else `remote.<name>.url`.
fn configured_push_url(workspace: &Path, remote: &str) -> Option<String> {
    validate_remote(remote).ok()?;
    match raw_config(workspace, &format!("remote.{remote}.pushurl")).ok()? {
        Some(value) => Some(value),
        None => raw_config(workspace, &format!("remote.{remote}.url")).ok()?,
    }
}

/// A remote's push URL as git resolves it for a push, unredacted.
pub(crate) fn effective_push_url(workspace: &Path, remote: &str) -> Option<String> {
    validate_remote(remote).ok()?;
    // get-url without --all hides additional destinations. Accept only
    // the one destination the confirmation can actually show.
    let bytes = git_read(
        workspace,
        &["remote", "get-url", "--push", "--all", remote],
        STATUS_TIMEOUT,
    )
    .ok()?;
    let url = std::str::from_utf8(&bytes).ok()?.strip_suffix('\n')?;
    (!url.is_empty() && !url.chars().any(char::is_control)).then(|| url.to_owned())
}

/// Keep addresses private, including credentials removed from a displayed URL.
/// A fetch and a push can legitimately address different repositories.
#[derive(PartialEq, Eq)]
pub(crate) struct RemotePin {
    pub(crate) fetch: String,
    pub(crate) push: String,
}

impl RemotePin {
    pub(crate) fn read(workspace: &Path, remote: &str) -> Result<Self, GitActionError> {
        let fetch = fetch_url(workspace, remote).ok_or_else(target_changed)?;
        // Keep this the last Git lookup before publication.
        let push = effective_push_url(workspace, remote).ok_or_else(|| {
            GitActionError::Conflict("Git could not confirm a single push destination. Check the remote addresses before trying again.".into())
        })?;
        Ok(Self { fetch, push })
    }

    fn split_fetch_url(&self) -> Option<String> {
        (self.fetch != self.push).then(|| display_remote(&self.fetch))
    }

    fn confirm_pull(&self, expect: Option<&GitTarget>) -> Result<(), GitActionError> {
        self.confirm(expect)?;
        match expect.and_then(|target| target.fetch_url.as_deref()) {
            Some(url) if url != display_remote(&self.fetch) => Err(target_changed()),
            None if self.fetch != self.push => Err(GitActionError::Conflict(
                "The fetch and push addresses differ. Refresh Git status before pulling. An older app must be updated to confirm the fetch address.".into()
            )),
            _ => Ok(()),
        }
    }

    fn confirm(&self, expect: Option<&GitTarget>) -> Result<(), GitActionError> {
        if expect
            .and_then(|target| target.push_url.as_ref())
            .is_some_and(|url| *url != display_remote(&self.push))
        {
            return Err(target_changed());
        }
        Ok(())
    }

    pub(crate) fn verify_push(&self, workspace: &Path, remote: &str) -> Result<(), GitActionError> {
        refuse_mirror(workspace, remote)?;
        self.verify(workspace, remote)
    }

    pub(crate) fn after_push(&self, workspace: &Path, remote: &str) -> Result<(), GitActionError> {
        self.verify(workspace, remote).map_err(|_| GitActionError::PushUnconfirmed(
            "The remote address changed or could not be verified during the push. The push may have landed. Check both destinations before retrying.".into()
        ))
    }

    pub(crate) fn verify(&self, workspace: &Path, remote: &str) -> Result<(), GitActionError> {
        if *self != Self::read(workspace, remote)? {
            return Err(GitActionError::Conflict(
                "The remote address changed. Check the destination and try again.".into(),
            ));
        }
        Ok(())
    }
}

/// Whether a full ref name resolves.
fn ref_exists(workspace: &Path, reference: &str) -> bool {
    git_opt(
        workspace,
        &["rev-parse", "--verify", "--quiet", reference],
        STATUS_TIMEOUT,
    )
    .is_some()
}

/// A remote's default branch: `<remote>/HEAD`, else `<remote>/main` or
/// `<remote>/master` when the remote has one of them.
fn remote_default_branch(workspace: &Path, remote: &str) -> Option<String> {
    default_from(workspace, remote, &format!("refs/remotes/{remote}/"))
}

/// The ref a branch named `base` is compared against: the forge's copy
/// (`refs/remotes/origin/<base>`) when the workspace has one, then the local
/// branch, then whatever git resolves the name to. `None` when nothing does or
/// the name could be read as an option.
fn base_reference(workspace: &Path, base: &str, remote: Option<&str>) -> Option<String> {
    if base.starts_with('-') || base.chars().any(char::is_control) {
        return None;
    }
    // The branch's push remote first: its copy of the base is what the pull
    // request merges into, while a local branch of that name may be stale.
    let remote = remote
        .filter(|remote| !remote.starts_with('-') && !remote.chars().any(char::is_control))
        .map(|remote| format!("refs/remotes/{remote}/"));
    for prefix in remote.into_iter().chain([
        "refs/remotes/origin/".to_owned(),
        "refs/heads/".to_owned(),
        String::new(),
    ]) {
        let candidate = format!("{prefix}{base}");
        if checked_ref(workspace, &candidate).ok()? {
            return Some(candidate);
        }
    }
    None
}

/// How many commits `HEAD` is ahead of and behind `reference`.
fn ahead_behind(workspace: &Path, reference: &str) -> Option<(u32, u32)> {
    let range = format!("HEAD...{reference}");
    git_opt(
        workspace,
        &["rev-list", "--left-right", "--count", &range],
        STATUS_TIMEOUT,
    )
    .and_then(|value| parse_ahead_behind(&value))
}

/// Parses `git rev-list --left-right --count`'s `ahead\tbehind`.
fn parse_ahead_behind(value: &str) -> Option<(u32, u32)> {
    let mut parts = value.split_whitespace();
    let ahead = parts.next()?.parse().ok()?;
    let behind = parts.next()?.parse().ok()?;
    Some((ahead, behind))
}

/// Paths from `git diff --name-status -z`, taking the current path of a
/// rename or copy.
fn name_status_changes(output: Vec<u8>, staged: bool) -> GitChangeSet {
    let mut records = output
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty());
    GitChangeSet::from_changes(std::iter::from_fn(|| {
        while let Some(status) = records.next() {
            let kind = status[0];
            let previous = match kind {
                b'R' | b'C' => records.next().filter(|_| staged && kind == b'R'),
                _ => None,
            };
            if let Some(path) = records.next().and_then(utf8_path) {
                return Some((kind, path, previous));
            }
        }
        None
    }))
}

/// The renames in `git diff --name-status -z`, as many as a status lists
/// paths. A copy leaves its source alone, so it is only a new file.
fn name_status_renames(output: &[u8]) -> Vec<GitRename> {
    let mut records = output
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty());
    let mut renames = Vec::new();
    while let Some(status) = records.next() {
        let first = records.next().and_then(utf8_path);
        let renamed = match status.first() {
            Some(b'R') => true,
            Some(b'C') => false,
            _ => continue,
        };
        let second = records.next().and_then(utf8_path);
        if let (true, Some(from), Some(to)) = (renamed, first, second) {
            renames.push(GitRename { from, to });
        }
    }
    renames.truncate(MAX_GIT_PATHS);
    renames
}

/// Every non-empty record of NUL-delimited output that is valid UTF-8.
fn nul_paths(output: Vec<u8>) -> Vec<String> {
    output
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
        .filter_map(utf8_path)
        .collect()
}

fn utf8_path(bytes: &[u8]) -> Option<String> {
    String::from_utf8(bytes.to_vec()).ok()
}

/// Stages what was asked and commits the index, blocking.
#[cfg(test)]
pub(crate) fn commit_blocking(
    workspace: &Path,
    message: &str,
    include_unstaged: bool,
    paths: Option<&[String]>,
) -> Result<GitCommitResult, GitActionError> {
    commit_pinned(
        workspace,
        message,
        include_unstaged,
        paths,
        None,
        None,
        None,
    )
}

fn commit_pinned(
    workspace: &Path,
    message: &str,
    include_unstaged: bool,
    paths: Option<&[String]>,
    whole: Option<&[String]>,
    expect: Option<&GitTarget>,
    backups: Option<&Path>,
) -> Result<GitCommitResult, GitActionError> {
    let message = validate_message(message)?;
    let _writer = Writer::claim(workspace)?;
    let budget = CommitBudget::start();
    let target = commit_target(workspace, &budget)?;
    if let Some(expect) = expect {
        check_captured(workspace, &target, expect, "committed")?;
    }
    let status = status_blocking(workspace)?;
    // A rebase leaves a detached HEAD too; naming the operation is the useful
    // message, so it is checked first.
    refuse_in_progress(workspace, &status, "committing")?;
    if status.branch.is_none() {
        return Err(GitActionError::Conflict(
            "the workspace has a detached HEAD; check out a branch before committing".into(),
        ));
    }
    let chosen = paths
        .map(|paths| validate_paths(workspace, paths))
        .transpose()?;
    let paths = match &chosen {
        Some(chosen) => {
            let paths = selection_pathspecs(workspace, chosen);
            refuse_replaced_paths(workspace, &paths, include_unstaged, budget.read()?)?;
            Some(paths)
        }
        None => None,
    };

    // How the selection reaches `add` and `commit --only`, decided before
    // anything is staged so an older git refuses with the index untouched.
    let route = match &paths {
        Some(paths) => Some(selection_route(workspace, paths, message, &budget)?),
        None => None,
    };

    if include_unstaged || paths.is_some() {
        refuse_conflict_markers(workspace, paths.as_deref(), &budget)?;
    }
    // Even a staged-only commit runs hooks that can reset the index.
    let mut backup = git::IndexBackup::take(workspace, budget.read()?).ok_or_else(|| {
        GitActionError::Local("Could not preserve the original index. Nothing was staged.".into())
    })?;
    let plan = CommitPlan {
        workspace,
        message,
        include_unstaged,
        chosen: chosen.as_deref(),
        paths: paths.as_deref(),
        whole,
        route,
        target: &target,
        expect,
        budget: &budget,
    };
    let action = format!("rein commit {}", uuid::Uuid::now_v7().simple());
    let mut attempted = false;
    let interrupted = match stage_and_commit(&plan, &mut backup, &action, &mut attempted) {
        Ok(()) => None,
        Err(error @ GitActionError::CommitUnconfirmed(_)) => Some(error),
        Err(error) if !attempted => return Err(error),
        Err(error) => return Err(undo_staging(&plan, &backup, error, backups)),
    };

    // Git updates the ref before running post-commit. Check our transaction
    // before considering any index recovery, even if the hook timed out.
    let read = |args: &[&str]| git_opt(workspace, args, STATUS_TIMEOUT);
    // A hook can amend our commit, leaving a different tree with the
    // same parent. Name this transaction in Git's own reflog. A hook's
    // child git may inherit the action, so take its oldest occurrence,
    // refusing an ambiguous run that extends outside the window.
    let landed = || {
        let branch = target.branch.as_deref()?;
        let log = read(&[
            "reflog",
            "show",
            "--no-show-signature",
            "--format=%H%x00%gs",
            "-65",
            branch,
        ])?;
        let prefix = format!("{action}:");
        let (position, oid) = log
            .lines()
            .enumerate()
            .filter_map(|(pos, line)| {
                let (oid, subject) = line.split_once('\0')?;
                subject.starts_with(&prefix).then_some((pos, oid))
            })
            .last()?;
        (position < 64
            && matches!(oid.len(), 40 | 64)
            && oid.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| oid.to_owned())
    };
    let commit = match (landed().or_else(landed), interrupted) {
        (Some(oid), _) => oid,
        (None, Some(error)) => return Err(undo_staging(&plan, &backup, error, backups)),
        (None, None) => {
            tracing::warn!("a commit landed, but its id could not be read");
            String::new()
        }
    };
    let short_commit = read(&["rev-parse", "--short", &commit])
        .unwrap_or_else(|| commit.chars().take(SHORT_COMMIT_CHARS).collect());
    let [log, no_signatures, utf8] = git::LOG;
    let subject = read(&[log, no_signatures, utf8, "-1", "--format=%s", &commit])
        .unwrap_or_else(|| message.lines().next().unwrap_or_default().trim().to_owned());
    let status = status_blocking(workspace).unwrap_or_else(|error| {
        tracing::warn!(%error, "a commit landed, but the status after it could not be read");
        let mut fallback = status_after_commit(status, include_unstaged, paths.is_some());
        fallback.head_commit = Some(commit.clone());
        fallback
    });
    Ok(GitCommitResult {
        commit,
        short_commit,
        subject,
        status,
    })
}

/// How much of a commit id stands in for the short one git would print.
const SHORT_COMMIT_CHARS: usize = 7;

/// The status before a commit, as that commit left it, for when the real one
/// cannot be read. The change lists of a commit of named paths stay as they
/// were: the next read corrects them.
fn status_after_commit(
    mut status: GitThreadStatus,
    include_unstaged: bool,
    named_paths: bool,
) -> GitThreadStatus {
    if !named_paths {
        status.staged = GitChangeSet::default();
        status.staged_renames = Vec::new();
        if include_unstaged {
            status.unstaged = GitChangeSet::default();
            status.untracked = GitChangeSet::default();
        }
    }
    if status.upstream.is_some() {
        status.ahead += 1;
    }
    if let Some(target) = &mut status.push_target {
        if target.remote_branch_exists {
            target.ahead += 1;
        }
        target.ahead_of_default = target.ahead_of_default.map(|ahead| ahead + 1);
    }
    status
}

/// One commit request, validated: what [`stage_and_commit`] writes.
struct CommitPlan<'a> {
    workspace: &'a Path,
    message: &'a str,
    include_unstaged: bool,
    /// The validated selection; `None` commits the index.
    chosen: Option<&'a [String]>,
    /// The selection as git is asked for it ([`selection_pathspecs`]).
    paths: Option<&'a [String]>,
    /// Chosen paths the person was told would include unstaged changes.
    whole: Option<&'a [String]>,
    /// How the selection reaches git; `Some` with `paths`.
    route: Option<SelectionRoute>,
    /// What a rerun after a held lock must still find (ADR-194).
    target: &'a CommitTarget,
    expect: Option<&'a GitTarget>,
    budget: &'a CommitBudget,
}

/// Said when rein cannot tell whether its staging is still there.
const MAYBE_STAGED: &str = "Files rein staged for this commit may still be staged.";

/// Puts the index back after a commit that failed once rein had staged files
/// for it, and returns the failure, saying so when the index could not be.
///
/// Only while the branch and its commit are the ones the commit started from:
/// a commit that landed after all keeps its index, and so does a branch that
/// a hook or another git moved.
fn undo_staging(
    plan: &CommitPlan<'_>,
    backup: &git::IndexBackup,
    error: GitActionError,
    backups: Option<&Path>,
) -> GitActionError {
    let &CommitPlan {
        workspace, target, ..
    } = plan;
    let recover = |failure: GitActionError| {
        let note = backups.and_then(|root| {
            // A hook can move HEAD, even from an unborn branch.
            let base = target.head.clone().or_else(|| empty_tree(workspace).ok());
            backup.recovery(root, base.as_deref())
        });
        match note {
            Some(note) => failure.with_note(&note),
            None => failure,
        }
    };
    if !backup.added() {
        // An `add` that failed can have staged some of its files. Otherwise only
        // a hook or another writer could have changed this index. Offer
        // inspection without ever overwriting the newer staging.
        let note = if plan.include_unstaged || plan.paths.is_some() {
            MAYBE_STAGED
        } else {
            "The index may have changed. Review the staged files before retrying."
        };
        return if backup.untouched(workspace, STATUS_TIMEOUT) {
            error
        } else {
            recover(error.with_note(note))
        };
    }
    // The commit's own budget may be what ran out.
    let budget = CommitBudget {
        limit: STATUS_TIMEOUT,
        deadline: Instant::now() + STATUS_TIMEOUT,
    };
    if !commit_target(workspace, &budget).is_ok_and(|now| now == *target) {
        return recover(match backup.still_staged(workspace, STATUS_TIMEOUT) {
            // A hook can reset the index to a different HEAD, losing
            // partial staging even though the new index is clean. A clean
            // index alone does not prove that our commit landed.
            Some(false) => error,
            Some(true) => error.with_note(
                "The files rein staged for this commit are still staged, because the branch or its last commit may have changed meanwhile.",
            ),
            None => error.with_note(MAYBE_STAGED),
        });
    }
    let unchanged = || commit_target(workspace, &budget).is_ok_and(|now| now == *target);
    let left = budget.deadline.saturating_duration_since(Instant::now());
    recover(match backup.restore(workspace, left, unchanged) {
        git::Restore::Partial => error.with_note("Other changes are still staged. Review the index before retrying."),
        git::Restore::Restored => return error,
        git::Restore::Changed => error.with_note(
            "Changes are still staged. A filter or another writer may have changed the index. Review it before trying again.",
        ),
        git::Restore::Locked => error.with_note(
            "The files rein staged for this commit are still staged, because another git process holds the index lock.",
        ),
        git::Restore::Unsure => error.with_note(MAYBE_STAGED),
        git::Restore::Failed => {
            error.with_note("The files rein staged for this commit are still staged.")
        }
    })
}

/// Stages what `plan` names and commits it. `backup` learns what rein staged,
/// so the caller can undo exactly that when this fails.
fn stage_and_commit(
    plan: &CommitPlan<'_>,
    backup: &mut git::IndexBackup,
    action: &str,
    attempted: &mut bool,
) -> Result<(), GitActionError> {
    let &CommitPlan {
        workspace,
        message,
        include_unstaged,
        chosen,
        paths,
        whole,
        route,
        target,
        expect,
        budget,
    } = plan;
    let check = || {
        if let Some(expect) = expect {
            check_target(workspace, expect, "committed")?;
        }
        ensure_commit_target(workspace, target, budget, "commit")
    };
    // Both add and commit --only can take new changes from disk. Check
    // before each real write, including a retry after waiting for a lock.
    let before_write = || {
        if let (false, Some(paths), Some(whole)) = (include_unstaged, paths, whole) {
            refuse_new_unstaged(workspace, paths, whole, budget)?;
        }
        check()
    };
    if include_unstaged || paths.is_some() {
        let mut args = vec!["--literal-pathspecs", "add"];
        if include_unstaged {
            args.push("-A");
        } else {
            // Only tracked changes; untracked files need the checkbox.
            args.push("-u");
        }
        let addable = paths
            .map(|paths| paths_to_add(workspace, paths, budget))
            .transpose()?;
        // `add` only adds, so on a git that can't read paths from its input
        // a long selection is staged in runs that each fit.
        let runs: Vec<(Vec<&str>, Option<Vec<u8>>)> = match (&addable, route) {
            (Some(paths), _) if paths.is_empty() => Vec::new(),
            (Some(paths), Some(route)) if !route.add_on_command_line => {
                if route.stdin {
                    let mut run = args.clone();
                    push_stdin_pathspecs(&mut run);
                    vec![(run, Some(nul_pathspecs(paths)))]
                } else {
                    path_batches(Some(paths.as_slice()))
                        .into_iter()
                        .flatten()
                        .map(|batch| {
                            let mut run = args.clone();
                            run.push("--");
                            run.extend(batch.iter().map(String::as_str));
                            (run, None)
                        })
                        .collect()
                }
            }
            (Some(paths), _) => {
                let mut run = args.clone();
                run.push("--");
                run.extend(paths.iter().map(String::as_str));
                vec![(run, None)]
            }
            (None, _) => {
                let mut run = args.clone();
                run.extend(["--", "."]);
                vec![(run, None)]
            }
        };
        for (run, input) in &runs {
            let mut prepare = || {
                check()?;
                crate::server::check_effect().map_err(|e| GitActionError::Conflict(e.message))?;
                backup.prepare_add(workspace, run, input.as_deref(), budget.read()?);
                before_write()?;
                if !backup.unchanged() {
                    return Err(GitActionError::Conflict("The index changed during staging preparation. Review the new staged changes before trying again.".into()));
                }
                Ok(())
            };
            prepare()?;
            *attempted = true;
            git_write_input(
                workspace,
                run,
                input.as_deref(),
                git::failed_on_lock,
                prepare,
                budget,
            )?;
            backup.staged();
        }
    }

    let prefix = if paths.is_none() {
        let bytes =
            git::run_bytes_with_timeout(workspace, ["rev-parse", "--show-prefix"], budget.read()?)
                .map_err(|e| budget.read_error(e))?;
        let prefix = bytes
            .strip_suffix(b"\n")
            .and_then(|raw| std::str::from_utf8(raw).ok())
            .ok_or_else(|| {
                GitActionError::Git("Git could not confirm the workspace prefix.".into())
            })?;
        prefix.to_owned()
    } else {
        String::new()
    };

    // The "nothing to commit" answer covers exactly the paths this request
    // names, so a staged change elsewhere neither enables nor blocks it.
    // Git commits a staged submodule whatever `diff.ignoreSubmodules` hides
    // from `git diff`, so every check of what is staged asks for them.
    let staged = match paths {
        Some(paths) => {
            let mut staged = Vec::new();
            for batch in path_batches(Some(paths)).into_iter().flatten() {
                let mut args = vec![
                    "--literal-pathspecs",
                    "diff",
                    "--cached",
                    "--name-only",
                    "--ignore-submodules=none",
                    "-z",
                    "--relative",
                    "--",
                ];
                args.extend(batch.iter().map(String::as_str));
                staged.extend(git_bytes(workspace, &args, budget.read()?)?);
            }
            staged
        }
        None => staged_snapshot(workspace, &prefix, budget)?,
    };
    if let (Some(paths), Some(route)) = (paths, route)
        && route.commit_whole_index
        && staged_outside(workspace, paths, budget.read()?)?
    {
        return Err(GitActionError::Conflict(
            "another git process staged changes outside the selected files while rein was staging them; review the staged changes, then commit again".into(),
        ));
    }
    if staged.iter().all(|byte| *byte == 0) {
        return Err(GitActionError::InvalidRequest(if paths.is_some() {
            "nothing under those paths is ready to commit; stage or include changes first".into()
        } else if include_unstaged {
            "there is nothing to commit in this workspace".into()
        } else {
            "nothing is staged; stage changes or include unstaged changes first".into()
        }));
    }

    // The message is always the value of `-m`, and `--` ends the option list.
    // `--only` records these paths and leaves other staged work staged.
    let mut args = vec!["--literal-pathspecs", "commit"];
    if strips_user_lines(workspace, message, budget)? {
        args.push("--cleanup=whitespace");
    }
    let mut input = None;
    // On a git too old to read paths from its input, a selection too long for
    // one command line is committed as the whole index: the route was only
    // allowed when nothing outside the selection is staged, and the recheck
    // below keeps it that way.
    let whole_index = route.is_some_and(|route| route.commit_whole_index);
    match (paths, route) {
        (Some(_), Some(route)) if route.commit_whole_index => {
            args.extend(["-m", message, "--"]);
        }
        (Some(paths), Some(route)) if route.stdin && !route.commit_on_command_line => {
            args.extend(["--only", "-m", message]);
            push_stdin_pathspecs(&mut args);
            input = Some(nul_pathspecs(paths));
        }
        (Some(paths), _) => {
            args.extend(["--only", "-m", message, "--"]);
            args.extend(paths.iter().map(String::as_str));
        }
        (None, _) => args.extend(["-m", message, "--"]),
    }
    // The lock holder may have staged more of a partially staged file,
    // even when every path is unchanged. `--only` leaves the rest of the index alone.
    let recheck = || {
        check()?;
        if paths.is_none() && staged_snapshot(workspace, &prefix, budget)? != staged {
            return Err(GitActionError::Conflict(
                "another git process changed what is staged while rein waited for it; review the staged changes, then commit again".into(),
            ));
        }
        if whole_index
            && let Some(paths) = paths
            && staged_outside(workspace, paths, budget.read()?)?
        {
            return Err(GitActionError::Conflict(
                "another git process staged changes outside the selected files while rein waited for it; review the staged changes, then commit again".into(),
            ));
        }
        Ok(())
    };
    // Only this worktree's own index lock is waited out: a branch named
    // `…index` has a ref lock ending in `index.lock` too, taken after hooks.
    let index = git::run_path_with_timeout(
        workspace,
        ["rev-parse", "--path-format=absolute", "--git-path", "index"],
        budget.read()?,
    )
    .map_err(GitActionError::Git)?;
    // Whatever the paths matched, only a chosen file is committed.
    let only_chosen = || match chosen {
        Some(chosen) => {
            let recorded =
                would_commit(workspace, &args, input.as_deref(), &index, &recheck, budget)?;
            refuse_unchosen(chosen, recorded.iter().map(Vec::as_slice))
        }
        None => Ok(()),
    };
    only_chosen()?;
    recheck()?;
    before_write()?;
    *attempted = true;
    if let Err(error) = git_write_output(
        workspace,
        &args,
        input.as_deref(),
        |output| git::died_on_index_lock(output, &index),
        || {
            recheck()?;
            only_chosen()?;
            before_write()
        },
        budget,
        Some(action),
    )
    .and_then(|out| git::into_text(out).map_err(GitActionError::Git))
    {
        let GitActionError::Git(message) = error else {
            return Err(error);
        };
        return Err(GitActionError::Git(format!(
            "git commit failed: {}",
            tail(&message)
        )));
    }
    Ok(())
}

/// A staged-only selection names files to keep excluded ones out. Of those
/// named, only files shown as partly staged may be taken whole. Ask Git for
/// the actual paths, even when the status list was cut short, and the way the
/// status does: a file that was only touched has no new changes.
fn refuse_new_unstaged(
    workspace: &Path,
    paths: &[String],
    whole: &[String],
    budget: &CommitBudget,
) -> Result<(), GitActionError> {
    let allowed: HashSet<_> = whole.iter().map(|path| path.as_bytes()).collect();
    // Never the refresh that is saved: the commit holds the index to its copy.
    let index = git::private_index(workspace, budget.read()?);
    for batch in path_batches(Some(paths)).into_iter().flatten() {
        let mut args = vec!["-c", "diff.autoRefreshIndex=false", "--literal-pathspecs"];
        args.push(worktree_diff_command(index.as_ref(), "diff-files"));
        args.extend(["--relative", "--no-renames", "--ignore-submodules=dirty"]);
        // Without an index of its own the count tells a touched text file apart.
        args.push(if index.is_some() {
            "--raw"
        } else {
            "--numstat"
        });
        args.extend(["-z", "--"]);
        args.extend(batch.iter().map(String::as_str));
        let found: Vec<Vec<u8>> = match &index {
            Some(index) => {
                let raw =
                    git::run_bytes_with_index(workspace, index.path(), &args, index.remaining())
                        .map_err(|error| budget.read_error(error))?;
                git::content_changes(workspace, index, &raw)
                    .into_iter()
                    .map(|record| record.path)
                    .collect()
            }
            None => git::run_bytes_with_timeout(workspace, &args, budget.read()?)
                .map_err(|error| budget.read_error(error))?
                .split(|byte| *byte == 0)
                .filter_map(|row| row.splitn(3, |byte| *byte == b'\t').nth(2))
                .map(<[u8]>::to_vec)
                .collect(),
        };
        if let Some(path) = found.iter().find(|path| !allowed.contains(path.as_slice())) {
            return Err(GitActionError::Conflict(format!(
                "{} now has unstaged changes. Review the selected files before committing.",
                String::from_utf8_lossy(path)
            )));
        }
    }
    Ok(())
}

/// The selection as the pathspecs git gets. A pathspec that names a folder
/// takes everything in it, so a chosen file that a folder has replaced is left
/// out when chosen files are in that folder: committing them removes the file
/// anyway, and `git commit --only` refuses a path that is a folder.
fn selection_pathspecs(workspace: &Path, chosen: &[String]) -> Vec<String> {
    let names: BTreeSet<&str> = chosen.iter().map(String::as_str).collect();
    chosen
        .iter()
        .filter(|path| {
            let folder = format!("{}/", path.trim_end_matches('/'));
            let replaced = names
                .range::<str, _>((Bound::Excluded(folder.as_str()), Bound::<&str>::Unbounded))
                .next()
                .is_some_and(|next| next.starts_with(&folder))
                && workspace
                    .join(path)
                    .symlink_metadata()
                    .is_ok_and(|meta| meta.is_dir());
            !replaced
        })
        .cloned()
        .collect()
}

/// Refuses `found`, the paths a commit of the chosen files records or a
/// message about them describes, when one of them was not chosen.
///
/// A choice names files, one by one. Git reads a path as that file or as
/// everything under a folder of that name, and gives the place of a file to a
/// folder (or the other way round) by dropping what was there. So the result
/// is compared, whatever led to it. A nested repository is listed as `name/`
/// and recorded as `name`.
fn refuse_unchosen<'a>(
    chosen: &[String],
    found: impl IntoIterator<Item = &'a [u8]>,
) -> Result<(), GitActionError> {
    let chosen: HashSet<&[u8]> = chosen
        .iter()
        .map(|path| path.trim_end_matches('/').as_bytes())
        .collect();
    match found.into_iter().find(|path| !chosen.contains(path)) {
        Some(path) => Err(unchosen_error(&String::from_utf8_lossy(path))),
        None => Ok(()),
    }
}

fn unchosen_error(path: &str) -> GitActionError {
    GitActionError::Conflict(format!(
        "the chosen files cannot be committed without {path}, which is not one of them (a file and a folder may have taken each other's place there). Choose it too, or commit everything"
    ))
}

/// The paths `commit`, a whole `git commit` command line, would record,
/// relative to `workspace`. Git answers itself (`--dry-run`), with the index it
/// would commit and without running a hook.
///
/// What a `pre-commit` hook stages is not in it, and is committed: that is
/// what such a hook is for, and git does the same everywhere.
fn would_commit(
    workspace: &Path,
    commit: &[&str],
    input: Option<&[u8]>,
    index: &Path,
    recheck: impl FnMut() -> Result<(), GitActionError>,
    budget: &CommitBudget,
) -> Result<Vec<Vec<u8>>, GitActionError> {
    // Both sides of a rename are named, each by itself.
    let mut args = vec!["-c", "status.renames=false", "-c", "diff.renames=false"];
    for arg in commit {
        args.push(*arg);
        if *arg == "commit" && !args.contains(&"--dry-run") {
            args.extend(["--dry-run", "--porcelain", "-z", "--untracked-files=no"]);
        }
    }
    let output = git_write_output(
        workspace,
        &args,
        input,
        |output| git::died_on_index_lock(output, index),
        recheck,
        budget,
        None,
    )?;
    // Exit 1 says that there is nothing to commit.
    if !matches!(output.0.code(), Some(0 | 1)) {
        return Err(
            git::into_text(output).map_or_else(GitActionError::Git, |_| {
                GitActionError::Git("git could not say what it would commit".into())
            }),
        );
    }
    let mut prefix =
        git::run_bytes_with_timeout(workspace, ["rev-parse", "--show-prefix"], budget.read()?)
            .map_err(|error| budget.read_error(error))?;
    if prefix.last() == Some(&b'\n') {
        prefix.pop();
    }
    Ok(porcelain_staged(&output.1)
        .into_iter()
        // A path outside the workspace keeps its full name: no chosen path
        // starts with a slash.
        .map(|path| match path.strip_prefix(prefix.as_slice()) {
            Some(inside) => inside.to_vec(),
            None => [b"/".as_slice(), path].concat(),
        })
        .collect())
}

/// The paths `git status --porcelain -z` lists as staged.
fn porcelain_staged(output: &[u8]) -> Vec<&[u8]> {
    let mut staged = Vec::new();
    let mut records = output.split(|byte| *byte == 0);
    while let Some(record) = records.next() {
        // `XY <path>`; `X` is the index against `HEAD`.
        let (Some(state), Some(path)) = (record.first(), record.get(3..)) else {
            continue;
        };
        if !matches!(state, b' ' | b'?' | b'!') {
            staged.push(path);
        }
        // The old name follows, should git report a rename all the same.
        if record[..2].iter().any(|state| matches!(state, b'R' | b'C'))
            && let Some(old) = records.next()
        {
            staged.push(old);
        }
    }
    staged
}

/// Refuses chosen files among which one is staged as gone while something new
/// is at its path. Git takes a chosen path as it is on disk, so the commit
/// would record the new file instead of the staged deletion.
///
/// The old name of a staged rename comes along with the new one (the app adds
/// it), so it is no choice of the file that has that name now. A plain
/// deletion is only named by who chose the path: with `include_unstaged` that
/// means the new file. A folder in the place of a chosen file is never meant:
/// its files are listed, and chosen, by themselves.
///
/// A file taken out of git and kept on disk, ignored from now on, is refused
/// with `include_unstaged` as well: `git add` takes no ignored file, and would
/// refuse everything chosen with it.
///
/// This is the early answer, before anything is staged or read for a model;
/// [`would_commit`] has the last word on a commit.
fn refuse_replaced_paths(
    workspace: &Path,
    paths: &[String],
    include_unstaged: bool,
    limit: Duration,
) -> Result<(), GitActionError> {
    let staged = git_bytes(
        workspace,
        &[
            "diff",
            "--cached",
            "--relative",
            "--name-status",
            "--ignore-submodules=none",
            "-z",
        ],
        limit,
    )?;
    let mut records = staged
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty());
    let mut gone = Vec::new();
    let mut taken_out = Vec::new();
    while let Some(status) = records.next() {
        let path = records.next().and_then(utf8_path);
        let renamed_to = match status.first() {
            Some(b'R' | b'C') => records.next().and_then(utf8_path),
            _ => None,
        };
        let implied = match status.first() {
            Some(b'D') => false,
            Some(b'R') => renamed_to.is_some_and(|to| {
                paths
                    .iter()
                    .any(|path| *path == to || to.starts_with(&format!("{path}/")))
            }),
            _ => continue,
        };
        if let Some(path) = path
            && paths.contains(&path)
        {
            if implied || !include_unstaged {
                gone.push(path);
            } else {
                taken_out.push(path);
            }
        }
    }
    if include_unstaged {
        let chosen: HashSet<&String> = paths.iter().collect();
        for batch in path_batches(Some(paths)).into_iter().flatten() {
            let mut args = vec![
                "--literal-pathspecs",
                "ls-files",
                "--others",
                "--exclude-standard",
                "-z",
                "--",
            ];
            args.extend(batch.iter().map(String::as_str));
            let found = nul_paths(git_bytes(workspace, &args, limit)?);
            if let Some(path) = found.iter().find(|path| !chosen.contains(path)) {
                return Err(unchosen_error(path));
            }
        }
    }
    if !taken_out.is_empty() {
        for batch in path_batches(Some(&taken_out)).into_iter().flatten() {
            let mut args = vec![
                "--literal-pathspecs",
                "ls-files",
                "--others",
                "--ignored",
                "--exclude-standard",
                "-z",
                "--",
            ];
            args.extend(batch.iter().map(String::as_str));
            if let Some(kept) = nul_paths(git_bytes(workspace, &args, limit)?).first() {
                return Err(GitActionError::Conflict(format!(
                    "{kept} was taken out of git and is still on disk, where git ignores it. A commit of chosen files cannot record that: commit all staged files without unstaged changes, or commit everything"
                )));
            }
        }
    }
    if gone.is_empty() {
        return Ok(());
    }
    // Asked of git, which knows a rename that only changed a name's case.
    // Ignored files count: a commit of the path would take one too.
    for batch in path_batches(Some(&gone)).into_iter().flatten() {
        let mut args = vec!["--literal-pathspecs", "ls-files", "--others", "-z", "--"];
        args.extend(batch.iter().map(String::as_str));
        if let Some(found) = nul_paths(git_bytes(workspace, &args, limit)?).first() {
            return Err(GitActionError::Conflict(format!(
                "a new file is at {found}, whose old file is staged as renamed or deleted. A commit of chosen files cannot tell the two apart: commit all staged files without unstaged changes, or commit everything"
            )));
        }
    }
    Ok(())
}

/// The selected paths `git add` can match: those on disk or in the index. A
/// staged deletion, and the old name of a staged rename, is in neither: it
/// is staged already, and `add` would refuse the whole selection over it,
/// while `commit --only` still finds it in `HEAD`.
fn paths_to_add(
    workspace: &Path,
    paths: &[String],
    budget: &CommitBudget,
) -> Result<Vec<String>, GitActionError> {
    let (mut addable, gone): (Vec<String>, Vec<String>) = paths
        .iter()
        .cloned()
        .partition(|path| workspace.join(path).symlink_metadata().is_ok());
    if gone.is_empty() {
        return Ok(addable);
    }
    let mut tracked = Vec::new();
    for batch in path_batches(Some(&gone)).into_iter().flatten() {
        let mut args = vec!["--literal-pathspecs", "ls-files", "-z", "--"];
        args.extend(batch.iter().map(String::as_str));
        tracked.extend(nul_paths(git_bytes(workspace, &args, budget.read()?)?));
    }
    addable.extend(gone.into_iter().filter(|path| {
        let folder = format!("{path}/");
        tracked
            .iter()
            .any(|tracked| tracked == path || tracked.starts_with(&folder))
    }));
    Ok(addable)
}

/// Most files a conflict-marker refusal names.
const MARKED_FILES_NAMED: usize = 5;

/// Refuses a commit that would stage a file whose merge conflict is not
/// resolved: `git add` marks it resolved whatever it holds (t3code #35132).
///
/// A conflict from `stash pop`, `merge --squash`, `cherry-pick -n` or
/// `checkout -m` leaves no operation in progress, only unmerged index
/// entries, so those are asked for. One whose file no longer has both markers
/// was resolved by hand and commits as usual.
fn refuse_conflict_markers(
    workspace: &Path,
    paths: Option<&[String]>,
    budget: &CommitBudget,
) -> Result<(), GitActionError> {
    let mut unmerged = std::collections::BTreeSet::new();
    for batch in path_batches(paths) {
        let mut args = vec!["--literal-pathspecs", "ls-files", "-u", "-z"];
        if let Some(batch) = batch {
            args.push("--");
            args.extend(batch.iter().map(String::as_str));
        }
        // `<mode> <blob> <stage>\t<path>`, one record per stage.
        for record in git_bytes(workspace, &args, budget.read()?)?.split(|byte| *byte == 0) {
            if let Some(tab) = record.iter().position(|byte| *byte == b'\t') {
                unmerged.insert(record[tab + 1..].to_vec());
            }
        }
    }
    let mut marked = Vec::new();
    for path in &unmerged {
        let file = workspace.join(git::path_from_bytes(path));
        // A deleted file, a symlink and a submodule hold no markers.
        if !file
            .symlink_metadata()
            .is_ok_and(|meta| meta.file_type().is_file())
        {
            continue;
        }
        let name = String::from_utf8_lossy(path).into_owned();
        match std::fs::File::open(&file).and_then(has_conflict_markers) {
            Ok(true) => marked.push(name),
            Ok(false) => {}
            Err(error) => {
                return Err(GitActionError::Conflict(format!(
                    "{name} has a merge conflict and could not be read to check that it is resolved ({error}); nothing was committed"
                )));
            }
        }
    }
    if marked.is_empty() {
        return Ok(());
    }
    let more = marked.len().saturating_sub(MARKED_FILES_NAMED);
    marked.truncate(MARKED_FILES_NAMED);
    let mut names = marked.join(", ");
    if more > 0 {
        names.push_str(&format!(" and {more} more"));
    }
    Err(GitActionError::Conflict(format!(
        "nothing was committed: a merge conflict still has its markers (<<<<<<< and >>>>>>>) in {names}; resolve it, then commit again"
    )))
}

/// Whether `file` has both a line that opens a conflict (`<<<<<<<`) and one
/// that closes it (`>>>>>>>`). A `=======` line alone is ordinary text (a
/// heading's underline). Seven or more, so a longer
/// `conflict-marker-size` is found too. Read in pieces, whatever its size.
fn has_conflict_markers(mut file: impl std::io::Read) -> std::io::Result<bool> {
    const MARKER: usize = 7;
    let (mut opens, mut closes) = (false, false);
    // The run of one marker character that starts the current line, while
    // it lasts.
    let mut run = Some((0u8, 0usize));
    let mut end_run = |run: Option<(u8, usize)>| {
        if let Some((mark, length)) = run
            && length >= MARKER
        {
            opens |= mark == b'<';
            closes |= mark == b'>';
        }
        opens && closes
    };
    let mut chunk = [0u8; 64 * 1024];
    loop {
        let read = match file.read(&mut chunk) {
            Ok(0) => return Ok(end_run(run)),
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        for &byte in &chunk[..read] {
            if byte == b'\n' {
                if end_run(run) {
                    return Ok(true);
                }
                run = Some((0, 0));
                continue;
            }
            run = match run {
                None => None,
                Some((_, 0)) if matches!(byte, b'<' | b'>') => Some((byte, 1)),
                Some((mark, length)) if length > 0 && byte == mark => Some((mark, length + 1)),
                // A marker is followed by its label or the line's end.
                Some(_) if matches!(byte, b' ' | b'\r') => {
                    end_run(run);
                    None
                }
                Some(_) => None,
            };
        }
    }
}

/// The whole index relative to HEAD, read fresh on every attempt. Compare
/// modes, full object IDs and NUL-delimited paths without rename heuristics.
/// Within what is left of `budget`.
fn staged_snapshot(
    workspace: &Path,
    prefix: &str,
    budget: &CommitBudget,
) -> Result<Vec<u8>, GitActionError> {
    let staged = git::run_bytes_with_timeout(
        workspace,
        [
            "diff",
            "--cached",
            "--raw",
            "--no-abbrev",
            "--no-renames",
            "--no-relative",
            "--ignore-submodules=none",
            "-z",
        ],
        budget.read()?,
    )
    .map_err(|error| budget.read_error(error))?;

    // Without rename detection each raw record is metadata NUL path NUL.
    // Check the very same snapshot for staged paths outside a subfolder.
    for path in staged.split(|byte| *byte == 0).skip(1).step_by(2) {
        if std::str::from_utf8(path).is_err() {
            let folder = path
                .iter()
                .rposition(|b| *b == b'/')
                .map(|slash| String::from_utf8_lossy(&path[..slash]).into_owned())
                .unwrap_or_else(|| "the repository root".to_owned());
            return Err(GitActionError::InvalidRequest(format!(
                "a staged file in {folder} has a name that is not UTF-8 and cannot be shown. Rename it or commit it with Git first."
            )));
        }
        if !path.starts_with(prefix.as_bytes()) {
            return Err(GitActionError::InvalidRequest(format!(
                "the index has staged changes outside this workspace ({}); commit or unstage them there first",
                String::from_utf8_lossy(path)
            )));
        }
    }
    Ok(staged)
}

/// Names an in-progress operation instead of a detached `HEAD` when both are
/// true, because the rebase tells the person what to do.
fn refuse_in_progress(
    workspace: &Path,
    status: &GitThreadStatus,
    action: &str,
) -> Result<(), GitActionError> {
    let operation = match status.operation {
        Some(operation) => operation.label(),
        None if revert_in_progress(workspace) => "revert",
        None => return Ok(()),
    };
    Err(GitActionError::Conflict(format!(
        "a {operation} is in progress; finish or abort it before {action}"
    )))
}

/// Whether a `git revert` stopped on a conflict, or has more commits to go.
///
/// Refused here and not reported in the status: [`GitOperation`] is closed on
/// the wire, and an older client could not read a status that names another.
/// `REVERT_HEAD` alone is not enough: `git revert --no-commit` leaves it
/// behind for a commit someone means to make.
fn revert_in_progress(workspace: &Path) -> bool {
    let [reverting, sequencer] =
        git_paths_exist(workspace, ["REVERT_HEAD", "sequencer"], STATUS_TIMEOUT);
    reverting
        && (sequencer
            || git_bytes(
                workspace,
                &["ls-files", "-u", "-z", "--", ":/"],
                STATUS_TIMEOUT,
            )
            .is_ok_and(|unmerged| !unmerged.is_empty()))
}

/// The remote a branch is pushed to.
///
/// An explicit choice wins, in git's own order: `branch.<name>.pushRemote`,
/// then `remote.pushDefault`. Such a value must name a remote of this
/// workspace (git also accepts `.` or a URL there; rein refuses those rather
/// than push somewhere else). Without one, the branch's remote
/// (`branch.<name>.remote`) is used only where git's `simple` push would use
/// it: when the branch tracks the same-name branch there. A branch that
/// tracks another branch (`feature` cut from `upstream/main`, as `gh repo
/// fork` leaves it) is pushed to `origin`, the forge remote in every layout
/// rein creates; without `origin`, the branch's remote, else the only remote.
fn push_remote(workspace: &Path, branch: &str) -> Result<String, GitActionError> {
    let remotes = parse_remotes(&git_text(workspace, &["remote"], STATUS_TIMEOUT)?);
    let config = [
        raw_config(workspace, &format!("branch.{branch}.pushRemote"))?,
        raw_config(workspace, "remote.pushDefault")?,
        raw_config(workspace, &format!("branch.{branch}.remote"))?.filter(|v| v != "."),
        raw_config(workspace, &format!("branch.{branch}.merge"))?,
    ];
    choose_remote(&remotes, branch, config)
}

// Also collect configured fetch URLs for transports rewritten to local paths.
// Git normalises section and key case but preserves branch and remote names.
// The last value wins, as with --get.
fn push_config(workspace: &Path, branch: &str) -> Option<[Option<String>; 4]> {
    let (status, out, stderr) = git::run_raw_command_with_input(
        git::command(workspace).args([
            "config",
            "-z",
            "--get-regexp",
            r"^(branch\..*\.(pushremote|remote|merge)|remote\.pushdefault|remote\..*\.url)$",
        ]),
        None,
        STATUS_TIMEOUT,
    )
    .ok()?;
    if !status.success() && (status.code() != Some(1) || !out.is_empty() || !stderr.is_empty()) {
        return None;
    }
    let keys = [
        format!("branch.{branch}.pushremote"),
        "remote.pushdefault".into(),
        format!("branch.{branch}.remote"),
        format!("branch.{branch}.merge"),
    ];
    let mut result = [None, None, None, None];
    for record in out.split(|byte| *byte == 0) {
        let mut fields = record.splitn(2, |byte| *byte == b'\n');
        let key = fields.next()?;
        let value = fields.next().unwrap_or_default();
        if key.starts_with(b"remote.") && key.ends_with(b".url") {
            // A rewrite can hide a forge. Save the same answer as a later
            // `git config --get` without requiring other remotes to be UTF-8.
            READ_MEMO.with(|memo| {
                if let Some(memo) = memo.borrow_mut().as_mut()
                    && let Ok(key) = std::str::from_utf8(key)
                {
                    let args = vec!["config".into(), "--get".into(), key.to_owned()];
                    memo.insert((workspace.to_owned(), args), Ok(value.to_vec()));
                }
            });
        } else if let Some(i) = keys.iter().position(|k| k.as_bytes() == key) {
            let value = std::str::from_utf8(value).ok()?;
            result[i] = (i < 2 || value != ".").then(|| value.to_owned());
        }
    }
    Some(result)
}

fn choose_remote(
    remotes: &[String],
    branch: &str,
    [push, default, tracked, merge]: [Option<String>; 4],
) -> Result<String, GitActionError> {
    for (key, value) in [
        (format!("branch.{branch}.pushRemote"), push),
        ("remote.pushDefault".to_owned(), default),
    ] {
        if let Some(remote) = value {
            if remotes.contains(&remote) {
                validate_remote(&remote)?;
                return Ok(remote);
            }
            return Err(GitActionError::InvalidRequest(format!(
                "{key} must name a remote of this workspace"
            )));
        }
    }
    let branch_remote = tracked.filter(|remote| remotes.contains(remote));
    let tracks_same_name = merge.as_deref() == Some(format!("refs/heads/{branch}").as_str());
    if let Some(remote) = &branch_remote
        && tracks_same_name
    {
        return Ok(remote.clone());
    }
    if remotes.iter().any(|remote| remote == "origin") {
        return Ok("origin".to_owned());
    }
    if let Some(remote) = branch_remote {
        return Ok(remote);
    }
    match remotes.len() {
        1 => Ok(remotes[0].clone()),
        0 => Err(GitActionError::InvalidRequest(
            "the workspace has no git remote to push to".into(),
        )),
        _ => Err(GitActionError::InvalidRequest(
            "the workspace has several remotes and none is origin. Choose a push remote in Git configuration.".into()
        )),
    }
}

fn config_bool(workspace: &Path, key: &str) -> Result<bool, GitActionError> {
    optional_answer(
        workspace,
        &["config", "--bool", "--get", key],
        STATUS_TIMEOUT,
    )
    .map(|answer| answer.as_deref() == Some("true"))
    .map_err(|_| GitActionError::Git("Git could not read the push settings.".into()))
}

fn refuse_mirror(workspace: &Path, remote: &str) -> Result<(), GitActionError> {
    if config_bool(workspace, &format!("remote.{remote}.mirror"))? {
        return Err(GitActionError::Conflict(
            "This remote is configured as a mirror. Choose a remote that accepts a single branch."
                .into(),
        ));
    }
    Ok(())
}

/// A config value as set. Only Git's missing-key exit means unset. Unlike
/// [`branch_config`], `.` is kept, so an explicit `pushRemote = .` is refused
/// instead of being read as unset.
fn raw_config(workspace: &Path, key: &str) -> Result<Option<String>, GitActionError> {
    optional_answer(workspace, &["config", "--get", key], STATUS_TIMEOUT)
        .map_err(|_| GitActionError::Git("Git could not read the push settings.".into()))
}

/// Whether a push to `remote` should set the branch's upstream.
///
/// A branch that tracks nothing gets one. A branch that tracks a branch on
/// the same remote is re-pointed to the pushed branch (a branch cut from
/// `origin/main` and pushed to `origin` tracks `origin/<branch>` afterwards,
/// as before). A branch that tracks another remote (`feature` tracking
/// `upstream/main` in a fork, pushed to `origin`) keeps the upstream someone
/// chose.
fn should_set_upstream(
    workspace: &Path,
    branch: &str,
    remote: &str,
    skip_existing: bool,
) -> Result<bool, GitActionError> {
    let merge = raw_config(workspace, &format!("branch.{branch}.merge"))?;
    let tracked = raw_config(workspace, &format!("branch.{branch}.remote"))?;
    Ok(match (tracked.as_deref(), merge.as_deref()) {
        (_, None) | (None | Some("."), _) => true,
        (Some(tracked), Some(merge)) => {
            tracked == remote && (!skip_existing || merge != format!("refs/heads/{branch}"))
        }
    })
}

fn checked_ref(workspace: &Path, reference: &str) -> Result<bool, GitActionError> {
    optional_answer(
        workspace,
        &["rev-parse", "--verify", "--quiet", reference],
        STATUS_TIMEOUT,
    )
    .map(|value| value.is_some())
    .map_err(GitActionError::Git)
}

/// Whether every push destination already has this branch at `HEAD`.
///
/// `refs/remotes/<remote>/<branch>` is only what the last fetch saw. A branch
/// deleted on the forge keeps that ref until `fetch --prune`, so a decision
/// made from it can skip the push a pull request needs; a ref that a fetch has
/// not advanced can hide a remote that moved. A dry-run push asks the exact
/// targets the real push will use — the named remote, every `pushurl` and any
/// `insteadOf` rewrite resolved once, the same way `git push` resolves them —
/// so it cannot query a different repository than the ones about to be
/// written. Every destination must report the branch as up to date; one
/// `[new branch]` among several is still a push the pull request needs.
/// It also answers through [`classify_push_failure`], so a rejected credential
/// or branch is reported as one instead of as raw git output.
fn remote_is_up_to_date(
    workspace: &Path,
    remote: &str,
    branch: &str,
    limit: Duration,
) -> Result<bool, GitActionError> {
    refuse_mirror(workspace, remote)?;
    let args = dry_run_push_args(branch, remote);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let refspec = format!("refs/heads/{branch}:refs/heads/{branch}");
    // A dry run with `--no-verify` sends nothing and runs no hook, so it is
    // safe to repeat after a dropped transfer, as a fetch is.
    let (success, stdout, stderr) = match git::run_network_read(workspace, &args, limit) {
        Ok(output) => combined(output),
        Err(error) => return Err(classify_push_error(&error)),
    };
    let flags = push_record_flags(&stdout, &refspec);
    if !success {
        return Err(classify_push_failure(&stdout, &stderr));
    }
    Ok(!flags.is_empty() && flags.iter().all(|flag| *flag == "="))
}

/// The porcelain flag of every record for one refspec in a push's stdout.
///
/// `git push --porcelain` prints one `<flag>\t<from>:<to>\t<summary>` record
/// per ref and destination, so two `pushurl`s report the branch twice. An
/// empty answer means git said nothing about the branch.
fn push_record_flags<'a>(stdout: &'a str, refspec: &str) -> Vec<&'a str> {
    stdout
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let flag = fields.next()?;
            (fields.next()? == refspec).then_some(flag)
        })
        .collect()
}

/// Push one checked object, regardless of what the branch names by spawn.
fn push_args(branch: &str, remote: &str, head: &str) -> Vec<String> {
    let mut args = push_command_args(branch, remote);
    args.pop();
    args.push(format!("{head}:refs/heads/{branch}"));
    args
}

/// The same push as a dry run, in porcelain form, for the pre-PR decision.
///
/// `--no-verify` belongs to this probe only: a dry run has no business running
/// the pre-push hook, which can fail, be slow, or change something. The real
/// push still runs it. `--recurse-submodules=no` is here for the same reason:
/// with `push.recurseSubmodules=on-demand` a dry run otherwise pushes
/// unpublished submodule commits for real, and the submodule's own pre-push
/// hook runs even though this command asks not to verify. The real push
/// checks unpublished submodules when recursion is configured.
fn dry_run_push_args(branch: &str, remote: &str) -> Vec<String> {
    let mut args = push_command_args(branch, remote);
    args.insert(3, "--dry-run".to_owned());
    args.insert(4, "--no-verify".to_owned());
    args.insert(5, "--recurse-submodules=no".to_owned());
    args
}

/// The push every caller shares: config hardening, porcelain, the remote and
/// the refspec.
fn push_command_args(branch: &str, remote: &str) -> Vec<String> {
    vec![
        "-c".to_owned(),
        "push.default=nothing".to_owned(),
        "push".to_owned(),
        "--porcelain".to_owned(),
        "--no-follow-tags".to_owned(),
        "--".to_owned(),
        remote.to_owned(),
        format!("refs/heads/{branch}:refs/heads/{branch}"),
    ]
}

/// Check the operation markers without a file scan. Unlike a best-effort
/// status label, an unreadable marker must stop the action.
fn network_guard(workspace: &Path, action: &str) -> Result<(), GitActionError> {
    operation_guard(workspace, action, &CommitBudget::start(), true)
}

fn operation_guard(
    workspace: &Path,
    action: &str,
    budget: &CommitBudget,
    wait_for_index: bool,
) -> Result<(), GitActionError> {
    let mut args = vec!["rev-parse", "--is-inside-work-tree"];
    if wait_for_index {
        args.extend(["--git-path", "index"]);
    }
    for name in [
        "rebase-merge",
        "rebase-apply",
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "sequencer",
    ] {
        args.extend(["--git-path", name]);
    }
    let raw = git_bytes(workspace, &args, budget.read()?)?;
    let invalid = || GitActionError::Git("could not verify git operation state".into());
    let text = std::str::from_utf8(&raw).map_err(|_| invalid())?;
    let mut lines = text.lines();
    if lines.next() != Some("true") {
        return Err(invalid());
    }
    if wait_for_index {
        let index = lines.next().filter(|p| !p.is_empty()).ok_or_else(invalid)?;
        reads::wait_for_lock(&workspace.join(index))?;
    }
    let mut exists = || {
        let path = lines
            .next()
            .filter(|line| !line.is_empty())
            .ok_or_else(invalid)?;
        workspace.join(path).try_exists().map_err(|_| invalid())
    };
    let flags = [
        exists()?,
        exists()?,
        exists()?,
        exists()?,
        exists()?,
        exists()?,
    ];
    if lines.next().is_some() {
        return Err(invalid());
    }
    let op = match flags {
        [true, ..] | [_, true, ..] => "rebase",
        [_, _, true, ..] => "merge",
        [_, _, _, true, ..] => "cherry-pick",
        [_, _, _, _, true, sequencer]
            if sequencer
                || !git_bytes(
                    workspace,
                    &["ls-files", "-u", "-z", "--", ":/"],
                    budget.read()?,
                )?
                .is_empty() =>
        {
            "revert"
        }
        _ => return Ok(()),
    };
    Err(GitActionError::Conflict(format!(
        "a {op} is in progress; finish or abort it before {action}"
    )))
}

/// Pushes the current branch, blocking.
#[cfg(test)]
pub(crate) fn push_blocking(
    workspace: &Path,
    set_upstream: bool,
) -> Result<GitPushResult, GitActionError> {
    push_pinned(workspace, set_upstream, None, &Cancel::new())
}

#[cfg(test)]
fn push_pinned(
    workspace: &Path,
    set_upstream: bool,
    expect: Option<&GitTarget>,
    cancel: &Cancel,
) -> Result<GitPushResult, GitActionError> {
    push_until(
        workspace,
        set_upstream,
        expect,
        cancel,
        Deadline::for_client(true, false),
    )
}
fn push_until(
    workspace: &Path,
    set_upstream: bool,
    expect: Option<&GitTarget>,
    cancel: &Cancel,
    deadline: Deadline,
) -> Result<GitPushResult, GitActionError> {
    let _writer = Writer::claim(workspace)?;
    let budget = CommitBudget::start();
    let target = commit_target(workspace, &budget)?;
    if let Some(expect) = expect {
        check_captured(workspace, &target, expect, "pushed")?;
    }
    network_guard(workspace, "pushing")?;
    let branch = target
        .branch
        .as_deref()
        .and_then(git::branch_of_ref)
        .ok_or_else(|| {
            GitActionError::Conflict(
                "the workspace has a detached HEAD; check out a branch before pushing".into(),
            )
        })?;
    validate_branch(&branch)?;
    let remote = push_remote(workspace, &branch)?;
    validate_remote(&remote)?;
    let destination = RemotePin::read(workspace, &remote)?;
    destination.confirm(expect)?;
    if !set_upstream && !checked_ref(workspace, &format!("refs/remotes/{remote}/{branch}"))? {
        return Err(GitActionError::InvalidRequest(format!(
            "branch {branch} has no upstream branch on {remote}; push with set_upstream to create {remote}/{branch}"
        )));
    }
    // An upstream on another remote is someone's choice (a fork's branch
    // tracking `upstream/main`); rewriting it would move where `git pull` and
    // the next status read look. Within the same remote it is re-pointed.
    let set_upstream = set_upstream && should_set_upstream(workspace, &branch, &remote, false)?;
    if let Some(expect) = expect {
        check_target(workspace, expect, "pushed")?;
    }
    if push_remote(workspace, &branch)? != remote
        || expect
            .and_then(|pin| pin.push_remote.as_ref())
            .is_some_and(|r| r != &remote)
    {
        return Err(target_changed());
    }
    let head = target.head.as_deref().ok_or_else(target_changed)?;
    let publish = Publish::prepare(workspace, &remote, &destination, &branch, head)?;
    ensure_commit_target(workspace, &target, &budget, "push")?;
    publish.run(deadline.step(PUSH_TIMEOUT), cancel)?;
    let tracking_failed =
        set_upstream && !track_after_push(workspace, &branch, &remote, &destination);
    let remote_branch = format!("{remote}/{branch}");
    // The push landed; a status that cannot be read does not undo it.
    let refreshed = status_blocking(workspace);
    let status_unavailable = tracking_failed || refreshed.is_err();
    let status = refreshed.unwrap_or_else(|error| {
        tracing::warn!(%error, "a push landed, but the status after it could not be read");
        let fallback = GitThreadStatus {
            branch: Some(branch.clone()),
            upstream: git_opt(
                workspace,
                &[
                    "rev-parse",
                    "--abbrev-ref",
                    "--symbolic-full-name",
                    "@{upstream}",
                ],
                STATUS_TIMEOUT,
            ),
            push_target: push_target_blocking(workspace, &branch),
            ..GitThreadStatus::default()
        };
        status_after_push(fallback, &remote_branch, set_upstream && !tracking_failed)
    });
    Ok(GitPushResult {
        status_unavailable,
        branch,
        remote_branch,
        status,
    })
}

/// The status before a push, as that push left it, for when the real one
/// cannot be read.
fn status_after_push(
    mut status: GitThreadStatus,
    remote_branch: &str,
    set_upstream: bool,
) -> GitThreadStatus {
    if set_upstream {
        status.upstream = Some(remote_branch.to_owned());
    }
    if status.upstream.as_deref() == Some(remote_branch) {
        (status.ahead, status.behind) = (0, 0);
    }
    if let Some(target) = &mut status.push_target {
        target.remote_branch_exists = true;
        (target.ahead, target.behind) = (0, 0);
    }
    status
}

// A raw oid cannot carry -u. Git already updated the tracking ref from the
// remote's fetch rules. Point the branch at that ref only if the original
// remote still means the same thing. A failed follow-up never retries a push.
fn track_after_push(workspace: &Path, branch: &str, remote: &str, pin: &RemotePin) -> bool {
    let upstream = format!("--set-upstream-to=refs/remotes/{remote}/{branch}");
    let result = pin.verify(workspace, remote).and_then(|()| {
        if should_set_upstream(workspace, branch, remote, true)? {
            crate::server::check_effect().map_err(|e| GitActionError::Conflict(e.message))?;
            git_text(
                workspace,
                &["branch", &upstream, "--", branch],
                STATUS_TIMEOUT,
            )?;
        }
        Ok(())
    });
    if result.is_err() {
        tracing::warn!("the push landed but the branch upstream could not be set");
    }
    result.is_ok()
}

// Aborting locally can leave receive-pack reporting a hangup. The
// one requested ref's explicit refusal takes precedence over that message.
fn push_refused(stdout: &str, stderr: &str) -> bool {
    stderr.lines().any(|line| {
        line.starts_with("The following submodule paths contain changes that can")
            || line.starts_with("fatal: invalid refspec ")
            || (line.starts_with("error: src refspec ")
                && (line.ends_with(" does not match any")
                    || line.ends_with(" matches more than one")))
    }) || stdout.lines().any(|line| {
        line.starts_with("!\t")
            && line.split('\t').nth(2).is_some_and(|reason| {
                reason.starts_with("[rejected]") || reason.starts_with("[remote rejected]")
            })
    })
}

fn push_result(output: Result<git::RawOutput, String>) -> Result<(), GitActionError> {
    let output = output.map_err(|error| classify_push_error(&error))?;
    if let Some(lock) = git::died_on_lock(&output) {
        return Err(locked_error(lock));
    }
    match combined(output) {
        (true, _stdout, _stderr) => Ok(()),
        (false, stdout, stderr) if push_refused(&stdout, &stderr) => {
            Err(classify_push_failure(&stdout, &stderr))
        }
        (false, _stdout, stderr)
            if git::transfer_dropped(&stderr)
                || stderr.lines().any(|line| {
                    matches!(
                        line.trim(),
                        "fatal: the remote end hung up unexpectedly"
                            | "fatal: remote end hung up unexpectedly"
                            | "remote end hung up unexpectedly"
                            | "the remote end hung up unexpectedly"
                    )
                }) =>
        {
            Err(GitActionError::PushUnconfirmed(format!(
                "the connection broke off during the push, so it may or may not have reached the remote; check the remote branch before pushing again: {}",
                tail(&rein_forge::redact(&redact_url_credentials(&stderr)))
            )))
        }
        (false, stdout, stderr) => Err(classify_push_failure(&stdout, &stderr)),
    }
}

/// A run's success and its trimmed stdout and stderr, both kept on failure:
/// a porcelain push reports each ref on stdout even when it exits non-zero.
fn combined((status, stdout, stderr): git::RawOutput) -> (bool, String, String) {
    (
        status.success(),
        String::from_utf8_lossy(&stdout).trim().to_owned(),
        String::from_utf8_lossy(&stderr).trim().to_owned(),
    )
}

/// Classifies a push or dry-run push from both of its streams.
///
/// A porcelain push prints each ref's fate on stdout, and exits non-zero when
/// one is rejected. With `advice.pushUpdateRejected=false` stderr then carries
/// only "failed to push some refs", so a rejection is invisible without the
/// stdout record. The two streams are joined for the decision and for the
/// detail, with stderr last because that is where the human-facing error is.
fn classify_push_failure(stdout: &str, stderr: &str) -> GitActionError {
    let mut combined = String::with_capacity(stdout.len() + stderr.len() + 1);
    combined.push_str(stdout.trim());
    if !stderr.trim().is_empty() {
        if !combined.is_empty() {
            combined.push('\n');
        }
        combined.push_str(stderr.trim());
    }
    classify_push_error(&combined)
}

/// Turns git's push output into the class the person needs to act on.
///
/// The text is redacted first: git can echo a credential-shaped URL back, both
/// a token in the URL and the userinfo or query that carried it, and an error
/// is not a place for a credential.
fn classify_push_error(error: &str) -> GitActionError {
    let error = rein_forge::redact(&redact_url_credentials(error));
    let lowered = error.to_ascii_lowercase();
    let detail = tail(&error);
    if credential_rejected(&lowered) {
        return GitActionError::Unauthorized(format!(
            "the remote rejected the credential: {detail}"
        ));
    }
    if lowered.contains("[rejected]")
        || lowered.contains("non-fast-forward")
        || lowered.contains("fetch first")
        || lowered.contains("updates were rejected")
    {
        return GitActionError::Conflict(format!(
            "the remote rejected the push because it has commits this branch does not; pull or rebase, then push again (rein never force-pushes): {detail}"
        ));
    }
    GitActionError::Git(format!("git push failed: {detail}"))
}

/// Whether git's lowercased output says the remote refused the credential, or
/// that there was none to offer.
fn credential_rejected(lowered: &str) -> bool {
    [
        "authentication failed",
        "authentication required",
        "could not read username",
        "could not read password",
        "permission denied",
        "access denied",
        "invalid username or password",
        "terminal prompts disabled",
        "support for password authentication was removed",
        "returned error: 401",
        "returned error: 403",
        "403 forbidden",
        "401 unauthorized",
    ]
    .iter()
    .any(|needle| lowered.contains(needle))
}

/// Deadline for one fetch of the branches a status counts against.
const FETCH_TIMEOUT: Duration = Duration::from_secs(60);
/// The shortest time between two fetches a status asks for.
const FETCH_INTERVAL: Duration = Duration::from_secs(60);
/// How often a failing remote doubles that time: 32 minutes at most.
const FETCH_BACKOFF_STEPS: u32 = 5;
/// The first git whose `fetch` can leave `FETCH_HEAD` alone.
const NO_FETCH_HEAD_GIT: (u32, u32) = (2, 29);

/// How long a branch's next fetch waits after `failures` failed ones in a row.
fn fetch_wait(failures: u32) -> Duration {
    FETCH_INTERVAL * 2u32.pow(failures.min(FETCH_BACKOFF_STEPS))
}

/// Where a status fetch keeps what it saw of a remote branch, outside the
/// remote-tracking refs (see [`look_at_branches`]).
const SEEN_REFS: &str = "refs/rein/remote/seen/";
/// What the remote-tracking ref said when that was fetched.
const SEEN_OVER_REFS: &str = "refs/rein/remote/over/";

/// The names under [`SEEN_REFS`] and [`SEEN_OVER_REFS`] for the
/// remote-tracking ref `tracking`: one flat component, so a branch `a` that
/// was deleted never stands in the way of `a/b`.
fn seen_refs(tracking: &str) -> Option<(String, String)> {
    let name = tracking
        .strip_prefix("refs/remotes/")?
        .replace('%', "%25")
        .replace('/', "%2F");
    Some((
        format!("{SEEN_REFS}{name}"),
        format!("{SEEN_OVER_REFS}{name}"),
    ))
}

/// The commits of those of `refs` that exist, by full name.
fn ref_tips(workspace: &Path, refs: &[&str]) -> std::collections::HashMap<String, String> {
    let mut args = vec!["for-each-ref", "--format=%(objectname) %(refname)"];
    args.extend(refs);
    git_opt(workspace, &args, STATUS_TIMEOUT)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.split_once(' '))
        .map(|(tip, name)| (name.to_owned(), tip.to_owned()))
        .collect()
}

/// The ref that holds the latest rein or git saw of the remote branch
/// `tracking` follows: what a status fetch saw, until a fetch, pull or push
/// moves the remote-tracking ref itself.
fn last_seen(workspace: &Path, tracking: String) -> String {
    let Some((seen, over)) = seen_refs(&tracking) else {
        return tracking;
    };
    let tips = ref_tips(workspace, &[&tracking, &seen, &over]);
    if tips.contains_key(&seen)
        && tips.contains_key(&over)
        && tips.get(&over) == tips.get(&tracking)
    {
        seen
    } else {
        tracking
    }
}

/// Fetches `branches` of `remote` for a status, without telling git's own
/// commands: `push --force-with-lease` takes a remote-tracking ref for what
/// its caller has seen, so moving that behind an agent's back would let it
/// overwrite commits nobody looked at (ADR-255).
fn look_at_branches(workspace: &Path, remote: &str, branches: &[&str]) -> Result<(), String> {
    let tracked: Vec<(String, String, String)> = branches
        .iter()
        .filter_map(|branch| {
            let tracking = format!("refs/remotes/{remote}/{branch}");
            let (seen, over) = seen_refs(&tracking)?;
            Some((tracking, seen, over))
        })
        .collect();
    // Read before the fetch: a ref somebody else moves meanwhile then no
    // longer matches, and counts by itself.
    let names: Vec<&str> = tracked.iter().map(|(name, _, _)| name.as_str()).collect();
    let before = ref_tips(workspace, &names);
    let refspecs: Vec<String> = branches
        .iter()
        .zip(&tracked)
        .map(|(branch, (_, seen, _))| format!("+refs/heads/{branch}:{seen}"))
        .collect();
    fetch_refs(workspace, remote, &refspecs, || Ok(()))?;
    for (tracking, _, over) in &tracked {
        if let Some(tip) = before.get(tracking) {
            git::run_with_timeout(workspace, ["update-ref", over, tip], STATUS_TIMEOUT)?;
        }
    }
    drop_unused_seen(workspace);
    Ok(())
}

/// Deletes what status fetches kept for remote-tracking refs that are gone,
/// so nothing keeps a deleted branch's commits.
fn drop_unused_seen(workspace: &Path) {
    let kept = ref_tips(workspace, &[SEEN_REFS, SEEN_OVER_REFS]);
    if kept.is_empty() {
        return;
    }
    let used: std::collections::HashSet<String> = ref_tips(workspace, &["refs/remotes/"])
        .keys()
        .filter_map(|tracking| seen_refs(tracking))
        .flat_map(|(seen, over)| [seen, over])
        .collect();
    for name in kept.keys().filter(|name| !used.contains(*name)) {
        if let Err(error) =
            git::run_with_timeout(workspace, ["update-ref", "-d", name], STATUS_TIMEOUT)
        {
            tracing::debug!(%error, %name, "could not drop a ref of a deleted remote branch");
        }
    }
}

/// Fetches `refspecs` and nothing else: no tags, no submodules, no ref the
/// remote's configured refspecs name (`--refmap=`), and `FETCH_HEAD` stays
/// what the person's or the agent's own fetch wrote. The error is git's own
/// text.
fn fetch_refs(
    workspace: &Path,
    remote: &str,
    refspecs: &[String],
    before_spawn: impl Fn() -> Result<(), String>,
) -> Result<(), String> {
    let mut args = vec![
        "fetch",
        "--quiet",
        "--no-tags",
        "--no-recurse-submodules",
        "--refmap=",
    ];
    if git_version(workspace).is_none_or(|(major, minor, _)| (major, minor) >= NO_FETCH_HEAD_GIT) {
        args.push("--no-write-fetch-head");
    }
    args.extend(["--", remote]);
    args.extend(refspecs.iter().map(String::as_str));
    git::run_network_read_with_ssh(
        workspace,
        &args,
        FETCH_TIMEOUT,
        git::uses_default_ssh,
        before_spawn,
    )
    .and_then(git::into_text)?;
    // Daemon git never starts Git's own gc (ADR-207).
    git::repack_fetched_objects_when_due(workspace);
    Ok(())
}

/// [`look_at_branches`] for those of `branches` that the remote still has. Git
/// fetches nothing at all when it lacks one: a branch deleted there after its
/// merge, or a renamed default branch that `<remote>/HEAD` still names. An
/// error when the remote cannot be asked, or has none of them.
fn look_at_existing_branches(
    workspace: &Path,
    remote: &str,
    branches: &[String],
) -> Result<(), String> {
    let mut wanted: Vec<&str> = branches.iter().map(String::as_str).collect();
    loop {
        let Err(error) = look_at_branches(workspace, remote, &wanted) else {
            return Ok(());
        };
        let asked = wanted.len();
        wanted.retain(|branch| !lacks_branch(&error, branch));
        if wanted.is_empty() || wanted.len() == asked {
            return Err(error);
        }
    }
}

/// Whether a fetch failed because the remote has no `branch`. Git names only
/// the first one it misses.
fn lacks_branch(error: &str, branch: &str) -> bool {
    let missing = format!("couldn't find remote ref refs/heads/{branch}");
    error
        .lines()
        .any(|line| line.trim_end().ends_with(missing.as_str()))
}

/// When one branch was last fetched for a status, and how that went.
#[derive(Debug, Default)]
struct FetchSlot {
    last: Option<Instant>,
    failures: u32,
}

/// The fetch slots, by common git dir, remote and checked-out branch.
type FetchSlots =
    std::collections::HashMap<(PathBuf, String, String), Arc<std::sync::Mutex<FetchSlot>>>;

static FETCHES: std::sync::LazyLock<std::sync::Mutex<FetchSlots>> =
    std::sync::LazyLock::new(std::sync::Mutex::default);

/// Fetches the remote branch a status counts against, and the remote's
/// default branch, unless that happened within [`fetch_wait`]. Requests that
/// arrive together share one fetch: the later ones wait for it, then find it
/// recent. Only branches the repository already tracks are asked for.
pub(crate) fn fetch_when_due(workspace: &Path) {
    let Some(branch) = current_branch(workspace) else {
        return;
    };
    let Ok(remote) = push_remote(workspace, &branch) else {
        return;
    };
    if validate_branch(&branch).is_err() || validate_remote(&remote).is_err() {
        return;
    }
    let mut branches = vec![branch.clone()];
    branches.extend(remote_default_branch(workspace, &remote).filter(|base| *base != branch));
    branches.retain(|name| ref_exists(workspace, &format!("refs/remotes/{remote}/{name}")));
    if branches.is_empty() {
        return;
    }
    let common =
        git::common_dir(workspace, STATUS_TIMEOUT).unwrap_or_else(|_| git::norm(workspace));
    let slot = {
        let mut slots = FETCHES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if slots.len() >= 256 {
            // One in use is held by its fetch as well as by the map.
            slots.retain(|_, slot| Arc::strong_count(slot) > 1);
        }
        Arc::clone(slots.entry((common, remote.clone(), branch)).or_default())
    };
    let mut slot = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if slot
        .last
        .is_some_and(|last| last.elapsed() < fetch_wait(slot.failures))
    {
        return;
    }
    let fetched = look_at_existing_branches(workspace, &remote, &branches);
    slot.last = Some(Instant::now());
    match fetched {
        Ok(()) => slot.failures = 0,
        Err(error) => {
            slot.failures = slot.failures.saturating_add(1);
            tracing::debug!(
                error = %rein_forge::redact(&redact_url_credentials(&error)),
                "a status fetch failed; the status keeps what git last knew"
            );
        }
    }
}

/// Fast-forwards the checked-out branch, blocking.
///
/// Never a merge commit, a rebase or a stash (`merge.autoStash` is turned
/// off): anything but a clean fast-forward is the person's or the agent's to
/// sort out. git itself refuses to overwrite local edits, and its words are
/// passed on.
///
/// The branch and commit read first are the ones pulled: a fetch can take a
/// minute, in which an agent or a person may switch branches, so both are
/// checked again before any answer and before every write.
fn pull_blocking(workspace: &Path, expect: Option<&GitTarget>) -> Result<(), GitActionError> {
    let _writer = Writer::claim(workspace)?;
    let budget = CommitBudget::start();
    let target = commit_target(workspace, &budget)?;
    if let Some(expect) = expect {
        check_captured(workspace, &target, expect, "pulled")?;
    }
    network_guard(workspace, "pulling")?;
    let branch = target
        .branch
        .as_deref()
        .and_then(git::branch_of_ref)
        .ok_or_else(|| {
            GitActionError::Conflict(
                "the workspace has a detached HEAD; check out a branch before pulling".into(),
            )
        })?;
    validate_branch(&branch)?;
    let remote = push_remote(workspace, &branch)?;
    validate_remote(&remote)?;
    let destination = RemotePin::read(workspace, &remote)?;
    destination.confirm_pull(expect)?;
    let unchanged = || {
        if revert_in_progress(workspace) {
            return Err(GitActionError::Conflict(
                "a revert started while rein waited; finish or abort it, then pull again".into(),
            ));
        }
        if push_remote(workspace, &branch)? != remote {
            return Err(target_changed());
        }
        if let Some(pin) = expect {
            check_target(workspace, pin, "pulled")?;
        }
        ensure_commit_target(workspace, &target, &budget, "pull")?;
        destination.verify(workspace, &remote)
    };
    // A retry can overwrite the tracking ref before the merge check.
    let refs = [format!(
        "+refs/heads/{branch}:refs/remotes/{remote}/{branch}"
    )];
    let fetched = fetch_refs(workspace, &remote, &refs, || {
        unchanged().map_err(|error| error.to_string())
    });
    unchanged()?;
    fetched.map_err(|error| {
        let error = rein_forge::redact(&redact_url_credentials(&error));
        let detail = tail(&error);
        if credential_rejected(&error.to_ascii_lowercase()) {
            GitActionError::Unauthorized(format!("the remote rejected the credential: {detail}"))
        } else {
            GitActionError::Git(format!("git fetch failed: {detail}"))
        }
    })?;
    // What is compared is what is merged, whatever moves the ref meanwhile.
    let theirs = git_text(
        workspace,
        &[
            "rev-parse",
            "--verify",
            &format!("refs/remotes/{remote}/{branch}^{{commit}}"),
        ],
        STATUS_TIMEOUT,
    )?;
    let ours = target.head.as_deref().unwrap_or("HEAD");
    let counts = git_text(
        workspace,
        &[
            "rev-list",
            "--left-right",
            "--count",
            &format!("{ours}...{theirs}"),
        ],
        STATUS_TIMEOUT,
    )?;
    let (ahead, behind) = parse_ahead_behind(&counts).ok_or_else(|| {
        GitActionError::Git(format!(
            "git could not compare {branch} with {remote}/{branch}"
        ))
    })?;
    unchanged()?;
    if behind == 0 {
        return Ok(());
    }
    if ahead > 0 {
        return Err(GitActionError::Conflict(format!(
            "{branch} and {remote}/{branch} have diverged ({ahead} ahead, {behind} behind), so it cannot be fast-forwarded; rebase or merge in the workspace"
        )));
    }
    // git takes the index lock before it touches a file, and runs its hook
    // after the merge without letting it fail the command, so a run that
    // found a lock changed nothing.
    git_write_input(
        workspace,
        &[
            "-c",
            "merge.autoStash=false",
            "merge",
            "--ff-only",
            // git counts an ignored file (`.env.local`) as expendable; only
            // its owner can say that.
            "--no-overwrite-ignore",
            "--quiet",
            &theirs,
        ],
        None,
        git::failed_on_lock,
        unchanged,
        &budget,
    )
    .map(drop)
    .map_err(|error| match error {
        GitActionError::Git(message) => GitActionError::Conflict(format!(
            "git did not fast-forward {branch}: {}",
            tail(&message)
        )),
        other => other,
    })
}

/// Switches to the new branch `name` at `HEAD`, blocking.
///
/// `checkout -b` without a start point moves only `HEAD`: hunks chosen with
/// `git add -p`, untracked files and an unborn branch all come along.
fn create_branch_blocking(
    workspace: &Path,
    name: &str,
    expect: Option<&GitTarget>,
) -> Result<(), GitActionError> {
    validate_new_branch(workspace, name)?;
    let budget = CommitBudget::start();
    let source = commit_target(workspace, &budget)?;
    if let Some(pin) = expect {
        check_captured(workspace, &source, pin, "changed")?;
    }
    let status = status_blocking(workspace)?;
    refuse_in_progress(workspace, &status, "creating a branch")?;
    if status.branch.is_none() {
        return Err(GitActionError::Conflict(
            "the workspace has a detached HEAD; check out a branch first".into(),
        ));
    }
    let recheck = || {
        if checked_ref(workspace, &format!("refs/heads/{name}"))? {
            return Err(GitActionError::InvalidRequest(format!(
                "a branch named {name} already exists; choose another name"
            )));
        }
        if let Some(target) = &status.push_target
            && checked_ref(workspace, &format!("refs/remotes/{}/{name}", target.remote))?
        {
            return Err(GitActionError::InvalidRequest(format!(
                "{} already has a branch named {name}; choose another name",
                target.remote
            )));
        }
        if let Some(pin) = expect {
            check_target(workspace, pin, "changed")?;
        }
        ensure_commit_target(workspace, &source, &budget, "creating a branch")
    };
    let index = git::run_path_with_timeout(
        workspace,
        ["rev-parse", "--path-format=absolute", "--git-path", "index"],
        budget.read()?,
    )
    .map_err(GitActionError::Git)?;
    recheck()?;
    let switched = git_write_output(
        workspace,
        &["checkout", "--quiet", "--no-track", "-b", name],
        None,
        |output| git::died_on_index_lock(output, &index),
        recheck,
        &budget,
        None,
    )?;
    let active = current_branch(workspace).as_deref() == Some(name);
    match git::into_text(switched) {
        Ok(_) if active => Ok(()),
        Ok(_) => Err(target_changed()),
        // A post-checkout hook can fail after Git created and switched.
        Err(error) if active => {
            tracing::warn!(%error, "a branch was created, but git reported a failure after it");
            Ok(())
        }
        Err(message) => Err(GitActionError::Git(format!(
            "git could not create {name}: {}",
            tail(&message)
        ))),
    }
}

/// Refuses a name git would not take for a branch, or would expand
/// (`@{-1}`).
fn validate_new_branch(workspace: &Path, name: &str) -> Result<(), GitActionError> {
    let valid = validate_branch(name).is_ok()
        && !name.contains("@{")
        && git_opt(
            workspace,
            &["check-ref-format", &format!("refs/heads/{name}")],
            STATUS_TIMEOUT,
        )
        .is_some();
    if valid {
        return Ok(());
    }
    Err(GitActionError::InvalidRequest(format!(
        "{name:?} is not a valid branch name"
    )))
}

/// A remote is one field. In particular, never leave the second half of
/// a password behind by splitting at a space. Git's scp shorthand already
/// carries the SSH login and has no password field.
fn display_remote(value: &str) -> String {
    if value.contains("://") {
        redact_one_url(value)
    } else {
        value.to_owned()
    }
}

/// Removes the credential-carrying parts of every URL in `text`.
///
/// Git echoes a failing URL whole, and a push URL can carry a credential in
/// its userinfo (`user:token@host`) or in its query (`?access_token=…`). The
/// token shapes [`rein_forge::redact`] knows are covered there; this covers
/// credentials with no recognisable shape by dropping passwords, queries
/// and fragments. HTTP user names can be tokens. SSH logins identify the
/// destination, particularly for home-relative paths.
///
/// The host is kept, because it is what tells the person which remote failed,
/// and it may be an IPv4 address, an IPv6 literal in brackets, a hostname, or
/// any of those with a port. A URL runs from its scheme to the next
/// whitespace, or to the quote that closes git's `'…'` field. A quote inside
/// the query or fragment is not where the URL ends: git prints it raw, so
/// stopping there would leave the rest of the URL (and its token) in the
/// message. Nor does whitespace inside the quote end the URL: git prints the
/// field whole, and a field with raw whitespace in it is not a URL, so the
/// whole field becomes a marker instead of being split at the whitespace and
/// leaving what follows it (often the rest of a token) in the message.
pub(crate) fn redact_url_credentials(text: &str) -> String {
    text.split_inclusive('\n').map(redact_line).collect()
}

/// Redacts the URLs on one line of git output (with its line break, if any).
///
/// A push's `To <url>` line is special: git prints the URL there unquoted and
/// last on the line, with the userinfo removed but the query kept raw, so any
/// whitespace in it is part of the URL. That whole run is one field — redacted
/// as a URL, or replaced as a marker when it contains whitespace — instead of
/// being cut at the first whitespace, which would leave the rest of a token
/// in the message.
fn redact_line(line: &str) -> String {
    let (body, line_break) = match line.strip_suffix('\n') {
        Some(body) => (body, "\n"),
        None => (line, ""),
    };
    let indent_len = body.len() - body.trim_start().len();
    let (indent, content) = body.split_at(indent_len);
    if let Some(field) = content.strip_prefix("To ") {
        let field = field.trim_end_matches('\r');
        if field.contains("://") {
            let redacted = if field.chars().any(char::is_whitespace) {
                "[redacted URL]".to_owned()
            } else {
                redact_one_url(field)
            };
            return format!("{indent}To {redacted}{line_break}");
        }
    }
    let mut output = redact_urls_in_line(body);
    output.push_str(line_break);
    output
}

/// Redacts every URL found in `text`, a single line of git output.
fn redact_urls_in_line(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(index) = rest.find("://") {
        // The scheme starts at the run of scheme characters before `://`;
        // everything earlier in the string is prose.
        // `char_indices` keeps the start on a character boundary even when
        // the text before the scheme is not ASCII (a localized quote such as
        // `«`), which a byte `+ 1` would split.
        let scheme_start = rest[..index]
            .char_indices()
            .rfind(|(_, ch)| !(ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.')))
            .map_or(0, |(start, ch)| start + ch.len_utf8());
        output.push_str(&rest[..scheme_start]);
        let after = &rest[scheme_start..];
        // A quote directly before the scheme opens the field git prints; its
        // matching close is the URL's end, not the first quote inside it.
        let open_quote = rest[..scheme_start]
            .chars()
            .next_back()
            .filter(|ch| matches!(ch, '\'' | '"'));
        let (field, trailing) = split_url_field(after, open_quote);
        match field {
            UrlField::Url(candidate) => output.push_str(&redact_one_url(candidate)),
            UrlField::Whitespace => output.push_str("[redacted URL]"),
        }
        rest = trailing;
    }
    output.push_str(rest);
    output
}

/// One URL field as [`split_url_field`] found it.
enum UrlField<'a> {
    /// A URL with no raw whitespace; its parts can be redacted.
    Url(&'a str),
    /// A quoted field that contains raw whitespace. No real URL does, so the
    /// field cannot be split into a URL and prose, and is replaced whole.
    Whitespace,
}

/// Splits one URL field off the start of `text`, returning it and the rest.
///
/// An unquoted field ends at the first whitespace (ASCII or Unicode), with
/// sentence punctuation after the URL left in the trailing text. A field git
/// opened with a quote runs to its closing quote — the last matching quote on
/// that line that a message follows with `:`, `)`, `.`, `,` or a line end —
/// and whitespace before that quote does not end it: git prints the field
/// whole, so cutting at a whitespace inside it would leave the rest of the URL
/// (and its token) in the message. Such a field is reported as
/// [`UrlField::Whitespace`] because a URL never contains raw whitespace.
fn split_url_field(text: &str, open_quote: Option<char>) -> (UrlField<'_>, &str) {
    let Some(quote) = open_quote else {
        let end = text.find(char::is_whitespace).unwrap_or(text.len());
        let trimmed = trim_prose_end(&text[..end]);
        return (UrlField::Url(&text[..trimmed]), &text[trimmed..]);
    };

    let line_end = text.find('\n').unwrap_or(text.len());
    let line = &text[..line_end];
    let closing = line
        .char_indices()
        .filter(|(_, ch)| *ch == quote)
        .map(|(index, _)| index)
        .rfind(|index| {
            let after = &line[index + quote.len_utf8()..];
            after.is_empty()
                || after.starts_with([':', ')', '.', ','])
                || after.trim_start_matches([' ', '\t', '\r']).is_empty()
        });
    let Some(closing) = closing else {
        // No closing quote on this line: keep the run to the next whitespace
        // as one URL, as before, so an internal quote cannot cut it short.
        let end = text.find(char::is_whitespace).unwrap_or(text.len());
        let trimmed = trim_prose_end(&text[..end]);
        return (UrlField::Url(&text[..trimmed]), &text[trimmed..]);
    };
    let field = &text[..closing];
    if field.chars().any(char::is_whitespace) {
        return (UrlField::Whitespace, &text[closing..]);
    }
    let trimmed = trim_prose_end(field);
    (UrlField::Url(&text[..trimmed]), &text[trimmed..])
}

/// Trims sentence punctuation that a message puts after a URL.
///
/// A URL echoed in prose can be followed by `)`, `,` or a full stop. A
/// closing `]` is kept when the URL opens an IPv6 literal with `[`, because
/// it is part of the host there.
fn trim_prose_end(text: &str) -> usize {
    let mut trimmed = text.len();
    while let Some((index, ch)) = text[..trimmed].char_indices().next_back() {
        let prose = match ch {
            ')' | ',' | ';' | ':' | '.' | '}' | '!' | '?' => true,
            ']' => !text[..trimmed].contains('['),
            _ => false,
        };
        if !prose {
            break;
        }
        trimmed = index;
    }
    trimmed
}

/// One URL without credentials, query or fragment.
///
/// A URL the parser cannot read is replaced whole rather than trimmed by
/// guesswork: guessing its end is exactly how a token used to survive.
fn redact_one_url(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(parsed) => redact_parsed_url(&parsed),
        Err(_) => "[redacted URL]".to_owned(),
    }
}

/// A parsed URL rebuilt from the parts that can be shown: scheme, host, port
/// and path, plus the SSH login when present.
fn redact_parsed_url(parsed: &url::Url) -> String {
    let mut output = String::with_capacity(parsed.as_str().len());
    output.push_str(parsed.scheme());
    output.push_str("://");
    if parsed.scheme() == "ssh" && !parsed.username().is_empty() {
        output.push_str(parsed.username());
        output.push('@');
    } else if !parsed.username().is_empty() || parsed.password().is_some() {
        output.push_str("[redacted]@");
    }
    match parsed.host() {
        Some(url::Host::Ipv6(address)) => {
            output.push('[');
            output.push_str(&address.to_string());
            output.push(']');
        }
        Some(url::Host::Ipv4(address)) => output.push_str(&address.to_string()),
        Some(url::Host::Domain(domain)) => output.push_str(domain),
        None => {}
    }
    if let Some(port) = parsed.port() {
        output.push(':');
        output.push_str(&port.to_string());
    }
    output.push_str(parsed.path());
    if parsed.query().is_some() {
        output.push_str("?[redacted]");
    }
    if parsed.fragment().is_some() {
        output.push_str("#[redacted]");
    }
    output
}

/// Pushes a branch before a PR, blocking; returns whether it pushed.
///
/// The decision is a dry-run push against the named remote, not the branch's
/// configured upstream, so a branch that tracks `origin/main` is still
/// published as its own name on the same remote — and the target is resolved
/// exactly as the real push resolves it.
fn push_for_pull_request_blocking(
    workspace: &Path,
    remote: &str,
    branch: &str,
    deadline: Deadline,
    cancel: &Cancel,
) -> Result<bool, GitActionError> {
    push_pr_checked(workspace, remote, branch, deadline, None, None, cancel)
        .map(|(changed, _, _)| changed)
}

pub(crate) async fn push_pr(
    workspace: &Path,
    remote: &str,
    branch: &str,
    deadline: Deadline,
    expect: Option<(&GitTarget, RemotePin)>,
) -> Result<(String, Writer), GitActionError> {
    let workspace = workspace.to_owned();
    let remote = remote.to_owned();
    let branch = branch.to_owned();
    let (expect, pin) = expect.map(|(target, pin)| (target.clone(), pin)).unzip();
    publishing(move |cancel| {
        push_pr_checked(
            &workspace,
            &remote,
            &branch,
            deadline,
            expect.as_ref(),
            pin,
            cancel,
        )
        .map(|(_, head, writer)| (head, writer))
    })
    .await
}

fn push_pr_checked(
    workspace: &Path,
    remote: &str,
    branch: &str,
    deadline: Deadline,
    expect: Option<&GitTarget>,
    pin: Option<RemotePin>,
    cancel: &Cancel,
) -> Result<(bool, String, Writer), GitActionError> {
    validate_branch(branch)?;
    validate_remote(remote)?;
    let writer = Writer::claim(workspace)?;
    // A forge lookup may have waited minutes. Never reconstruct the
    // private address from the display string after that wait.
    let destination = match pin {
        Some(pin) => pin,
        None => RemotePin::read(workspace, remote)?,
    };
    let budget = CommitBudget::start();
    let initial = commit_target(workspace, &budget)?;
    if let Some(pin) = expect {
        check_captured(workspace, &initial, pin, "pushed or opened")?;
        destination.confirm(expect)?;
    }
    let head = initial.head.clone().ok_or_else(target_changed)?;
    let unchanged = || {
        if let Some(expect) = expect {
            if expect.branch != branch || expect.push_remote.as_deref() != Some(remote) {
                return Err(target_changed());
            }
            check_target(workspace, expect, "pushed or opened")?;
        }
        network_guard(workspace, "pushing")?;
        if initial
            .branch
            .as_deref()
            .and_then(git::branch_of_ref)
            .as_deref()
            != Some(branch)
            || initial != commit_target(workspace, &CommitBudget::start())?
        {
            return Err(target_changed());
        }
        destination.verify(workspace, remote)
    };
    unchanged()?;
    let current = current_branch(workspace);
    if current.as_deref() != Some(branch) {
        return Err(GitActionError::Conflict(format!(
            "the workspace is on {}, not {branch}; check out {branch} before opening a pull request",
            current.as_deref().unwrap_or("a detached HEAD")
        )));
    }
    // Compare the remote's own answer with `HEAD`, not the local tracking ref:
    // a stale ref can name a branch that was deleted, or miss one that moved.
    if remote_is_up_to_date(workspace, remote, branch, deadline.step(PR_LOOKUP_TIMEOUT))? {
        unchanged()?;
        return Ok((false, head, writer));
    }
    // As for every push: never re-point an upstream on another remote, and
    // nothing to do when it already names the pushed branch.
    let set_upstream = should_set_upstream(workspace, branch, remote, true)?;
    let publish = Publish::prepare(workspace, remote, &destination, branch, &head)?;
    unchanged()?;
    publish.run(pr_push_budget(&deadline), cancel)?;
    if set_upstream {
        track_after_push(workspace, branch, remote, &destination);
    }
    unchanged().map_err(|_| GitActionError::Conflict(
        "Git confirmed the push, but the checkout or destination could no longer be verified. No pull request was opened. Refresh Git status before trying again.".into(),
    ))?;
    Ok((true, head, writer))
}

// Ask the installed Git to interpret its own commentChar/commentString
// precedence. Whitespace cleanup and blank-line folding cannot change the
// number of nonblank lines, so only a removed comment needs an override.
fn strips_user_lines(
    workspace: &Path,
    message: &str,
    budget: &CommitBudget,
) -> Result<bool, GitActionError> {
    let cleanup = optional_answer(
        workspace,
        &["config", "--get", "commit.cleanup"],
        budget.read()?,
    )
    .map_err(|_| GitActionError::Git("Could not read commit cleanup settings.".into()))?;
    if cleanup.as_deref() != Some("strip") {
        return Ok(false);
    }
    let mut command = git::command(workspace);
    command.args(["stripspace", "--strip-comments"]);
    let output =
        git::run_raw_command_with_input(&mut command, Some(message.as_bytes()), budget.read()?)
            .map_err(|e| budget.read_error(e))?;
    let stripped = git::into_text(output).map_err(GitActionError::Git)?;
    let lines = |text: &str| text.lines().filter(|line| !line.trim().is_empty()).count();
    Ok(lines(&stripped) < lines(message))
}

/// Validates one commit message.
fn validate_message(message: &str) -> Result<&str, GitActionError> {
    let trimmed = message.trim();
    if trimmed.is_empty() {
        return Err(GitActionError::InvalidRequest(
            "write a commit message before committing".into(),
        ));
    }
    if trimmed.chars().count() > MESSAGE_MAX_CHARS {
        return Err(GitActionError::InvalidRequest(format!(
            "a commit message is at most {MESSAGE_MAX_CHARS} characters"
        )));
    }
    if trimmed.contains('\0') {
        return Err(GitActionError::InvalidRequest(
            "a commit message cannot contain a NUL byte".into(),
        ));
    }
    Ok(trimmed)
}

/// Validates one branch name before it is passed to git as an argument.
fn validate_branch(branch: &str) -> Result<(), GitActionError> {
    if branch.is_empty()
        || branch.starts_with('-')
        || branch.starts_with('.')
        || branch.contains("..")
        || branch.chars().any(char::is_control)
    {
        return Err(GitActionError::InvalidRequest(format!(
            "{branch:?} is not a branch rein will push"
        )));
    }
    Ok(())
}

/// Validates one remote name before it is passed to git as an argument.
fn validate_remote(remote: &str) -> Result<(), GitActionError> {
    if remote.is_empty()
        || remote.starts_with('-')
        || remote.contains(':')
        || remote.chars().any(char::is_control)
    {
        return Err(GitActionError::InvalidRequest(
            "Choose a named Git remote.".into(),
        ));
    }
    Ok(())
}

/// Bytes one command line may give the selected paths (and, for a commit,
/// its message). Windows caps a whole command line at 32,767 UTF-16 units,
/// which a selection of a few hundred files in a deep tree passes (t3code
/// #35128); this leaves room for git's own arguments and the workspace path.
#[cfg(windows)]
const PATHS_PER_COMMAND_LINE: usize = 16 * 1024;

/// Bytes one command line may give the selected paths (and, for a commit,
/// its message). Linux allows about 2 MB of arguments and macOS 1 MB, so a
/// selection stays on the command line, read by any git and in one diff,
/// until it is far larger than a hand-picked one.
#[cfg(not(windows))]
const PATHS_PER_COMMAND_LINE: usize = 256 * 1024;

/// The first git whose `add` and `commit` read pathspecs from their input
/// (`--pathspec-from-file`).
const PATHSPEC_FROM_FILE_GIT: (u32, u32) = (2, 26);

/// What one path costs on a command line: its bytes (never fewer than its
/// UTF-16 units) plus a separator and quotes.
fn command_line_cost(path: &str) -> usize {
    path.len() + 3
}

/// What a commit message costs on the same command line: its bytes, the
/// escapes Windows quoting adds for quotes and backslashes, and its quotes.
fn message_cost(message: &str) -> usize {
    message.len()
        + message
            .bytes()
            .filter(|byte| matches!(byte, b'"' | b'\\'))
            .count()
        + 3
}

/// Whether `paths`, with `extra` bytes of other arguments, fit one command
/// line.
fn fits_command_line(paths: &[String], extra: usize) -> bool {
    paths
        .iter()
        .map(|path| command_line_cost(path))
        .sum::<usize>()
        .saturating_add(extra)
        <= PATHS_PER_COMMAND_LINE
}

/// The selected paths in runs that each fit on one command line, in order.
/// For a diff, merge the runs' answers with [`merge_batched_diffs`]. No
/// selection is one run with `None`.
fn path_batches(paths: Option<&[String]>) -> Vec<Option<&[String]>> {
    let Some(paths) = paths else {
        return vec![None];
    };
    let mut batches = Vec::new();
    let mut start = 0;
    let mut used = 0;
    for (index, path) in paths.iter().enumerate() {
        let cost = command_line_cost(path);
        if index > start && used + cost > PATHS_PER_COMMAND_LINE {
            batches.push(Some(&paths[start..index]));
            start = index;
            used = 0;
        }
        used += cost;
    }
    if start < paths.len() || batches.is_empty() {
        batches.push(Some(&paths[start..]));
    }
    batches
}

/// How a `-z` diff's output splits into per-file records.
#[derive(Clone, Copy, Debug)]
enum DiffRecords {
    /// A header field, then the path (`--raw`, `--name-status`).
    HeaderThenPath,
    /// One field that ends with the path (`--numstat`).
    Numstat,
}

/// Splits a `-z` diff output into `(path, record)` pairs, each record with
/// its NUL terminators. A trailing partial record is dropped.
fn diff_records(output: &[u8], format: DiffRecords) -> Vec<(&[u8], &[u8])> {
    let mut records = Vec::new();
    let mut start = 0;
    let next_field = |from: usize| -> Option<usize> {
        output[from..]
            .iter()
            .position(|byte| *byte == 0)
            .map(|offset| from + offset)
    };
    while start < output.len() {
        match format {
            DiffRecords::HeaderThenPath => {
                let Some(header_end) = next_field(start) else {
                    break;
                };
                let Some(path_end) = next_field(header_end + 1) else {
                    break;
                };
                records.push((&output[header_end + 1..path_end], &output[start..=path_end]));
                start = path_end + 1;
            }
            DiffRecords::Numstat => {
                let Some(end) = next_field(start) else {
                    break;
                };
                let field = &output[start..end];
                let path = field
                    .splitn(3, |byte| *byte == b'\t')
                    .nth(2)
                    .map(|path| {
                        let skip = path.iter().take_while(|byte| **byte == b'\n').count();
                        &path[skip..]
                    })
                    .unwrap_or(&[]);
                records.push((path, &output[start..=end]));
                start = end + 1;
            }
        }
    }
    records
}

/// Merges the outputs of one `-z` diff run over batches of a selection into
/// what one run over the whole selection gives: each file once, in git's
/// order (byte order of the path, as the index sorts). A file two batches
/// both match (a folder in one, a file under it in another) keeps the
/// records of the first batch that matched it. One batch is returned as is.
fn merge_batched_diffs(outputs: Vec<Vec<u8>>, format: DiffRecords) -> Vec<u8> {
    if outputs.len() <= 1 {
        return outputs.into_iter().next().unwrap_or_default();
    }
    let mut by_path: std::collections::BTreeMap<&[u8], (usize, Vec<&[u8]>)> =
        std::collections::BTreeMap::new();
    for (batch, output) in outputs.iter().enumerate() {
        for (path, record) in diff_records(output, format) {
            let entry = by_path.entry(path).or_insert_with(|| (batch, Vec::new()));
            if entry.0 == batch {
                entry.1.push(record);
            }
        }
    }
    by_path
        .into_values()
        .flat_map(|(_, records)| records)
        .flatten()
        .copied()
        .collect()
}

/// Asks git for its pathspecs on its input, NUL-separated. `--literal-pathspecs`
/// applies to these too.
fn push_stdin_pathspecs(args: &mut Vec<&str>) {
    args.extend(["--pathspec-from-file=-", "--pathspec-file-nul"]);
}

/// The selection as NUL-separated pathspecs; a validated path never holds a
/// NUL.
fn nul_pathspecs(paths: &[String]) -> Vec<u8> {
    let mut input = Vec::with_capacity(paths.iter().map(|path| path.len() + 1).sum());
    for path in paths {
        input.extend_from_slice(path.as_bytes());
        input.push(0);
    }
    input
}

/// How a commit's selection reaches `add` and `commit`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SelectionRoute {
    /// `add` takes the paths as arguments.
    add_on_command_line: bool,
    /// `commit --only` takes the paths and the message as arguments.
    commit_on_command_line: bool,
    /// What doesn't fit goes on git's input (`--pathspec-from-file`).
    stdin: bool,
    /// git can't read paths from its input and the commit's don't fit: `add`
    /// runs in batches and the commit records the whole index, allowed only
    /// while nothing outside the selection is staged.
    commit_whole_index: bool,
}

/// Decides how a selection reaches git, before anything is staged.
fn selection_route(
    workspace: &Path,
    paths: &[String],
    message: &str,
    budget: &CommitBudget,
) -> Result<SelectionRoute, GitActionError> {
    let add_on_command_line = fits_command_line(paths, 0);
    let commit_on_command_line = fits_command_line(paths, message_cost(message));
    if commit_on_command_line {
        return Ok(SelectionRoute {
            add_on_command_line,
            commit_on_command_line,
            stdin: false,
            commit_whole_index: false,
        });
    }
    let version = git_version(workspace);
    // A git whose version can't be read is assumed current: it says so
    // itself if it isn't.
    if version.is_none_or(|version| (version.0, version.1) >= PATHSPEC_FROM_FILE_GIT) {
        return Ok(SelectionRoute {
            add_on_command_line,
            commit_on_command_line,
            stdin: true,
            commit_whole_index: false,
        });
    }
    let (major, minor, patch) = version.unwrap_or_default();
    if staged_outside(workspace, paths, budget.read()?)? {
        return Err(GitActionError::Conflict(format!(
            "this selection is too long for one git command line, and git {major}.{minor}.{patch} \
             can't read the paths from its input (git {}.{} or later can), so rein can't commit \
             only these files while other changes are staged; update git, unstage the other \
             changes, or commit fewer files at a time",
            PATHSPEC_FROM_FILE_GIT.0, PATHSPEC_FROM_FILE_GIT.1
        )));
    }
    Ok(SelectionRoute {
        add_on_command_line,
        commit_on_command_line,
        stdin: false,
        commit_whole_index: true,
    })
}

/// Whether anything is staged that the selection doesn't cover, judged by
/// git's own pathspec matching (a selected folder covers what is under it).
fn staged_outside(
    workspace: &Path,
    paths: &[String],
    limit: Duration,
) -> Result<bool, GitActionError> {
    let names = |pathspecs: Option<&[String]>| -> Result<Vec<u8>, GitActionError> {
        let mut args = vec![
            "--literal-pathspecs",
            "diff",
            "--cached",
            "--name-only",
            "--no-renames",
            "--no-relative",
            "--ignore-submodules=none",
            "-z",
        ];
        if let Some(pathspecs) = pathspecs {
            args.push("--");
            args.extend(pathspecs.iter().map(String::as_str));
        }
        git_bytes(workspace, &args, limit)
    };
    let mut covered = std::collections::HashSet::new();
    for batch in path_batches(Some(paths)).into_iter().flatten() {
        covered.extend(nul_paths(names(Some(batch))?));
    }
    Ok(nul_paths(names(None)?)
        .iter()
        .any(|path| !covered.contains(path)))
}

/// The version of the git rein runs, read once per daemon.
fn git_version(workspace: &Path) -> Option<(u32, u32, u32)> {
    #[cfg(test)]
    {
        if let Some(version) = GIT_VERSION_FOR_TESTS.with(std::cell::Cell::get) {
            return Some(version);
        }
    }
    static VERSION: std::sync::OnceLock<Option<(u32, u32, u32)>> = std::sync::OnceLock::new();
    *VERSION.get_or_init(|| {
        git_text(workspace, &["--version"], STATUS_TIMEOUT)
            .ok()
            .and_then(|text| parse_git_version(&text))
    })
}

#[cfg(test)]
thread_local! {
    /// Test seam: the git version this thread's commits act as if they run.
    static GIT_VERSION_FOR_TESTS: std::cell::Cell<Option<(u32, u32, u32)>> =
        const { std::cell::Cell::new(None) };
}

/// `git version 2.39.2.windows.1` or `git version 2.45.0 (Apple Git-154)`.
fn parse_git_version(text: &str) -> Option<(u32, u32, u32)> {
    let number = text
        .trim()
        .strip_prefix("git version ")?
        .split_whitespace()
        .next()?;
    let mut parts = number.split('.').map(|part| {
        part.chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
            .parse::<u32>()
            .ok()
    });
    let major = parts.next()??;
    let minor = parts.next()??;
    let patch = parts.next().flatten().unwrap_or(0);
    Some((major, minor, patch))
}

/// Validates requested paths as literal, workspace-relative names.
fn validate_paths(workspace: &Path, paths: &[String]) -> Result<Vec<String>, GitActionError> {
    if paths.is_empty() {
        return Err(GitActionError::InvalidRequest(
            "name at least one path, or leave paths empty for everything".into(),
        ));
    }
    let mut validated = Vec::with_capacity(paths.len());
    for path in paths {
        validated.push(validate_path(workspace, path)?);
    }
    Ok(validated)
}

/// One path: relative, inside the workspace, never option- or magic-shaped.
fn validate_path(workspace: &Path, path: &str) -> Result<String, GitActionError> {
    if path.is_empty() {
        return Err(GitActionError::InvalidRequest(
            "a path cannot be empty".into(),
        ));
    }
    #[cfg(not(unix))]
    if path
        .split(['/', '\\'])
        .any(|part| part.trim() != part || part.ends_with('.'))
    {
        return Err(GitActionError::InvalidRequest(format!(
            "path {path:?} has leading or trailing whitespace"
        )));
    }
    if path.starts_with('-') || path.starts_with(':') {
        return Err(GitActionError::InvalidRequest(format!(
            "path {path:?} cannot start with {start:?}",
            start = &path[..1]
        )));
    }
    if path.chars().any(char::is_control) {
        return Err(GitActionError::InvalidRequest(format!(
            "path {path:?} contains a control character"
        )));
    }
    let candidate = Path::new(path);
    if candidate.is_absolute() {
        return Err(GitActionError::InvalidRequest(format!(
            "path {path:?} must be relative to the workspace"
        )));
    }
    for component in candidate.components() {
        match component {
            Component::Normal(_) | Component::CurDir => {}
            Component::ParentDir => {
                return Err(GitActionError::InvalidRequest(format!(
                    "path {path:?} escapes the workspace"
                )));
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(GitActionError::InvalidRequest(format!(
                    "path {path:?} must be relative to the workspace"
                )));
            }
        }
    }
    // The lexical check above already proves containment for a relative path
    // without `..`; this also refuses a workspace whose path is not itself
    // absolute, which no thread can have.
    if !workspace.is_absolute() {
        return Err(GitActionError::Local(format!(
            "workspace {} is not an absolute path",
            workspace.display()
        )));
    }
    Ok(path.to_owned())
}

/// The revision a working-tree diff starts from.
///
/// A repository with no commits has no `HEAD`; git diffs a first commit
/// against the empty tree. Its object id depends on the repository's object
/// format, so a SHA-256 repository gets its own empty tree rather than the
/// SHA-1 one (which git there cannot resolve).
fn diff_base(workspace: &Path) -> Result<String, GitActionError> {
    if git_opt(
        workspace,
        &["rev-parse", "--verify", "--quiet", "HEAD"],
        STATUS_TIMEOUT,
    )
    .is_some()
    {
        return Ok("HEAD".to_owned());
    }
    empty_tree(workspace)
}

/// The empty tree's object id for this repository's object format.
///
/// The documented formats have a known id; anything else (or a git too old to
/// name the format) asks git for it instead of guessing.
fn empty_tree(workspace: &Path) -> Result<String, GitActionError> {
    let format = git_text(
        workspace,
        &["rev-parse", "--show-object-format"],
        STATUS_TIMEOUT,
    )
    .unwrap_or_default();
    match format.trim() {
        "sha1" => Ok(SHA1_EMPTY_TREE.to_owned()),
        "sha256" => Ok(SHA256_EMPTY_TREE.to_owned()),
        _ => {
            let id = git_text(
                workspace,
                &["hash-object", "-t", "tree", EMPTY_FILE],
                STATUS_TIMEOUT,
            )?;
            let id = id.trim();
            if id.is_empty() {
                return Err(GitActionError::Git(
                    "git could not name the empty tree".into(),
                ));
            }
            Ok(id.to_owned())
        }
    }
}

/// Builds the commit-message input, blocking.
fn commit_input_blocking(
    workspace: &Path,
    include_unstaged: bool,
    paths: Option<&[String]>,
) -> Result<CommitInput, GitActionError> {
    let paths = paths
        .map(|paths| validate_paths(workspace, paths))
        .transpose()?;
    let chosen = paths;
    let paths = match &chosen {
        Some(chosen) => {
            let paths = selection_pathspecs(workspace, chosen);
            refuse_replaced_paths(workspace, &paths, include_unstaged, INPUT_TIMEOUT)?;
            Some(paths)
        }
        None => None,
    };
    let mut args = vec!["--literal-pathspecs"];
    // A named path is committed with `--only`, which records its working-tree
    // content whether or not it was staged. Describe that, not just the index.
    // A repository with no commits has no `HEAD` to compare with; the empty
    // tree is the same baseline git uses for a first commit. The working tree
    // is read through a refreshed private index (ADR-207).
    let base;
    let mut read_index = None;
    if include_unstaged || paths.is_some() {
        base = diff_base(workspace)?;
        read_index = git::refreshed_index(workspace, INPUT_TIMEOUT);
        args.extend([
            worktree_diff_command(read_index.as_ref(), "diff-index"),
            base.as_str(),
            "--ignore-submodules=dirty",
        ]);
    } else {
        args.extend(["diff", "--cached", "--ignore-submodules=none"]);
    }
    args.extend([
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
        "--relative",
    ]);
    args.push("--submodule=short");
    // Plan from the per-file line counts first: a staged lockfile rewrite,
    // SQL dump or minified bundle is named, never read into memory only to
    // be cut to the first 12k characters.
    let could_not_read = |error: GitActionError| match error {
        GitActionError::Git(message) => {
            GitActionError::Git(format!("could not read the diff: {message}"))
        }
        other => other,
    };
    let mut numstat_outputs = Vec::new();
    for batch in path_batches(paths.as_deref()) {
        let mut numstat = args.clone();
        numstat.extend(["--numstat", "-z"]);
        if let Some(batch) = batch {
            numstat.push("--");
            numstat.extend(batch.iter().map(String::as_str));
        }
        numstat_outputs.push(
            worktree_bytes(workspace, read_index.as_ref(), &numstat, INPUT_TIMEOUT)
                .map_err(could_not_read)?,
        );
    }
    // Each file once, in git's order, before anything is counted or planned.
    let numstat = merge_batched_diffs(numstat_outputs, DiffRecords::Numstat);
    if let Some(chosen) = &chosen {
        let found = diff_records(&numstat, DiffRecords::Numstat);
        refuse_unchosen(chosen, found.into_iter().map(|(path, _)| path))?;
    }
    let plan = plan_diff(&numstat);
    let diff = if plan.read.is_empty() {
        String::new()
    } else {
        // Plumbing prints raw records unless asked for the patch.
        args.extend(["-p", "--"]);
        // Line counts do not bound bytes: a one-line minified bundle or JSON
        // dump counts `+1`. The read keeps only what the message can use and
        // drains the rest without holding it; batches stop once it is full.
        let mut patch = Vec::new();
        for batch in path_batches(Some(plan.read.as_slice()))
            .into_iter()
            .flatten()
        {
            let room = DIFF_READ_MAX_BYTES.saturating_sub(patch.len());
            if room == 0 {
                break;
            }
            let mut batch_args = args.clone();
            batch_args.extend(batch.iter().map(String::as_str));
            let (part, _cut) = git_read_capped(
                workspace,
                read_index.as_ref(),
                &batch_args,
                INPUT_TIMEOUT,
                room,
            )
            .map_err(could_not_read)?;
            patch.extend(part);
        }
        String::from_utf8_lossy(&patch).trim().to_owned()
    };
    // The names go last and are kept whole: the patch gives up its tail
    // first.
    let mut named = String::new();
    if !plan.named.is_empty() {
        named.push_str("\n\nLarge or binary changes (names only):\n");
        for line in plan.named.iter().take(50) {
            named.push_str("- ");
            named.push_str(line);
            named.push('\n');
        }
        if plan.named.len() > 50 {
            named.push_str(&format!("- and {} more\n", plan.named.len() - 50));
        }
        named = cap(&named, DIFF_MAX_CHARS / 2);
    }
    let mut diff = cap(&diff, DIFF_MAX_CHARS.saturating_sub(named.chars().count()));
    diff.push_str(&named);

    if include_unstaged {
        // Untracked files are named, never read: their contents are not part
        // of the diff, and sending them would leak unrelated files.
        let mut untracked = nul_paths(git_bytes(
            workspace,
            &["ls-files", "--others", "--exclude-standard", "-z"],
            INPUT_TIMEOUT,
        )?);
        if let Some(chosen) = &chosen {
            let chosen: HashSet<&String> = chosen.iter().collect();
            untracked.retain(|path| chosen.contains(path));
        }
        if !untracked.is_empty() {
            diff.push_str("\n\nUntracked files (names only):\n");
            for path in untracked.iter().take(50) {
                diff.push_str("- ");
                diff.push_str(path);
                diff.push('\n');
            }
            if untracked.len() > 50 {
                diff.push_str(&format!("- and {} more\n", untracked.len() - 50));
            }
            diff = cap(&diff, DIFF_MAX_CHARS);
        }
    }
    if diff.trim().is_empty() {
        return Err(GitActionError::InvalidRequest(if include_unstaged {
            "there are no changes to describe".into()
        } else {
            "there are no staged changes to describe; stage something first".into()
        }));
    }

    let [log, no_signatures, utf8] = git::LOG;
    let subjects = git_opt(
        workspace,
        &[
            log,
            no_signatures,
            utf8,
            &format!("-n{RECENT_SUBJECTS}"),
            "--format=%s",
        ],
        INPUT_TIMEOUT,
    )
    .map(|value| {
        value
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(|line| line.chars().take(SUBJECT_MAX_CHARS).collect())
            .collect()
    })
    .unwrap_or_default();
    Ok(CommitInput {
        diff,
        recent_subjects: subjects,
    })
}

/// Builds the pull request input, blocking.
#[cfg(test)]
fn pull_request_input_blocking(
    workspace: &Path,
    base: Option<&str>,
) -> Result<PullRequestInput, GitActionError> {
    pull_request_input_with(workspace, base, None)
}

/// [`pull_request_input_blocking`], comparing the branch with `base_remote`'s
/// copy of the base when one is named (a fork's confirmed main project).
fn pull_request_input_with(
    workspace: &Path,
    base: Option<&str>,
    base_remote: Option<&str>,
) -> Result<PullRequestInput, GitActionError> {
    if let Some(remote) = base_remote {
        validate_remote(remote)?;
        if !remote_names(workspace).iter().any(|known| known == remote) {
            return Err(GitActionError::InvalidRequest(format!(
                "{remote} is not a remote of this workspace"
            )));
        }
    }
    let base = match base.map(str::trim).filter(|base| !base.is_empty()) {
        Some(base) => base.to_owned(),
        None => default_branch(workspace).ok_or_else(|| {
            GitActionError::InvalidRequest(
                "no default branch was detected; name the branch this pull request targets".into(),
            )
        })?,
    };
    if base.starts_with('-') || base.chars().any(char::is_control) {
        return Err(GitActionError::InvalidRequest(format!(
            "{base:?} is not a branch name"
        )));
    }
    let remote = current_branch(workspace)
        .and_then(|branch| push_target_blocking(workspace, &branch))
        .map(|target| target.remote);
    let remote = base_remote.map(ToOwned::to_owned).or(remote);
    let reference = base_reference(workspace, &base, remote.as_deref()).ok_or_else(|| {
        GitActionError::InvalidRequest(format!(
            "the workspace has no branch {base} to compare against"
        ))
    })?;
    let range = format!("{reference}..HEAD");
    let [log, no_signatures, utf8] = git::LOG;
    let commits = git_text(
        workspace,
        &[log, no_signatures, utf8, "--format=%s%n%b%n---", &range],
        INPUT_TIMEOUT,
    )?;
    let commits = commits.trim();
    if commits.is_empty() {
        return Err(GitActionError::InvalidRequest(format!(
            "the branch has no commits against {base} to describe"
        )));
    }
    let stat = git_text(
        workspace,
        &[
            "diff",
            "--stat",
            "--ignore-submodules=none",
            "--submodule=short",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            &range,
        ],
        INPUT_TIMEOUT,
    )?;
    let subjects = git_text(
        workspace,
        &[log, no_signatures, utf8, "--format=%s", &range],
        INPUT_TIMEOUT,
    )?
    .lines()
    .map(|line| {
        line.trim()
            .chars()
            .take(SUBJECT_MAX_CHARS)
            .collect::<String>()
    })
    .filter(|line| !line.is_empty())
    .collect();
    Ok(PullRequestInput {
        commits: cap(commits, COMMITS_MAX_CHARS),
        diff_stat: cap(stat.trim(), DIFF_STAT_MAX_CHARS),
        base,
        subjects,
    })
}

/// Most patch bytes a commit-message diff keeps: the text is cut to
/// [`DIFF_MAX_CHARS`] characters anyway, at most four bytes each.
const DIFF_READ_MAX_BYTES: usize = DIFF_MAX_CHARS * 4 + 1024;

/// Runs a read-only `git` keeping at most `max_bytes` of its stdout.
///
/// The pipe is drained to the end so git finishes normally, but anything
/// past `max_bytes` is dropped as it arrives: a 50 MB single-line file costs
/// a few kilobytes of memory. The run is bounded by `limit`. Returns the
/// bytes and whether they were cut.
fn git_read_capped(
    workspace: &Path,
    index: Option<&git::ReadIndex>,
    args: &[&str],
    limit: Duration,
    max_bytes: usize,
) -> Result<(Vec<u8>, bool), GitActionError> {
    use std::process::Stdio;
    let mut command = git::command_in(workspace);
    if let Some(index) = index {
        command.env("GIT_INDEX_FILE", index.path());
    }
    command
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut tree = git::spawn_tree(&mut command)
        .map_err(|error| GitActionError::Git(format!("run git: {error}")))?;
    let deadline = tree.watchdog(limit);
    // stderr is drained on its own thread so a chatty git cannot fill that
    // pipe while stdout is read here.
    let stderr = tree
        .child()
        .stderr
        .take()
        .map(|pipe| std::thread::spawn(move || read_capped(pipe, 16 * 1024).0));
    let (stdout, cut) = match tree.child().stdout.take() {
        Some(pipe) => read_capped(pipe, max_bytes),
        None => (Vec::new(), false),
    };
    let status = tree.wait();
    let fired = deadline.fired();
    drop(deadline);
    let stderr = stderr
        .and_then(|reader| reader.join().ok())
        .unwrap_or_default();
    if fired {
        return Err(GitActionError::Git(format!(
            "git timed out after {}s",
            limit.as_secs()
        )));
    }
    match status {
        Ok(status) if status.success() => Ok((stdout, cut)),
        Ok(status) => Err(GitActionError::Git(git::failure_message(status, &stderr))),
        Err(error) => Err(GitActionError::Git(format!("wait for git: {error}"))),
    }
}

/// Reads `pipe` to its end, keeping the first `max` bytes and dropping the
/// rest as it arrives. Returns the kept bytes and whether any were dropped.
fn read_capped(mut pipe: impl std::io::Read, max: usize) -> (Vec<u8>, bool) {
    let mut kept = Vec::with_capacity(max.min(64 * 1024));
    let mut cut = false;
    let mut chunk = [0u8; 16 * 1024];
    loop {
        match pipe.read(&mut chunk) {
            Ok(0) => return (kept, cut),
            Ok(read) => {
                let room = max.saturating_sub(kept.len());
                if read > room {
                    cut = true;
                }
                kept.extend_from_slice(&chunk[..read.min(room)]);
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return (kept, cut),
        }
    }
}

/// Most changed lines one file may have and still have its patch read for a
/// commit message.
const DIFF_FILE_MAX_LINES: u64 = 1_500;

/// Most changed lines read across all files; the patch is cut to
/// [`DIFF_MAX_CHARS`] anyway, so reading far more only costs memory.
const DIFF_TOTAL_MAX_LINES: u64 = 4_000;

/// Most files whose patch is read, which also bounds the pathspec length
/// (Windows caps a command line at 32k characters).
const DIFF_MAX_FILES: usize = 100;

/// Which changed files a commit-message diff reads, and which it only names.
#[derive(Debug, Default, PartialEq, Eq)]
struct DiffPlan {
    /// Paths whose patch is read.
    read: Vec<String>,
    /// `path (+added −deleted)` or `path (binary)` for files only named.
    named: Vec<String>,
}

/// Plans a commit-message diff from `git diff --numstat -z`.
///
/// Records are `added<TAB>deleted<TAB>path<NUL>` (with `--no-renames` there
/// is no rename form); a binary file counts `-`. Files are read in git's order
/// until the total budget runs out; a binary file, a file over the per-file
/// budget, and everything past the total are named instead.
fn plan_diff(numstat: &[u8]) -> DiffPlan {
    let mut plan = DiffPlan::default();
    let mut total = 0u64;
    for record in numstat.split(|byte| *byte == 0) {
        let Ok(record) = std::str::from_utf8(record) else {
            continue;
        };
        let mut fields = record.splitn(3, '\t');
        let (Some(added), Some(deleted), Some(path)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let path = path.trim_start_matches('\n');
        if path.is_empty() {
            continue;
        }
        let (Ok(added), Ok(deleted)) = (added.parse::<u64>(), deleted.parse::<u64>()) else {
            plan.named.push(format!("{path} (binary)"));
            continue;
        };
        let lines = added + deleted;
        if lines > DIFF_FILE_MAX_LINES
            || total + lines > DIFF_TOTAL_MAX_LINES
            || plan.read.len() >= DIFF_MAX_FILES
        {
            plan.named.push(format!("{path} (+{added} −{deleted})"));
            continue;
        }
        total += lines;
        plan.read.push(path.to_owned());
    }
    plan
}

/// Truncates at a character boundary and says so.
fn cap(value: &str, limit: usize) -> String {
    if value.chars().count() <= limit {
        return value.to_owned();
    }
    let mut capped: String = value.chars().take(limit).collect();
    capped.push_str("\n[truncated]");
    capped
}

/// The end of a long failure message.
fn tail(value: &str) -> String {
    let value = value.trim();
    let count = value.chars().count();
    if count <= ERROR_TAIL_CHARS {
        return value.to_owned();
    }
    let tail: String = value.chars().skip(count - ERROR_TAIL_CHARS).collect();
    format!("…{tail}")
}

mod fallback;
mod publish;
pub(crate) mod reads;
use publish::Publish;

#[cfg(test)]
mod tests;
