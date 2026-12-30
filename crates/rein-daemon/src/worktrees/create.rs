//! Creating a git worktree for a new thread.
//!
//! A thread that asks for isolation gets a checkout of its project's current
//! `HEAD` on its own branch, and the thread's workspace becomes that checkout.
//! The main checkout is only read: every git command here runs `-C` against
//! it, and `git worktree add` never touches its index or working tree.

pub(crate) mod restore;
mod setup;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rein_protocol::WorktreeRequest;

use super::branch_naming;
use super::git;
use super::ownership::{self, Content, Refusal, Removal};
use super::settings::{
    WorktreeSettingsStore, expand_location, location_inside_repo, validate_location,
};
use crate::project_config::worktree_commands::{
    self, WorktreeCommand, WorktreeStep, WorktreeTarget,
};

/// Why a worktree whose create command is not approved is not made.
const CREATE_NOT_APPROVED: &str = "this project's rein.json sets its own worktree create command, which is not approved on this computer; review it in Settings → Projects, or start in the project's own folder";

/// How long each short git step of a create may take: probes, the
/// registration (`git worktree add --no-checkout`, which runs no hook), and
/// a rollback's removal. The checkout and the submodule update run the
/// project's own code and are long writes instead ([`LONG_WRITE`]).
const CREATE_TIMEOUT: Duration = Duration::from_secs(120);

/// The only bound on the checkout (post-checkout hook, LFS smudge) and the
/// submodule update: a leak guard, not a deadline (ADR-208). A shutdown or an
/// abandoned request cancels them sooner ([`WorktreeCreator::close_admission`]);
/// the submodule update's network part keeps its stall limit.
const LONG_WRITE: Duration = crate::process_tree::LONG_WRITE_CEILING;

/// [`CREATE_TIMEOUT`], or a test's shorter limit on this thread.
fn step_limit() -> Duration {
    #[cfg(test)]
    if let Some(limit) = test_hooks::STEP_LIMIT.with(std::cell::Cell::get) {
        return limit;
    }
    CREATE_TIMEOUT
}

/// What a long create step's failure says: a cancel, the leak guard and a
/// hook's leftover process holding git's output are named, any other
/// failure is git's own message. (A step that succeeded while such a
/// process held its output is not a failure at all.)
fn long_step_error(step: &str, error: String) -> String {
    if git::cancelled(&error) {
        format!("{step} was cancelled")
    } else if git::output_held(&error) {
        format!("{step} failed, and {error}")
    } else if git::timed_out(&error) {
        format!(
            "{step} was still running after {} minutes",
            LONG_WRITE.as_secs() / 60
        )
    } else {
        error
    }
}

/// The checkout of a new worktree, as an error names it.
const CHECKOUT_STEP: &str = "the checkout (with the project's checkout hook)";

/// How long asking the remote for its default branch, or fetching it, may
/// take. A remote that cannot be reached usually fails much sooner.
const FETCH_TIMEOUT: Duration = Duration::from_secs(120);

/// Why a thread worktree was not created.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CreateError {
    /// Starting from the remote's default branch failed: the repository has
    /// no usable remote, it could not be reached, or it names no default
    /// branch. Nothing was created; the person can start from the local
    /// branch instead.
    OriginUnavailable(String),
    /// The pull request's head is no longer the commit the person saw.
    HeadMoved(String),
    /// Any other failure.
    Failed(String),
}

impl std::fmt::Display for CreateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OriginUnavailable(message) | Self::HeadMoved(message) | Self::Failed(message) => {
                f.write_str(message)
            }
        }
    }
}

impl From<String> for CreateError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

impl From<CreateError> for String {
    fn from(error: CreateError) -> Self {
        error.to_string()
    }
}

/// Where a new thread branch starts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum WorktreeBase {
    /// The project's current `HEAD`, as it is on disk.
    #[default]
    Head,
    /// The remote's default branch, fetched first (T3 Code's
    /// `startFromOrigin`). Only a new branch uses it; an existing branch is
    /// attached with its own history.
    Origin,
    /// The verified commit from a computer move. Always a new branch.
    Moved(String),
    /// A pull request's head, fetched first (ADR-266). Always a new branch.
    PullRequest(PullRequestBase),
}

/// The pull request head a new worktree starts at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestBase {
    /// Its number, which names the branch.
    pub number: u32,
    /// The git remote of the repository it is on.
    pub remote: String,
    /// The ref there that names its head ([`rein_forge::pr_head_ref`]).
    pub head_ref: String,
    /// The head commit the person saw; Bitbucket abbreviates it.
    pub commit: String,
    /// The head is from a fork. Nothing of it runs on checkout: no hook (a
    /// relative `core.hooksPath` would be the fork's own), no submodule (its
    /// `.gitmodules` may name any URL) and no project setup.
    pub fork: bool,
}

/// The fresh remote commit a branch starts from when it starts from origin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OriginBase {
    /// The remote that was fetched.
    pub remote: String,
    /// Its default branch.
    pub branch: String,
    /// The commit `refs/remotes/<remote>/<branch>` names after the fetch.
    pub commit: String,
}

/// What a project's settings change about a new worktree (ADR-147),
/// resolved from its override, this computer, its `rein.json` and the
/// defaults.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectWorktreeOptions {
    /// The branch a new branch starts from: `<remote>/<branch>` fetched when
    /// starting from origin, the local branch otherwise. `None` keeps the
    /// remote's default branch or the main checkout's `HEAD`.
    pub base_branch: Option<String>,
    /// How submodules are checked out.
    pub submodules: rein_protocol::WorktreeSubmodules,
    /// The project's own approved create command, instead of `git worktree
    /// add` and its checkout (ADR-280).
    pub create_command: Option<WorktreeCommand>,
    /// A name for a branch rein makes, from a model the person's naming
    /// rules asked (ADR-280). `None` uses the first prompt.
    pub suggested_name: Option<String>,
    /// The commit the worktree starts at is a stranger's, whatever the base
    /// says: the project's checkout is, or the branch was a fork's. Its
    /// checkout is held to [`PullRequestBase::fork`]'s rule.
    pub foreign: bool,
}

impl ProjectWorktreeOptions {
    /// The options `folder`'s project resolves to on this computer, or why
    /// its worktree may not be made: the file names a create command that is
    /// not approved. rein does not make a plain worktree in its place, since
    /// the project says one is not enough.
    pub fn resolve(
        store: &Arc<crate::project_config::ProjectConfigStore>,
        folder: &Path,
    ) -> Result<Self, String> {
        let resolved = store.resolve(&crate::project_config::read_folder(folder));
        let create_command = worktree_commands::resolve(store, folder, WorktreeStep::Create)
            .map_err(|_| CREATE_NOT_APPROVED.to_owned())?;
        Ok(Self {
            base_branch: resolved.base_branch,
            submodules: resolved.submodules,
            create_command,
            suggested_name: None,
            foreign: false,
        })
    }
}

/// The remote a start-from-origin fetches: the one the current branch
/// tracks, else `origin`, else the only remote there is.
fn origin_remote(repo: &Path) -> Result<String, String> {
    let remotes = git::run_with_timeout(repo, ["remote"], step_limit())
        .map_err(|error| format!("could not list the repository's remotes: {error}"))?;
    let remotes: Vec<&str> = remotes
        .lines()
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .collect();
    match remotes.as_slice() {
        [] => return Err("this repository has no remote to start from".to_owned()),
        [only] => return Ok((*only).to_owned()),
        _ => {}
    }
    let tracked = git::current_branch(repo, step_limit())
        .ok()
        .flatten()
        .and_then(|branch| {
            git::run_with_timeout(
                repo,
                ["config", "--get", &format!("branch.{branch}.remote")],
                step_limit(),
            )
            .ok()
        })
        // A remote of "." tracks another local branch; it is not a remote.
        .filter(|remote| remotes.contains(&remote.as_str()));
    if let Some(remote) = tracked {
        return Ok(remote);
    }
    if remotes.contains(&"origin") {
        return Ok("origin".to_owned());
    }
    Err(format!(
        "this repository has several remotes ({}) and none is named origin",
        remotes.join(", ")
    ))
}

/// The remote's default branch and the tip it advertised in the same reply.
/// When the server omits the symbolic ref, the clone's default is only a
/// guess, so fetch that branch even if the advertised HEAD is already here.
fn origin_default_branch(repo: &Path, remote: &str) -> Result<(String, Option<String>), String> {
    let listed = git::run_network_read(
        repo,
        &["ls-remote", "--symref", "--", remote, "HEAD"],
        FETCH_TIMEOUT,
    )
    .and_then(git::into_text)
    .map_err(|error| {
        format!(
            "could not reach the remote `{remote}`: {}",
            crate::git_actions::redact_url_credentials(&error)
        )
    })?;
    let advertised = listed.lines().find_map(|line| {
        let target = line.strip_prefix("ref:")?.trim();
        let (target, name) = target.split_once(char::is_whitespace)?;
        (name.trim() == "HEAD")
            .then(|| target.strip_prefix("refs/heads/"))
            .flatten()
            .map(str::to_owned)
    });
    if let Some(branch) = advertised {
        let tip = listed.lines().find_map(|line| {
            let (oid, name) = line.split_once(char::is_whitespace)?;
            (name.trim() == "HEAD").then(|| oid.to_owned())
        });
        return Ok((branch, tip));
    }
    let local = git::run_with_timeout(
        repo,
        [
            "symbolic-ref",
            "--quiet",
            &format!("refs/remotes/{remote}/HEAD"),
        ],
        step_limit(),
    )
    .ok()
    .and_then(|target| {
        target
            .strip_prefix(&format!("refs/remotes/{remote}/"))
            .map(str::to_owned)
    });
    local
        .map(|branch| (branch, None))
        .ok_or_else(|| format!("the remote `{remote}` does not name a default branch"))
}

/// Fetches the remote's default branch and returns the commit it names now.
///
/// Only that one branch is fetched, into its own remote-tracking ref, so a
/// big repository with many branches stays quick. The main checkout's
/// working tree and index are never touched.
pub fn resolve_origin_base(repo: &Path) -> Result<OriginBase, String> {
    resolve_origin_base_on(repo, None)
}

/// [`resolve_origin_base`] for `branch` instead of the remote's default
/// branch, when a project names one (`rein.json`'s `worktree.baseBranch` or
/// its override, ADR-147).
pub fn resolve_origin_base_on(repo: &Path, branch: Option<&str>) -> Result<OriginBase, String> {
    let remote = origin_remote(repo)?;
    let (branch, advertised) = match branch {
        Some(branch) => (branch.to_owned(), None),
        None => origin_default_branch(repo, &remote)?,
    };
    if !is_valid_branch_name(&branch) {
        return Err(format!(
            "the remote `{remote}` names `{branch}` as its default branch, which is not a branch name rein can use"
        ));
    }
    let tracking = format!("refs/remotes/{remote}/{branch}");
    let tracking_commit = || {
        git::run_with_timeout(
            repo,
            [
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{tracking}^{{commit}}"),
            ],
            step_limit(),
        )
    };
    // ls-remote already checked freshness. Only skip the second connection
    // when the exact tracking ref resolves to that commit locally.
    if let Some(commit) = advertised
        && tracking_commit().as_ref() == Ok(&commit)
    {
        return Ok(OriginBase {
            remote,
            branch,
            commit,
        });
    }
    fetch_coalesced(repo, &remote, &branch, || {
        git::run_network_read(
            repo,
            &[
                "fetch",
                "--quiet",
                "--no-tags",
                "--no-recurse-submodules",
                "--refmap=",
                "--",
                &remote,
                &format!("+refs/heads/{branch}:{tracking}"),
            ],
            FETCH_TIMEOUT,
        )
        .and_then(git::into_text)
        .map(drop)
    })
    .map_err(|error| {
        format!(
            "could not fetch `{branch}` from the remote `{remote}`: {}",
            crate::git_actions::redact_url_credentials(&error)
        )
    })?;
    // Daemon git never starts Git's auto gc (ADR-207), so what fetches add is
    // packed here now and then, in the background.
    git::repack_fetched_objects_when_due(repo);
    let commit = tracking_commit()
        .map_err(|_| format!("the remote `{remote}` has no commit on `{branch}` yet"))?;
    Ok(OriginBase {
        remote,
        branch,
        commit,
    })
}

/// Fetches a pull request's head and proves it is the commit the person saw.
///
/// Answers the commit and the private ref that keeps it until a branch does.
/// The refspec is explicit, so a clone that fetches only some branches works
/// too, and each start has a ref of its own: neither a local branch nor a
/// remote-tracking ref of the same name is read or moved.
fn fetch_pull_request(
    repo: &Path,
    pull: &PullRequestBase,
) -> Result<(OriginBase, String), CreateError> {
    // It becomes half of a refspec, and may be a branch name from the forge.
    let short = pull.head_ref.trim_start_matches("refs/");
    if !valid_branch(repo, short.trim_start_matches("heads/"))? {
        return Err(CreateError::Failed(format!(
            "`{}` is not a ref rein can fetch",
            pull.head_ref
        )));
    }
    let kept = format!("refs/rein/pull/{}", uuid::Uuid::now_v7().simple());
    git::run_network_read(
        repo,
        &[
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-recurse-submodules",
            "--refmap=",
            "--",
            &pull.remote,
            &format!("+{}:{kept}", pull.head_ref),
        ],
        FETCH_TIMEOUT,
    )
    .and_then(git::into_text)
    .map_err(|error| {
        CreateError::Failed(format!(
            "could not fetch pull request #{} from the remote `{}`: {}",
            pull.number,
            pull.remote,
            crate::git_actions::redact_url_credentials(&error)
        ))
    })?;
    git::repack_fetched_objects_when_due(repo);
    let commit = git::run_with_timeout(
        repo,
        [
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{kept}^{{commit}}"),
        ],
        step_limit(),
    )
    .map_err(CreateError::Failed);
    match commit {
        Ok(commit) if commit.starts_with(&pull.commit.to_ascii_lowercase()) => Ok((
            OriginBase {
                remote: pull.remote.clone(),
                branch: String::new(),
                commit,
            },
            kept,
        )),
        other => {
            drop_ref(repo, &kept);
            other.and(Err(CreateError::HeadMoved(format!(
                "pull request #{} has other commits than the ones you looked at; look at them, then try again",
                pull.number
            ))))
        }
    }
}

/// Deletes a ref of rein's own; one left behind only keeps its commit.
fn drop_ref(repo: &Path, name: &str) {
    if let Err(error) = git::run_with_timeout(repo, ["update-ref", "-d", name], step_limit()) {
        tracing::debug!(%error, %name, "could not drop a fetched pull request's ref");
    }
}

/// One remote branch's fetch, shared by the creates that ask for it at once.
#[derive(Default)]
struct FetchSlot {
    /// When the last successful fetch through this slot finished.
    fetched: Option<std::time::Instant>,
}

/// The fetch slots in use, by common git dir, remote and branch.
type FetchSlots = std::sync::Mutex<
    std::collections::BTreeMap<(PathBuf, String, String), Arc<std::sync::Mutex<FetchSlot>>>,
>;

/// Runs `fetch` for `<remote>/<branch>` of `repo`'s repository, one at a time
/// per repository and branch (ADR-194).
///
/// Two creates that start from origin together would otherwise race for the
/// same remote-tracking ref, and the loser fails with `cannot lock ref`
/// (t3code #19411). A create that waited while another fetch of the same
/// branch was in flight uses that fetch instead of starting its own, since
/// the answer it would get is the same. Failures are never shared: the next
/// create tries for itself.
fn fetch_coalesced(
    repo: &Path,
    remote: &str,
    branch: &str,
    fetch: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    static SLOTS: FetchSlots = std::sync::Mutex::new(std::collections::BTreeMap::new());
    let lock_slots = || {
        SLOTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    };
    let arrived = std::time::Instant::now();
    // Linked worktrees of one repository share its refs, so the key is the
    // common dir; a repository it cannot name is keyed by its own path.
    let common =
        git::common_dir(repo, git::observation_timeout()).unwrap_or_else(|_| git::norm(repo));
    let key = (common, remote.to_owned(), branch.to_owned());
    let slot = Arc::clone(lock_slots().entry(key.clone()).or_default());
    let result = {
        let mut guard = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.fetched.is_some_and(|finished| finished >= arrived) {
            Ok(())
        } else {
            let result = fetch();
            if result.is_ok() {
                guard.fetched = Some(std::time::Instant::now());
            }
            result
        }
    };
    // The last one out forgets the slot: a later create fetches afresh.
    let mut slots = lock_slots();
    if Arc::strong_count(&slot) == 2 {
        slots.remove(&key);
    }
    result
}

/// A worktree created for a thread.
#[derive(Clone, Debug)]
pub struct CreatedWorktree {
    /// Absolute checkout path.
    pub path: PathBuf,
    /// Main worktree of the repository.
    pub repo: PathBuf,
    /// The branch checked out there.
    pub branch: String,
    /// Whether rein made the branch, and so may delete it when rolling back.
    pub created_branch: bool,
    /// The admin dir (`<common>/worktrees/<id>`) this checkout's `.git` names
    /// when it was created.
    registration: Option<PathBuf>,
    /// The token this call wrote into the registration's admin dir. A
    /// replacement registration at the same path (git names the admin dir after
    /// the checkout path, so it would be reused) has no such marker.
    owner: Option<String>,
    /// The commit `HEAD` named before the add, for verifying a branch this
    /// call made before deleting it.
    head: Option<String>,
    /// The durable record that survives a crash before the thread adopts this
    /// checkout, so the next startup can finish the rollback. A checkout that is
    /// made again for its thread has none: the thread's own record knows it.
    record: Option<PendingRecordFile>,
    /// Whether a file that git ignores keeps the checkout as well: it is a thread's
    /// own folder, or was there while no daemon ran, so somebody may have worked in
    /// it.
    keeps_ignored: bool,
    /// The creates still waiting for their thread. A shutdown rolls them back
    /// and waits, instead of losing the rollback with the process.
    pending: Option<Arc<PendingWorktrees>>,
    /// The files a move from another computer writes into it (ADR-176), which
    /// may go with it.
    written: Option<crate::thread_move_git::Snapshot>,
    /// The code there is a stranger's, and held (ADR-266).
    foreign: bool,
}

/// One create that has not been adopted by a thread yet.
///
/// Written atomically under the daemon's data before `git worktree add` runs,
/// and updated as cleanup progresses. The owner token is the marker in the
/// registration's admin dir, so a sweep only removes a checkout this create
/// made and never a worktree someone else made. `admin` is filled in as soon
/// as git has made the registration; a record without it is an intent whose
/// create was interrupted before ownership could be proved.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
struct PendingRecord {
    repo: PathBuf,
    path: PathBuf,
    branch: String,
    created_branch: bool,
    head: Option<String>,
    owner: String,
    /// The registration's admin dir (`<common>/worktrees/<id>`), once git has
    /// made it and this create has marked it.
    #[serde(default)]
    admin: Option<PathBuf>,
    /// Whether the checkout's removal has started. Written before
    /// `git worktree remove` runs, so a kill between the removal and the flag
    /// below still tells the next startup the checkout is gone.
    #[serde(default)]
    removing: bool,
    /// Whether the checkout and its registration are gone.
    #[serde(default)]
    checkout_removed: bool,
    /// Whether the branch this create made is gone (or was never rein's).
    #[serde(default)]
    branch_removed: bool,
    /// Whether the cleanup left the checkout where it is, for Settings to list:
    /// nothing else knows of it ([`left_behind`]).
    #[serde(default)]
    left: bool,
    /// Whether it is a subagent's that never started (ADR-250), not a thread's.
    #[serde(default)]
    child: bool,
}

/// One record on disk, and the data last read or written for it.
#[derive(Clone, Debug)]
struct PendingRecordFile {
    path: PathBuf,
    data: PendingRecord,
}

impl PendingRecordFile {
    /// See [`PendingRecord::left`].
    fn save_left(&self) {
        let data = PendingRecord {
            left: true,
            ..self.data.clone()
        };
        if let Err(error) = write_pending_record(&self.path, &data) {
            tracing::warn!(%error, path = %self.data.path.display(), "could not note a worktree that was left");
        }
    }
}

/// Creates whose thread does not exist yet, shared with the creator so a
/// shutdown can wait for every rollback.
#[derive(Default)]
struct PendingWorktrees {
    created: std::sync::Mutex<Vec<CreatedWorktree>>,
    /// Rollbacks already started in the background, which a shutdown waits for.
    rollbacks: std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>,
    /// Create admission. Closing it stops new creates; the wait drains the
    /// ones already admitted so shutdown never takes a create mid-adoption.
    admission: std::sync::Mutex<Admission>,
    admission_changed: tokio::sync::Notify,
}

#[derive(Default)]
struct Admission {
    closed: bool,
    active: usize,
    /// The cancel flag of every create still running its git steps, keyed
    /// by a per-create number. Closing admission sets them all, so a
    /// checkout hook that runs for many minutes cannot hold a shutdown
    /// (ADR-208).
    running: std::collections::BTreeMap<u64, crate::process_tree::Cancel>,
    next_running: u64,
}

/// One create's entry in [`Admission::running`]. Dropping it leaves the set
/// and sets the flag: a create whose request was abandoned (its future
/// dropped) ends its long git step and rolls back instead of finishing for
/// nobody.
struct RunningCreate {
    pending: Arc<PendingWorktrees>,
    id: u64,
    cancel: crate::process_tree::Cancel,
}

impl Drop for RunningCreate {
    fn drop(&mut self) {
        lock(&self.pending.admission).running.remove(&self.id);
        self.cancel.cancel();
    }
}

/// One in-flight thread-creation admission.
///
/// Held from before the checkout is made until the thread has durably adopted
/// it (or its rollback was started), so a shutdown can close admission and
/// wait for either outcome instead of taking the checkout.
pub struct CreateAdmission {
    pending: Arc<PendingWorktrees>,
}

impl Drop for CreateAdmission {
    fn drop(&mut self) {
        let mut admission = lock(&self.pending.admission);
        admission.active = admission.active.saturating_sub(1);
        drop(admission);
        self.pending.admission_changed.notify_waiters();
    }
}

impl std::fmt::Debug for PendingWorktrees {
    /// The created entries hold this set, so printing them would recurse.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingWorktrees")
            .field("created", &lock(&self.created).len())
            .field("rollbacks", &lock(&self.rollbacks).len())
            .field("active", &lock(&self.admission).active)
            .finish()
    }
}

impl PendingWorktrees {
    fn add(&self, created: CreatedWorktree) {
        lock(&self.created).push(created);
    }

    fn remove(&self, path: &Path) {
        lock(&self.created).retain(|created| created.path != path);
    }

    fn track(&self, handle: tokio::task::JoinHandle<()>) {
        let mut rollbacks = lock(&self.rollbacks);
        rollbacks.retain(|handle| !handle.is_finished());
        rollbacks.push(handle);
    }

    fn take_created(&self) -> Vec<CreatedWorktree> {
        std::mem::take(&mut *lock(&self.created))
    }

    fn take_rollbacks(&self) -> Vec<tokio::task::JoinHandle<()>> {
        std::mem::take(&mut *lock(&self.rollbacks))
    }

    fn admit(self: &Arc<Self>) -> Result<CreateAdmission, String> {
        let mut admission = lock(&self.admission);
        if admission.closed {
            return Err("the daemon is shutting down; no worktree was created".to_owned());
        }
        admission.active += 1;
        Ok(CreateAdmission {
            pending: Arc::clone(self),
        })
    }

    fn close_admission(&self) {
        let mut admission = lock(&self.admission);
        admission.closed = true;
        for cancel in admission.running.values() {
            cancel.cancel();
        }
        drop(admission);
        self.admission_changed.notify_waiters();
    }

    /// Registers a running create's cancel flag; already set when admission
    /// is closed.
    fn running(self: &Arc<Self>) -> RunningCreate {
        let cancel = crate::process_tree::Cancel::new();
        let mut admission = lock(&self.admission);
        if admission.closed {
            cancel.cancel();
        }
        admission.next_running += 1;
        let id = admission.next_running;
        admission.running.insert(id, cancel.clone());
        drop(admission);
        RunningCreate {
            pending: Arc::clone(self),
            id,
            cancel,
        }
    }

    async fn wait_for_admissions(&self) {
        loop {
            let notified = self.admission_changed.notified();
            if lock(&self.admission).active == 0 {
                return;
            }
            notified.await;
        }
    }
}

/// Panics in a test would poison the lock; the sets are still usable.
fn lock<T>(set: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    set.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// What one rollback attempt did.
struct Cleanup {
    /// Nothing is left to retry: the record is retired.
    finished: bool,
    /// This attempt removed a checkout or deleted a branch rein made.
    did_work: bool,
    /// Why the checkout stays, when it does.
    left: Option<String>,
}

impl Cleanup {
    /// Nothing was proved enough to act on; the record stays for a retry.
    const NONE: Self = Self {
        finished: false,
        did_work: false,
        left: None,
    };
    /// The record is finished and this attempt had nothing left to remove.
    const FINISHED: Self = Self {
        finished: true,
        did_work: false,
        left: None,
    };
}

impl CreatedWorktree {
    /// The token in the checkout's registration, for the thread's record
    /// ([`crate::journal::ThreadCheckout::owner`]).
    pub(crate) fn owner(&self) -> Option<String> {
        self.owner.clone()
    }

    /// Whether its code is a stranger's, which runs no setup (ADR-266).
    pub(crate) fn is_foreign(&self) -> bool {
        self.foreign
    }

    /// The thread now owns this checkout, so neither a shutdown nor the next
    /// startup's sweep may remove it.
    pub fn keep(&self) {
        self.retire();
    }

    /// What the thread this was made for records of it: whose it is does not
    /// depend on whether git answers in time. An error says that something else
    /// is at the path by now. Blocking.
    pub(crate) fn accept(
        &self,
    ) -> Result<
        (
            crate::journal::ThreadCheckout,
            crate::journal::WorktreeIdentity,
        ),
        String,
    > {
        restore::accepted(
            &self.path,
            self.owner.as_deref().unwrap_or_default(),
            crate::journal::ThreadCheckout {
                branch: Some(self.branch.clone()),
                foreign: Some(self.foreign),
                ..Default::default()
            },
        )
    }

    /// Notes the files a move is about to write into the checkout.
    pub(crate) fn writes(&mut self, snapshot: crate::thread_move_git::Snapshot) {
        self.written = Some(snapshot);
    }

    /// Starts the rollback without waiting for it, off the async runtime when
    /// there is one, and records it so a shutdown can wait for it.
    pub fn rollback_detached(self) {
        let pending = self.pending.clone();
        // The in-flight task now owns this cleanup; leave it out of the
        // created set so shutdown waits on the task, not on a second rollback
        // of the same checkout.
        if let Some(pending) = &pending {
            pending.remove(&self.path);
        }
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                let task = handle.spawn_blocking(move || {
                    let _ = self.rollback();
                });
                if let Some(pending) = pending {
                    pending.track(task);
                }
            }
            // Outside a runtime (a plain unit test) it runs inline.
            Err(_) => {
                let _ = self.rollback();
            }
        }
    }

    /// Best-effort removal after the thread this was made for never started.
    ///
    /// The checkout goes only when [`ownership::remove`] finds it to be this
    /// create's own, unlocked, unused, and without anything that rein's own
    /// create did not put there. Otherwise it stays, with its record, for the
    /// next startup to try again.
    ///
    /// Once the checkout itself is gone, the record is the proof: the record
    /// says this create removed the checkout, so only the branch step is left,
    /// guarded by the branch not being registered, not being checked out, and
    /// still pointing at the commit this create started from.
    ///
    /// Returns `true` when this attempt's record is finished (the checkout is
    /// gone, or the path was positively identified as a replacement).
    pub fn rollback(&self) -> bool {
        self.rollback_with(true).finished
    }

    /// [`Self::rollback`], and what to add to the error that caused it: where
    /// the checkout was left and why, if it was.
    fn rollback_and_say(&self) -> String {
        match self.rollback_with(true).left {
            Some(why) => format!(
                ". What is at {at} was left there: {why}. To give it up, remove it in Settings → Worktrees, or run `git worktree remove --force {word}` in the repository",
                at = self.path.display(),
                word = git::shell_word(&self.path),
            ),
            None => String::new(),
        }
    }

    /// [`Self::rollback`], optionally deferring instead of waiting for another
    /// create that holds the folder's claim. Startup uses the deferring form so
    /// a busy create never stalls the daemon.
    fn rollback_with(&self, wait: bool) -> Cleanup {
        #[cfg(test)]
        test_hooks::before_rollback(&self.path);
        // A retry of the same branch may claim this folder the moment the
        // checkout leaves. Hold the claim across the checks, the removal and
        // the branch step, so it can only start before or after this rollback
        // instead of in the middle of it.
        let claim = match self.claim(wait) {
            Ok(Some(claim)) => claim,
            Ok(None) => {
                tracing::info!(
                    path = %self.path.display(),
                    "another create holds the worktree folder; deferring recovery"
                );
                return Cleanup::NONE;
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    path = %self.path.display(),
                    "could not claim the worktree folder; leaving it in place"
                );
                self.save_left();
                return Cleanup::NONE;
            }
        };
        if self.checkout_removed() {
            // The checkout this create made is already gone, and the record
            // says so was its own. There is no registration left to prove, so
            // the record itself is the ownership proof; only the branch guards
            // remain.
            return self.finish_after_removal();
        }
        let Some(owner) = self.owner.as_deref() else {
            tracing::warn!(
                path = %self.path.display(),
                "refusing to roll back a worktree whose owner marker was not recorded at creation"
            );
            return Cleanup::NONE;
        };
        // The folder this create made before git ran goes while it is empty.
        let claimed = claim.names(owner);
        if claimed {
            let _ = std::fs::remove_dir(&self.path);
        }
        let removing = std::cell::Cell::new(false);
        let removed = ownership::remove(&Removal {
            path: &self.path,
            common_dir: &self.repo,
            token: owner,
            content: match &self.written {
                Some(written) => Content::Moved(written),
                None => Content::Unfinished {
                    ignored: self.keeps_ignored,
                },
            },
            running: &|| ownership::in_use(&self.path),
            before: &|admin| {
                #[cfg(test)]
                test_hooks::before_rollback_remove(&self.path);
                // The removal is marked before git runs: a kill between
                // `git worktree remove` and the progress write below must
                // still let the next start finish the branch step instead of
                // retiring the record and leaking the branch.
                if !self.save_removing(admin) {
                    return Err("its removal could not be recorded".to_owned());
                }
                removing.set(true);
                // The removal is now on record; this is the last point before
                // git acts on it.
                #[cfg(test)]
                test_hooks::before_cleanup_removal(&self.path);
                Ok(())
            },
        });
        if let Err(refusal) = removed {
            if matches!(refusal, Refusal::NotTheirs(_)) && self.replaced(owner, claimed) {
                // A different checkout lives here now; this attempt has
                // nothing left to remove.
                self.retire();
                return Cleanup::FINISHED;
            }
            tracing::warn!(
                path = %self.path.display(),
                "left an unfinished worktree in place: {refusal}"
            );
            // One that was killed before its mark is listed as well.
            if !matches!(refusal, Refusal::NotTheirs(_)) || registered(&self.repo, &self.path) {
                self.save_left();
            }
            return Cleanup {
                left: Some(refusal.to_string()),
                ..Cleanup::NONE
            };
        }
        if !removing.get() && !claimed {
            // Nothing is there, and nothing says that anything of this create's
            // was. One whose registration is known to be gone is over.
            let known = self.registration.is_some()
                || self
                    .record
                    .as_ref()
                    .is_some_and(|record| record.data.admin.is_some());
            if !known {
                return Cleanup::NONE;
            }
            self.retire();
            return Cleanup::FINISHED;
        }
        // The checkout and its registration are gone; record that before the
        // branch step, so a crash here still tells the next startup the record
        // is the ownership proof.
        let mut did_work = removing.get();
        if !self.save_progress(true, false) {
            return Cleanup {
                did_work,
                ..Cleanup::NONE
            };
        }
        if self.created_branch && !self.branch_removed() {
            let existed = branch_exists(&self.repo, &self.branch);
            if !delete_created_branch(&self.repo, &self.path, &self.branch, self.head.as_deref()) {
                return Cleanup {
                    did_work,
                    ..Cleanup::NONE
                };
            }
            if !self.save_progress(true, true) {
                return Cleanup {
                    did_work: true,
                    ..Cleanup::NONE
                };
            }
            did_work |= existed && !branch_exists(&self.repo, &self.branch);
        }
        self.retire();
        Cleanup {
            finished: true,
            did_work,
            left: None,
        }
    }

    /// The last step of a rollback whose checkout is already gone.
    ///
    /// The record says this create removed its own checkout, so no
    /// registration is left to prove. Only a branch this create made is
    /// deleted, and [`delete_created_branch`] still refuses one that is
    /// registered, checked out, or no longer points at the commit this create
    /// started from.
    fn finish_after_removal(&self) -> Cleanup {
        let mut did_work = false;
        if self.created_branch && !self.branch_removed() {
            let existed = branch_exists(&self.repo, &self.branch);
            if !delete_created_branch(&self.repo, &self.path, &self.branch, self.head.as_deref()) {
                return Cleanup::NONE;
            }
            if !self.save_progress(true, true) {
                return Cleanup {
                    did_work,
                    ..Cleanup::NONE
                };
            }
            did_work = existed && !branch_exists(&self.repo, &self.branch);
        }
        self.retire();
        Cleanup {
            finished: true,
            did_work,
            left: None,
        }
    }

    /// Whether another checkout stands at the path now, rather than one that
    /// merely became unreadable: its registration has another token, or none
    /// where this create had written its own. That is so once there is an index,
    /// and before it where the claim does not name this create.
    fn replaced(&self, owner: &str, claimed: bool) -> bool {
        git::checkout_at(&self.path).is_some_and(|found| {
            ownership::token_of(&found.admin).map_or_else(
                || !claimed || ownership::has_index(&found.admin),
                |token| token != owner,
            )
        })
    }

    fn checkout_removed(&self) -> bool {
        let Some(record) = &self.record else {
            return false;
        };
        record.data.checkout_removed
            // The removal was marked before git ran. If it was killed, or the
            // progress write failed, right after `git worktree remove`, the
            // record still says the checkout exists while both paths are gone.
            || (record.data.removing
                && !self.path.exists()
                && record
                    .data
                    .admin
                    .as_ref()
                    .is_some_and(|admin| !admin.exists()))
    }

    fn branch_removed(&self) -> bool {
        self.record
            .as_ref()
            .is_some_and(|record| record.data.branch_removed)
    }

    /// Writes cleanup progress before the next destructive step starts.
    fn save_progress(&self, checkout_removed: bool, branch_removed: bool) -> bool {
        let Some(record) = &self.record else {
            return true;
        };
        let mut data = record.data.clone();
        data.checkout_removed |= checkout_removed;
        data.branch_removed |= branch_removed;
        match write_pending_record(&record.path, &data) {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(
                    %error,
                    path = %record.path.display(),
                    "could not record worktree cleanup progress"
                );
                false
            }
        }
    }

    /// Notes that the checkout stays, for Settings to list.
    fn save_left(&self) {
        if let Some(record) = &self.record {
            record.save_left();
        }
    }

    /// Marks the checkout's removal before `git worktree remove` runs, and
    /// records the admin dir it is about to remove.
    ///
    /// A failed write keeps the record and skips the removal: a crash after an
    /// unmarked removal would leave a record that says the checkout still
    /// exists, and the branch would leak.
    fn save_removing(&self, admin: &Path) -> bool {
        let Some(record) = &self.record else {
            return true;
        };
        let mut data = record.data.clone();
        data.removing = true;
        data.admin = Some(admin.to_path_buf());
        match write_pending_record(&record.path, &data) {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(
                    %error,
                    path = %record.path.display(),
                    "could not record the start of a worktree removal"
                );
                false
            }
        }
    }

    /// Retires this attempt's durable record and its in-flight entry. Called
    /// only once the thread owns the checkout, or cleanup is actually done (or
    /// the path is positively a replacement). A record that cannot be removed
    /// is harmless: the next sweep checks the same identity again.
    fn retire(&self) {
        if let Some(pending) = &self.pending {
            pending.remove(&self.path);
        }
        if let Some(record) = &self.record {
            let _ = std::fs::remove_file(&record.path);
        }
    }

    /// The destination folder's claim, for the length of a rollback.
    ///
    /// The checkout path is always `<location>/<project>/<folder>`, so the
    /// claim is the one a create for the same folder takes.
    fn claim(&self, wait: bool) -> Result<Option<ClaimLock>, String> {
        let Some(project_dir) = self.path.parent() else {
            return Ok(None);
        };
        let Some(location) = project_dir.parent() else {
            return Ok(None);
        };
        let Some(project) = project_dir.file_name().and_then(|name| name.to_str()) else {
            return Ok(None);
        };
        ClaimLock::acquire_with(location, project, &self.path, wait)
    }
}

/// The admin dir a checkout's `.git` file names, resolved against the
/// checkout when git wrote it relatively.
fn worktree_gitdir(checkout: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(checkout.join(".git")).ok()?;
    let target = text.trim().strip_prefix("gitdir:")?.trim();
    if target.is_empty() {
        return None;
    }
    let target = Path::new(target);
    Some(super::git::norm(&if target.is_absolute() {
        target.to_path_buf()
    } else {
        checkout.join(target)
    }))
}

/// Whether the destination's claim file names `owner`.
///
/// A create writes its owner token into the claim file before `git worktree
/// add` runs. The claim file is rewritten only by a create holding the
/// folder's lock, and a folder that exists cannot be claimed again, so it
/// always names the last create there.
pub(super) fn claim_names_owner(dest: &Path, owner: &str) -> bool {
    claim_of(dest).is_some_and(|claim| {
        std::fs::read_to_string(claim).is_ok_and(|token| token.trim() == owner)
    })
}

/// Whether rein ever made a worktree at `dest`: a folder's claim file stays.
pub(crate) fn was_made_by_rein(dest: &Path) -> bool {
    claim_of(dest).is_some_and(|claim| claim.symlink_metadata().is_ok())
}

/// The claim file of the checkout folder `dest`.
fn claim_of(dest: &Path) -> Option<PathBuf> {
    let project_dir = dest.parent()?;
    let project = project_dir.file_name()?.to_str()?;
    Some(claim_path(project_dir.parent()?, project, dest))
}

/// The folder, under the daemon's data, that one file per unadopted create is
/// written to.
fn pending_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("worktrees-pending")
}

/// Check the local inventory before asking any thread about its workspace.
pub(super) fn has_pending_creates(data_dir: &Path) -> bool {
    std::fs::read_dir(pending_dir(data_dir))
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
}

/// The intent a create records before it changes anything in git.
#[allow(clippy::too_many_arguments)]
fn new_pending_record(
    data_dir: &Path,
    repo: &Path,
    path: &Path,
    branch: &str,
    created_branch: bool,
    head: Option<&str>,
    owner: &str,
) -> Result<PendingRecordFile, String> {
    let dir = pending_dir(data_dir);
    std::fs::create_dir_all(&dir).map_err(|error| {
        format!(
            "could not create the worktree recovery folder {}: {error}",
            dir.display()
        )
    })?;
    let data = PendingRecord {
        repo: repo.to_path_buf(),
        path: path.to_path_buf(),
        branch: branch.to_owned(),
        created_branch,
        head: head.map(str::to_owned),
        owner: owner.to_owned(),
        admin: None,
        removing: false,
        checkout_removed: false,
        branch_removed: !created_branch,
        left: false,
        child: false,
    };
    let record = PendingRecordFile {
        path: dir.join(format!("{}.json", uuid::Uuid::now_v7().simple())),
        data,
    };
    write_pending_record(&record.path, &record.data)
        .map_err(|error| format!("could not record the worktree creation intent: {error}"))?;
    Ok(record)
}

/// Notes the checkout of a subagent that never started and could not be cleaned
/// up. No record of the subagent is left to list it by. With `head`, `branch` was
/// made for it at that commit, and goes with it.
pub(crate) fn note_left_child(
    data_dir: &Path,
    repo: &Path,
    path: &Path,
    branch: &str,
    head: Option<&str>,
    owner: &str,
) {
    let made = head.is_some();
    match new_pending_record(data_dir, repo, path, branch, made, head, owner) {
        Ok(mut record) => {
            record.data.child = true;
            record.save_left();
        }
        Err(error) => {
            tracing::warn!(%error, path = %path.display(), "could not note a worktree that was left");
        }
    }
}

/// The worktrees whose cleanup left them where they are and that no thread or
/// subagent has, for Settings to list with a way to remove them. The start that
/// finds nothing in them any more finishes the cleanup itself ([`sweep_pending`]).
/// Blocking.
pub(crate) fn left_behind(data_dir: &Path) -> Vec<super::store::StoredWorktree> {
    let mut left = Vec::new();
    for entry in std::fs::read_dir(pending_dir(data_dir))
        .into_iter()
        .flatten()
        .flatten()
    {
        let file = entry.path();
        if file.extension().is_none_or(|extension| extension != "json") {
            continue;
        }
        let Some(record) = std::fs::read(&file)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<PendingRecord>(&bytes).ok())
            .filter(|record| record.left)
        else {
            continue;
        };
        let since = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .map_or_else(|_| chrono::Utc::now(), chrono::DateTime::from);
        let repo = git::repo_of(&record.repo).unwrap_or(record.repo);
        left.push(super::store::StoredWorktree {
            path: git::norm_listed(&record.path)
                .to_string_lossy()
                .into_owned(),
            repo: repo.to_string_lossy().into_owned(),
            branch: Some(record.branch),
            origin: if record.child {
                rein_protocol::WorktreeOrigin::Subagent
            } else {
                rein_protocol::WorktreeOrigin::Thread
            },
            first_seen: since,
            last_seen: since,
            accesses: Vec::new(),
        });
    }
    left
}

/// Writes one recovery record atomically: a synced temporary file in the same
/// folder is renamed over the record, then the folder itself is synced.
///
/// A kill at any point leaves either the previous complete record or the new
/// one, never a half-written JSON file the sweep has to guess about.
fn write_pending_record(path: &Path, record: &PendingRecord) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(record).map_err(std::io::Error::other)?;
    let dir = path
        .parent()
        .ok_or_else(|| std::io::Error::other(format!("{} has no parent folder", path.display())))?;
    std::fs::create_dir_all(dir)?;
    let temp = dir.join(format!(".{}.tmp", uuid::Uuid::now_v7().simple()));
    let mut file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temp)?;
    let result = (|| {
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, path)?;
        // Syncing the folder makes the rename itself durable; not every
        // platform can open a folder, and there the rename is still atomic.
        if let Ok(dir) = std::fs::File::open(dir) {
            let _ = dir.sync_all();
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

/// Finishes the rollback of creates that never reached a thread, at startup.
///
/// A create that fails after its checkout exists rolls back immediately; a
/// shutdown during that rollback would otherwise leave an rein-owned
/// registration nothing uses. The records are written before a create returns,
/// so whatever is left here belongs to an attempt no thread adopted. A record
/// that names a checkout a thread now uses is dropped without touching it. The
/// rollback itself refuses whatever is not this attempt's own, and whatever holds
/// a file it did not write, one that git ignores included.
///
/// Returns the checkout paths that are gone afterwards. Best effort: every
/// failure is logged, and a record that cannot be handled now is retried at the
/// next startup.
pub fn sweep_pending(data_dir: &Path, in_use: &[String]) -> Vec<PathBuf> {
    let dir = pending_dir(data_dir);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let checked = std::cell::OnceCell::<Vec<PathBuf>>::new();
    let mut swept = Vec::new();
    for entry in entries.flatten() {
        let record_file = entry.path();
        if record_file.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Ok(bytes) = std::fs::read(&record_file) else {
            continue;
        };
        let Ok(record) = serde_json::from_slice::<PendingRecord>(&bytes) else {
            tracing::warn!(
                path = %record_file.display(),
                "skipping a create recovery record that could not be read"
            );
            continue;
        };
        let in_use = checked.get_or_init(|| {
            in_use
                .iter()
                .map(|path| git::norm(Path::new(path)))
                .collect()
        });
        let path = git::norm(&record.path);
        let used = || {
            in_use
                .iter()
                .any(|used| path == *used || used.starts_with(&path))
        };
        if record.child {
            // A follow-up took it, or a person opened a thread in it.
            if used() {
                let _ = std::fs::remove_file(&record_file);
                continue;
            }
            let gone = crate::subagents::worktree::remove(
                data_dir,
                &record.repo,
                &record.path,
                &record.branch,
                false,
                &|| ownership::in_use(&record.path),
            );
            if matches!(gone, Ok(()) | Err(Refusal::NotTheirs(_))) {
                let _ = std::fs::remove_file(&record_file);
            }
            if gone.is_ok() {
                if record.created_branch {
                    let head = record.head.as_deref();
                    delete_created_branch(&record.repo, &record.path, &record.branch, head);
                }
                swept.push(record.path);
            }
            continue;
        }
        // A thread may have been created just before the crash; it owns the
        // checkout now, so the record is finished, not swept.
        if used() {
            let _ = std::fs::remove_file(&record_file);
            continue;
        }
        let created = CreatedWorktree {
            path: record.path.clone(),
            repo: record.repo.clone(),
            branch: record.branch.clone(),
            created_branch: record.created_branch,
            registration: record
                .admin
                .clone()
                .or_else(|| worktree_gitdir(&record.path)),
            owner: Some(record.owner.clone()),
            head: record.head.clone(),
            record: Some(PendingRecordFile {
                path: record_file.clone(),
                data: record.clone(),
            }),
            keeps_ignored: true,
            pending: None,
            written: None,
            foreign: git::is_held(&record.path),
        };
        if created.rollback_with(false).did_work {
            swept.push(record.path);
        }
    }
    swept
}

/// Whether `repo` still has a registration whose checkout is `path`.
///
/// A snapshot git could not answer proves nothing, so it reads as registered:
/// the caller then leaves the checkout alone.
fn registered(repo: &Path, path: &Path) -> bool {
    let path = super::git::norm(path);
    super::git::registrations(repo)
        .map(|snapshot| {
            snapshot
                .iter()
                .any(|registration| registration.path == path)
        })
        .unwrap_or(true)
}

/// Whether `refs/heads/<branch>` exists in `repo`.
pub(crate) fn branch_exists(repo: &Path, branch: &str) -> bool {
    let reference = format!("refs/heads/{branch}");
    super::git::run_with_timeout(
        repo,
        ["rev-parse", "--verify", reference.as_str()],
        step_limit(),
    )
    .is_ok()
}

/// Whether `git worktree add -b` failed because the branch is there already, so
/// that it is not one this add made.
pub(crate) fn branch_was_there(error: &str) -> bool {
    // Older versions begin the sentence with it.
    error.to_ascii_lowercase().contains("a branch named ")
}

/// Deletes a branch this call created after a failed add or a rollback, while it
/// is still at `head`, the commit it was made at.
///
/// Runs while the destination's claim is held. [`super::delete_branch_at`] keeps
/// one that anything uses by now. Returns `true` when the branch step is finished:
/// either the branch is gone, or it is no longer the ref this create made.
pub(crate) fn delete_created_branch(
    repo: &Path,
    dest: &Path,
    branch: &str,
    head: Option<&str>,
) -> bool {
    #[cfg(test)]
    test_hooks::before_branch_delete(dest);
    if registered(repo, dest) {
        return false;
    }
    let Some(head) = head else {
        return true;
    };
    match super::delete_branch_at(repo, branch, head) {
        Ok(()) => true,
        Err(why) => {
            tracing::info!(%branch, "left a branch that was made for a worktree: {why}");
            false
        }
    }
}

/// Creates thread worktrees with this machine's saved settings.
#[derive(Clone)]
pub struct WorktreeCreator {
    data_dir: PathBuf,
    settings: Arc<WorktreeSettingsStore>,
    pending: Arc<PendingWorktrees>,
    /// The folders being checked out again (ADR-264).
    restoring: Arc<restore::Folders>,
    /// The folders whose held back setup a person asked for and that is not
    /// done yet ([`setup::AskedSetup`]).
    asked: Arc<std::sync::Mutex<std::collections::BTreeSet<PathBuf>>>,
    /// Per-project base branch and submodules (ADR-147).
    project_config: Option<Arc<crate::project_config::ProjectConfigStore>>,
}

impl WorktreeCreator {
    /// A creator rooted at the daemon's data directory.
    pub fn new(data_dir: PathBuf, settings: Arc<WorktreeSettingsStore>) -> Self {
        Self {
            data_dir,
            settings,
            pending: Arc::default(),
            restoring: Arc::default(),
            asked: Arc::default(),
            project_config: None,
        }
    }

    /// Asks the model for a branch name before a person's start makes its
    /// checkouts, when their settings hold naming rules (ADR-280). Never
    /// fails: without an answer the name comes from the prompt.
    pub(crate) async fn suggest_name(
        &self,
        service: &dyn crate::text_generation::TextGeneration,
        request: &WorktreeRequest,
        prompt: &str,
        harness: rein_protocol::HarnessKind,
    ) -> Option<String> {
        branch_naming::suggest(&self.settings.get(), service, request, prompt, harness).await
    }

    /// Resolves each project's base branch and submodules from `store`.
    #[must_use]
    pub fn with_project_config(
        mut self,
        store: Arc<crate::project_config::ProjectConfigStore>,
    ) -> Self {
        self.project_config = Some(store);
        self
    }

    /// Creates the requested worktree from the project's `HEAD`, off the
    /// async runtime.
    pub async fn create_for_thread(
        &self,
        workspace: &str,
        request: &WorktreeRequest,
        prompt: &str,
    ) -> Result<CreatedWorktree, String> {
        self.create_for_thread_from(workspace, request, prompt, WorktreeBase::Head, false)
            .await
            .map_err(String::from)
    }

    /// Creates the requested worktree with its branch starting at `base`, off
    /// the async runtime. See [`ProjectWorktreeOptions::foreign`].
    pub async fn create_for_thread_from(
        &self,
        workspace: &str,
        request: &WorktreeRequest,
        prompt: &str,
        base: WorktreeBase,
        foreign: bool,
    ) -> Result<CreatedWorktree, CreateError> {
        self.create_with_name(
            workspace,
            request,
            prompt,
            base,
            foreign,
            std::future::ready(None),
        )
        .await
    }

    /// Resolve the base while the optional branch naming model runs. A failed
    /// fetch returns immediately, dropping the suggestion future with it.
    pub(crate) async fn create_with_name(
        &self,
        workspace: &str,
        request: &WorktreeRequest,
        prompt: &str,
        base: WorktreeBase,
        foreign: bool,
        suggestion: impl Future<Output = Option<String>>,
    ) -> Result<CreatedWorktree, CreateError> {
        if lock(&self.pending.admission).closed {
            return Err(CreateError::Failed(
                "the daemon is shutting down; no worktree was created".to_owned(),
            ));
        }
        let workspace = PathBuf::from(workspace);
        let settings = self.settings.get();
        let data_dir = self.data_dir.clone();
        let prompt = prompt.to_owned();
        let request = request.clone();
        // A computer move checks out a snapshot and runs none of the
        // project's code, its create command included.
        let project_config = self.project_config.clone();
        let moving = matches!(base, WorktreeBase::Moved(_));
        // Nor is a fork's code run on checkout, by a command or a hook.
        let strangers = foreign || matches!(&base, WorktreeBase::PullRequest(pull) if pull.fork);
        let (send_name, receive_name) = tokio::sync::oneshot::channel();
        // Set by a shutdown, or by dropping this future: the checkout and
        // submodule steps then end at once and the create rolls back.
        let running = self.pending.running();
        let cancel = running.cancel.clone();
        // Every probe and `git worktree add` shells out and blocks.
        let mut create = tokio::task::spawn_blocking(crate::server::checked_worker(move || {
            let mut options = match project_config {
                // A move and a stranger's checkout never run the command, so
                // an unapproved one does not stop them.
                Some(store) if moving || strangers => {
                    let resolved = store.resolve(&crate::project_config::read_folder(&workspace));
                    ProjectWorktreeOptions {
                        base_branch: resolved.base_branch,
                        submodules: resolved.submodules,
                        ..ProjectWorktreeOptions::default()
                    }
                }
                Some(store) => ProjectWorktreeOptions::resolve(&store, &workspace)?,
                None => ProjectWorktreeOptions::default(),
            };
            options.foreign = foreign;
            let created = create_blocking_cancellable(
                &workspace,
                &request,
                &prompt,
                &settings,
                &data_dir,
                dirs::home_dir().as_deref(),
                base,
                options,
                Some(receive_name),
                &cancel,
            )?;
            // Cancelled after the last long step: nobody will adopt this
            // checkout, so it is rolled back now rather than at the next start.
            if cancel.is_cancelled() {
                let left = created.rollback_and_say();
                return Err(CreateError::Failed(format!(
                    "the worktree setup was cancelled{left}"
                )));
            }
            Ok(created)
        }));
        let mut created = tokio::select! {
            result = &mut create => result,
            name = suggestion => {
                let _ = send_name.send(name);
                create.await
            }
        }
        .map_err(|error| {
            CreateError::Failed(format!("the worktree setup task failed: {error}"))
        })??;
        // Finished: leaving the set must not cancel anything that matters
        // (the blocking steps are done).
        drop(running);
        created.pending = Some(Arc::clone(&self.pending));
        self.pending.add(created.clone());
        Ok(created)
    }

    /// Stops new thread creates from making a checkout.
    ///
    /// Called as soon as the listener stops accepting work. A create that
    /// already passed this gate finishes through adoption or rollback before
    /// [`Self::drain_admissions`] returns; one still in its checkout or
    /// submodule update is cancelled, so it rolls back promptly instead of
    /// holding the shutdown for as long as the project's hook runs (ADR-208).
    pub fn close_admission(&self) {
        self.pending.close_admission();
    }

    /// One in-flight thread-creation admission, held until the thread has
    /// adopted its checkout or its rollback was started.
    pub fn admit(&self) -> Result<CreateAdmission, String> {
        self.pending.admit()
    }

    /// Waits for every admitted thread create to finish adopting or rolling
    /// back its checkout.
    pub async fn drain_admissions(&self) {
        self.pending.wait_for_admissions().await;
    }

    /// Waits for every rollback a shutdown could otherwise lose, then rolls
    /// back each create no thread adopted and waits for that too.
    ///
    /// A checkout in `in_use` is retired without touching it: a thread that
    /// committed while shutdown was draining owns it. The admission drain has
    /// already run, so no new thread can appear here.
    pub async fn shutdown(&self, in_use: &[String]) {
        self.shutdown_guarded(Some(in_use)).await;
    }

    pub(crate) async fn shutdown_guarded(&self, in_use: Option<&[String]>) {
        for handle in self.pending.take_rollbacks() {
            let _ = handle.await;
        }
        // With uncertain ownership leave the pending records for the next startup.
        let Some(in_use) = in_use else {
            return;
        };
        let created = self.pending.take_created();
        if created.is_empty() {
            return;
        }
        let in_use: Vec<PathBuf> = in_use
            .iter()
            .map(|path| git::norm(Path::new(path)))
            .collect();
        let _ = tokio::task::spawn_blocking(move || {
            for created in created {
                let path = git::norm(&created.path);
                if in_use
                    .iter()
                    .any(|used| path == *used || used.starts_with(&path))
                {
                    created.keep();
                    continue;
                }
                created.rollback();
            }
        })
        .await;
    }
}

/// [`WorktreeCreator::create_for_thread`] as a blocking call.
///
/// `home` expands a `~` location; tests pass their own so no real home folder
/// is touched.
pub fn create_blocking(
    workspace: &Path,
    request: &WorktreeRequest,
    prompt: &str,
    settings: &rein_protocol::WorktreeSettings,
    data_dir: &Path,
    home: Option<&Path>,
) -> Result<CreatedWorktree, String> {
    create_blocking_from(
        workspace,
        request,
        prompt,
        settings,
        data_dir,
        home,
        WorktreeBase::Head,
    )
    .map_err(String::from)
}

/// [`WorktreeCreator::create_for_thread_from`] as a blocking call.
///
/// With [`WorktreeBase::Origin`] and a branch rein makes, the remote is
/// fetched before anything is claimed, so a remote that cannot be reached
/// leaves nothing behind and is reported as
/// [`CreateError::OriginUnavailable`]. The new branch starts at the fetched
/// commit itself, not the remote-tracking ref, so it does not track the
/// remote's default branch: a later push goes to the thread's own branch.
pub fn create_blocking_from(
    workspace: &Path,
    request: &WorktreeRequest,
    prompt: &str,
    settings: &rein_protocol::WorktreeSettings,
    data_dir: &Path,
    home: Option<&Path>,
    base: WorktreeBase,
) -> Result<CreatedWorktree, CreateError> {
    create_blocking_with(
        workspace,
        request,
        prompt,
        settings,
        data_dir,
        home,
        base,
        &ProjectWorktreeOptions::default(),
    )
}

/// [`create_blocking_from`] with a project's base branch and submodule
/// choice (ADR-147).
///
/// A base branch moves where a branch rein makes starts: from origin, that
/// branch is fetched instead of the remote's default; otherwise it is the
/// local branch of that name, which must exist. An existing branch is still
/// attached with its own history.
#[allow(clippy::too_many_arguments)]
pub fn create_blocking_with(
    workspace: &Path,
    request: &WorktreeRequest,
    prompt: &str,
    settings: &rein_protocol::WorktreeSettings,
    data_dir: &Path,
    home: Option<&Path>,
    base: WorktreeBase,
    options: &ProjectWorktreeOptions,
) -> Result<CreatedWorktree, CreateError> {
    create_blocking_cancellable(
        workspace,
        request,
        prompt,
        settings,
        data_dir,
        home,
        base,
        options.clone(),
        None,
        &crate::process_tree::Cancel::new(),
    )
}

/// [`create_blocking_with`] whose checkout and submodule update end as soon
/// as `cancel` is set, rolling the create back (ADR-208).
#[allow(clippy::too_many_arguments)]
pub(crate) fn create_blocking_cancellable(
    workspace: &Path,
    request: &WorktreeRequest,
    prompt: &str,
    settings: &rein_protocol::WorktreeSettings,
    data_dir: &Path,
    home: Option<&Path>,
    base: WorktreeBase,
    mut options: ProjectWorktreeOptions,
    pending_name: Option<tokio::sync::oneshot::Receiver<Option<String>>>,
    cancel: &crate::process_tree::Cancel,
) -> Result<CreatedWorktree, CreateError> {
    let base_branch = options.base_branch.as_deref();
    let moving = matches!(base, WorktreeBase::Moved(_));
    let foreign = options.foreign || matches!(&base, WorktreeBase::PullRequest(pull) if pull.fork);
    let mut fetched = None;
    let origin = match base {
        // Not a repository: reported by the create below, as for `Origin`.
        WorktreeBase::PullRequest(pull) if workspace.is_dir() && git::is_git_repo(workspace) => {
            match git::toplevel(workspace) {
                Some(repo) => {
                    let (origin, kept) = fetch_pull_request(&repo, &pull)?;
                    fetched = Some((repo, kept));
                    Some(origin)
                }
                None => None,
            }
        }
        WorktreeBase::PullRequest(_) => None,
        WorktreeBase::Moved(commit) => {
            if !matches!(commit.len(), 40 | 64) || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(CreateError::Failed("invalid move commit".into()));
            }
            Some(OriginBase {
                remote: String::new(),
                branch: String::new(),
                commit,
            })
        }
        WorktreeBase::Head => match base_branch {
            Some(branch) if workspace.is_dir() && git::is_git_repo(workspace) => {
                match git::toplevel(workspace) {
                    Some(repo) if makes_branch(&repo, request) => {
                        Some(local_base(&repo, branch).map_err(CreateError::Failed)?)
                    }
                    _ => None,
                }
            }
            _ => None,
        },
        // Anything that is not a repository is reported by the create below,
        // with the same message a local start gives.
        WorktreeBase::Origin if workspace.is_dir() && git::is_git_repo(workspace) => {
            match git::toplevel(workspace) {
                Some(repo) => {
                    let named = request
                        .branch()
                        .map(str::trim)
                        .filter(|named| !named.is_empty());
                    // An existing branch is attached with its own history and
                    // an invalid name is refused below; neither needs a fetch.
                    let fetch = match named {
                        Some(named) => is_valid_branch_name(named) && !branch_exists(&repo, named),
                        None => true,
                    };
                    if fetch {
                        Some(
                            resolve_origin_base_on(&repo, base_branch)
                                .map_err(CreateError::OriginUnavailable)?,
                        )
                    } else {
                        None
                    }
                }
                None => None,
            }
        }
        WorktreeBase::Origin => None,
    };
    // Only claiming the branch needs its name. The fetch above can proceed
    // without it. A dropped start must still release any private PR ref.
    if let Some(name) = pending_name {
        match name.blocking_recv() {
            Ok(suggestion) => options.suggested_name = suggestion,
            Err(_) => cancel.cancel(),
        }
    }
    let created = if cancel.is_cancelled() {
        Err(CreateError::Failed(
            "the worktree setup was cancelled".into(),
        ))
    } else {
        create_at(
            workspace,
            request,
            prompt,
            settings,
            data_dir,
            home,
            origin.as_ref(),
            &options,
            moving,
            foreign,
            cancel,
        )
        .map_err(CreateError::Failed)
    };
    // The new branch keeps the commit now, or nothing needs it.
    if let Some((repo, kept)) = fetched {
        drop_ref(&repo, &kept);
    }
    created
}

/// Whether this request makes a new branch (none named, or a valid name
/// that does not exist yet), so a base branch applies.
fn makes_branch(repo: &Path, request: &WorktreeRequest) -> bool {
    match request
        .branch()
        .map(str::trim)
        .filter(|named| !named.is_empty())
    {
        Some(named) => is_valid_branch_name(named) && !branch_exists(repo, named),
        None => true,
    }
}

/// The local `branch` as a start point, for a project base branch without
/// starting from origin.
fn local_base(repo: &Path, branch: &str) -> Result<OriginBase, String> {
    let commit = git::run_with_timeout(
        repo,
        [
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}^{{commit}}"),
        ],
        step_limit(),
    )
    .map_err(|_| {
        format!(
            "the project's base branch `{branch}` does not exist in this repository; create it, or turn on From origin"
        )
    })?;
    Ok(OriginBase {
        remote: String::new(),
        branch: branch.to_owned(),
        commit,
    })
}

/// The create itself. `origin` is the fetched commit a new branch starts
/// from; `None` starts it from the main checkout's `HEAD`.
#[allow(clippy::too_many_arguments)]
fn create_at(
    workspace: &Path,
    request: &WorktreeRequest,
    prompt: &str,
    settings: &rein_protocol::WorktreeSettings,
    data_dir: &Path,
    home: Option<&Path>,
    origin: Option<&OriginBase>,
    options: &ProjectWorktreeOptions,
    moving: bool,
    foreign: bool,
    cancel: &crate::process_tree::Cancel,
) -> Result<CreatedWorktree, String> {
    let submodules = if foreign {
        rein_protocol::WorktreeSubmodules::None
    } else {
        options.submodules
    };
    let create_command = options
        .create_command
        .as_ref()
        .filter(|_| !moving && !foreign);
    if !workspace.is_dir() {
        return Err(format!(
            "the workspace {} does not exist on this host",
            workspace.display()
        ));
    }
    // Distinguish "git is missing" from "this is not a repository": both
    // probes fail, but only one is something the person can fix by installing
    // git.
    if let Err(error) = git::run_with_timeout(workspace, ["--version"], step_limit())
        && error.contains("could not run git")
    {
        return Err("git is not installed or could not be run on this host".to_owned());
    }
    if !git::is_git_repo(workspace) {
        return Err(format!("{} is not a git repository", workspace.display()));
    }
    let repo = git::toplevel(workspace)
        .ok_or_else(|| format!("{} is not a git repository", workspace.display()))?;

    let branches = git::run_with_timeout(
        &repo,
        ["for-each-ref", "--format=%(refname)", "refs/heads"],
        step_limit(),
    )
    .map_err(|error| format!("could not list the repository's branches: {error}"))?;
    // Full ref names are requested and the prefix stripped here: git shortens
    // a name that a tag shares (`release` becomes `heads/release`), which would
    // make the branch look free.
    let branches: std::collections::HashSet<&str> = branches
        .lines()
        .filter_map(|line| line.strip_prefix("refs/heads/"))
        .collect();
    let worktrees = git::list_worktrees(&repo)
        .map_err(|error| format!("could not read the repository's worktrees: {error}"))?;

    let location = match settings.location.as_deref() {
        Some(location) => {
            validate_location(location)?;
            expand_location(location, home)?
        }
        None => data_dir.join("worktrees"),
    };
    // A checkout inside the main checkout would make the main worktree dirty,
    // and `git worktree add` may refuse it outright; refuse before claiming.
    //
    // `repo` is the workspace's own checkout, which for a linked worktree (or
    // a bare repository's worktree) is not the main one, while the project is
    // named after the main checkout. The destination must be outside both, or
    // a location that holds the main checkout leaks new checkouts into it. The
    // same check also refuses a location inside a sibling linked worktree.
    // The layout is resolved once, here, so the folder that was checked is the
    // folder every branch below is created in.
    let destination = project_destination(&repo, &location)?;

    // The folder is claimed atomically before any git call (see [`claim_dir`]),
    // so two creates for one folder can never both own it and then remove each
    // other's checkout after the loser's `git worktree add` fails. The claim is
    // held until this call's cleanup finishes, so a failed add that removes the
    // folder cannot let a second create register a checkout before the first
    // has finished deleting it.
    let (branch, mut created_branch, dest, claim) = match request.branch().map(str::trim) {
        Some(named) if !named.is_empty() => {
            if !valid_branch(&repo, named)? {
                return Err(format!("`{named}` is not a valid branch name"));
            }
            // `list_worktrees` names linked checkouts only, so the main
            // checkout's own branch is asked for separately.
            let main_branch = git::current_branch(&repo, step_limit()).ok().flatten();
            if main_branch.as_deref() == Some(named) {
                return Err(format!(
                    "the branch `{named}` is already checked out at {}",
                    repo.display()
                ));
            }
            if let Some(existing) = worktrees
                .iter()
                .find(|worktree| worktree.branch.as_deref() == Some(named))
            {
                return Err(format!(
                    "the branch `{named}` is already checked out at {}",
                    existing.path.display()
                ));
            }
            let dest = destination.checkout(named);
            let Some(claim) = destination.claim(&dest)? else {
                return Err(format!("a folder already exists at {}", dest.display()));
            };
            // An existing branch is attached, not recreated, so its history
            // is the one the person asked for.
            (named.to_owned(), !branches.contains(named), dest, claim)
        }
        _ => claim_generated_branch(
            settings,
            prompt,
            options.suggested_name.as_deref(),
            &branches,
            &worktrees,
            &destination,
        )?,
    };

    // The branch was read before the folder was claimed. A rollback of the same
    // named branch can delete it while this call waits for the claim, and a
    // retry can check the branch out. Re-read it under the claim so the add
    // attaches only a branch that is really there and really free.
    if let Some(named) = request
        .branch()
        .map(str::trim)
        .filter(|named| !named.is_empty())
        && let Ok(snapshot) = git::registrations(&repo)
    {
        if let Some(holder) = snapshot
            .iter()
            .find(|registration| registration.branch() == Some(named))
        {
            claim.remove_folder();
            return Err(format!(
                "the branch `{named}` is already checked out at {}",
                holder.path.display()
            ));
        }
        // One that is there is never taken for one this makes, and then deleted.
        created_branch = match super::branch_tip(&repo, named) {
            Ok(tip) => tip.is_none(),
            Err(error) => {
                claim.remove_folder();
                return Err(format!("could not read the branch `{named}`: {error}"));
            }
        };
    }

    if moving && !created_branch {
        claim.remove_folder();
        return Err("the destination branch is taken".into());
    }
    add_claimed(
        Adding {
            data_dir,
            repo,
            dest,
            branch,
            created_branch,
            claim,
            origin,
            submodules,
            create_command,
            owner: restore::new_token(),
            moving,
            foreign,
            restoring: false,
        },
        cancel,
    )
}

/// A folder this call claimed, and the branch to check out in it.
struct Adding<'a> {
    data_dir: &'a Path,
    repo: PathBuf,
    dest: PathBuf,
    branch: String,
    /// Whether the add makes the branch, so a rollback deletes it.
    created_branch: bool,
    claim: Claim,
    /// Where a branch this makes starts, unless at the main checkout's `HEAD`.
    origin: Option<&'a OriginBase>,
    submodules: rein_protocol::WorktreeSubmodules,
    /// The project's own approved create command, instead of git's add and
    /// checkout (ADR-280). Never for a move or a stranger's code.
    create_command: Option<&'a WorktreeCommand>,
    /// The token to mark the registration with.
    owner: String,
    moving: bool,
    /// The commit is a fork's: the checkout is held ([`git::hold`]).
    foreign: bool,
    /// Whether this checks a thread's removed worktree out again (ADR-264).
    restoring: bool,
}

/// Registers and checks out the worktree in a claimed folder, or leaves
/// nothing of it behind.
fn add_claimed(
    adding: Adding<'_>,
    cancel: &crate::process_tree::Cancel,
) -> Result<CreatedWorktree, String> {
    let Adding {
        data_dir,
        repo,
        dest,
        branch,
        created_branch,
        claim,
        origin,
        submodules,
        create_command,
        owner,
        moving,
        foreign,
        restoring,
    } = adding;
    // A new branch starts at the fetched remote commit when the thread starts
    // from origin; an existing branch is attached as it is.
    let start = origin.filter(|_| created_branch);
    let head = match start {
        Some(origin) => Some(origin.commit.clone()),
        None => git::run_with_timeout(&repo, ["rev-parse", "HEAD"], step_limit()).ok(),
    };
    // The intent is durable before git changes anything. A kill during the
    // registration, the checkout hook or the submodule update therefore leaves
    // a record that names exactly the attempt and its owner token. A thread that
    // gets its checkout back has it in its own record.
    let record = if restoring {
        None
    } else {
        match new_pending_record(
            data_dir,
            &repo,
            &dest,
            &branch,
            created_branch,
            head.as_deref(),
            &owner,
        ) {
            Ok(record) => Some(record),
            Err(error) => {
                claim.remove_folder();
                drop(claim);
                return Err(error);
            }
        }
    };
    let by_command = create_command.is_some();
    // What a failed registration leaves: only what this call made goes, a
    // registration, the folder it claimed, and a branch it created at the commit
    // it started from. The claim is held throughout, so no other create can claim
    // the folder until this cleanup is done.
    let give_up = |claim: Claim, made_branch: bool| {
        let mut record = record.clone();
        if let Some(record) = record.as_mut().filter(|_| !made_branch) {
            // Before anything else: a later start must not take the branch that
            // somebody else made for this one's.
            record.data.created_branch = false;
            record.data.branch_removed = true;
            if let Err(error) = write_pending_record(&record.path, &record.data) {
                tracing::warn!(%error, path = %dest.display(), "could not note whose a branch is");
            }
        }
        let made = made_branch.then_some(branch.as_str());
        let (removed, branch_gone) = clean_failed_add(
            &repo,
            &dest,
            &claim,
            made,
            head.as_deref(),
            &owner,
            by_command,
        );
        if let Some(record) = &mut record {
            if removed && branch_gone {
                let _ = std::fs::remove_file(&record.path);
            } else {
                record.data.branch_removed |= branch_gone;
                record.save_left();
            }
        }
    };
    #[cfg(test)]
    test_hooks::killed(&dest, "intent recorded")?;
    let dest_text = dest.to_string_lossy().into_owned();
    // The owner token goes into the claim, which exists before the add: it says
    // which create the folder was last made by. It lets nobody delete anything
    // but that folder while it is empty.
    claim.record_owner(&owner);
    // `--no-checkout` splits registration from checkout: the owner marker is
    // written while the registration exists, and only then does the checkout
    // (and its post-checkout hook) run. A kill in that hook leaves both the
    // marker and the record.
    if let Err(error) = crate::server::check_effect() {
        give_up(claim, false);
        return Err(error.message);
    }
    if let Some(command) = create_command {
        // The project's own way of making a worktree (ADR-280). It gets the
        // empty folder claimed above and must leave this repository's
        // worktree there, on this branch; it does its own checkout. From a
        // restore the repository is its common dir, and the command runs in
        // the main checkout.
        let folder = if restoring {
            restore::project_folder(&repo)
        } else {
            repo.clone()
        };
        let made = command
            .run(
                &WorktreeTarget {
                    repo: &folder,
                    path: &dest,
                    branch: Some(&branch),
                    base: head.as_deref().filter(|_| created_branch),
                    new_branch: created_branch,
                    force: false,
                },
                cancel,
                LONG_WRITE,
            )
            .and_then(|()| verify_command_made(&repo, &dest, &branch));
        if let Err(error) = made {
            claim_command_leftovers(&repo, &dest, &claim, &owner);
            give_up(claim, created_branch && !branch_was_there(&error));
            return Err(format!(
                "could not create the worktree at {}: the project's worktree create command: {error}{}",
                dest.display(),
                still_listed(&dest)
            ));
        }
    } else {
        let mut args = vec!["--no-checkout"];
        if let Some(origin) = start {
            // `--no-track`: the branch is the thread's own, so it must not
            // inherit the remote default branch as its upstream.
            args.extend(["--no-track", "-b", &branch, &dest_text, &origin.commit]);
        } else if created_branch {
            args.extend(["-b", &branch, &dest_text]);
        } else {
            args.extend([dest_text.as_str(), &branch]);
        }
        if let Err(error) = git::add_worktree(&repo, &dest, args, step_limit()) {
            give_up(claim, created_branch && !branch_was_there(&error));
            return Err(format!(
                "could not create the worktree at {}: {error}{}",
                dest.display(),
                still_listed(&dest)
            ));
        }
    }

    #[cfg(test)]
    test_hooks::killed(&dest, "registered")?;
    let registration = worktree_gitdir(&dest);
    // Git wrote no index yet, so one that has it is somebody's, unless the
    // project's command did its checkout already.
    let marked = registration.as_deref().is_some_and(|admin| {
        (by_command || !ownership::has_index(admin)) && ownership::mark(admin, &owner)
    });
    if !marked {
        give_up(claim, created_branch);
        return Err(format!(
            "could not prove ownership of the worktree at {}{}",
            dest.display(),
            still_listed(&dest)
        ));
    }
    let mut record = record;
    if let Some(record) = &mut record {
        record.data.admin = registration.clone();
        if let Err(error) = write_pending_record(&record.path, &record.data) {
            tracing::warn!(
                %error,
                path = %record.path.display(),
                "could not update the worktree recovery record with its registration"
            );
        }
    }
    #[cfg(test)]
    test_hooks::killed(&dest, "marked")?;
    let created = CreatedWorktree {
        registration,
        owner: Some(owner.clone()),
        head,
        record,
        keeps_ignored: restoring,
        pending: None,
        written: None,
        path: dest.clone(),
        repo,
        branch,
        created_branch,
        foreign,
    };
    // Each step below runs the project's code or a clone, for as long as that
    // takes. What is at the path afterwards may be somebody's: no further step is
    // done in that, and it is left as it is.
    let still_there = || ownership::made_at(&dest, &owner, foreign).map(drop);
    // Populate the working tree now that ownership is durable. A failing
    // checkout is rolled back through the same verified registration.
    // A move populates this private checkout from the working snapshot
    // directly, with hooks off. Do not run a checkout hook or project setup.
    //
    // The checkout runs the project's post-checkout hook and LFS smudge, which
    // can legitimately take many minutes on a big repository: it has no
    // deadline but the leak guard, and a cancel ends it (ADR-208). Submodules
    // are checked out next, in the configured mode ([`init_submodules`]).
    //
    // A stranger's code is held from before its first file is there, so git
    // runs nothing of it then or later (ADR-266).
    let held = match &created.registration {
        Some(admin) if foreign => git::hold(admin),
        _ => Ok(()),
    };
    let populated = held.and_then(|()| {
        // The project's own command did its checkout itself.
        if moving || create_command.is_some() {
            return Ok(());
        }
        tracing::info!(
            path = %dest.display(),
            "checking out the new worktree (with the project's checkout hook)"
        );
        git::populate_worktree(&created.repo, &dest, &still_there, cancel, LONG_WRITE)
            .map_err(|error| long_step_error(CHECKOUT_STEP, error))
    });
    if let Err(error) = populated {
        // The claim cannot be held while `rollback` takes it again.
        drop(claim);
        let left = created.rollback_and_say();
        return Err(format!(
            "could not create the worktree at {}: its checkout failed: {error}{left}",
            dest.display()
        ));
    }

    #[cfg(test)]
    test_hooks::killed(&dest, "checked out")?;
    if let Err(error) = still_there() {
        drop(claim);
        created.rollback();
        return Err(error);
    }
    // New worktrees start without submodule contents. A repository that
    // declares them gets a full recursive checkout, so the agent does not run
    // against empty folders that look like real ones.
    if !moving
        && submodules != rein_protocol::WorktreeSubmodules::None
        && dest.join(".gitmodules").is_file()
        && let Err(error) = {
            tracing::info!(path = %dest.display(), "checking out the new worktree's submodules");
            init_submodules(&dest, submodules, None, cancel)
        }
    {
        // The claim cannot be held while `rollback` takes it again.
        drop(claim);
        let left = created.rollback_and_say();
        return Err(format!(
            "the worktree was created but its submodules could not be initialised: {error}{left}"
        ));
    }
    if let Err(error) = still_there() {
        drop(claim);
        created.rollback();
        return Err(error);
    }

    // The checkout wrote the index in the same second as most files, so git
    // would re-read every file on each status and diff until the index is
    // rewritten. Refresh it once, before the agent or a setup script can run
    // git there (ADR-207, t3code #21341).
    if !moving {
        git::refresh_new_checkout(&dest, CREATE_TIMEOUT);
    }

    #[cfg(test)]
    test_hooks::killed(&dest, "whole")?;
    drop(claim);
    Ok(created)
}

/// What to add to an error when the cleanup after it left the checkout at `dest`.
pub(crate) fn still_listed(dest: &Path) -> &'static str {
    if git::checkout_at(dest).is_some() {
        ". It was left there: remove it in Settings → Worktrees"
    } else {
        ""
    }
}

/// Checks that a project's create command made what it was asked for: a
/// worktree of `repo` registered at `dest`, on `branch`. Everything rein does
/// with the checkout later (status, turns, clearing) relies on it.
fn verify_command_made(repo: &Path, dest: &Path, branch: &str) -> Result<(), String> {
    let expected = git::norm(dest);
    let registrations = git::registrations(repo)
        .map_err(|error| format!("its result could not be checked: {error}"))?;
    let made = registrations
        .iter()
        .find(|registration| registration.path == expected);
    match made {
        Some(made) if made.branch() == Some(branch) => Ok(()),
        Some(_) => Err(format!(
            "it finished, but the worktree is not on the branch `{branch}` (REIN_WORKTREE_BRANCH)"
        )),
        None => Err(format!(
            "it finished, but left no git worktree of this repository at {} (REIN_WORKTREE_PATH)",
            dest.display()
        )),
    }
}

/// Prepares what a failed create command left in the folder claimed for it to
/// go with the rest of the attempt: its registration gets this create's token,
/// and files without one, which the command put into rein's empty folder, are
/// deleted.
fn claim_command_leftovers(repo: &Path, dest: &Path, claim: &Claim, owner: &str) {
    if !claim.still_ours() {
        return;
    }
    if let Some(found) = git::checkout_at(dest) {
        let common = git::common_dir(repo, step_limit());
        if common.is_ok_and(|common| found.common == git::norm(&common)) {
            ownership::mark(&found.admin, owner);
        }
        return;
    }
    if registered(repo, dest) || ownership::in_use(dest) {
        return;
    }
    if let Err(error) = super::trash::remove_tree(dest) {
        tracing::warn!(%error, path = %dest.display(), "could not delete what a worktree create command left");
    }
}

/// Whether rein made the registration `admin` of the checkout at `path` for a
/// thread: only then does a project's remove command apply to it (ADR-280). A
/// subagent's has its id for a token, which its folder is named after.
pub(super) fn made_by_rein(admin: &Path, path: &Path) -> bool {
    ownership::token_of(admin).is_some_and(|token| {
        path.parent()
            .and_then(Path::file_name)
            .is_none_or(|folder| folder != token.as_str())
    })
}

/// Best-effort cleanup after `git worktree add` failed.
///
/// A failed add can leave a registration, a branch (`-b` ran before the
/// checkout failed), or neither. The claim held here names this attempt, and
/// [`ownership::remove`] takes only what has its token; the folder goes while it
/// is empty. There is deliberately no repository-wide prune: an unrelated user
/// worktree that is temporarily moved must keep its registration.
///
/// Returns whether the checkout is gone, and whether the branch is, or was never
/// this call's; a failure leaves the recovery record for the next startup.
/// `by_command` says that the project's create command ran instead of git's add.
fn clean_failed_add(
    repo: &Path,
    dest: &Path,
    claim: &Claim,
    created_branch: Option<&str>,
    head: Option<&str>,
    owner: &str,
    by_command: bool,
) -> (bool, bool) {
    claim.remove_folder();
    let removed = ownership::remove(&Removal {
        path: dest,
        common_dir: repo,
        token: owner,
        // What a project's create command installed is no work of anybody's.
        content: Content::Unfinished {
            ignored: !by_command,
        },
        running: &|| ownership::in_use(dest),
        before: &|_| {
            #[cfg(test)]
            test_hooks::before_cleanup_removal(dest);
            Ok(())
        },
    });
    if let Err(refusal) = &removed {
        tracing::warn!(path = %dest.display(), "left what a failed worktree add made in place: {refusal}");
    }
    let branch_gone =
        created_branch.is_none_or(|branch| delete_created_branch(repo, dest, branch, head));
    (removed.is_ok(), branch_gone)
}

/// Checks out `dest`'s submodules as a network git ([`git::network_command`]).
///
/// Registering a submodule writes the repository's shared `.git/config`, and
/// git refuses rather than waits when another create holds `config.lock`
/// (t3code #25700). Retry only that registration failure. A failed checkout
/// can leave HEAD at the pinned commit with no files, so a second update
/// might skip checkout and mask the failure that should trigger rollback.
///
/// A long write (ADR-208): clones and checkouts of big submodules (LFS
/// included) take as long as they take. The network part is bounded by the
/// stall limit, the rest only by the leak guard and `cancel`. With `only`, just
/// those.
fn init_submodules<'a>(
    dest: &Path,
    mode: rein_protocol::WorktreeSubmodules,
    only: impl IntoIterator<Item = &'a Path>,
    cancel: &crate::process_tree::Cancel,
) -> Result<String, String> {
    let args = submodule_args(dest, mode).into_iter().map(Into::into);
    // By its name alone: in a pattern, `lib[1]` is `lib1` as well.
    let only = only.into_iter().map(|path| {
        let mut literal = std::ffi::OsString::from(":(literal)");
        literal.push(path);
        literal
    });
    let args: Vec<std::ffi::OsString> = args.chain(["--".into()]).chain(only).collect();
    let default_ssh = git::uses_default_ssh(dest);
    git::run_long_write_command(
        || {
            let mut command = git::network_command(dest, true, default_ssh);
            command.args(&args);
            command
        },
        git::submodule_registration_lock,
        cancel,
        LONG_WRITE,
    )
    .and_then(git::into_text)
    .map_err(|error| long_step_error("the submodule update", error))
}

/// `git submodule update` with the local-path permission a checkout of a
/// repository with local submodules needs.
///
/// Git refuses the `file` transport for submodules unless told otherwise
/// (CVE-2022-39253). A repository whose `.gitmodules` names a relative,
/// absolute or `file:` URL is a local checkout the person already has, so that
/// one command may use local paths; a repository with only network remotes is
/// left at git's stricter default.
fn submodule_args(dest: &Path, mode: rein_protocol::WorktreeSubmodules) -> Vec<&'static str> {
    let needs_file = std::fs::read_to_string(dest.join(".gitmodules"))
        .map(|text| {
            text.lines().any(|line| {
                let Some((key, value)) = line.split_once('=') else {
                    return false;
                };
                if key.trim() != "url" {
                    return false;
                }
                let url = value.trim();
                url.starts_with("file:")
                    || url.starts_with("./")
                    || url.starts_with("../")
                    || Path::new(url).is_absolute()
            })
        })
        .unwrap_or(false);
    let mut args = if needs_file {
        vec!["-c", "protocol.file.allow=always"]
    } else {
        Vec::new()
    };
    args.extend(["submodule", "update", "--init"]);
    // Top level only checks out the repository's own submodules, not theirs.
    if mode == rein_protocol::WorktreeSubmodules::Recursive {
        args.push("--recursive");
    }
    args
}

/// The daemon-generated branch for `prompt`, with a short suffix when the
/// obvious name is taken, and its checkout folder claimed for this call.
///
/// A name whose folder another create claimed first gets the next suffix. The
/// fallback never trusts the prefix: a prefix saved before prefix validation
/// existed can still start an invalid name, so a candidate git would refuse is
/// replaced by one that needs no prefix at all.
fn claim_generated_branch(
    settings: &rein_protocol::WorktreeSettings,
    prompt: &str,
    suggested: Option<&str>,
    branches: &std::collections::HashSet<&str>,
    worktrees: &[git::GitWorktree],
    destination: &ProjectDestination,
) -> Result<(String, bool, std::path::PathBuf, Claim), String> {
    let prefix = branch_naming::prefix(settings, prompt);
    let base = branch_naming::base_name(settings, prompt, suggested);
    for suffix in 1..=1000 {
        let candidate = if suffix == 1 {
            base.clone()
        } else {
            format!("{base}-{suffix}")
        };
        if !free_branch_name(&candidate, branches, worktrees) {
            continue;
        }
        let dest = destination.checkout(&candidate);
        // Another create may have taken this folder between the listing and
        // now; the atomic claim is what decides, not the earlier look.
        if let Some(claim) = destination.claim(&dest)? {
            return Ok((candidate, true, dest, claim));
        }
    }
    // Every readable name in the window is taken; name it by the folder the
    // person is likely to recognise instead of failing.
    for _ in 0..100 {
        let unique = format!("thread-{}", uuid::Uuid::now_v7().simple());
        let with_prefix = format!("{prefix}{unique}");
        let candidate = with_prefix
            .chars()
            .take(80)
            .collect::<String>()
            .trim_end_matches(['/', '.'])
            .to_owned();
        let candidate = if is_valid_branch_name(&candidate) {
            candidate
        } else {
            unique
        };
        let dest = destination.checkout(&candidate);
        if let Some(claim) = destination.claim(&dest)? {
            return Ok((candidate, true, dest, claim));
        }
    }
    Err("could not find a free name for the new worktree".to_owned())
}

/// Whether `candidate` is a name git accepts and no branch or checkout uses.
fn free_branch_name(
    candidate: &str,
    branches: &std::collections::HashSet<&str>,
    worktrees: &[git::GitWorktree],
) -> bool {
    is_valid_branch_name(candidate)
        && !branches.contains(candidate)
        && worktrees
            .iter()
            .all(|worktree| worktree.branch.as_deref() != Some(candidate))
}

/// A branch name for `title` that none of `branches` takes, for a branch made
/// in the checkout that is already there (the git button's **Create branch**):
/// the same prefix and slug a new worktree's branch gets.
pub(crate) fn suggested_branch(
    prefix: &str,
    title: &str,
    branches: &std::collections::HashSet<&str>,
) -> Option<String> {
    let base = format!("{}{}", branch_prefix(prefix), prompt_slug(title));
    (1..=1000)
        .map(|suffix| {
            if suffix == 1 {
                base.clone()
            } else {
                format!("{base}-{suffix}")
            }
        })
        .find(|candidate| free_branch_name(candidate, branches, &[]))
}

/// Claims `dest` for this call, creating its parent first.
///
/// The claim has two parts, and both last until this call's cleanup is done:
///
/// * a lock file in `<location>/.claims`, so a second create for the same
///   folder waits for this call instead of registering a checkout while a
///   failed add is still being cleaned up (a failed add can remove the folder,
///   and `create_dir` alone would then let the second create in);
/// * the folder itself, created with `create_dir`, which is atomic and decides
///   which call owns it.
///
/// Returns `Ok(None)` when the folder was already there: git accepts an empty
/// folder, but an existing one may hold another call's checkout, so it is never
/// reused.
fn claim_dir(location: &Path, project: &str, dest: &Path) -> Result<Option<Claim>, String> {
    #[cfg(test)]
    test_hooks::before_claim(dest);
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            format!(
                "could not create the worktree folder {}: {error}",
                parent.display()
            )
        })?;
    }
    claim_folder(ClaimLock::acquire(location, project, dest)?, dest)
}

/// The second half of [`claim_dir`]: makes the folder under its lock.
fn claim_folder(lock: ClaimLock, dest: &Path) -> Result<Option<Claim>, String> {
    match std::fs::create_dir(dest) {
        Ok(()) => {
            let identity = dir_identity(dest);
            #[cfg(test)]
            test_hooks::record_claim_identity(dest, identity);
            Ok(Some(Claim {
                dest: dest.to_path_buf(),
                identity,
                _lock: lock,
            }))
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(None),
        Err(error) => Err(format!(
            "could not create the worktree folder {}: {error}",
            dest.display()
        )),
    }
}

/// The identity of the folder a claim created.
///
/// Only the same directory (same device and inode) is taken for the claim's. On
/// platforms without device and inode numbers the
/// value is a unit, so this cannot tell one directory from another; there the
/// claim's lock file is the only guard against a second create.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DirIdentity {
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
}

/// The identity of `path` as a directory; `None` when it is missing or a file.
fn dir_identity(path: &Path) -> Option<DirIdentity> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(path).ok()?;
        meta.is_dir().then(|| DirIdentity {
            device: meta.dev(),
            inode: meta.ino(),
        })
    }
    #[cfg(not(unix))]
    {
        path.is_dir().then_some(DirIdentity {})
    }
}

/// A hold on one destination folder.
struct Claim {
    dest: PathBuf,
    identity: Option<DirIdentity>,
    /// Released when this is dropped; on Unix the file itself is left in
    /// `.claims` so every create locks the same inode.
    _lock: ClaimLock,
}

impl Claim {
    /// Whether `dest` is still the very directory this claim created.
    fn still_ours(&self) -> bool {
        self.identity.is_some() && dir_identity(&self.dest) == self.identity
    }

    /// Gives the folder up before git ran: it is empty, or it stays.
    fn remove_folder(&self) {
        if self.still_ours() {
            let _ = std::fs::remove_dir(&self.dest);
        }
    }

    /// Remembers `owner` in the claim file, before `git worktree add` runs.
    ///
    /// It says which create the folder was last made by (see
    /// [`claim_names_owner`]).
    fn record_owner(&self, owner: &str) -> bool {
        self._lock.record_owner(owner)
    }
}

/// One destination's lock file, held for the life of a [`Claim`].
struct ClaimLock {
    #[cfg(any(unix, windows))]
    _file: std::fs::File,
    #[cfg(not(any(unix, windows)))]
    path: PathBuf,
}

/// The lock file one destination uses, inside the location's `.claims` folder.
fn claim_path(location: &Path, project: &str, dest: &Path) -> PathBuf {
    let folder = dest
        .file_name()
        .map(|name| folder_name(&name.to_string_lossy()))
        .unwrap_or_else(|| "worktree".to_owned());
    location
        .join(".claims")
        .join(format!("{}--{folder}.lock", folder_name(project)))
}

impl ClaimLock {
    fn acquire(location: &Path, project: &str, dest: &Path) -> Result<Self, String> {
        Self::acquire_with(location, project, dest, true)?
            .ok_or_else(|| format!("another worktree create is still using {}", dest.display()))
    }

    /// Writes `owner` into the claim file, durably.
    ///
    /// The os lock is on the file itself, so rewriting its contents keeps the
    /// claim held. A reader only uses the token when `git worktree add` has
    /// already registered the checkout and no owner marker names another
    /// create, so a stale token from an earlier create is never proof.
    fn record_owner(&self, owner: &str) -> bool {
        #[cfg(any(unix, windows))]
        let result = {
            use std::io::{Seek, SeekFrom, Write};
            let mut file = &self._file;
            (|| {
                file.set_len(0)?;
                file.seek(SeekFrom::Start(0))?;
                file.write_all(owner.as_bytes())?;
                file.sync_all()
            })()
        };
        #[cfg(not(any(unix, windows)))]
        let result = std::fs::write(&self.path, owner);
        if let Err(error) = result {
            tracing::warn!(%error, "could not record the worktree owner in its claim file");
            return false;
        }
        true
    }

    /// [`claim_names_owner`] for whoever holds the claim: Windows lets nobody
    /// else open the file meanwhile, the holder included.
    fn names(&self, owner: &str) -> bool {
        #[cfg(any(unix, windows))]
        let text = {
            use std::io::{Read, Seek, SeekFrom};
            let mut file = &self._file;
            let mut text = String::new();
            file.seek(SeekFrom::Start(0))
                .and_then(|_| file.read_to_string(&mut text))
                .map(|_| text)
        };
        #[cfg(not(any(unix, windows)))]
        let text = std::fs::read_to_string(&self.path);
        text.is_ok_and(|text| text.trim() == owner)
    }

    /// Takes the folder's claim, or answers `None` when `wait` is false and
    /// another create holds it.
    ///
    /// Unix and Windows use an OS lock released when the process exits, so a
    /// crash never leaves a stale marker that makes the next startup wait.
    fn acquire_with(
        location: &Path,
        project: &str,
        dest: &Path,
        wait: bool,
    ) -> Result<Option<Self>, String> {
        let path = claim_path(location, project, dest);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|error| {
                format!(
                    "could not create the worktree claim folder {}: {error}",
                    dir.display()
                )
            })?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            let file = std::fs::OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .truncate(false)
                .open(&path)
                .map_err(|error| format!("could not open {}: {error}", path.display()))?;
            // A forked child briefly inherits every open descriptor until it
            // execs. Give a nonblocking sweep that short window before calling
            // the folder busy; a real create still leaves it deferred.
            let deferral_deadline =
                std::time::Instant::now() + std::time::Duration::from_millis(40);
            loop {
                let operation = if wait {
                    libc::LOCK_EX
                } else {
                    libc::LOCK_EX | libc::LOCK_NB
                };
                let locked = unsafe { libc::flock(file.as_raw_fd(), operation) };
                if locked == 0 {
                    return Ok(Some(Self { _file: file }));
                }
                let error = std::io::Error::last_os_error();
                if error.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                if !wait
                    && matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::PermissionDenied
                    )
                {
                    if std::time::Instant::now() >= deferral_deadline {
                        return Ok(None);
                    }
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                }
                return Err(format!("could not lock {}: {error}", path.display()));
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let deadline = std::time::Instant::now() + Duration::from_secs(600);
            loop {
                let opened = std::fs::OpenOptions::new()
                    .create(true)
                    .read(true)
                    .write(true)
                    .truncate(false)
                    .share_mode(0)
                    .open(&path);
                match opened {
                    Ok(file) => return Ok(Some(Self { _file: file })),
                    Err(error) if !wait => {
                        let _ = (dest, error);
                        return Ok(None);
                    }
                    Err(_) if std::time::Instant::now() >= deadline => {
                        return Err(format!(
                            "another worktree create is still using {}",
                            dest.display()
                        ));
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(50)),
                }
            }
        }
        #[cfg(not(any(unix, windows)))]
        {
            if !wait && path.exists() {
                return Ok(None);
            }
            let deadline = std::time::Instant::now() + Duration::from_secs(600);
            loop {
                match std::fs::OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .open(&path)
                {
                    Ok(mut file) => {
                        let _ = writeln!(file, "{}", std::process::id());
                        return Ok(Some(Self { path }));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                        if !wait || std::time::Instant::now() >= deadline {
                            return Ok(None);
                        }
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    Err(error) => {
                        return Err(format!("could not create {}: {error}", path.display()));
                    }
                }
            }
        }
    }
}

#[cfg(not(any(unix, windows)))]
impl Drop for ClaimLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Normalises the configured prefix: invalid characters become hyphens, the
/// trailing slash is optional, and an empty prefix adds nothing.
pub fn branch_prefix(prefix: &str) -> String {
    let mut cleaned = String::new();
    for character in prefix.trim().chars() {
        if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.' | '/') {
            cleaned.push(character);
        } else {
            cleaned.push('-');
        }
    }
    while cleaned.contains("//") {
        cleaned = cleaned.replace("//", "/");
    }
    let cleaned = cleaned.trim_start_matches('-').trim_matches('/');
    if cleaned.is_empty() {
        return String::new();
    }
    format!("{cleaned}/")
}

/// A short, readable slug for the branch from the first prompt.
pub(super) fn prompt_slug(prompt: &str) -> String {
    let mut slug = String::new();
    for word in prompt.split_whitespace().take(8) {
        let cleaned: String = word
            .chars()
            .map(|character| {
                if character.is_ascii_alphanumeric() {
                    character.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect();
        let cleaned = cleaned.trim_matches('-');
        if cleaned.is_empty() {
            continue;
        }
        if !slug.is_empty() {
            slug.push('-');
        }
        slug.push_str(cleaned);
        if slug.len() >= 32 {
            break;
        }
    }
    let slug = slug.trim_matches('-');
    if slug.is_empty() {
        "thread".to_owned()
    } else {
        slug.chars()
            .take(40)
            .collect::<String>()
            .trim_end_matches(['-', '.'])
            .to_owned()
    }
}

/// Where a branch's checkout lives: one folder per branch, so a branch with a
/// `/` does not become a surprise directory tree.
#[cfg(test)]
fn checkout_path(location: &Path, project: &str, branch: &str) -> PathBuf {
    location.join(project).join(folder_name(branch))
}

/// A folder-safe name for a branch.
fn folder_name(branch: &str) -> String {
    let mut name = String::new();
    for character in branch.chars() {
        if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.') {
            name.push(character);
        } else {
            name.push('-');
        }
    }
    let name = name.trim_matches(['-', '.', ' ']);
    if name.is_empty() {
        "worktree".to_owned()
    } else {
        name.to_owned()
    }
}

/// Where one location holds this project's checkouts, from one layout.
///
/// The folder name and the destination both come from the same
/// [`git::Layout`], so a create can never check one destination and make
/// another: the project folder is named after the layout's main checkout, and
/// `<location>/<project>` is the exact folder the refusal check saw.
struct ProjectDestination {
    location: PathBuf,
    project: String,
    /// `<location>/<project>`, the folder this project's checkouts go in.
    folder: PathBuf,
}

impl ProjectDestination {
    /// The checkout folder for `branch`.
    fn checkout(&self, branch: &str) -> PathBuf {
        self.folder.join(folder_name(branch))
    }

    /// Claims this branch's folder, creating its parents first.
    fn claim(&self, dest: &Path) -> Result<Option<Claim>, String> {
        claim_dir(&self.location, &self.project, dest)
    }
}

/// The project folder name: the main worktree's folder.
fn project_name_of(main: &Path) -> String {
    main.file_name()
        .and_then(|name| name.to_str())
        .map(folder_name)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "project".to_owned())
}

/// Why `location` may not hold this project's checkouts, when it may not, or
/// the destination it holds when it may.
///
/// Checkouts go to `<location>/<project>/<branch>`, so the location itself may
/// be outside every checkout while the folder it holds for this project is one
/// (Location `~/code` for the project `~/code/api`). The destination is refused
/// inside the workspace's own checkout, its main checkout — which a linked
/// worktree, a `--separate-git-dir` repository, a submodule or a bare
/// repository's worktree keep somewhere else — and inside any other linked
/// worktree of the same repository.
///
/// Both the creator and Settings validation use this, so a location they would
/// disagree about cannot be saved and then fail on the first thread.
fn project_destination(workspace: &Path, location: &Path) -> Result<ProjectDestination, String> {
    let layout = git::layout(workspace).map_err(|error| {
        format!(
            "the worktree location {} could not be checked against {}: {error}; choose a folder after git can tell which folder is the project's main checkout",
            location.display(),
            workspace.display()
        )
    })?;
    let main = &layout.main;
    let project = project_name_of(main);
    let destination = location.join(&project);
    if location_inside_repo(workspace, &destination) {
        return Err(destination_message(location, &destination, workspace));
    }
    if location_inside_repo(main, &destination) {
        if git::is_bare(main, git::OBSERVATION_GIT_TIMEOUT).ok() == Some(true) {
            return Err(format!(
                "the worktree location {} would put new checkouts (under {}) inside the bare repository's git directory {}, which has no working tree to hold them; choose a folder outside it",
                location.display(),
                destination.display(),
                main.display()
            ));
        }
        return Err(destination_message(location, &destination, main));
    }
    let workspace_norm = git::norm(workspace);
    let main_norm = git::norm(main);
    let common_norm = git::norm(&layout.common);
    for registration in layout
        .snapshot
        .iter()
        .filter(|registration| !registration.bare)
    {
        if registration.path == workspace_norm
            || registration.path == main_norm
            // A submodule's main registration names its git dir; it has no
            // working tree of its own, and the working tree was checked above.
            || registration.path == common_norm
        {
            continue;
        }
        if location_inside_repo(&registration.path, &destination) {
            return Err(format!(
                "the worktree location {} would put new checkouts (under {}) inside another worktree of this repository, {}; choose a folder outside it",
                location.display(),
                destination.display(),
                registration.path.display()
            ));
        }
    }
    // Backstop: refuse a destination inside a working tree of this same
    // repository even when that checkout is not registered and never proves
    // itself as the main one — a folder whose `.git` is gone, a metadata
    // directory named `.git`, an unregistered linked worktree. The deepest
    // folder that exists is the one git is asked about, so a destination that
    // does not exist yet is still judged by the folder it would go into.
    if let Some(ancestor) = deepest_existing_ancestor(&destination)
        && git::common_dir(&ancestor, git::OBSERVATION_GIT_TIMEOUT)
            .is_ok_and(|common| common == common_norm)
    {
        return Err(destination_message(location, &destination, &ancestor));
    }
    Ok(ProjectDestination {
        location: location.to_path_buf(),
        project,
        folder: destination,
    })
}

/// The refusal [`project_destination`] gives for a location it cannot use.
pub(crate) fn destination_refusal(workspace: &Path, location: &Path) -> Option<String> {
    project_destination(workspace, location).err()
}

/// The refusal shared by every checkout that would hold the destination.
fn destination_message(location: &Path, destination: &Path, checkout: &Path) -> String {
    format!(
        "the worktree location {} would put new checkouts (under {}) inside the project checkout {}; choose a folder outside it",
        location.display(),
        destination.display(),
        checkout.display()
    )
}

/// The deepest folder on `path`'s way up that exists, `path` included.
fn deepest_existing_ancestor(path: &Path) -> Option<PathBuf> {
    let mut current = path;
    loop {
        if current.exists() {
            return Some(current.to_path_buf());
        }
        current = current.parent()?;
    }
}

/// Whether `git` accepts `name` as a branch.
fn valid_branch(repo: &Path, name: &str) -> Result<bool, String> {
    if name.starts_with('-') {
        return Ok(false);
    }
    match git::run_with_timeout(repo, ["check-ref-format", "--branch", name], step_limit()) {
        Ok(_) => Ok(true),
        // `check-ref-format` reports an invalid name as a plain failure.
        Err(error) if error.contains("could not run git") => Err(error),
        Err(_) => Ok(false),
    }
}

/// Generated names are built from safe pieces; this is the final guard that
/// the result is still a name git will accept.
///
/// Settings validation uses it too, so a saved prefix is refused at the point
/// the person can still fix it instead of failing at creation.
pub(crate) fn is_valid_branch_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && !name.starts_with('/')
        && !name.ends_with('/')
        && !name.ends_with('.')
        && !name.contains("..")
        && !name.contains("@{")
        && !name.contains("//")
        && name.split('/').all(|part| {
            !part.is_empty()
                && !part.starts_with('.')
                && !part.ends_with(".lock")
                && part.chars().all(|character| {
                    character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.' | '/')
                })
        })
}

#[cfg(test)]
pub(crate) mod test_hooks {
    //! Hooks that let a test hold one create's cleanup or one rollback open, so
    //! the race against a second create (and the async runtime) is deterministic.

    use std::path::PathBuf;
    use std::sync::{Arc, Barrier, Mutex};
    use std::time::{Duration, Instant};

    struct Pause {
        dest: PathBuf,
        paused: Arc<Barrier>,
        release: Arc<Barrier>,
    }

    // Keyed by destination (a list, not one slot), because tests in one binary
    // run in parallel and several may watch different folders at once.
    static PAUSE_BEFORE_REMOVE: Mutex<Vec<Pause>> = Mutex::new(Vec::new());
    static PAUSE_BEFORE_BRANCH: Mutex<Vec<Pause>> = Mutex::new(Vec::new());
    static PAUSE_BEFORE_CLAIM: Mutex<Vec<Pause>> = Mutex::new(Vec::new());
    static PAUSE_BEFORE_ROLLBACK_REMOVE: Mutex<Vec<Pause>> = Mutex::new(Vec::new());
    static HOLD_ROLLBACK: Mutex<Option<(PathBuf, Duration)>> = Mutex::new(None);
    static CLAIM_IDENTITY: Mutex<Vec<(PathBuf, Option<super::DirIdentity>)>> =
        Mutex::new(Vec::new());

    thread_local! {
        /// A shorter limit for a create's short steps on this thread
        /// ([`super::step_limit`]), so a test can prove the checkout is not
        /// one of them (ADR-208).
        pub(crate) static STEP_LIMIT: std::cell::Cell<Option<Duration>> =
            const { std::cell::Cell::new(None) };
    }

    static KILLED: Mutex<Vec<(PathBuf, &'static str)>> = Mutex::new(Vec::new());

    /// Stops the next restore to `dest` at `step` and leaves everything as it
    /// is then, the way a killed daemon does.
    pub(crate) fn kill_at(dest: PathBuf, step: &'static str) {
        super::lock(&KILLED).push((dest, step));
    }

    type Meanwhile = Box<dyn FnOnce() + Send>;
    static MEANWHILE: Mutex<Vec<(PathBuf, &'static str, Meanwhile)>> = Mutex::new(Vec::new());

    /// Has somebody do `what` when the next create or restore in `dest` comes to
    /// `step`, which then goes on.
    pub(crate) fn meanwhile(dest: PathBuf, step: &'static str, what: Meanwhile) {
        super::lock(&MEANWHILE).push((dest, step, what));
    }

    /// Whether [`kill_at`] stops `dest` here.
    pub(super) fn killed(dest: &std::path::Path, step: &str) -> Result<(), String> {
        let what = {
            let mut waiting = super::lock(&MEANWHILE);
            let index = waiting
                .iter()
                .position(|(path, at, _)| path == dest && *at == step);
            index.map(|index| waiting.remove(index).2)
        };
        if let Some(what) = what {
            what();
        }
        let mut killed = super::lock(&KILLED);
        let Some(index) = killed
            .iter()
            .position(|(path, at)| path == dest && *at == step)
        else {
            return Ok(());
        };
        killed.remove(index);
        Err(format!("killed: {step}"))
    }

    /// Holds a cleanup of `dest` just before its destructive removal, until a
    /// test releases it. A rollback has already recorded the removal here; a
    /// failed add has no record and pauses before its recursive removal.
    pub(crate) fn pause_before_cleanup_removal(
        dest: PathBuf,
        paused: Arc<Barrier>,
        release: Arc<Barrier>,
    ) {
        install(
            &PAUSE_BEFORE_REMOVE,
            Pause {
                dest,
                paused,
                release,
            },
        );
    }

    /// Holds a rollback for `dest` after its first identity check and before
    /// the re-check and destructive command, until a test releases it.
    pub(crate) fn pause_before_rollback_remove(
        dest: PathBuf,
        paused: Arc<Barrier>,
        release: Arc<Barrier>,
    ) {
        install(
            &PAUSE_BEFORE_ROLLBACK_REMOVE,
            Pause {
                dest,
                paused,
                release,
            },
        );
    }

    /// Holds a cleanup for `dest` just before it deletes a branch it created,
    /// until a test releases it.
    pub(crate) fn pause_before_branch_delete(
        dest: PathBuf,
        paused: Arc<Barrier>,
        release: Arc<Barrier>,
    ) {
        install(
            &PAUSE_BEFORE_BRANCH,
            Pause {
                dest,
                paused,
                release,
            },
        );
    }

    /// Holds a create for `dest` before it claims the folder, until a test
    /// releases it, so a test can act on the branch it read a moment earlier.
    pub(crate) fn pause_before_claim(dest: PathBuf, paused: Arc<Barrier>, release: Arc<Barrier>) {
        install(
            &PAUSE_BEFORE_CLAIM,
            Pause {
                dest,
                paused,
                release,
            },
        );
    }

    /// Whether `dest`'s claim is held right now (by any call in this process).
    pub(crate) fn claim_held(
        location: &std::path::Path,
        project: &str,
        dest: &std::path::Path,
    ) -> bool {
        let path = super::claim_path(location, project, dest);
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            let Ok(file) = std::fs::File::open(&path) else {
                return false;
            };
            let locked = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if locked == 0 {
                unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
                return false;
            }
            true
        }
        #[cfg(not(unix))]
        {
            let _ = (location, project);
            path.exists()
        }
    }

    /// Holds a rollback of `dest` for `hold` so a test can watch the runtime.
    pub(crate) fn hold_rollback(dest: PathBuf, hold: Duration) {
        *HOLD_ROLLBACK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some((dest, hold));
    }

    /// Adds a pause for its destination, replacing an earlier one for the same
    /// folder.
    fn install(slot: &Mutex<Vec<Pause>>, pause: Pause) {
        let mut slot = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        slot.retain(|installed| installed.dest != pause.dest);
        slot.push(pause);
    }

    /// Forgets the pause hooks this test installed for `dest`.
    ///
    /// Scoped by destination, because tests in one binary run in parallel and
    /// one test must never erase another's hook.
    pub(crate) fn clear_failed_add_hooks(dest: &std::path::Path) {
        for slot in [
            &PAUSE_BEFORE_REMOVE,
            &PAUSE_BEFORE_BRANCH,
            &PAUSE_BEFORE_CLAIM,
            &PAUSE_BEFORE_ROLLBACK_REMOVE,
        ] {
            slot.lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .retain(|pause| pause.dest != dest);
        }
        CLAIM_IDENTITY
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|(recorded, _)| recorded != dest);
    }

    /// The directory identity a claim for `dest` recorded when it made the
    /// folder, so a test can put a different directory there on purpose.
    #[cfg(unix)]
    pub(super) fn claim_identity(dest: &std::path::Path) -> Option<super::DirIdentity> {
        CLAIM_IDENTITY
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .rev()
            .find(|(recorded, _)| recorded == dest)
            .and_then(|(_, identity)| *identity)
    }

    pub(super) fn record_claim_identity(
        dest: &std::path::Path,
        identity: Option<super::DirIdentity>,
    ) {
        let mut recorded = CLAIM_IDENTITY
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        recorded.retain(|(path, _)| path != dest);
        recorded.push((dest.to_path_buf(), identity));
    }

    /// Forgets the rollback hold this test installed.
    pub(crate) fn clear_rollback() {
        *HOLD_ROLLBACK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }

    pub(super) fn before_cleanup_removal(dest: &std::path::Path) {
        pause(&PAUSE_BEFORE_REMOVE, dest);
    }

    pub(super) fn before_branch_delete(dest: &std::path::Path) {
        pause(&PAUSE_BEFORE_BRANCH, dest);
    }

    pub(super) fn before_claim(dest: &std::path::Path) {
        pause(&PAUSE_BEFORE_CLAIM, dest);
    }

    pub(super) fn before_rollback_remove(dest: &std::path::Path) {
        pause(&PAUSE_BEFORE_ROLLBACK_REMOVE, dest);
    }

    /// Waits on the pause a test installed for `dest`, when there is one.
    fn pause(slot: &Mutex<Vec<Pause>>, dest: &std::path::Path) {
        let waiting = slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .find(|pause| pause.dest == dest)
            .map(|pause| (Arc::clone(&pause.paused), Arc::clone(&pause.release)));
        if let Some((paused, release)) = waiting {
            paused.wait();
            release.wait();
        }
    }

    pub(super) fn before_rollback(dest: &std::path::Path) {
        let hold = HOLD_ROLLBACK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .filter(|(held, _)| held == dest)
            .map(|(_, hold)| *hold);
        if let Some(hold) = hold {
            let until = Instant::now() + hold;
            while Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The folder rein names a project's checkouts in.
    fn project_name(repo: &Path) -> String {
        git::layout(repo)
            .map(|layout| project_name_of(&layout.main))
            .unwrap_or_else(|_| project_name_of(repo))
    }

    fn run(dir: &Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("repo");
        init_repo(dir.path());
        dir
    }

    /// Makes `dir` a repository with one commit, the way a project folder is.
    fn init_repo(dir: &Path) {
        run(dir, &["init", "-q", "-b", "main"]);
        run(dir, &["config", "user.email", "wt@example.invalid"]);
        run(dir, &["config", "user.name", "worktree test"]);
        std::fs::write(dir.join("README.md"), "hello\n").expect("readme");
        run(dir, &["add", "README.md"]);
        run(dir, &["commit", "-q", "-m", "init"]);
    }

    fn settings(location: Option<&Path>) -> rein_protocol::WorktreeSettings {
        rein_protocol::WorktreeSettings {
            location: location.map(|path| path.to_string_lossy().into_owned()),
            ..rein_protocol::WorktreeSettings::default()
        }
    }

    #[test]
    fn generated_branch_uses_the_prefix_and_prompt() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let created = create_blocking(
            repo.path(),
            &WorktreeRequest::Generated(true),
            "Fix the login loop please",
            &settings(None),
            data.path(),
            None,
        )
        .expect("create");
        assert_eq!(created.branch, "rein/fix-the-login-loop-please");
        assert!(created.path.is_dir());
        assert_eq!(
            created.path,
            checkout_path(
                &data.path().join("worktrees"),
                &project_name(repo.path()),
                "rein/fix-the-login-loop-please"
            )
        );
        assert_eq!(
            git::toplevel(&created.path).as_deref(),
            Some(created.path.as_path())
        );
    }

    /// The checkout writes the index in the same second as its files, so
    /// every later status or diff would re-hash the whole checkout ("racily
    /// clean" entries). The create refreshes the index once, in a later
    /// second (ADR-207, t3code #21341).
    #[test]
    fn a_new_worktree_has_no_racily_clean_index_entries() {
        let repo = repo();
        for n in 0..20 {
            std::fs::write(repo.path().join(format!("f{n}.txt")), format!("{n}\n")).expect("write");
        }
        run(repo.path(), &["add", "."]);
        run(repo.path(), &["commit", "-q", "-m", "files"]);
        let data = tempfile::tempdir().expect("data");
        let created = create_blocking(
            repo.path(),
            &WorktreeRequest::Named("feature/racy".into()),
            "anything",
            &settings(None),
            data.path(),
            None,
        )
        .expect("create");
        let second = |path: &Path| {
            std::fs::metadata(path)
                .and_then(|meta| meta.modified())
                .expect("mtime")
                .duration_since(std::time::UNIX_EPOCH)
                .expect("after epoch")
                .as_secs()
        };
        let index = git::run_path_with_timeout(
            &created.path,
            ["rev-parse", "--path-format=absolute", "--git-path", "index"],
            CREATE_TIMEOUT,
        )
        .expect("index path");
        let index_second = second(&index);
        for n in 0..20 {
            let file = created.path.join(format!("f{n}.txt"));
            assert!(
                index_second > second(&file),
                "f{n}.txt is racily clean in the new worktree"
            );
        }
    }

    #[test]
    fn a_named_branch_is_attached_as_written() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let created = create_blocking(
            repo.path(),
            &WorktreeRequest::Named("feature/readme".into()),
            "anything",
            &settings(None),
            data.path(),
            None,
        )
        .expect("create");
        assert_eq!(created.branch, "feature/readme");
        assert!(created.created_branch);
        let branch = git::run_with_timeout(
            &created.path,
            ["rev-parse", "--abbrev-ref", "HEAD"],
            CREATE_TIMEOUT,
        )
        .expect("branch");
        assert_eq!(branch, "feature/readme");
    }

    #[test]
    fn an_empty_prefix_generates_a_bare_slug() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let created = create_blocking(
            repo.path(),
            &WorktreeRequest::Generated(true),
            "No prefix here",
            &rein_protocol::WorktreeSettings {
                branch_prefix: String::new(),
                ..rein_protocol::WorktreeSettings::default()
            },
            data.path(),
            None,
        )
        .expect("create");
        assert_eq!(created.branch, "no-prefix-here");
    }

    #[test]
    fn a_taken_generated_name_gets_a_suffix() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        run(repo.path(), &["branch", "rein/same-task"]);
        let created = create_blocking(
            repo.path(),
            &WorktreeRequest::Generated(true),
            "same task",
            &settings(None),
            data.path(),
            None,
        )
        .expect("create");
        assert_eq!(created.branch, "rein/same-task-2");
    }

    #[test]
    fn a_branch_checked_out_elsewhere_is_refused() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        run(repo.path(), &["branch", "busy-branch"]);
        let other = data.path().join("other");
        run(
            repo.path(),
            &[
                "worktree",
                "add",
                "-q",
                other.to_str().unwrap(),
                "busy-branch",
            ],
        );
        let error = create_blocking(
            repo.path(),
            &WorktreeRequest::Named("busy-branch".into()),
            "task",
            &settings(None),
            data.path(),
            None,
        )
        .expect_err("refused");
        assert!(error.contains("already checked out"), "{error}");
    }

    #[test]
    fn a_branch_checked_out_in_the_main_checkout_is_refused() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let error = create_blocking(
            repo.path(),
            &WorktreeRequest::Named("main".into()),
            "task",
            &settings(None),
            data.path(),
            None,
        )
        .expect_err("the main checkout's own branch cannot be checked out twice");
        assert!(error.contains("already checked out"), "{error}");
    }

    #[test]
    fn a_non_git_folder_is_refused() {
        let folder = tempfile::tempdir().expect("folder");
        let data = tempfile::tempdir().expect("data");
        let error = create_blocking(
            folder.path(),
            &WorktreeRequest::Generated(true),
            "task",
            &settings(None),
            data.path(),
            None,
        )
        .expect_err("refused");
        assert!(error.contains("not a git repository"), "{error}");
    }

    #[test]
    fn the_custom_location_is_used_and_tilde_expands_against_home() {
        let repo = repo();
        let custom = tempfile::tempdir().expect("custom");
        let data = tempfile::tempdir().expect("data");
        let created = create_blocking(
            repo.path(),
            &WorktreeRequest::Generated(true),
            "custom place",
            &settings(Some(custom.path())),
            data.path(),
            None,
        )
        .expect("create");
        assert!(created.path.starts_with(custom.path()));
        assert!(!created.path.starts_with(data.path()));

        let home = tempfile::tempdir().expect("home");
        let settings = rein_protocol::WorktreeSettings {
            location: Some("~/checkouts".into()),
            ..rein_protocol::WorktreeSettings::default()
        };
        let created = create_blocking(
            repo.path(),
            &WorktreeRequest::Generated(true),
            "home place",
            &settings,
            data.path(),
            Some(home.path()),
        )
        .expect("create");
        assert!(
            created.path.starts_with(home.path().join("checkouts")),
            "{}",
            created.path.display()
        );
    }

    fn repo_with_submodule() -> (tempfile::TempDir, tempfile::TempDir) {
        let sub = tempfile::tempdir().expect("submodule");
        run(sub.path(), &["init", "-q", "-b", "main"]);
        run(sub.path(), &["config", "user.email", "wt@example.invalid"]);
        run(sub.path(), &["config", "user.name", "worktree test"]);
        std::fs::write(sub.path().join("inner.txt"), "inside\n").expect("inner");
        run(sub.path(), &["add", "inner.txt"]);
        run(sub.path(), &["commit", "-q", "-m", "sub init"]);

        let repo = repo();
        // The submodule lives in another temp folder, so git needs to be told
        // this repository's local `file` remotes are trusted.
        run(repo.path(), &["config", "protocol.file.allow", "always"]);
        run(
            repo.path(),
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-q",
                sub.path().to_str().unwrap(),
                "sub",
            ],
        );
        run(repo.path(), &["commit", "-q", "-m", "add submodule"]);

        (repo, sub)
    }

    #[test]
    fn a_repository_with_submodules_gets_them_checked_out() {
        let (repo, _sub) = repo_with_submodule();
        let data = tempfile::tempdir().expect("data");
        let created = create_blocking(
            repo.path(),
            &WorktreeRequest::Generated(true),
            "with a submodule",
            &settings(None),
            data.path(),
            None,
        )
        .expect("create");
        assert!(
            created.path.join("sub").join("inner.txt").is_file(),
            "the submodule is checked out in the worktree"
        );
    }

    /// With `submodule.recurse=true` a plain checkout enters submodules the
    /// new worktree does not have yet and fails (t3code #45839).
    #[test]
    fn submodule_recursion_in_the_config_does_not_stop_a_new_worktree() {
        let (repo, _sub) = repo_with_submodule();
        run(repo.path(), &["config", "submodule.recurse", "true"]);
        let data = tempfile::tempdir().expect("data");
        let created = create_blocking(
            repo.path(),
            &WorktreeRequest::Generated(true),
            "with recursion",
            &settings(None),
            data.path(),
            None,
        )
        .expect("create");
        assert!(created.path.join("sub").join("inner.txt").is_file());
        assert_eq!(
            git::run(&created.path, ["status", "--porcelain"]).expect("status"),
            ""
        );
    }

    /// A tag named like the main checkout's branch does not hide that the
    /// branch is checked out there.
    #[test]
    fn a_checked_out_branch_that_shares_its_name_with_a_tag_is_still_refused() {
        let repo = repo();
        let branch = git::current_branch(repo.path(), Duration::from_secs(10))
            .expect("branch")
            .expect("attached");
        run(repo.path(), &["tag", &branch]);
        let data = tempfile::tempdir().expect("data");
        let error = create_blocking(
            repo.path(),
            &WorktreeRequest::Named(branch.clone()),
            "same name",
            &settings(None),
            data.path(),
            None,
        )
        .expect_err("already checked out");
        assert!(
            error.to_string().contains("is already checked out at"),
            "{error}"
        );
        assert_eq!(
            crate::fs::git::branch(repo.path()).as_deref(),
            Some(branch.as_str())
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_submodule_checkout_is_not_retried_and_stays_with_its_repository() {
        use std::os::unix::fs::PermissionsExt;

        let (repo, _sub) = repo_with_submodule();
        let data = tempfile::tempdir().expect("data");
        // Git copies the template into the new submodule gitdir before checkout.
        // Release the lock after the failure. A second update can now succeed
        // with an empty index because the clone's HEAD is already the pinned commit.
        let template = data.path().join("template");
        std::fs::create_dir(&template).unwrap();
        std::fs::write(template.join("index.lock"), "").unwrap();
        let wrapper = data.path().join("git");
        std::fs::write(
            &wrapper,
            r#"#!/bin/sh
case "$*" in
    *"submodule update"*)
        dir=$(dirname "$0")
        echo update >> "$dir/calls"
        GIT_TEMPLATE_DIR="$dir/template" git "$@"
        status=$?
        # The worktree is the argument after `-C`, wherever rein's own
        # leading `-c` config puts it.
        prev=; for arg in "$@"; do
            if test "$prev" = -C; then work=$arg; break; fi
            prev=$arg
        done
        admin=$(git -C "$work/sub" rev-parse --absolute-git-dir) || exit 1
        if test -f "$admin/index.lock"; then
            mv "$admin/index.lock" "$dir/released"
        fi
        exit "$status"
        ;;
esac
exec git "$@"
"#,
        )
        .unwrap();
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();

        let branch = "locked-submodule";
        let result = git::network_unix_tests::with_git(wrapper, || {
            create_blocking(
                repo.path(),
                &WorktreeRequest::Named(branch.into()),
                "with a submodule",
                &settings(None),
                data.path(),
                None,
            )
        });
        assert!(data.path().join("released").exists());
        assert_eq!(git::network_unix_tests::calls(data.path()), ["update"]);
        let error = result.expect_err("the submodule checkout failed");
        assert!(error.contains("index.lock"), "{error}");
        // A submodule's repository is not judged: the checkout stays, and the
        // error says why, where, and how to give it up.
        let dest = checkout_path(
            &data.path().join("worktrees"),
            &project_name(repo.path()),
            branch,
        );
        assert!(error.contains("contains submodules"), "{error}");
        let command = format!("git worktree remove --force {}", dest.display());
        assert!(error.contains(&command), "{error}");
        assert!(sweep_pending(data.path(), &[]).is_empty());
        assert!(dest.is_dir() && branch_exists(repo.path(), branch));

        run(
            repo.path(),
            &[
                "worktree",
                "remove",
                "--force",
                dest.to_str().expect("path"),
            ],
        );
        sweep_pending(data.path(), &[]);
        assert!(
            !branch_exists(repo.path(), branch),
            "the rest goes at a start"
        );
    }

    /// A submodule below a folder whose clone fails leaves nothing but folders, so
    /// the create leaves nothing either.
    #[test]
    fn a_submodule_that_was_never_cloned_leaves_no_checkout() {
        let (repo, sub) = repo_with_submodule();
        let url = sub.path().to_str().expect("path").to_owned();
        let add = [
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "--quiet",
            "add",
        ];
        run(repo.path(), &[&add[..], &[&url, "vendor/lib"]].concat());
        run(repo.path(), &["commit", "-q", "-m", "below a folder"]);
        sub.close().expect("cannot be reached");
        let data = tempfile::tempdir().expect("data");
        let error = create_blocking(
            repo.path(),
            &WorktreeRequest::Named("no-clone".into()),
            "",
            &settings(None),
            data.path(),
            None,
        )
        .expect_err("the clone fails");
        assert!(error.contains("submodules could not be"), "{error}");
        assert!(!error.contains("was left there"), "{error}");
        assert!(!branch_exists(repo.path(), "no-clone"));
        let dest = checkout_path(
            &data.path().join("worktrees"),
            &project_name(repo.path()),
            "no-clone",
        );
        assert!(!dest.exists());
        assert!(left_behind(data.path()).is_empty());
    }

    /// Killed between git's registration and the mark, a create leaves a worktree
    /// that nothing proves to be rein's. No start removes it: Settings lists it, and
    /// once a person removed it, the branch goes too.
    #[test]
    fn a_create_killed_before_its_mark_is_left_and_listed() {
        for saved in [false, true] {
            let repo = repo();
            let data = tempfile::tempdir().expect("data");
            let dest = checkout_path(
                &data.path().join("worktrees"),
                &project_name(repo.path()),
                "unmarked",
            );
            let create = || {
                create_blocking(
                    repo.path(),
                    &WorktreeRequest::Named("unmarked".into()),
                    "",
                    &settings(None),
                    data.path(),
                    None,
                )
            };
            test_hooks::kill_at(dest.clone(), "registered");
            create().expect_err("killed");
            if saved {
                std::fs::write(dest.join("mine.txt"), "mine").expect("file");
            }
            assert!(sweep_pending(data.path(), &[]).is_empty(), "{saved}");
            assert!(dest.join(".git").is_file(), "{saved}");
            assert_eq!(dest.join("mine.txt").is_file(), saved);
            let left = left_behind(data.path());
            assert_eq!(left.len(), 1, "{saved}: {left:?}");
            assert_eq!(left[0].branch.as_deref(), Some("unmarked"));

            let at = dest.to_str().expect("path");
            run(repo.path(), &["worktree", "remove", "--force", at]);
            sweep_pending(data.path(), &[]);
            assert!(left_behind(data.path()).is_empty(), "{saved}");
            assert!(!branch_exists(repo.path(), "unmarked"), "{saved}");
        }
    }

    /// Git refuses a branch that somebody made since rein looked. It is theirs from
    /// then on, also when a file in the folder puts the cleanup off to a later
    /// start, and also at the very commit rein would have started from.
    #[test]
    fn a_branch_somebody_else_made_first_outlives_a_put_off_cleanup() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let dest = checkout_path(
            &data.path().join("worktrees"),
            &project_name(repo.path()),
            "raced",
        );
        let race = {
            let (repo, dest) = (repo.path().to_owned(), dest.clone());
            move || {
                run(&repo, &["branch", "raced"]);
                std::fs::write(dest.join("mine.txt"), "mine").expect("file");
            }
        };
        test_hooks::meanwhile(dest.clone(), "intent recorded", Box::new(race));
        create_blocking(
            repo.path(),
            &WorktreeRequest::Named("raced".into()),
            "",
            &settings(None),
            data.path(),
            None,
        )
        .expect_err("the branch is taken");
        assert!(dest.join("mine.txt").is_file());
        std::fs::remove_file(dest.join("mine.txt")).expect("move out");
        sweep_pending(data.path(), &[]);
        assert!(!dest.exists(), "the empty folder was rein's");
        assert!(branch_exists(repo.path(), "raced"), "the branch was not");
        let pending = std::fs::read_dir(data.path().join("worktrees-pending"));
        assert_eq!(pending.expect("pending dir").count(), 0);
        for older in ["A branch named 'x' already exists.", "a branch named 'x'"] {
            assert!(branch_was_there(older));
        }
    }

    /// Somebody else's checkout, or a folder, that takes the place of a new
    /// worktree while its hook runs is not taken for it: the create fails, and
    /// both are left as they are.
    #[test]
    fn what_takes_a_new_worktrees_place_is_not_taken_for_it() {
        for plain in [false, true] {
            let repo = repo();
            let data = tempfile::tempdir().expect("data");
            let dest = checkout_path(
                &data.path().join("worktrees"),
                &project_name(repo.path()),
                "swapped",
            );
            let away = git::norm(data.path()).join("away");
            let swap = {
                let (repo, dest, away) = (repo.path().to_owned(), dest.clone(), away.clone());
                move || {
                    let [at, to] = [&dest, &away].map(|path| path.to_str().expect("path"));
                    run(&repo, &["worktree", "move", at, to]);
                    if plain {
                        std::fs::create_dir(&dest).expect("folder");
                    } else {
                        run(&repo, &["worktree", "add", "-q", "-b", "theirs", at]);
                    }
                    std::fs::write(dest.join("mine.txt"), "mine").expect("file");
                }
            };
            test_hooks::meanwhile(dest.clone(), "checked out", Box::new(swap));
            let error = create_blocking(
                repo.path(),
                &WorktreeRequest::Named("swapped".into()),
                "",
                &settings(None),
                data.path(),
                None,
            )
            .expect_err("not its own");
            assert!(error.contains("took the place"), "plain {plain}: {error}");
            assert!(dest.join("mine.txt").is_file(), "plain {plain}");
            assert!(away.join(".git").is_file(), "plain {plain}");
            assert!(branch_exists(repo.path(), "swapped"), "plain {plain}");
            assert!(left_behind(data.path()).is_empty(), "plain {plain}");
        }
    }

    /// A new checkout of a stranger's code is only taken for that while the mark
    /// that holds it is there, and says so in what the thread records (ADR-266).
    #[test]
    fn a_strangers_checkout_is_accepted_with_its_mark_alone() {
        for lost in [false, true] {
            let repo = repo();
            let data = tempfile::tempdir().expect("data");
            let dest = checkout_path(
                &data.path().join("worktrees"),
                &project_name(repo.path()),
                "theirs",
            );
            let options = ProjectWorktreeOptions {
                foreign: true,
                ..Default::default()
            };
            if lost {
                let (at, dest) = (dest.clone(), dest.clone());
                let release = move || {
                    let admin = git::registration_of(&dest).expect("registration");
                    git::release(&admin).expect("release");
                };
                test_hooks::meanwhile(at, "checked out", Box::new(release));
            }
            let created = create_blocking_with(
                repo.path(),
                &WorktreeRequest::Named("theirs".into()),
                "",
                &settings(None),
                data.path(),
                None,
                WorktreeBase::Head,
                &options,
            );
            if lost {
                let error = String::from(created.expect_err("no mark"));
                assert!(error.contains("lost the mark"), "{error}");
                assert!(!dest.exists(), "nothing is in it, so it is cleaned up");
                continue;
            }
            let created = created.expect("create");
            let (checkout, _) = created.accept().expect("its own");
            assert_eq!(checkout.foreign, Some(true));
            assert_eq!(checkout.owner, created.owner());
            let admin = git::registration_of(&dest).expect("registration");
            git::release(&admin).expect("release");
            let error = created.accept().expect_err("no mark");
            assert!(error.contains("lost the mark"), "{error}");
        }
    }

    #[test]
    fn a_project_can_skip_submodules_or_stop_at_the_top_level() {
        assert_eq!(
            submodule_args(
                Path::new("/nowhere"),
                rein_protocol::WorktreeSubmodules::TopLevel
            ),
            ["submodule", "update", "--init"]
        );
        assert_eq!(
            submodule_args(
                Path::new("/nowhere"),
                rein_protocol::WorktreeSubmodules::Recursive
            ),
            ["submodule", "update", "--init", "--recursive"]
        );

        let (repo, _sub) = repo_with_submodule();
        let data = tempfile::tempdir().expect("data");
        let created = create_blocking_with(
            repo.path(),
            &WorktreeRequest::Generated(true),
            "without submodules",
            &settings(None),
            data.path(),
            None,
            WorktreeBase::Head,
            &ProjectWorktreeOptions {
                submodules: rein_protocol::WorktreeSubmodules::None,
                ..ProjectWorktreeOptions::default()
            },
        )
        .expect("create");
        assert!(
            !created.path.join("sub").join("inner.txt").exists(),
            "no submodule is checked out"
        );
    }

    #[test]
    fn a_missing_git_program_is_reported_as_not_installed() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let missing = data.path().join("no-such-git");
        git::GIT_PROGRAM.with(|slot| *slot.borrow_mut() = Some(missing));
        let result = create_blocking(
            repo.path(),
            &WorktreeRequest::Generated(true),
            "task",
            &settings(None),
            data.path(),
            None,
        );
        git::GIT_PROGRAM.with(|slot| *slot.borrow_mut() = None);
        let error = result.expect_err("git cannot be run");
        assert_eq!(
            error,
            "git is not installed or could not be run on this host"
        );
    }

    #[test]
    fn an_invalid_prefix_never_generates_an_invalid_branch() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        for (suffix, prefix) in [("dot", ".hidden"), ("dots", "v1..2")] {
            let created = create_blocking(
                repo.path(),
                &WorktreeRequest::Generated(true),
                &format!("prefix {suffix}"),
                &rein_protocol::WorktreeSettings {
                    branch_prefix: prefix.into(),
                    ..rein_protocol::WorktreeSettings::default()
                },
                data.path(),
                None,
            )
            .expect("create with a prefix the generator must not trust");
            assert!(
                is_valid_branch_name(&created.branch),
                "`{prefix}` produced `{}`",
                created.branch
            );
            assert!(
                !created.branch.starts_with('.') && !created.branch.contains(".."),
                "`{prefix}` produced `{}`",
                created.branch
            );
            assert!(created.path.is_dir());
        }
    }

    /// Two creates that pick the same folder never delete each other's
    /// checkout: the loser refuses, or moves to the next generated suffix.
    #[test]
    fn concurrent_creates_for_one_folder_leave_the_winners_checkout_intact() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let settings = settings(None);

        // A named branch has one folder; exactly one call can own it.
        for round in 0..30 {
            let branch = format!("shared-topic-{round}");
            let barrier = std::sync::Barrier::new(2);
            let results = std::thread::scope(|scope| {
                let handles: Vec<_> = (0..2)
                    .map(|_| {
                        let barrier = &barrier;
                        let branch = branch.as_str();
                        let repo = repo.path();
                        let data = data.path();
                        let settings = &settings;
                        scope.spawn(move || {
                            barrier.wait();
                            create_blocking(
                                repo,
                                &WorktreeRequest::Named(branch.into()),
                                "same task",
                                settings,
                                data,
                                None,
                            )
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|handle| handle.join().expect("join"))
                    .collect::<Vec<_>>()
            });

            let (winners, losers): (Vec<_>, Vec<_>) = results.into_iter().partition(Result::is_ok);
            assert_eq!(
                winners.len(),
                1,
                "round {round}: exactly one create owns the folder"
            );
            let winner = winners.into_iter().next().expect("winner").expect("ok");
            assert!(winner.path.is_dir(), "round {round}: the checkout exists");
            assert!(
                winner.path.join("README.md").is_file(),
                "round {round}: the checkout still has its files"
            );
            let loser = losers
                .into_iter()
                .next()
                .expect("loser")
                .expect_err("the loser is refused");
            assert!(
                loser.contains("a folder already exists")
                    || loser.contains("already checked out at"),
                "round {round}: {loser}"
            );
        }

        // A generated name may use the next suffix instead of failing, but no
        // successful call may lose the checkout another call made.
        for round in 0..30 {
            let barrier = std::sync::Barrier::new(2);
            let results = std::thread::scope(|scope| {
                let handles: Vec<_> = (0..2)
                    .map(|_| {
                        let barrier = &barrier;
                        let repo = repo.path();
                        let data = data.path();
                        let settings = &settings;
                        scope.spawn(move || {
                            barrier.wait();
                            create_blocking(
                                repo,
                                &WorktreeRequest::Generated(true),
                                "same task",
                                settings,
                                data,
                                None,
                            )
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|handle| handle.join().expect("join"))
                    .collect::<Vec<_>>()
            });

            let winners: Vec<_> = results
                .iter()
                .filter_map(|result| result.as_ref().ok())
                .collect();
            assert!(
                !winners.is_empty(),
                "round {round}: one create must win: {results:?}"
            );
            for winner in &winners {
                assert!(
                    winner.path.join("README.md").is_file(),
                    "round {round}: {} lost its files: {results:?}",
                    winner.path.display()
                );
            }
            let mut paths: Vec<_> = winners.iter().map(|winner| winner.path.clone()).collect();
            paths.sort();
            paths.dedup();
            assert_eq!(
                paths.len(),
                winners.len(),
                "round {round}: each create owns a distinct checkout"
            );
        }
    }

    /// A failed `git worktree add` that removes its own folder must not delete
    /// a checkout a second create made in that window.
    ///
    /// A required smudge filter fails the first create's checkout (git removes
    /// the folder itself), while the second create attaches a branch made
    /// before the filter existed and checks out the same folder successfully.
    #[test]
    fn a_failed_add_never_deletes_a_checkout_a_second_create_made() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let base = git::run_with_timeout(repo.path(), ["rev-parse", "HEAD"], CREATE_TIMEOUT)
            .expect("base commit");
        // The filter only exists from the next commit on, so a branch made from
        // `base` still checks out.
        std::fs::write(repo.path().join(".gitattributes"), "*.md filter=broken\n")
            .expect("attributes");
        run(repo.path(), &["config", "filter.broken.smudge", "false"]);
        run(repo.path(), &["config", "filter.broken.clean", "cat"]);
        run(repo.path(), &["config", "filter.broken.required", "true"]);
        run(repo.path(), &["add", ".gitattributes"]);
        run(repo.path(), &["commit", "-q", "-m", "attributes"]);

        let location = data.path().join("worktrees");
        let project = project_name(repo.path());
        for round in 0..30 {
            // `race/<n>` (new branch at the failing HEAD) and `race-<n>` (an
            // existing branch from before the filter) share one folder.
            let failing = format!("race/{round}");
            let safe = format!("race-{round}");
            run(repo.path(), &["branch", &safe, &base]);
            let dest = checkout_path(&location, &project, &failing);
            let paused = std::sync::Arc::new(std::sync::Barrier::new(2));
            let release = std::sync::Arc::new(std::sync::Barrier::new(2));
            test_hooks::pause_before_cleanup_removal(dest.clone(), paused.clone(), release.clone());

            let settings = settings(None);
            let (first, second) = std::thread::scope(|scope| {
                let first = scope.spawn(|| {
                    create_blocking(
                        repo.path(),
                        &WorktreeRequest::Named(failing.clone()),
                        "racing create",
                        &settings,
                        data.path(),
                        None,
                    )
                });
                // The first create has failed and its cleanup is paused where
                // the old code would delete next. The claim must still be held
                // there, or a second create could register a checkout in the
                // gap.
                paused.wait();
                let held = test_hooks::claim_held(&location, &project, &dest);
                if !held {
                    // Let the paused cleanup and its thread finish before
                    // reporting, so a failed check never deadlocks the scope.
                    release.wait();
                    let _ = first.join();
                    panic!(
                        "round {round}: the failed create still holds the folder while its cleanup is paused"
                    );
                }
                let second = scope.spawn(|| {
                    create_blocking(
                        repo.path(),
                        &WorktreeRequest::Named(safe.clone()),
                        "second create",
                        &settings,
                        data.path(),
                        None,
                    )
                });
                // The second create is blocked on the claim, so it can only
                // start once the first cleanup has released it.
                release.wait();
                (
                    first.join().expect("first join"),
                    second.join().expect("second join"),
                )
            });
            assert!(
                first.is_err(),
                "round {round}: the failing add is reported: {first:?}"
            );
            let second = second.unwrap_or_else(|error| {
                panic!("round {round}: the second create succeeds: {error}")
            });
            assert_eq!(second.path, dest, "round {round}: one folder");
            assert!(
                second.path.join("README.md").is_file(),
                "round {round}: the second create's checkout survives"
            );
            assert!(
                git::list_worktrees(repo.path())
                    .expect("list")
                    .iter()
                    .any(|worktree| worktree.path == second.path),
                "round {round}: the second create's registration survives"
            );
            test_hooks::clear_failed_add_hooks(&dest);
        }
    }

    /// Rolling back a thread's worktree never removes a replacement checkout
    /// that another thread created at the same folder.
    #[test]
    fn a_rollback_removes_only_its_own_checkout() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let first = create_blocking(
            repo.path(),
            &WorktreeRequest::Named("feature/login".into()),
            "first",
            &settings(None),
            data.path(),
            None,
        )
        .expect("first create");
        // The original checkout disappears (an external delete and prune), so
        // the folder is free for another thread.
        std::fs::remove_dir_all(&first.path).expect("remove first");
        let _ = git::run_with_timeout(
            repo.path(),
            ["worktree", "prune", "--expire", "now"],
            CREATE_TIMEOUT,
        );
        let replacement = create_blocking(
            repo.path(),
            &WorktreeRequest::Named("feature-login".into()),
            "replacement",
            &settings(None),
            data.path(),
            None,
        )
        .expect("replacement create");
        assert_eq!(replacement.path, first.path);
        std::fs::write(replacement.path.join("replacement.txt"), "kept\n").expect("marker");

        first.rollback();

        assert!(
            replacement.path.join("replacement.txt").is_file(),
            "the replacement's files are untouched"
        );
        assert!(
            replacement.path.join("README.md").is_file(),
            "the replacement is still a checkout"
        );
        assert!(
            git::list_worktrees(repo.path())
                .expect("list")
                .iter()
                .any(|worktree| worktree.path == replacement.path),
            "the replacement's registration is untouched"
        );
        assert!(
            git::run_with_timeout(
                repo.path(),
                ["rev-parse", "--verify", "refs/heads/feature-login"],
                CREATE_TIMEOUT,
            )
            .is_ok(),
            "the replacement's branch is untouched"
        );
    }

    /// The admin-dir half of the rollback guard: a checkout moved with git keeps
    /// its admin dir name, so a replacement at the old path gets `…1`. Only
    /// comparing the admin dir can tell that replacement from the original;
    /// the owner marker alone still names this rollback.
    #[test]
    fn a_rollback_ignores_a_replacement_under_another_admin_dir() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let first = create_blocking(
            repo.path(),
            &WorktreeRequest::Named("feature/login".into()),
            "first",
            &settings(None),
            data.path(),
            None,
        )
        .expect("first create");
        // Moving a checkout updates its registration in place; its admin dir
        // keeps the old name (`feature-login`) and this create's owner marker.
        let moved = data.path().join("moved");
        std::fs::create_dir_all(&moved).expect("moved");
        let moved_path = moved.join("feature-login");
        run(
            repo.path(),
            &[
                "worktree",
                "move",
                first.path.to_str().expect("path"),
                moved_path.to_str().expect("path"),
            ],
        );
        // Registering a checkout at the old path now needs a different admin
        // dir, so `.git` names `feature-login1` while `feature-login` still
        // names this rollback and holds its marker.
        let replacement = create_blocking(
            repo.path(),
            &WorktreeRequest::Named("feature-login".into()),
            "replacement",
            &settings(None),
            data.path(),
            None,
        )
        .expect("replacement create");
        assert_eq!(replacement.path, first.path);
        let admin = repo.path().join(".git/worktrees/feature-login1");
        assert!(
            admin.is_dir(),
            "the replacement registered under a new admin dir: {}",
            admin.display()
        );
        std::fs::write(replacement.path.join("replacement.txt"), "kept\n").expect("marker");

        first.rollback();

        assert!(
            replacement.path.join("replacement.txt").is_file(),
            "the replacement's files are untouched"
        );
        assert!(
            git::list_worktrees(repo.path())
                .expect("list")
                .iter()
                .any(|worktree| worktree.path == replacement.path),
            "the replacement's registration is untouched"
        );
        assert!(
            git::run_with_timeout(
                repo.path(),
                ["rev-parse", "--verify", "refs/heads/feature-login"],
                CREATE_TIMEOUT,
            )
            .is_ok(),
            "the replacement's branch is untouched"
        );
        assert!(
            moved_path.join("README.md").is_file(),
            "the moved checkout is untouched"
        );
    }

    /// Cleanup removes only the very directory the claim created: a folder
    /// replaced by a different directory before the removal is left alone.
    #[cfg(unix)]
    #[test]
    fn a_failed_add_leaves_a_replacement_directory_alone() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        std::fs::write(repo.path().join(".gitattributes"), "*.md filter=broken\n")
            .expect("attributes");
        run(repo.path(), &["config", "filter.broken.smudge", "false"]);
        run(repo.path(), &["config", "filter.broken.clean", "cat"]);
        run(repo.path(), &["config", "filter.broken.required", "true"]);
        run(repo.path(), &["add", ".gitattributes"]);
        run(repo.path(), &["commit", "-q", "-m", "attributes"]);

        let location = data.path().join("worktrees");
        let project = project_name(repo.path());
        let dest = checkout_path(&location, &project, "broken/add");
        let paused = Arc::new(std::sync::Barrier::new(2));
        let release = Arc::new(std::sync::Barrier::new(2));
        test_hooks::pause_before_cleanup_removal(dest.clone(), paused.clone(), release.clone());

        let settings = settings(None);
        let repo_path = repo.path().to_path_buf();
        let data_path = data.path().to_path_buf();
        let failing_data = data_path.clone();
        let failing_dest = dest.clone();
        let handle = std::thread::spawn(move || {
            create_blocking(
                &repo_path,
                &WorktreeRequest::Named("broken/add".into()),
                "broken",
                &settings,
                &failing_data,
                None,
            )
        });
        paused.wait();
        // Another process put a different directory at the same path in the
        // window before cleanup's recursive removal. Its inode must differ from
        // the one the claim recorded, so build candidates until one does (a
        // freshly freed inode can be handed out again) and move it into place.
        let claimed =
            test_hooks::claim_identity(&failing_dest).expect("the claim recorded its folder");
        let scratch = data_path.join("replacement");
        std::fs::create_dir_all(&scratch).expect("scratch");
        let mut replacement = None;
        let mut keep_alive = Vec::new();
        for attempt in 0..8 {
            let candidate = scratch.join(format!("dir-{attempt}"));
            std::fs::create_dir(&candidate).expect("candidate");
            if dir_identity(&candidate) == Some(claimed) {
                // Hold this one so its inode cannot be reused by the next.
                keep_alive.push(candidate);
            } else {
                replacement = Some(candidate);
                break;
            }
        }
        let replacement = replacement.expect("a directory with a different identity");
        let _ = std::fs::remove_dir_all(&failing_dest);
        std::fs::rename(&replacement, &failing_dest).expect("put the replacement in place");
        std::fs::write(failing_dest.join("new.txt"), "kept\n").expect("replacement file");
        release.wait();
        let result = handle.join().expect("join");
        assert!(result.is_err(), "the failing add is reported: {result:?}");
        assert!(
            failing_dest.join("new.txt").is_file(),
            "cleanup never removes a directory it did not create"
        );
        drop(keep_alive);
        test_hooks::clear_failed_add_hooks(&dest);
    }

    /// A retry of the same named branch that read the branch before the
    /// cleanup waited for the folder still creates it: the cleanup holds the
    /// claim while it deletes the old branch, and the retry re-reads the branch
    /// once it holds the claim.
    #[test]
    fn a_retry_of_the_same_branch_survives_a_racing_rollback() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let location = data.path().join("worktrees");
        let project = project_name(repo.path());
        let dest = checkout_path(&location, &project, "feature/login");
        let first = create_blocking(
            repo.path(),
            &WorktreeRequest::Named("feature/login".into()),
            "first",
            &settings(None),
            data.path(),
            None,
        )
        .expect("first create");
        assert_eq!(first.path, dest);

        let branch_pause = Arc::new(std::sync::Barrier::new(2));
        let branch_release = Arc::new(std::sync::Barrier::new(2));
        test_hooks::pause_before_branch_delete(
            dest.clone(),
            branch_pause.clone(),
            branch_release.clone(),
        );
        let claim_pause = Arc::new(std::sync::Barrier::new(2));
        let claim_release = Arc::new(std::sync::Barrier::new(2));
        test_hooks::pause_before_claim(dest.clone(), claim_pause.clone(), claim_release.clone());

        let repo_path = repo.path().to_path_buf();
        let data_path = data.path().to_path_buf();
        let settings = settings(None);
        let rollback = std::thread::spawn(move || first.rollback());
        // The rollback is between removing the checkout and deleting the
        // branch; it must still hold the claim so no retry can start here.
        branch_pause.wait();
        assert!(
            test_hooks::claim_held(&location, &project, &dest),
            "the rollback holds the folder while it deletes the branch"
        );
        // The retry lists the branch while it still exists, then waits for the
        // claim. It is paused just before taking it.
        let retry = std::thread::spawn(move || {
            create_blocking(
                &repo_path,
                &WorktreeRequest::Named("feature/login".into()),
                "retry",
                &settings,
                &data_path,
                None,
            )
        });
        claim_pause.wait();
        // Let the rollback delete the branch the retry read a moment ago.
        branch_release.wait();
        rollback.join().expect("rollback");
        assert!(
            git::run_with_timeout(
                repo.path(),
                ["rev-parse", "--verify", "refs/heads/feature/login"],
                CREATE_TIMEOUT,
            )
            .is_err(),
            "the rollback removed the old branch"
        );
        claim_release.wait();
        let retry = retry.join().expect("join");
        let retry = retry.unwrap_or_else(|error| panic!("the retry succeeds: {error}"));
        assert_eq!(retry.path, dest);
        assert!(
            retry.path.join("README.md").is_file(),
            "the retry's checkout has its files"
        );
        assert!(
            git::run_with_timeout(
                repo.path(),
                ["rev-parse", "--verify", "refs/heads/feature/login"],
                CREATE_TIMEOUT,
            )
            .is_ok(),
            "the retry recreated the branch it was going to attach"
        );
        test_hooks::clear_failed_add_hooks(&dest);
    }

    /// A tag that shares a branch's name must not hide the branch from the
    /// cleanup: the full ref is checked, and the branch this create made is
    /// deleted even when the tag points at an older commit.
    #[test]
    fn a_tag_with_a_branch_name_does_not_block_cleanup() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        // The tag points at the first commit; the branch this create makes
        // starts at the second one.
        run(repo.path(), &["tag", "release"]);
        std::fs::write(repo.path().join("README.md"), "second\n").expect("second");
        run(repo.path(), &["commit", "-q", "-am", "second"]);
        let created = create_blocking(
            repo.path(),
            &WorktreeRequest::Named("release".into()),
            "release",
            &settings(None),
            data.path(),
            None,
        )
        .expect("the branch is made next to the tag");
        assert!(created.created_branch);

        created.rollback();

        assert!(
            git::run_with_timeout(
                repo.path(),
                ["rev-parse", "--verify", "refs/heads/release"],
                CREATE_TIMEOUT,
            )
            .is_err(),
            "the branch this create made is removed"
        );
        assert!(
            git::run_with_timeout(
                repo.path(),
                ["rev-parse", "--verify", "refs/tags/release"],
                CREATE_TIMEOUT
            )
            .is_ok(),
            "the tag is left alone"
        );
    }

    /// A failing `post-checkout` hook leaves the branch and registration git
    /// made; a failed create removes both, and the empty folder it claimed.
    #[cfg(unix)]
    #[test]
    fn a_failed_post_checkout_hook_leaves_no_branch_or_registration() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let hook = repo.path().join(".git/hooks/post-checkout");
        std::fs::write(&hook, "#!/bin/sh\nexit 1\n").expect("hook");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        }
        let dest = checkout_path(
            &data.path().join("worktrees"),
            &project_name(repo.path()),
            "hook/x",
        );
        let error = create_blocking(
            repo.path(),
            &WorktreeRequest::Named("hook/x".into()),
            "hook",
            &settings(None),
            data.path(),
            None,
        )
        .expect_err("the post-checkout hook fails the add");
        assert!(error.contains("could not create the worktree"), "{error}");
        assert!(
            git::list_worktrees(repo.path()).expect("list").is_empty(),
            "no registration is left behind"
        );
        assert!(
            git::run_with_timeout(
                repo.path(),
                ["rev-parse", "--verify", "refs/heads/hook/x"],
                CREATE_TIMEOUT,
            )
            .is_err(),
            "the branch the failed add made is removed"
        );
        assert!(!dest.exists(), "the claimed folder is removed");
    }

    /// Installs an executable `post-checkout` hook with `body`.
    #[cfg(unix)]
    fn post_checkout_hook(repo: &Path, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        let hook = repo.join(".git/hooks/post-checkout");
        std::fs::write(&hook, format!("#!/bin/sh\n{body}\n")).expect("hook");
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    /// Runs `add` on a thread of its own with `git` as the daemon's git.
    #[cfg(unix)]
    fn adding<'scope, 'env, T: Send + 'scope>(
        scope: &'scope std::thread::Scope<'scope, 'env>,
        git: &Path,
        add: impl FnOnce() -> T + Send + 'scope,
    ) -> std::thread::ScopedJoinHandle<'scope, T> {
        let git = git.to_path_buf();
        scope.spawn(move || git::network_unix_tests::with_git(git, add))
    }

    /// Git writes a worktree's record in steps, and any git that reads it
    /// halfway dies. So no two adds of rein's, a thread's or a subagent's,
    /// are before that point in one repository at once.
    #[cfg(unix)]
    #[test]
    fn worktrees_of_one_repository_are_registered_one_at_a_time() {
        use std::os::unix::fs::PermissionsExt;
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let (busy, both) = (data.path().join("busy"), data.path().join("both"));
        let slow = data.path().join("git-slow");
        std::fs::write(
            &slow,
            format!(
                "#!/bin/sh\ncase \" $* \" in *' worktree add '*)\n\
                 mkdir '{busy}' 2>/dev/null || : > '{both}'\nsleep 0.1\nrmdir '{busy}' 2>/dev/null;;\n\
                 esac\nexec git \"$@\"\n",
                busy = busy.display(),
                both = both.display(),
            ),
        )
        .expect("script");
        std::fs::set_permissions(&slow, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let settings = settings(None);
        std::thread::scope(|scope| {
            let threads = ["one", "two"].map(|branch| {
                let (repo, data, settings) = (repo.path(), data.path(), &settings);
                adding(scope, &slow, move || {
                    let request = WorktreeRequest::Named(branch.into());
                    create_blocking(repo, &request, "task", settings, data, None).map(drop)
                })
            });
            let subagents = ["three", "four"].map(|branch| {
                let (repo, dest) = (repo.path(), data.path().join(branch));
                adding(scope, &slow, move || {
                    crate::subagents::worktree::create(repo, &dest, branch, false)
                })
            });
            for add in threads.into_iter().chain(subagents) {
                add.join().expect("join").expect("added");
            }
        });
        assert!(!both.exists(), "two adds ran at once");
    }

    /// Only the registration is taken in turns: a checkout that hangs in the
    /// project's hook holds up no other worktree of the repository.
    #[cfg(unix)]
    #[test]
    fn a_hung_checkout_holds_up_no_other_worktree() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let (hung, go) = (data.path().join("hung"), data.path().join("go"));
        post_checkout_hook(
            repo.path(),
            &format!(
                "[ \"$(git symbolic-ref --short HEAD)\" = slow ] || exit 0\necho yes > '{}'\n\
                 for _ in $(seq 600); do [ -e '{}' ] && exit 0; sleep 0.1; done\nexit 1",
                hung.display(),
                go.display()
            ),
        );
        std::thread::scope(|scope| {
            let slow = scope.spawn(|| {
                crate::subagents::worktree::create(
                    repo.path(),
                    &data.path().join("slow"),
                    "slow",
                    false,
                )
            });
            wait_for_file(&hung, Duration::from_secs(60));
            let quick = crate::subagents::worktree::create(
                repo.path(),
                &data.path().join("quick"),
                "quick",
                false,
            );
            let still_hung = !slow.is_finished();
            std::fs::write(&go, "").expect("go");
            quick.expect("the second worktree");
            assert!(still_hung, "the second waited for the first");
            slow.join().expect("join").expect("the first worktree");
        });
    }

    /// Waits for a file a hook writes, then reads it.
    #[cfg(unix)]
    fn wait_for_file(path: &Path, limit: Duration) -> String {
        let deadline = std::time::Instant::now() + limit;
        loop {
            if let Ok(text) = std::fs::read_to_string(path)
                && !text.trim().is_empty()
            {
                return text;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "{} never appeared",
                path.display()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Whether the process `pid` still exists.
    #[cfg(unix)]
    fn alive(pid: libc::pid_t) -> bool {
        // SAFETY: signal 0 only checks that the pid exists.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    /// A thread's new worktree is a new one for the project's checkout hook, too,
    /// and its files and rein's mark are there by then.
    #[cfg(unix)]
    #[test]
    fn the_checkout_hook_sees_a_new_worktree() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let log = data.path().join("log");
        post_checkout_hook(
            repo.path(),
            &format!(
                "test -f README.md && test -f \"$(git rev-parse --absolute-git-dir)/rein-owner\" \\\n\
                 && echo \"$1 $3 ${{GIT_DIR-none}}\" >> '{}'",
                log.display()
            ),
        );
        let created = create_blocking(
            repo.path(),
            &WorktreeRequest::Named("new/hook".into()),
            "",
            &settings(None),
            data.path(),
            None,
        );
        created.expect("create").keep();
        let log = std::fs::read_to_string(&log).expect("the hook ran");
        assert_eq!(log, format!("{} 1 none\n", "0".repeat(40)));
    }

    /// The project's post-checkout hook is not one of a create's short steps:
    /// a hook that runs longer than their limit still yields a worktree
    /// (ADR-208, t3code #23802). Fails on a build that bounds the checkout by
    /// the step limit.
    #[cfg(unix)]
    #[test]
    fn a_checkout_hook_slower_than_the_step_limit_still_creates_the_worktree() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let ran = data.path().join("hook-ran");
        post_checkout_hook(
            repo.path(),
            &format!("sleep 2; echo done > '{}'", ran.display()),
        );
        test_hooks::STEP_LIMIT.with(|limit| limit.set(Some(Duration::from_secs(1))));
        let created = create_blocking(
            repo.path(),
            &WorktreeRequest::Named("slow/hook".into()),
            "slow hook",
            &settings(None),
            data.path(),
            None,
        );
        test_hooks::STEP_LIMIT.with(|limit| limit.set(None));
        let created = created.expect("a slow checkout hook finishes");
        assert!(ran.is_file(), "the hook ran to its end");
        assert!(
            created.path.join("README.md").is_file(),
            "the files are there"
        );
        created.keep();
    }

    /// A cancel during the checkout hook ends git and the hook's own
    /// processes, and the create leaves no folder, registration or branch.
    #[cfg(unix)]
    #[test]
    fn a_cancel_during_the_checkout_hook_ends_it_and_leaves_nothing() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let pid_file = data.path().join("hook.pid");
        post_checkout_hook(
            repo.path(),
            &format!("sleep 60 & echo $! > '{}'; wait", pid_file.display()),
        );
        let dest = checkout_path(
            &data.path().join("worktrees"),
            &project_name(repo.path()),
            "cancel/hook",
        );
        let cancel = crate::process_tree::Cancel::new();
        let create = {
            let cancel = cancel.clone();
            let repo = repo.path().to_path_buf();
            let data = data.path().to_path_buf();
            std::thread::spawn(move || {
                create_blocking_cancellable(
                    &repo,
                    &WorktreeRequest::Named("cancel/hook".into()),
                    "cancel",
                    &settings(None),
                    &data,
                    None,
                    WorktreeBase::Head,
                    ProjectWorktreeOptions::default(),
                    None,
                    &cancel,
                )
            })
        };
        let sleeper: libc::pid_t = wait_for_file(&pid_file, Duration::from_secs(30))
            .trim()
            .parse()
            .expect("pid");
        let cancelled_at = std::time::Instant::now();
        cancel.cancel();
        let error = create
            .join()
            .expect("create thread")
            .expect_err("a cancelled create fails");
        assert!(
            cancelled_at.elapsed() < Duration::from_secs(20),
            "the cancel ended the hook at once"
        );
        assert!(error.to_string().contains("was cancelled"), "{error}");
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while alive(sleeper) {
            assert!(
                std::time::Instant::now() < deadline,
                "the hook's process survived"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            git::list_worktrees(repo.path()).expect("list").is_empty(),
            "no registration is left behind"
        );
        assert!(
            !branch_exists(repo.path(), "cancel/hook"),
            "the branch the create made is removed"
        );
        assert!(!dest.exists(), "the folder is removed");
    }

    /// Closing admission (a shutdown) cancels a create still in its checkout
    /// hook, so the shutdown does not wait for as long as the hook runs.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn closing_admission_cancels_a_create_in_its_checkout_hook() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let started = data.path().join("hook.pid");
        post_checkout_hook(
            repo.path(),
            &format!("echo $$ > '{}'; sleep 60", started.display()),
        );
        let creator = Arc::new(WorktreeCreator::new(
            data.path().to_path_buf(),
            Arc::new(crate::worktrees::settings::WorktreeSettingsStore::in_memory()),
        ));
        let admission = creator.admit().expect("admitted");
        let create = {
            let creator = Arc::clone(&creator);
            let repo = repo.path().to_str().expect("utf-8").to_owned();
            tokio::spawn(async move {
                creator
                    .create_for_thread(
                        &repo,
                        &WorktreeRequest::Named("closing/hook".into()),
                        "closing",
                    )
                    .await
            })
        };
        let pid_file = started.clone();
        tokio::task::spawn_blocking(move || wait_for_file(&pid_file, Duration::from_secs(30)))
            .await
            .expect("hook started");
        let closed_at = std::time::Instant::now();
        creator.close_admission();
        let error = tokio::time::timeout(Duration::from_secs(20), create)
            .await
            .expect("the create ended soon after admission closed")
            .expect("task")
            .expect_err("the create was cancelled");
        assert!(error.contains("was cancelled"), "{error}");
        assert!(closed_at.elapsed() < Duration::from_secs(20));
        drop(admission);
        tokio::time::timeout(Duration::from_secs(5), creator.drain_admissions())
            .await
            .expect("drained");
        assert!(
            git::list_worktrees(repo.path()).expect("list").is_empty(),
            "the cancelled create rolled back"
        );
    }

    /// Dropping the `create_for_thread` future (a request nobody waits for
    /// any more) cancels a create still in its checkout hook: the hook ends
    /// and the create rolls back, leaving no folder, registration or branch.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dropping_the_create_future_cancels_and_rolls_back() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let started = data.path().join("hook.pid");
        post_checkout_hook(
            repo.path(),
            &format!("echo $$ > '{}'; sleep 60", started.display()),
        );
        let creator = Arc::new(WorktreeCreator::new(
            data.path().to_path_buf(),
            Arc::new(crate::worktrees::settings::WorktreeSettingsStore::in_memory()),
        ));
        let create = {
            let creator = Arc::clone(&creator);
            let repo = repo.path().to_str().expect("utf-8").to_owned();
            tokio::spawn(async move {
                creator
                    .create_for_thread(
                        &repo,
                        &WorktreeRequest::Named("dropped/hook".into()),
                        "dropped",
                    )
                    .await
            })
        };
        let pid_file = started.clone();
        let hook: libc::pid_t =
            tokio::task::spawn_blocking(move || wait_for_file(&pid_file, Duration::from_secs(30)))
                .await
                .expect("hook started")
                .trim()
                .parse()
                .expect("pid");
        // Aborting the task drops the future mid-await.
        create.abort();
        let _ = create.await;
        let dest = checkout_path(
            &data.path().join("worktrees"),
            &project_name(repo.path()),
            "dropped/hook",
        );
        let repo_path = repo.path().to_path_buf();
        tokio::task::spawn_blocking(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(20);
            // The rollback removes the registration and folder, then the
            // branch it made.
            while alive(hook)
                || !git::list_worktrees(&repo_path).expect("list").is_empty()
                || dest.exists()
                || branch_exists(&repo_path, "dropped/hook")
            {
                assert!(
                    std::time::Instant::now() < deadline,
                    "the dropped create neither ended its hook nor rolled back"
                );
                std::thread::sleep(Duration::from_millis(50));
            }
        })
        .await
        .expect("rolled back");
    }

    /// A cancel during the submodule update ends it (and what it started)
    /// and rolls the create back.
    #[cfg(unix)]
    #[test]
    fn a_cancel_during_the_submodule_update_ends_it_and_leaves_nothing() {
        use std::os::unix::fs::PermissionsExt;
        let (repo, _sub) = repo_with_submodule();
        let data = tempfile::tempdir().expect("data");
        let pid_file = data.path().join("update.pid");
        let wrapper = data.path().join("git");
        std::fs::write(
            &wrapper,
            format!(
                r#"#!/bin/sh
case "$*" in
    *"submodule update"*)
        sleep 60 &
        echo $! > '{}'
        wait
        exit 1
        ;;
esac
exec git "$@"
"#,
                pid_file.display()
            ),
        )
        .expect("wrapper");
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let branch = "cancel/submodules";
        let cancel = crate::process_tree::Cancel::new();
        let create = {
            let cancel = cancel.clone();
            let repo = repo.path().to_path_buf();
            let data = data.path().to_path_buf();
            std::thread::spawn(move || {
                git::network_unix_tests::with_git(wrapper, || {
                    create_blocking_cancellable(
                        &repo,
                        &WorktreeRequest::Named(branch.into()),
                        "cancel",
                        &settings(None),
                        &data,
                        None,
                        WorktreeBase::Head,
                        ProjectWorktreeOptions::default(),
                        None,
                        &cancel,
                    )
                })
            })
        };
        let sleeper: libc::pid_t = wait_for_file(&pid_file, Duration::from_secs(30))
            .trim()
            .parse()
            .expect("pid");
        let cancelled_at = std::time::Instant::now();
        cancel.cancel();
        let error = create
            .join()
            .expect("create thread")
            .expect_err("a cancelled create fails");
        assert!(cancelled_at.elapsed() < Duration::from_secs(20));
        assert!(error.to_string().contains("was cancelled"), "{error}");
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while alive(sleeper) {
            assert!(
                std::time::Instant::now() < deadline,
                "the update's process survived"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!branch_exists(repo.path(), branch));
        assert!(
            !checkout_path(
                &data.path().join("worktrees"),
                &project_name(repo.path()),
                branch
            )
            .exists()
        );
        assert!(git::list_worktrees(repo.path()).expect("list").is_empty());
    }

    /// With a symlinked location git lists the resolved path; the cleanup still
    /// finds and removes the registration and branch it made.
    #[cfg(unix)]
    #[test]
    fn a_symlinked_location_still_cleans_up_a_failed_add() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let real = data.path().join("real");
        std::fs::create_dir(&real).expect("real");
        let link = data.path().join("link");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");
        let hook = repo.path().join(".git/hooks/post-checkout");
        std::fs::write(&hook, "#!/bin/sh\nexit 1\n").expect("hook");
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        }
        let error = create_blocking(
            repo.path(),
            &WorktreeRequest::Named("link/x".into()),
            "symlink",
            &settings(Some(&link)),
            data.path(),
            None,
        )
        .expect_err("the post-checkout hook fails the add");
        assert!(error.contains("could not create the worktree"), "{error}");
        assert!(
            git::list_worktrees(repo.path()).expect("list").is_empty(),
            "the registration is found through the resolved path and removed"
        );
        assert!(
            git::run_with_timeout(
                repo.path(),
                ["rev-parse", "--verify", "refs/heads/link/x"],
                CREATE_TIMEOUT,
            )
            .is_err(),
            "the branch is removed too"
        );
        let dest = real
            .join(project_name(repo.path()))
            .join(folder_name("link/x"));
        assert!(!dest.exists(), "{} is gone", dest.display());
    }

    /// A location inside the main checkout is refused before anything exists.
    #[test]
    fn a_location_inside_the_checkout_is_refused() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let inside = repo.path().join("inside");
        std::fs::create_dir(&inside).expect("inside");
        let error = create_blocking(
            repo.path(),
            &WorktreeRequest::Named("refused/x".into()),
            "inside",
            &settings(Some(&inside)),
            data.path(),
            None,
        )
        .expect_err("a checkout inside the main checkout is refused");
        assert!(error.contains("inside the project checkout"), "{error}");
        assert!(
            !inside.join(project_name(repo.path())).exists(),
            "nothing was created inside the main checkout"
        );
        assert!(
            !git::run_with_timeout(
                repo.path(),
                ["rev-parse", "--verify", "refs/heads/refused/x"],
                CREATE_TIMEOUT
            )
            .is_ok(),
            "no branch was made"
        );
    }

    /// A location that is the project's parent folder puts the checkout
    /// (`<location>/<project>/<branch>`) inside the main checkout, so it is
    /// refused before anything exists.
    #[test]
    fn a_location_that_is_the_projects_parent_is_refused() {
        let root = tempfile::tempdir().expect("root");
        let repo = root.path().join("api");
        std::fs::create_dir(&repo).expect("api");
        init_repo(&repo);
        let data = tempfile::tempdir().expect("data");
        let error = create_blocking(
            &repo,
            &WorktreeRequest::Named("parent/x".into()),
            "parent",
            &settings(Some(root.path())),
            data.path(),
            None,
        )
        .expect_err("the destination is the main checkout");
        assert!(error.contains("inside the project checkout"), "{error}");
        assert!(
            !git::run_with_timeout(
                &repo,
                ["rev-parse", "--verify", "refs/heads/parent/x"],
                CREATE_TIMEOUT
            )
            .is_ok(),
            "no branch was made"
        );
        assert!(
            !root.path().join("api").join("parent-x").exists(),
            "nothing was created inside the main checkout"
        );
    }

    /// A thread can start from a linked worktree, whose main checkout lives
    /// elsewhere. The project folder is named after the main checkout, so a
    /// location holding the main checkout's parent would land the new checkout
    /// in it even though it is nowhere near the workspace.
    #[test]
    fn a_linked_worktree_refuses_a_location_inside_the_main_checkout() {
        let root = tempfile::tempdir().expect("root");
        let main = root.path().join("api");
        std::fs::create_dir(&main).expect("api");
        init_repo(&main);
        let linked = root.path().join("linked");
        run(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature",
                linked.to_str().unwrap(),
            ],
        );
        let data = tempfile::tempdir().expect("data");
        let error = create_blocking(
            &linked,
            &WorktreeRequest::Named("linked/x".into()),
            "linked",
            &settings(Some(root.path())),
            data.path(),
            None,
        )
        .expect_err("the destination is the main checkout, not the linked one");
        assert!(error.contains("inside the project checkout"), "{error}");
        assert!(
            error.contains(&main.to_string_lossy().into_owned()),
            "{error}"
        );
        let dest = main.join(folder_name("linked/x"));
        assert!(
            !dest.exists(),
            "nothing was created inside the main checkout"
        );
        assert!(
            git::run_with_timeout(
                &main,
                ["rev-parse", "--verify", "refs/heads/linked/x"],
                CREATE_TIMEOUT,
            )
            .is_err(),
            "no branch was made"
        );
        assert_eq!(
            git::list_worktrees(&main).expect("list").len(),
            1,
            "the checkout that was already there is still the only one"
        );
    }

    /// A bare repository's worktree has its git directory (the common dir, and
    /// the folder the project is named after) elsewhere. A location holding
    /// that directory would put the new checkout inside it, so it is refused.
    #[test]
    fn a_bare_repository_worktree_refuses_a_location_inside_its_git_directory() {
        let root = tempfile::tempdir().expect("root");
        let source = root.path().join("source");
        std::fs::create_dir(&source).expect("source");
        init_repo(&source);
        let bare = root.path().join("repo.git");
        run(
            root.path(),
            &["clone", "-q", "--bare", "source", "repo.git"],
        );
        let linked = root.path().join("linked");
        run(
            &bare,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature",
                linked.to_str().unwrap(),
            ],
        );
        let data = tempfile::tempdir().expect("data");
        let error = create_blocking(
            &linked,
            &WorktreeRequest::Named("bare/x".into()),
            "bare",
            &settings(Some(root.path())),
            data.path(),
            None,
        )
        .expect_err("the destination is the bare repository's git directory");
        assert!(
            error.contains("inside the bare repository's git directory"),
            "{error}"
        );
        assert!(
            error.contains("choose a folder outside it"),
            "the refusal says what to do: {error}"
        );
        assert!(
            error.contains(&bare.to_string_lossy().into_owned()),
            "{error}"
        );
        let dest = bare.join(folder_name("bare/x"));
        assert!(
            !dest.exists(),
            "nothing was created inside the git directory"
        );
        assert!(
            git::run_with_timeout(
                &bare,
                ["rev-parse", "--verify", "refs/heads/bare/x"],
                CREATE_TIMEOUT,
            )
            .is_err(),
            "no branch was made"
        );
        assert_eq!(
            git::list_worktrees(&bare).expect("list").len(),
            1,
            "the checkout that was already there is still the only one"
        );
    }

    /// A tag that shares a name with a branch must not hide the branch: the
    /// branch is attached, not recreated.
    #[test]
    fn a_tag_with_a_branch_name_does_not_hide_the_branch() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        run(repo.path(), &["branch", "release"]);
        run(repo.path(), &["tag", "release"]);
        let created = create_blocking(
            repo.path(),
            &WorktreeRequest::Named("release".into()),
            "release",
            &settings(None),
            data.path(),
            None,
        )
        .expect("the existing branch is attached");
        assert!(
            !created.created_branch,
            "the branch was seen next to its same-named tag"
        );
        assert!(
            git::run_with_timeout(
                repo.path(),
                ["rev-parse", "--verify", "refs/heads/release"],
                CREATE_TIMEOUT,
            )
            .is_ok(),
            "the existing branch is still there"
        );
    }

    #[test]
    fn invalid_prefix_characters_become_hyphens() {
        assert_eq!(branch_prefix("feat:"), "feat-/");
        assert_eq!(branch_prefix("feat"), "feat/");
        assert_eq!(branch_prefix("feat/"), "feat/");
        assert_eq!(branch_prefix(""), "");
        assert_eq!(branch_prefix("  "), "");
        assert_eq!(branch_prefix("a  b"), "a--b/");
    }

    /// A `--separate-git-dir` repository names its common dir something other
    /// than `.git`, so the main checkout is not found by the common dir's name.
    /// The registration still names it, and a location that holds it must be
    /// refused from a linked worktree of that repository.
    #[test]
    fn a_separate_git_dir_worktree_refuses_a_location_inside_the_main_checkout() {
        let root = tempfile::tempdir().expect("root");
        let main = root.path().join("api");
        std::fs::create_dir(&main).expect("api");
        let gitdir = root.path().join("api.git");
        run(
            root.path(),
            &[
                "init",
                "-q",
                "-b",
                "main",
                "--separate-git-dir",
                gitdir.to_str().unwrap(),
                main.to_str().unwrap(),
            ],
        );
        run(&main, &["config", "user.email", "wt@example.invalid"]);
        run(&main, &["config", "user.name", "worktree test"]);
        std::fs::write(main.join("README.md"), "hello\n").expect("readme");
        run(&main, &["add", "README.md"]);
        run(&main, &["commit", "-q", "-m", "init"]);
        assert_eq!(git::repo_of(&main), None, "the common dir is not `.git`");

        let linked = root.path().join("linked");
        run(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature",
                linked.to_str().unwrap(),
            ],
        );

        let data = tempfile::tempdir().expect("data");
        let error = create_blocking(
            &linked,
            &WorktreeRequest::Named("separate/x".into()),
            "separate",
            &settings(Some(root.path())),
            data.path(),
            None,
        )
        .expect_err("the destination is the separate git dir repository's main checkout");
        assert!(error.contains("inside the project checkout"), "{error}");
        assert!(
            error.contains(&main.to_string_lossy().into_owned()),
            "the refusal names the main checkout: {error}"
        );
        assert!(
            !error.contains("admin-meta") && !error.contains("api.git"),
            "the refusal never names the metadata directory: {error}"
        );
        let dest = main.join(folder_name("separate/x"));
        assert!(
            !dest.exists(),
            "nothing was created inside the main checkout"
        );
        assert!(
            git::run_with_timeout(
                &main,
                ["rev-parse", "--verify", "refs/heads/separate/x"],
                CREATE_TIMEOUT,
            )
            .is_err(),
            "no branch was made"
        );
        assert!(
            git::list_worktrees(&main)
                .expect("list")
                .iter()
                .all(|worktree| worktree.branch.as_deref() != Some("separate/x")),
            "only the linked checkout that was already there is registered"
        );
    }

    /// A linked worktree inside the metadata directory's parent proves nothing
    /// about where the main checkout is: `repo_of` names that parent after the
    /// common dir's `.git`. A location that is an ignored repository inside the
    /// real main checkout must still be refused instead of accepted because the
    /// workspace happens to sit inside the folder git calls the main worktree.
    #[test]
    fn a_linked_worktree_inside_the_metadata_parent_never_proves_the_main_checkout() {
        let root = tempfile::tempdir().expect("root");
        let meta = root.path().join("meta");
        std::fs::create_dir(&meta).expect("meta");
        let main = root.path().join("code").join("api");
        std::fs::create_dir_all(&main).expect("api");
        run(
            root.path(),
            &[
                "init",
                "-q",
                "-b",
                "main",
                "--separate-git-dir",
                meta.join(".git").to_str().unwrap(),
                main.to_str().unwrap(),
            ],
        );
        run(&main, &["config", "user.email", "wt@example.invalid"]);
        run(&main, &["config", "user.name", "worktree test"]);
        std::fs::write(main.join(".gitignore"), "vendor/\n").expect("ignore");
        run(&main, &["add", ".gitignore"]);
        run(&main, &["commit", "-q", "-m", "init"]);
        let workspace = meta.join("wt");
        run(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature",
                workspace.to_str().unwrap(),
            ],
        );
        assert_eq!(
            git::repo_of(&workspace),
            Some(meta.clone()),
            "git names the metadata parent as the main worktree"
        );

        // An ignored repository nested inside the real main checkout keeps the
        // destination's deepest existing ancestor out of this repository, so
        // only the main-checkout proof can refuse the location.
        let nested = main.join("vendor").join("lib");
        std::fs::create_dir_all(&nested).expect("nested repository");
        init_repo(&nested);

        let data = tempfile::tempdir().expect("data");
        let error = create_blocking(
            &workspace,
            &WorktreeRequest::Named("nested/x".into()),
            "nested",
            &settings(Some(&nested)),
            data.path(),
            None,
        )
        .expect_err("the location is inside the real main checkout");
        assert!(
            error.contains("main checkout could not be found"),
            "the refusal says the main checkout is unknown: {error}"
        );
        assert!(
            !nested.join("meta").exists(),
            "nothing was created under the location"
        );
        assert!(
            git::run_with_timeout(
                &main,
                ["rev-parse", "--verify", "refs/heads/nested/x"],
                CREATE_TIMEOUT,
            )
            .is_err(),
            "no branch was made"
        );
    }

    /// A metadata parent proves nothing from a tracked name that resolves
    /// inside a worktree below it. With the metadata dir at `meta/.git`, the
    /// real checkout at `code/api` and a linked worktree at `meta/docs`, the
    /// tracked `docs/README.md` exists as `meta/docs/README.md` — inside the
    /// worktree, not in the metadata parent — so `meta` must not pass as the
    /// main checkout. A create is refused and nothing lands in the real main
    /// checkout.
    #[test]
    fn a_metadata_parent_never_passes_on_a_tracked_path_inside_the_workspace() {
        let root = tempfile::tempdir().expect("root");
        let meta = root.path().join("meta");
        std::fs::create_dir(&meta).expect("meta");
        let main = root.path().join("code").join("api");
        std::fs::create_dir_all(&main).expect("api");
        run(
            root.path(),
            &[
                "init",
                "-q",
                "-b",
                "main",
                "--separate-git-dir",
                meta.join(".git").to_str().unwrap(),
                main.to_str().unwrap(),
            ],
        );
        run(&main, &["config", "user.email", "wt@example.invalid"]);
        run(&main, &["config", "user.name", "worktree test"]);
        std::fs::write(main.join(".gitignore"), "vendor/\n").expect("ignore");
        std::fs::write(main.join("README.md"), "hello\n").expect("readme");
        std::fs::create_dir(main.join("docs")).expect("docs");
        std::fs::write(main.join("docs").join("README.md"), "docs\n").expect("docs readme");
        run(&main, &["add", ".gitignore", "README.md", "docs/README.md"]);
        run(&main, &["commit", "-q", "-m", "init"]);
        let workspace = meta.join("docs");
        run(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "docs",
                workspace.to_str().unwrap(),
            ],
        );
        assert_eq!(
            git::repo_of(&workspace),
            Some(meta.clone()),
            "git names the metadata parent as the main worktree"
        );
        assert!(
            workspace.join("README.md").is_file(),
            "the tracked `docs/README.md` is the workspace's own file"
        );

        // An ignored repository nested inside the real main checkout keeps the
        // destination's deepest existing ancestor out of this repository, so
        // only the main-checkout proof can refuse the location.
        let nested = main.join("vendor").join("lib");
        std::fs::create_dir_all(&nested).expect("nested repository");
        init_repo(&nested);

        let data = tempfile::tempdir().expect("data");
        let error = create_blocking(
            &workspace,
            &WorktreeRequest::Named("nested/x".into()),
            "nested",
            &settings(Some(&nested)),
            data.path(),
            None,
        )
        .expect_err("the location is inside the real main checkout");
        assert!(
            error.contains("main checkout could not be found"),
            "the refusal says the main checkout is unknown: {error}"
        );
        assert!(
            !nested.join("meta").exists(),
            "nothing was created under the location"
        );
        assert!(
            git::run_with_timeout(
                &main,
                ["rev-parse", "--verify", "refs/heads/nested/x"],
                CREATE_TIMEOUT,
            )
            .is_err(),
            "no branch was made"
        );
    }

    /// The same metadata parent proves nothing from a tracked name that
    /// resolves inside *another* registered worktree below it, even when the
    /// workspace itself is elsewhere: with a second linked worktree at
    /// `meta/docs` and the workspace at `elsewhere`, `docs/README.md` is still
    /// that other worktree's file.
    #[test]
    fn a_metadata_parent_never_passes_on_another_worktree_below_it() {
        let root = tempfile::tempdir().expect("root");
        let meta = root.path().join("meta");
        std::fs::create_dir(&meta).expect("meta");
        let main = root.path().join("code").join("api");
        std::fs::create_dir_all(&main).expect("api");
        run(
            root.path(),
            &[
                "init",
                "-q",
                "-b",
                "main",
                "--separate-git-dir",
                meta.join(".git").to_str().unwrap(),
                main.to_str().unwrap(),
            ],
        );
        run(&main, &["config", "user.email", "wt@example.invalid"]);
        run(&main, &["config", "user.name", "worktree test"]);
        std::fs::write(main.join(".gitignore"), "vendor/\n").expect("ignore");
        std::fs::write(main.join("README.md"), "hello\n").expect("readme");
        std::fs::create_dir(main.join("docs")).expect("docs");
        std::fs::write(main.join("docs").join("README.md"), "docs\n").expect("docs readme");
        run(&main, &["add", ".gitignore", "README.md", "docs/README.md"]);
        run(&main, &["commit", "-q", "-m", "init"]);
        let docs = meta.join("docs");
        run(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "docs",
                docs.to_str().unwrap(),
            ],
        );
        let workspace = root.path().join("elsewhere");
        run(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "elsewhere",
                workspace.to_str().unwrap(),
            ],
        );
        assert_eq!(
            git::repo_of(&workspace),
            Some(meta.clone()),
            "git names the metadata parent as the main worktree"
        );

        let nested = main.join("vendor").join("lib");
        std::fs::create_dir_all(&nested).expect("nested repository");
        init_repo(&nested);

        let data = tempfile::tempdir().expect("data");
        let error = create_blocking(
            &workspace,
            &WorktreeRequest::Named("nested/x".into()),
            "nested",
            &settings(Some(&nested)),
            data.path(),
            None,
        )
        .expect_err("the location is inside the real main checkout");
        assert!(
            error.contains("main checkout could not be found"),
            "the refusal says the main checkout is unknown: {error}"
        );
        assert!(
            git::run_with_timeout(
                &main,
                ["rev-parse", "--verify", "refs/heads/nested/x"],
                CREATE_TIMEOUT,
            )
            .is_err(),
            "no branch was made"
        );
    }

    /// A main checkout moved inside one of its own linked worktrees (and
    /// repaired) is still found: the worktree that contains it lends it no
    /// files, so it must not hide the checkout's own tracked files either.
    #[test]
    fn a_main_checkout_inside_its_own_linked_worktree_is_still_found() {
        let root = tempfile::tempdir().expect("root");
        let original = root.path().join("r");
        std::fs::create_dir(&original).expect("r");
        init_repo(&original);
        std::fs::write(original.join(".gitignore"), "sub/\n").expect("ignore");
        run(&original, &["add", ".gitignore"]);
        run(&original, &["commit", "-q", "-m", "ignore sub"]);
        let linked = root.path().join("wt");
        run(
            &original,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "wt",
                linked.to_str().unwrap(),
            ],
        );
        std::fs::create_dir(linked.join("sub")).expect("sub");
        let moved = linked.join("sub").join("repo");
        std::fs::rename(&original, &moved).expect("move the main checkout");
        run(&moved, &["worktree", "repair"]);

        let layout = git::layout(&linked).expect("the moved main checkout is found");
        assert_eq!(
            git::norm(&layout.main),
            git::norm(&moved),
            "the main checkout is the moved folder"
        );
    }

    /// A linked worktree nested inside its own main checkout (`repo/.wt/one`,
    /// the common `.worktrees/` layout) still resolves the real main checkout:
    /// being inside it is not proof enough on its own, but the main checkout
    /// holds a tracked path, so creating a thread checkout from there works.
    #[test]
    fn a_linked_worktree_nested_in_its_own_main_checkout_can_create() {
        let root = tempfile::tempdir().expect("root");
        let main = root.path().join("repo");
        std::fs::create_dir(&main).expect("repo");
        init_repo(&main);
        std::fs::write(main.join(".git").join("info").join("exclude"), ".wt/\n").expect("exclude");
        let workspace = main.join(".wt").join("one");
        run(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "one",
                workspace.to_str().unwrap(),
            ],
        );

        let location = tempfile::tempdir().expect("location");
        let data = tempfile::tempdir().expect("data");
        let created = create_blocking(
            &workspace,
            &WorktreeRequest::Named("nested-ok/x".into()),
            "nested",
            &settings(Some(location.path())),
            data.path(),
            None,
        )
        .expect("a worktree nested in its own main checkout can create");
        // The project folder is named after the real main checkout, which is
        // only known once the main checkout is resolved.
        assert!(
            git::norm(&created.path).starts_with(git::norm(&location.path().join("repo"))),
            "the checkout lands under the main checkout's project folder: {}",
            created.path.display()
        );
    }

    /// A repository whose `HEAD` tree is empty cannot prove its main checkout
    /// from a linked worktree: no tracked path shows which folder holds the
    /// working tree, and a metadata parent has the same `.git` shape. The
    /// location is refused rather than guessed (docs/worktrees.md says so); one
    /// tracked file is the proof that makes the same request work.
    #[test]
    fn an_empty_head_tree_refuses_a_location_until_the_repository_tracks_a_file() {
        let root = tempfile::tempdir().expect("root");
        let main = root.path().join("api");
        std::fs::create_dir(&main).expect("api");
        run(&main, &["init", "-q", "-b", "main"]);
        run(&main, &["config", "user.email", "wt@example.invalid"]);
        run(&main, &["config", "user.name", "worktree test"]);
        run(&main, &["commit", "-q", "--allow-empty", "-m", "init"]);
        let workspace = root.path().join("linked");
        run(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature",
                workspace.to_str().unwrap(),
            ],
        );
        let location = tempfile::tempdir().expect("location");
        let data = tempfile::tempdir().expect("data");

        let error = create_blocking(
            &workspace,
            &WorktreeRequest::Named("empty/x".into()),
            "empty",
            &settings(Some(location.path())),
            data.path(),
            None,
        )
        .expect_err("an empty HEAD tree cannot prove the main checkout");
        assert!(
            error.contains("main checkout could not be found"),
            "the refusal says the main checkout is unknown: {error}"
        );
        assert!(
            !location.path().join("api").exists(),
            "nothing was created under the location"
        );

        std::fs::write(main.join("README.md"), "hello\n").expect("readme");
        run(&main, &["add", "README.md"]);
        run(&main, &["commit", "-q", "-m", "readme"]);
        let created = create_blocking(
            &workspace,
            &WorktreeRequest::Named("empty/x".into()),
            "empty",
            &settings(Some(location.path())),
            data.path(),
            None,
        )
        .expect("the tracked file proves the main checkout");
        assert_eq!(
            created.path,
            checkout_path(location.path(), "api", "empty/x")
        );
        created.keep();
    }

    /// A `--separate-git-dir` repository whose metadata dir sits under an
    /// unrelated parent, seen from a linked worktree, leaves nothing that
    /// proves which folder is the main checkout. rein refuses every location
    /// rather than guess, and never puts a checkout in the real main checkout.
    ///
    /// The metadata dir is tried under its own name and under `.git`: git
    /// reports the parent of a metadata dir called `.git` as the main worktree,
    /// and rein must not believe that either.
    #[test]
    fn an_unprovable_main_checkout_refuses_every_location() {
        refuses_every_location_when_the_main_checkout_cannot_be_proved("admin-meta");
        refuses_every_location_when_the_main_checkout_cannot_be_proved(".git");
    }

    /// [`an_unprovable_main_checkout_refuses_every_location`] for one metadata
    /// directory name.
    fn refuses_every_location_when_the_main_checkout_cannot_be_proved(metadata: &str) {
        let root = tempfile::tempdir().expect("root");
        let meta = root.path().join("meta");
        std::fs::create_dir(&meta).expect("meta");
        let main = root.path().join("code").join("api");
        std::fs::create_dir_all(&main).expect("api");
        let gitdir = meta.join(metadata);
        run(
            root.path(),
            &[
                "init",
                "-q",
                "-b",
                "main",
                "--separate-git-dir",
                gitdir.to_str().unwrap(),
                main.to_str().unwrap(),
            ],
        );
        run(&main, &["config", "user.email", "wt@example.invalid"]);
        run(&main, &["config", "user.name", "worktree test"]);
        std::fs::write(main.join("README.md"), "hello\n").expect("readme");
        run(&main, &["add", "README.md"]);
        run(&main, &["commit", "-q", "-m", "init"]);
        let linked = root.path().join("code").join("linked");
        run(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature",
                linked.to_str().unwrap(),
            ],
        );
        if metadata == ".git" {
            assert_eq!(
                git::repo_of(&linked),
                Some(meta.clone()),
                "git names the metadata dir's parent as the main worktree"
            );
        }

        let data = tempfile::tempdir().expect("data");
        let locations = [main.clone(), main.join("nested")];
        for location in &locations {
            let error = create_blocking(
                &linked,
                &WorktreeRequest::Named("guessed/x".into()),
                "guessed",
                &settings(Some(location)),
                data.path(),
                None,
            )
            .expect_err("the main checkout cannot be proved");
            assert!(
                error.contains("main checkout could not be found"),
                "the refusal says the main checkout is unknown: {error}"
            );
            assert!(
                !error.contains(metadata) && !error.contains("api.git"),
                "the refusal never names the metadata directory: {error}"
            );
            assert!(
                !main.join(folder_name("guessed/x")).exists()
                    && !linked.join(folder_name("guessed/x")).exists(),
                "no checkout was made inside the main checkout or the workspace"
            );
        }
        assert!(
            git::run_with_timeout(
                &main,
                ["rev-parse", "--verify", "refs/heads/guessed/x"],
                CREATE_TIMEOUT,
            )
            .is_err(),
            "no branch was made"
        );
        assert!(
            git::list_worktrees(&main)
                .expect("list")
                .iter()
                .all(|worktree| worktree.branch.as_deref() != Some("guessed/x")),
            "only the linked checkout that was already there is registered"
        );
    }

    /// A checkout of the same repository that git no longer registers is still
    /// refused as a location: the deepest existing folder is asked for its
    /// common dir, which is this repository's.
    #[test]
    fn an_unregistered_checkouts_folder_is_still_refused_as_a_location() {
        let root = tempfile::tempdir().expect("root");
        let main = root.path().join("api");
        std::fs::create_dir(&main).expect("api");
        init_repo(&main);
        let stale = root.path().join("stale");
        run(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "unlisted",
                stale.to_str().unwrap(),
            ],
        );
        // Deleting the admin entry's `gitdir` is what makes git stop listing
        // a registration whose checkout is still a working tree.
        let admin = worktree_gitdir(&stale).expect("admin dir");
        std::fs::remove_file(admin.join("gitdir")).expect("remove gitdir");
        assert!(
            git::list_worktrees(&main).expect("list").is_empty(),
            "git no longer lists the checkout"
        );

        let data = tempfile::tempdir().expect("data");
        let error = create_blocking(
            &main,
            &WorktreeRequest::Named("guessed/x".into()),
            "guessed",
            &settings(Some(&stale)),
            data.path(),
            None,
        )
        .expect_err("the destination is a working tree of the same repository");
        assert!(error.contains("inside the project checkout"), "{error}");
        assert!(
            error.contains(&stale.to_string_lossy().into_owned()),
            "the refusal names the checkout: {error}"
        );
        assert!(
            !stale
                .join(project_name(&main))
                .join(folder_name("guessed/x"))
                .exists(),
            "no checkout was made inside the unregistered checkout"
        );
    }

    /// The folder a location holds for a project is named from the same layout
    /// the refusal check used, so a create from a linked worktree makes its
    /// checkout under the main checkout's name and nowhere else.
    #[test]
    fn a_linked_worktree_creates_under_the_main_checkouts_project_folder() {
        let root = tempfile::tempdir().expect("root");
        let main = root.path().join("api");
        std::fs::create_dir(&main).expect("api");
        init_repo(&main);
        let linked = root.path().join("linked");
        run(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature",
                linked.to_str().unwrap(),
            ],
        );
        let location = root.path().join("checkouts");
        let data = tempfile::tempdir().expect("data");
        let created = create_blocking(
            &linked,
            &WorktreeRequest::Named("layout/x".into()),
            "layout",
            &settings(Some(&location)),
            data.path(),
            None,
        )
        .expect("create");
        assert_eq!(
            created.path,
            location.join("api").join(folder_name("layout/x")),
            "the checkout is in the checked project folder"
        );
        assert!(
            !location.join("linked").exists(),
            "nothing was created under the workspace's own folder name"
        );
    }

    /// A submodule's common dir lives under its superproject, so the main
    /// checkout is not found by the common dir's name either. Its registration
    /// names it, and a location that holds it must be refused from a linked
    /// worktree of the submodule.
    #[test]
    fn a_submodule_worktree_refuses_a_location_inside_its_main_checkout() {
        let root = tempfile::tempdir().expect("root");
        let source = root.path().join("source");
        std::fs::create_dir(&source).expect("source");
        init_repo(&source);
        let host = root.path().join("host");
        std::fs::create_dir(&host).expect("host");
        init_repo(&host);
        run(
            &host,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-q",
                source.to_str().unwrap(),
                "sub",
            ],
        );
        run(&host, &["commit", "-q", "-m", "add a submodule"]);

        let sub = host.join("sub");
        let linked = root.path().join("linked");
        run(
            &sub,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature",
                linked.to_str().unwrap(),
            ],
        );
        assert_eq!(git::repo_of(&linked), None, "the common dir is not `.git`");

        let data = tempfile::tempdir().expect("data");
        let error = create_blocking(
            &linked,
            &WorktreeRequest::Named("submodule/x".into()),
            "submodule",
            &settings(Some(host.as_path())),
            data.path(),
            None,
        )
        .expect_err("the destination is the submodule's main checkout");
        assert!(error.contains("inside the project checkout"), "{error}");
        assert!(
            error.contains(&sub.to_string_lossy().into_owned()),
            "the refusal names the submodule checkout: {error}"
        );
        let dest = sub.join(folder_name("submodule/x"));
        assert!(
            !dest.exists(),
            "nothing was created inside the submodule checkout"
        );
        assert!(
            git::run_with_timeout(
                &sub,
                ["rev-parse", "--verify", "refs/heads/submodule/x"],
                CREATE_TIMEOUT,
            )
            .is_err(),
            "no branch was made"
        );
        assert!(
            git::list_worktrees(&sub)
                .expect("list")
                .iter()
                .all(|worktree| worktree.branch.as_deref() != Some("submodule/x")),
            "only the linked checkout that was already there is registered"
        );
    }

    /// A location inside a sibling linked worktree puts the new checkout in a
    /// working tree that belongs to another thread, so it is refused as well.
    #[test]
    fn a_location_inside_a_sibling_worktree_is_refused() {
        let root = tempfile::tempdir().expect("root");
        let main = root.path().join("api");
        std::fs::create_dir(&main).expect("api");
        init_repo(&main);
        let sibling = root.path().join("feature");
        run(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature",
                sibling.to_str().unwrap(),
            ],
        );
        let data = tempfile::tempdir().expect("data");
        let error = create_blocking(
            &main,
            &WorktreeRequest::Named("sibling/x".into()),
            "sibling",
            &settings(Some(&sibling)),
            data.path(),
            None,
        )
        .expect_err("the destination is inside another worktree");
        assert!(error.contains("another worktree"), "{error}");
        assert!(
            error.contains(&sibling.to_string_lossy().into_owned()),
            "the refusal names the sibling: {error}"
        );
        let dest = sibling
            .join(project_name(&main))
            .join(folder_name("sibling/x"));
        assert!(!dest.exists(), "nothing was created inside the sibling");
        assert!(
            git::run_with_timeout(
                &main,
                ["rev-parse", "--verify", "refs/heads/sibling/x"],
                CREATE_TIMEOUT,
            )
            .is_err(),
            "no branch was made"
        );
        assert_eq!(
            git::list_worktrees(&main).expect("list").len(),
            1,
            "the sibling is still the only linked checkout"
        );
    }

    /// A create that never reaches its thread leaves a record; the next startup
    /// removes the checkout, its registration and the branch rein made.
    #[test]
    fn an_interrupted_create_is_swept_before_the_next_start() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let created = create_blocking(
            repo.path(),
            &WorktreeRequest::Named("interrupted/x".into()),
            "interrupted",
            &settings(None),
            data.path(),
            None,
        )
        .expect("create");
        assert!(created.path.is_dir());
        assert!(
            data.path().join("worktrees-pending").is_dir(),
            "the create wrote a recovery record"
        );

        let swept = sweep_pending(data.path(), &[]);
        assert_eq!(swept, vec![created.path.clone()]);
        assert!(!created.path.exists(), "the checkout is gone");
        assert!(
            git::list_worktrees(repo.path()).expect("list").is_empty(),
            "the registration is gone"
        );
        assert!(
            git::run_with_timeout(
                repo.path(),
                ["rev-parse", "--verify", "refs/heads/interrupted/x"],
                CREATE_TIMEOUT,
            )
            .is_err(),
            "the branch this create made is gone"
        );
    }

    /// Holds `branch`'s deletion closed, as a crash between the checkout's
    /// removal and `git branch -D` would.
    fn block_branch_delete(repo: &Path, branch: &str) -> PathBuf {
        let lock = repo
            .join(".git")
            .join("refs")
            .join("heads")
            .join(format!("{branch}.lock"));
        std::fs::create_dir_all(lock.parent().expect("ref folder")).expect("ref folder");
        std::fs::write(&lock, b"").expect("ref lock");
        lock
    }

    /// The checkout is removed, then the process dies before its branch is
    /// deleted. The record is the proof at the next startup: it deletes the
    /// branch this create made and retires itself.
    #[test]
    fn a_removed_checkout_with_its_branch_pending_is_finished_at_the_next_start() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let created = create_blocking(
            repo.path(),
            &WorktreeRequest::Named("crashed/x".into()),
            "crashed",
            &settings(None),
            data.path(),
            None,
        )
        .expect("create");
        let lock = block_branch_delete(repo.path(), "crashed/x");
        assert!(!created.rollback(), "the branch step could not finish yet");
        assert!(!created.path.exists(), "the checkout was removed");
        assert!(
            std::fs::read_dir(data.path().join("worktrees-pending"))
                .expect("pending dir")
                .next()
                .is_some(),
            "the record stays until the branch is gone"
        );

        std::fs::remove_file(&lock).expect("unblock the branch");
        let swept = sweep_pending(data.path(), &[]);
        assert_eq!(
            swept,
            vec![created.path.clone()],
            "the next startup deletes the branch"
        );
        assert!(
            git::run_with_timeout(
                repo.path(),
                ["rev-parse", "--verify", "refs/heads/crashed/x"],
                CREATE_TIMEOUT,
            )
            .is_err(),
            "the branch this create made is gone"
        );
        assert!(
            std::fs::read_dir(data.path().join("worktrees-pending"))
                .expect("pending dir")
                .next()
                .is_none(),
            "the record is retired"
        );
    }

    /// A checkout folder deleted by hand leaves its registration and marker
    /// behind. The admin dir alone then proves ownership, and the next start
    /// finishes the removal (git accepts a registration whose folder is gone)
    /// and deletes the branch rein made.
    #[test]
    fn a_deleted_checkout_folder_with_its_registration_is_finished_at_the_next_start() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let created = create_blocking(
            repo.path(),
            &WorktreeRequest::Named("deleted/x".into()),
            "deleted",
            &settings(None),
            data.path(),
            None,
        )
        .expect("create");
        std::fs::remove_dir_all(&created.path).expect("remove the checkout folder");
        assert_eq!(
            git::list_worktrees(repo.path()).expect("list").len(),
            1,
            "the registration is still there"
        );

        let swept = sweep_pending(data.path(), &[]);
        assert_eq!(swept, vec![created.path.clone()]);
        assert!(
            git::list_worktrees(repo.path()).expect("list").is_empty(),
            "the registration is gone"
        );
        assert!(
            git::run_with_timeout(
                repo.path(),
                ["rev-parse", "--verify", "refs/heads/deleted/x"],
                CREATE_TIMEOUT,
            )
            .is_err(),
            "the branch this create made is gone"
        );
        assert!(
            std::fs::read_dir(data.path().join("worktrees-pending"))
                .expect("pending dir")
                .next()
                .is_none(),
            "the record is retired"
        );
    }

    /// A kill between `git worktree remove` and the progress write leaves a
    /// record that still says the checkout exists. The "removing" mark written
    /// before the removal is what lets the next start delete the branch
    /// instead of retiring the record and leaking it.
    #[test]
    fn a_removal_marked_before_git_runs_finishes_the_branch_at_the_next_start() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let created = create_blocking(
            repo.path(),
            &WorktreeRequest::Named("unsaved/x".into()),
            "unsaved",
            &settings(None),
            data.path(),
            None,
        )
        .expect("create");
        run(
            repo.path(),
            &[
                "worktree",
                "remove",
                "--force",
                created.path.to_str().unwrap(),
            ],
        );
        let pending = data.path().join("worktrees-pending");
        let record_file = std::fs::read_dir(&pending)
            .expect("pending dir")
            .next()
            .expect("a record")
            .expect("record entry")
            .path();
        let mut record: PendingRecord =
            serde_json::from_slice(&std::fs::read(&record_file).expect("read the record"))
                .expect("parse the record");
        assert!(record.admin.is_some(), "the create recorded its admin dir");
        // The state a kill after the removal, before the progress write, leaves.
        record.removing = true;
        record.checkout_removed = false;
        record.branch_removed = false;
        write_pending_record(&record_file, &record).expect("record");
        assert!(
            git::run_with_timeout(
                repo.path(),
                ["rev-parse", "--verify", "refs/heads/unsaved/x"],
                CREATE_TIMEOUT,
            )
            .is_ok(),
            "the branch is still there when the process dies"
        );

        let swept = sweep_pending(data.path(), &[]);
        assert_eq!(swept, vec![created.path.clone()]);
        assert!(
            git::run_with_timeout(
                repo.path(),
                ["rev-parse", "--verify", "refs/heads/unsaved/x"],
                CREATE_TIMEOUT,
            )
            .is_err(),
            "the next start deletes the branch this create made"
        );
        assert!(
            std::fs::read_dir(&pending)
                .expect("pending dir")
                .next()
                .is_none(),
            "the record is retired"
        );
    }

    /// A create killed before it registered anything leaves a record proved only
    /// by the claim token. With no admin dir and an empty destination, the next
    /// start finishes it: the branch rein made and the empty folder are removed,
    /// and the record is retired instead of retrying forever.
    #[test]
    fn a_claim_proven_record_without_a_registration_finishes_at_the_next_start() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let created = create_blocking(
            repo.path(),
            &WorktreeRequest::Named("claimonly/x".into()),
            "claim only",
            &settings(None),
            data.path(),
            None,
        )
        .expect("create");
        // What a kill inside a failed add's cleanup leaves: no registration and
        // no checkout, but an empty folder and a claim that names the create.
        run(
            repo.path(),
            &[
                "worktree",
                "remove",
                "--force",
                created.path.to_str().unwrap(),
            ],
        );
        std::fs::create_dir(&created.path).expect("empty destination");
        let pending = data.path().join("worktrees-pending");
        let record_file = std::fs::read_dir(&pending)
            .expect("pending dir")
            .next()
            .expect("a record")
            .expect("record entry")
            .path();
        let mut record: PendingRecord =
            serde_json::from_slice(&std::fs::read(&record_file).expect("read the record"))
                .expect("parse the record");
        assert!(
            claim_names_owner(&record.path, &record.owner),
            "the claim proves this create made the folder"
        );
        record.admin = None;
        record.removing = false;
        record.checkout_removed = false;
        record.branch_removed = false;
        write_pending_record(&record_file, &record).expect("record");

        let swept = sweep_pending(data.path(), &[]);
        assert_eq!(
            swept,
            vec![created.path.clone()],
            "the branch deletion is real work"
        );
        assert!(!created.path.exists(), "the empty destination is removed");
        assert!(
            git::run_with_timeout(
                repo.path(),
                ["rev-parse", "--verify", "refs/heads/claimonly/x"],
                CREATE_TIMEOUT,
            )
            .is_err(),
            "the branch this create made is deleted"
        );
        assert!(
            std::fs::read_dir(&pending)
                .expect("pending dir")
                .next()
                .is_none(),
            "the record is retired"
        );
    }

    /// The owner token written into the destination's claim before
    /// `git worktree add` says which create used the folder last, so it must name
    /// the create's record.
    #[test]
    fn a_create_writes_its_owner_into_the_destination_claim() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let created = create_blocking(
            repo.path(),
            &WorktreeRequest::Named("claimed/x".into()),
            "claimed",
            &settings(None),
            data.path(),
            None,
        )
        .expect("create");
        let record = created.record.as_ref().expect("a recovery record");
        let folder = created.path.parent().expect("project folder");
        let location = folder.parent().expect("location");
        let project = folder
            .file_name()
            .expect("project name")
            .to_str()
            .expect("utf-8 project name");
        let claim = claim_path(location, project, &created.path);
        assert_eq!(
            std::fs::read_to_string(&claim)
                .expect("the claim file")
                .trim(),
            record.data.owner,
            "the claim names the create that owns the folder"
        );
        created.keep();
    }

    /// The record marks the removal and names the admin dir before git runs, so
    /// a kill between `git worktree remove` and the progress write still lets the
    /// next start finish the branch step instead of retiring the record.
    #[test]
    fn a_rollback_records_the_removal_and_admin_before_git_removes_the_checkout() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let mut created = create_blocking(
            repo.path(),
            &WorktreeRequest::Named("marked/x".into()),
            "marked",
            &settings(None),
            data.path(),
            None,
        )
        .expect("create");
        let admin = created.registration.clone().expect("a registration");
        let record = created.record.as_mut().expect("a recovery record");
        // Drop the admin from the record file, so only the removal write can
        // put it back before git acts.
        record.data.admin = None;
        let record_path = record.path.clone();
        write_pending_record(&record_path, &record.data).expect("record without an admin");

        let paused = std::sync::Arc::new(std::sync::Barrier::new(2));
        let release = std::sync::Arc::new(std::sync::Barrier::new(2));
        test_hooks::pause_before_cleanup_removal(
            created.path.clone(),
            paused.clone(),
            release.clone(),
        );
        let path = created.path.clone();
        let handle = std::thread::spawn(move || created.rollback());
        paused.wait();
        let record: PendingRecord =
            serde_json::from_slice(&std::fs::read(&record_path).expect("read the record"))
                .expect("parse the record");
        assert!(record.removing, "the removal is marked before git runs");
        assert_eq!(
            record.admin.as_deref(),
            Some(admin.as_path()),
            "the record names the admin dir git is about to remove"
        );
        release.wait();
        assert!(handle.join().expect("join"), "the rollback finishes");
        test_hooks::clear_failed_add_hooks(&path);
        assert!(!path.exists(), "the checkout is removed");
    }

    /// A branch deletion that fails keeps the record and the branch for a later
    /// retry; the sweep reports only what it actually removed.
    #[test]
    fn a_failed_branch_delete_is_retried_on_a_later_start() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let created = create_blocking(
            repo.path(),
            &WorktreeRequest::Named("blocked/x".into()),
            "blocked",
            &settings(None),
            data.path(),
            None,
        )
        .expect("create");
        let lock = block_branch_delete(repo.path(), "blocked/x");

        let swept = sweep_pending(data.path(), &[]);
        assert_eq!(
            swept,
            vec![created.path.clone()],
            "the checkout removal is real work"
        );
        assert!(!created.path.exists(), "the checkout is gone");
        assert!(
            git::run_with_timeout(
                repo.path(),
                ["rev-parse", "--verify", "refs/heads/blocked/x"],
                CREATE_TIMEOUT,
            )
            .is_ok(),
            "the branch is kept while it cannot be deleted"
        );
        assert!(
            std::fs::read_dir(data.path().join("worktrees-pending"))
                .expect("pending dir")
                .next()
                .is_some(),
            "the record is kept for the next startup"
        );

        std::fs::remove_file(&lock).expect("unblock the branch");
        let swept = sweep_pending(data.path(), &[]);
        assert_eq!(swept, vec![created.path.clone()], "the branch is deleted");
        assert!(
            git::run_with_timeout(
                repo.path(),
                ["rev-parse", "--verify", "refs/heads/blocked/x"],
                CREATE_TIMEOUT,
            )
            .is_err(),
            "the retried startup deletes the branch"
        );
        assert!(
            std::fs::read_dir(data.path().join("worktrees-pending"))
                .expect("pending dir")
                .next()
                .is_none(),
            "the record is retired"
        );
    }

    #[test]
    fn a_missing_empty_or_temporary_only_inventory_needs_no_workspace_reads() {
        let data = tempfile::tempdir().unwrap();
        let dir = pending_dir(data.path());
        assert!(!has_pending_creates(data.path()));
        std::fs::create_dir(&dir).unwrap();
        assert!(!has_pending_creates(data.path()));
        std::fs::write(dir.join("staged.tmp"), "").unwrap();
        assert!(!has_pending_creates(data.path()));
        std::fs::write(dir.join("pending.json"), "{}").unwrap();
        assert!(has_pending_creates(data.path()));
    }

    /// A record with nothing left to remove is retired silently: it is not
    /// reported as a checkout that was swept.
    #[test]
    fn a_record_with_nothing_left_to_remove_is_not_reported_as_swept() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let path = data.path().join("checkouts").join("api").join("gone-x");
        let record = PendingRecord {
            repo: repo.path().to_path_buf(),
            path: path.clone(),
            branch: "gone/x".into(),
            created_branch: true,
            head: None,
            owner: "already-cleaned".into(),
            admin: None,
            removing: false,
            checkout_removed: true,
            branch_removed: true,
            left: false,
            child: false,
        };
        std::fs::create_dir_all(data.path().join("worktrees-pending")).expect("pending dir");
        write_pending_record(
            &data.path().join("worktrees-pending").join("done.json"),
            &record,
        )
        .expect("record");

        assert!(
            sweep_pending(data.path(), &[]).is_empty(),
            "nothing was removed"
        );
        assert!(
            std::fs::read_dir(data.path().join("worktrees-pending"))
                .expect("pending dir")
                .next()
                .is_none(),
            "the finished record is retired"
        );
    }

    /// A worktree rein did not make is never removed, even when a recovery
    /// record happens to name its path: the owner marker does not match.
    #[test]
    fn a_worktree_rein_did_not_make_survives_the_sweep() {
        let root = tempfile::tempdir().expect("root");
        let main = root.path().join("api");
        std::fs::create_dir(&main).expect("api");
        init_repo(&main);
        let user = root.path().join("user-worktree");
        run(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "mine",
                user.to_str().unwrap(),
            ],
        );
        let data = tempfile::tempdir().expect("data");
        let record = PendingRecord {
            repo: main.clone(),
            path: user.clone(),
            branch: "mine".into(),
            created_branch: false,
            head: None,
            owner: "not-reins-owner".into(),
            admin: None,
            removing: false,
            checkout_removed: false,
            branch_removed: true,
            left: false,
            child: false,
        };
        std::fs::create_dir_all(data.path().join("worktrees-pending")).expect("pending dir");
        write_pending_record(
            &data.path().join("worktrees-pending").join("user.json"),
            &record,
        )
        .expect("record");

        sweep_pending(data.path(), &[]);
        assert!(user.is_dir(), "the user's checkout is left alone");
        assert_eq!(
            git::list_worktrees(&main).expect("list").len(),
            1,
            "its registration is left alone"
        );
        assert!(
            git::run_with_timeout(
                &main,
                ["rev-parse", "--verify", "refs/heads/mine"],
                CREATE_TIMEOUT,
            )
            .is_ok(),
            "its branch is left alone"
        );
    }

    /// A record whose checkout a thread now uses is finished, not swept: the
    /// thread owns it, so both stay.
    #[test]
    fn an_in_use_worktree_survives_the_sweep() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let created = create_blocking(
            repo.path(),
            &WorktreeRequest::Named("in-use/x".into()),
            "in use",
            &settings(None),
            data.path(),
            None,
        )
        .expect("create");

        let in_use = vec![created.path.to_string_lossy().into_owned()];
        assert!(sweep_pending(data.path(), &in_use).is_empty());
        assert!(created.path.is_dir(), "the thread's checkout stays");
        assert_eq!(
            git::list_worktrees(repo.path()).expect("list").len(),
            1,
            "its registration stays"
        );
        assert!(
            git::run_with_timeout(
                repo.path(),
                ["rev-parse", "--verify", "refs/heads/in-use/x"],
                CREATE_TIMEOUT,
            )
            .is_ok(),
            "its branch stays"
        );
        assert!(
            std::fs::read_dir(data.path().join("worktrees-pending"))
                .expect("pending dir")
                .next()
                .is_none(),
            "the recovered record is gone"
        );
    }

    /// A thread that happens to work in a parent folder does not own a pending
    /// checkout inside it. Only the checkout itself, or a folder inside it, is
    /// "in use".
    #[test]
    fn a_thread_opened_at_a_parent_folder_does_not_protect_a_pending_checkout() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let created = create_blocking(
            repo.path(),
            &WorktreeRequest::Named("in-use/parent".into()),
            "in use",
            &settings(None),
            data.path(),
            None,
        )
        .expect("create");
        let project_dir = created.path.parent().expect("project folder");
        let location = project_dir.parent().expect("location");
        let above = vec![location.to_string_lossy().into_owned()];

        let swept = sweep_pending(data.path(), &above);
        assert_eq!(swept, vec![created.path.clone()]);
        assert!(
            !created.path.exists(),
            "the checkout was not mistaken for the thread's own"
        );
    }

    /// A thread whose workspace is inside a pending checkout does protect it.
    #[test]
    fn a_thread_inside_a_pending_checkout_protects_it() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let created = create_blocking(
            repo.path(),
            &WorktreeRequest::Named("in-use/inside".into()),
            "in use",
            &settings(None),
            data.path(),
            None,
        )
        .expect("create");
        let inside = created.path.join("src");
        std::fs::create_dir(&inside).expect("src");
        let in_use = vec![inside.to_string_lossy().into_owned()];

        assert!(sweep_pending(data.path(), &in_use).is_empty());
        assert!(created.path.is_dir(), "the thread's checkout stays");
    }

    /// A shutdown rolls back every create no thread adopted before it returns.
    #[tokio::test]
    async fn shutdown_rolls_back_every_create_no_thread_kept() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let creator = WorktreeCreator::new(
            data.path().to_path_buf(),
            Arc::new(crate::worktrees::settings::WorktreeSettingsStore::in_memory()),
        );
        let created = creator
            .create_for_thread(
                repo.path().to_str().unwrap(),
                &WorktreeRequest::Named("shutdown/x".into()),
                "shutdown",
            )
            .await
            .expect("create");
        assert!(created.path.is_dir());
        assert_eq!(
            git::list_worktrees(repo.path()).expect("list").len(),
            1,
            "the checkout exists before shutdown"
        );

        creator.shutdown(&[]).await;
        assert!(!created.path.exists(), "the checkout is rolled back");
        assert!(
            git::list_worktrees(repo.path()).expect("list").is_empty(),
            "the registration is rolled back"
        );
        assert!(
            git::run_with_timeout(
                repo.path(),
                ["rev-parse", "--verify", "refs/heads/shutdown/x"],
                CREATE_TIMEOUT,
            )
            .is_err(),
            "the branch this create made is rolled back"
        );
    }

    /// A thread working above a create's folder is not "in use" for it: the
    /// create is still rolled back at shutdown.
    #[tokio::test]
    async fn shutdown_rolls_back_a_create_below_a_threads_folder() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let creator = WorktreeCreator::new(
            data.path().to_path_buf(),
            Arc::new(crate::worktrees::settings::WorktreeSettingsStore::in_memory()),
        );
        let created = creator
            .create_for_thread(
                repo.path().to_str().unwrap(),
                &WorktreeRequest::Named("shutdown/below".into()),
                "shutdown",
            )
            .await
            .expect("create");
        let project_dir = created.path.parent().expect("project folder");
        let location = project_dir.parent().expect("location");
        let above = vec![location.to_string_lossy().into_owned()];

        creator.shutdown(&above).await;
        assert!(
            !created.path.exists(),
            "a parent folder is not the thread's own checkout"
        );
    }

    /// A checkout its thread kept is not rolled back by a later shutdown.
    #[tokio::test]
    async fn shutdown_leaves_a_create_its_thread_kept() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let creator = WorktreeCreator::new(
            data.path().to_path_buf(),
            Arc::new(crate::worktrees::settings::WorktreeSettingsStore::in_memory()),
        );
        let created = creator
            .create_for_thread(
                repo.path().to_str().unwrap(),
                &WorktreeRequest::Named("kept/x".into()),
                "kept",
            )
            .await
            .expect("create");
        created.keep();

        creator.shutdown(&[]).await;
        assert!(created.path.is_dir(), "the thread's checkout stays");
        assert_eq!(
            git::list_worktrees(repo.path()).expect("list").len(),
            1,
            "its registration stays"
        );
        assert!(
            git::run_with_timeout(
                repo.path(),
                ["rev-parse", "--verify", "refs/heads/kept/x"],
                CREATE_TIMEOUT,
            )
            .is_ok(),
            "its branch stays"
        );
        assert!(
            std::fs::read_dir(data.path().join("worktrees-pending"))
                .expect("pending dir")
                .next()
                .is_none(),
            "its recovery record is gone"
        );
    }

    /// Recovery cleans only the registration it proved it made. A user
    /// worktree that was moved by hand is stale to git, but its registration
    /// must survive another create's rollback.
    #[test]
    fn a_moved_user_worktree_keeps_its_registration_after_recovery() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let user = data.path().join("user-worktree");
        run(
            repo.path(),
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "mine",
                user.to_str().expect("path"),
            ],
        );
        let moved = data.path().join("moved-user-worktree");
        std::fs::rename(&user, &moved).expect("move the user worktree");

        let created = create_blocking(
            repo.path(),
            &WorktreeRequest::Named("rein/other".into()),
            "other",
            &settings(None),
            data.path(),
            None,
        )
        .expect("create");
        assert!(created.rollback(), "the rein create is cleaned up");

        let registrations = git::registrations(repo.path()).expect("registrations");
        assert!(
            registrations
                .iter()
                .any(|registration| registration.branch() == Some("mine")),
            "the moved user worktree still has its registration"
        );
    }

    /// A replacement registered at the same path after the first identity
    /// check survives the rollback.
    #[test]
    fn a_replacement_after_verification_survives_the_rollback() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let first = create_blocking(
            repo.path(),
            &WorktreeRequest::Named("race/x".into()),
            "first",
            &settings(None),
            data.path(),
            None,
        )
        .expect("create");
        let dest = first.path.clone();
        let paused = Arc::new(std::sync::Barrier::new(2));
        let release = Arc::new(std::sync::Barrier::new(2));
        test_hooks::pause_before_rollback_remove(dest.clone(), paused.clone(), release.clone());

        let repo_path = repo.path().to_path_buf();
        let rollback = std::thread::spawn(move || first.rollback());
        paused.wait();
        // Another actor removes the verified checkout and registers a
        // different branch at the same path.
        run(
            &repo_path,
            &[
                "worktree",
                "remove",
                "--force",
                dest.to_str().expect("path"),
            ],
        );
        let _ = std::fs::remove_dir_all(&dest);
        run(
            &repo_path,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "replacement",
                dest.to_str().expect("path"),
            ],
        );
        std::fs::write(dest.join("replacement.txt"), "kept\n").expect("replacement file");
        release.wait();

        assert!(rollback.join().expect("rollback"), "the old record retires");
        assert!(
            dest.join("replacement.txt").is_file(),
            "the replacement's files are untouched"
        );
        assert!(
            git::list_worktrees(&repo_path)
                .expect("list")
                .iter()
                .any(|worktree| worktree.branch.as_deref() == Some("replacement")),
            "the replacement's registration is untouched"
        );
        test_hooks::clear_failed_add_hooks(&dest);
    }

    /// A locked worktree keeps its recovery record until it can be removed.
    #[test]
    fn a_locked_worktree_is_retried_after_it_is_unlocked() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let created = create_blocking(
            repo.path(),
            &WorktreeRequest::Named("locked/x".into()),
            "locked",
            &settings(None),
            data.path(),
            None,
        )
        .expect("create");
        run(
            repo.path(),
            &["worktree", "lock", created.path.to_str().expect("path")],
        );

        assert!(!created.rollback(), "a locked worktree is not removed");
        assert!(created.path.is_dir());
        assert_eq!(
            std::fs::read_dir(data.path().join("worktrees-pending"))
                .expect("pending dir")
                .count(),
            1,
            "the recovery record remains"
        );

        run(
            repo.path(),
            &["worktree", "unlock", created.path.to_str().expect("path")],
        );
        let swept = sweep_pending(data.path(), &[]);
        assert_eq!(swept, vec![created.path.clone()]);
        assert!(!created.path.exists(), "the unlocked checkout is removed");
    }

    /// A create no thread took goes at the next start, unless it holds a file
    /// that git did not write. Then it stays until that is gone.
    #[test]
    fn a_create_nobody_took_stays_with_a_file_that_is_not_its_own() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let created = create_blocking(
            repo.path(),
            &WorktreeRequest::Named("left/x".into()),
            "left",
            &settings(None),
            data.path(),
            None,
        )
        .expect("create");
        let mine = created.path.join("notes.md");
        std::fs::write(&mine, "mine").expect("file");
        assert!(sweep_pending(data.path(), &[]).is_empty());
        let left = created.rollback_and_say();
        assert!(left.contains("notes.md"), "{left}");
        assert!(mine.is_file());
        assert!(branch_exists(repo.path(), "left/x"));

        std::fs::remove_file(&mine).expect("moved out");
        let swept = sweep_pending(data.path(), &[]);
        assert_eq!(swept, vec![created.path.clone()], "the next start finishes");
        assert!(!branch_exists(repo.path(), "left/x"));
    }

    /// A create interrupted after its owner marker was written but before its
    /// checkout completed is finished at the next startup.
    #[test]
    fn a_create_interrupted_after_its_marker_is_swept() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let location = data.path().join("worktrees");
        let project = project_name(repo.path());
        let dest = checkout_path(&location, &project, "interrupted/after-marker");
        std::fs::create_dir_all(dest.parent().expect("parent")).expect("parent");
        let head = git::run_with_timeout(repo.path(), ["rev-parse", "HEAD"], CREATE_TIMEOUT)
            .expect("head");
        let record = new_pending_record(
            data.path(),
            repo.path(),
            &dest,
            "interrupted/after-marker",
            true,
            Some(&head),
            "owner-after-marker",
        )
        .expect("intent");
        run(
            repo.path(),
            &[
                "worktree",
                "add",
                "--no-checkout",
                "-b",
                "interrupted/after-marker",
                dest.to_str().expect("path"),
            ],
        );
        let admin = worktree_gitdir(&dest).expect("registration");
        assert!(ownership::mark(&admin, "owner-after-marker"));
        let mut saved = record.data.clone();
        saved.admin = Some(admin);
        write_pending_record(&record.path, &saved).expect("record admin");

        let swept = sweep_pending(data.path(), &[]);
        assert_eq!(swept, vec![dest.clone()]);
        assert!(!dest.exists(), "the interrupted checkout is gone");
        assert!(
            git::run_with_timeout(
                repo.path(),
                [
                    "rev-parse",
                    "--verify",
                    "refs/heads/interrupted/after-marker"
                ],
                CREATE_TIMEOUT,
            )
            .is_err(),
            "its branch is gone"
        );
    }

    /// A busy folder is deferred instead of blocking startup on a claim.
    #[test]
    fn a_busy_recovery_is_deferred_not_waited_for() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let created = create_blocking(
            repo.path(),
            &WorktreeRequest::Named("busy/x".into()),
            "busy",
            &settings(None),
            data.path(),
            None,
        )
        .expect("create");
        let project_dir = created.path.parent().expect("project dir");
        let location = project_dir.parent().expect("location");
        let project = project_dir.file_name().unwrap().to_str().unwrap();
        let held = ClaimLock::acquire(location, project, &created.path).expect("claim");

        let started = std::time::Instant::now();
        let swept = sweep_pending(data.path(), &[]);
        assert!(swept.is_empty(), "a busy record is not swept yet");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the sweep did not wait for the claim"
        );
        assert!(created.path.is_dir(), "the checkout is untouched");
        drop(held);

        let swept = sweep_pending(data.path(), &[]);
        assert_eq!(swept, vec![created.path.clone()]);
    }

    /// A `--separate-git-dir` repository whose main checkout sits at the
    /// destination is refused from the main checkout itself, with the real
    /// working-tree name rather than the metadata directory.
    #[test]
    fn a_separate_git_dir_main_checkout_refuses_a_location_holding_it() {
        let root = tempfile::tempdir().expect("root");
        let main = root.path().join("api");
        std::fs::create_dir(&main).expect("api");
        let gitdir = root.path().join("admin-meta");
        run(
            root.path(),
            &[
                "init",
                "-q",
                "-b",
                "main",
                "--separate-git-dir",
                gitdir.to_str().unwrap(),
                main.to_str().unwrap(),
            ],
        );
        run(&main, &["config", "user.email", "wt@example.invalid"]);
        run(&main, &["config", "user.name", "worktree test"]);
        std::fs::write(main.join("README.md"), "hello\n").expect("readme");
        run(&main, &["add", "README.md"]);
        run(&main, &["commit", "-q", "-m", "init"]);

        let data = tempfile::tempdir().expect("data");
        let error = create_blocking(
            &main,
            &WorktreeRequest::Named("separate-main/x".into()),
            "separate",
            &settings(Some(root.path())),
            data.path(),
            None,
        )
        .expect_err("the location holds the main checkout");
        assert!(error.contains("inside the project checkout"), "{error}");
        assert!(
            error.contains("api"),
            "the refusal names the checkout: {error}"
        );
        assert!(
            !main.join(folder_name("separate-main/x")).exists(),
            "nothing was created in the main checkout"
        );
    }

    /// An unreadable sibling admin entry means containment cannot be proved,
    /// so the location is refused rather than allowing a nested add.
    #[test]
    fn an_unreadable_sibling_registration_refuses_the_location() {
        let root = tempfile::tempdir().expect("root");
        let main = root.path().join("api");
        std::fs::create_dir(&main).expect("api");
        init_repo(&main);
        let sibling = root.path().join("feature");
        run(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature",
                sibling.to_str().unwrap(),
            ],
        );
        let common = git::common_dir(&main, git::OBSERVATION_GIT_TIMEOUT).expect("common");
        let admin = std::fs::read_dir(common.join("worktrees"))
            .expect("admin entries")
            .flatten()
            .map(|entry| entry.path())
            .find(|path| {
                std::fs::read_to_string(path.join("gitdir"))
                    .ok()
                    .is_some_and(|text| text.contains("feature"))
            })
            .expect("sibling admin");
        std::fs::remove_file(admin.join("gitdir")).expect("remove gitdir");
        std::fs::create_dir(admin.join("gitdir")).expect("unreadable gitdir");

        let data = tempfile::tempdir().expect("data");
        let error = create_blocking(
            &main,
            &WorktreeRequest::Named("sibling/unreadable".into()),
            "sibling",
            &settings(Some(&sibling)),
            data.path(),
            None,
        )
        .expect_err("containment cannot be established");
        assert!(error.contains("could not be checked"), "{error}");
        assert!(
            !sibling
                .join(project_name(&main))
                .join(folder_name("sibling/unreadable"))
                .exists(),
            "nothing was created inside the unreadable sibling"
        );
        assert!(
            git::run_with_timeout(
                &main,
                ["rev-parse", "--verify", "refs/heads/sibling/unreadable"],
                CREATE_TIMEOUT,
            )
            .is_err(),
            "no branch was made"
        );
    }

    /// A project cloned from an upstream whose default branch is `trunk`,
    /// with one more commit upstream than the clone has seen.
    struct Upstream {
        _root: tempfile::TempDir,
        upstream: PathBuf,
        project: PathBuf,
    }

    impl Upstream {
        fn new() -> Self {
            let root = tempfile::tempdir().expect("root");
            let upstream = root.path().join("upstream");
            std::fs::create_dir_all(&upstream).expect("upstream dir");
            run(&upstream, &["init", "-q", "-b", "trunk"]);
            run(&upstream, &["config", "user.email", "wt@example.invalid"]);
            run(&upstream, &["config", "user.name", "worktree test"]);
            std::fs::write(upstream.join("README.md"), "one\n").expect("readme");
            run(&upstream, &["add", "README.md"]);
            run(&upstream, &["commit", "-q", "-m", "one"]);
            let project = root.path().join("project");
            run(
                root.path(),
                &["clone", "-q", &upstream.to_string_lossy(), "project"],
            );
            std::fs::write(upstream.join("README.md"), "two\n").expect("readme");
            run(&upstream, &["commit", "-q", "-am", "two"]);
            Self {
                _root: root,
                upstream,
                project,
            }
        }

        fn rev(dir: &Path, rev: &str) -> String {
            git::run_with_timeout(dir, ["rev-parse", rev], CREATE_TIMEOUT).expect("rev-parse")
        }
    }

    #[tokio::test]
    async fn the_origin_fetch_runs_while_the_custom_branch_name_is_pending() {
        let fixture = Upstream::new();
        let data = tempfile::tempdir().expect("data");
        let creator = WorktreeCreator::new(
            data.path().to_path_buf(),
            Arc::new(WorktreeSettingsStore::in_memory()),
        );
        let tip = Upstream::rev(&fixture.upstream, "HEAD");
        let suggestion = async {
            // The naming service cannot answer until the updated tracking
            // ref is visible. Serial preparation would deadlock here.
            while Upstream::rev(&fixture.project, "refs/remotes/origin/trunk") != tip {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Some("custom-name".to_owned())
        };
        let created = tokio::time::timeout(
            Duration::from_secs(10),
            creator.create_with_name(
                fixture.project.to_str().expect("path"),
                &WorktreeRequest::Generated(true),
                "First prompt",
                WorktreeBase::Origin,
                false,
                suggestion,
            ),
        )
        .await
        .expect("fetch proceeded before the name was ready")
        .expect("create");
        assert_eq!(created.branch, "rein/custom-name");
        assert_eq!(Upstream::rev(&created.path, "HEAD"), tip);
        created.keep();
    }

    #[test]
    fn a_changed_remote_default_wins_over_the_clones_head() {
        let fixture = Upstream::new();
        run(&fixture.upstream, &["checkout", "-q", "-b", "new-default"]);
        let base = resolve_origin_base(&fixture.project).expect("resolve");
        assert_eq!(base.branch, "new-default");
        assert_eq!(base.commit, Upstream::rev(&fixture.upstream, "HEAD"));
        assert_eq!(
            base.commit,
            Upstream::rev(&fixture.project, "refs/remotes/origin/new-default")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_current_origin_needs_only_the_remote_head_lookup() {
        use std::os::unix::fs::PermissionsExt;

        let fixture = Upstream::new();
        let dir = tempfile::tempdir().expect("wrapper");
        let wrapper = dir.path().join("git");
        std::fs::write(
            &wrapper,
            r#"#!/bin/sh
case " $* " in
    *" ls-remote "*) echo lookup >> "$0.calls";;
    *" fetch "*) echo fetch >> "$0.calls";;
esac
exec git "$@"
"#,
        )
        .expect("wrapper");
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        git::network_unix_tests::with_git(wrapper, || {
            let fresh = resolve_origin_base(&fixture.project).expect("fetch new tip");
            let again = resolve_origin_base(&fixture.project).expect("check tip");
            assert_eq!(fresh, again);
        });
        assert_eq!(
            std::fs::read_to_string(dir.path().join("git.calls")).expect("calls"),
            "lookup\nfetch\nlookup\n"
        );
    }

    #[test]
    fn starting_from_origin_branches_from_the_fetched_default_branch() {
        let fixture = Upstream::new();
        let data = tempfile::tempdir().expect("data");
        let local_before = Upstream::rev(&fixture.project, "trunk");
        let fresh = Upstream::rev(&fixture.upstream, "trunk");
        assert_ne!(local_before, fresh, "the clone is one commit behind");

        let created = create_blocking_from(
            &fixture.project,
            &WorktreeRequest::Generated(true),
            "Ship it",
            &settings(None),
            data.path(),
            None,
            WorktreeBase::Origin,
        )
        .expect("create");
        assert!(created.created_branch);
        assert_eq!(
            Upstream::rev(&created.path, "HEAD"),
            fresh,
            "the branch starts at what the remote has now"
        );
        assert_eq!(
            std::fs::read_to_string(created.path.join("README.md")).expect("readme"),
            "two\n"
        );
        assert_eq!(
            Upstream::rev(&fixture.project, "trunk"),
            local_before,
            "the project's own branch is left alone"
        );
        assert!(
            git::run_with_timeout(
                &fixture.project,
                [
                    "config",
                    "--get",
                    &format!("branch.{}.remote", created.branch)
                ],
                CREATE_TIMEOUT,
            )
            .is_err(),
            "the thread's branch does not track the remote default branch"
        );
    }

    #[test]
    fn a_project_base_branch_is_fetched_from_origin_instead_of_the_default() {
        let fixture = Upstream::new();
        run(&fixture.upstream, &["checkout", "-q", "-b", "develop"]);
        std::fs::write(fixture.upstream.join("README.md"), "develop\n").expect("readme");
        run(&fixture.upstream, &["commit", "-q", "-am", "develop"]);
        run(&fixture.upstream, &["checkout", "-q", "trunk"]);
        let data = tempfile::tempdir().expect("data");
        let created = create_blocking_with(
            &fixture.project,
            &WorktreeRequest::Generated(true),
            "On develop",
            &settings(None),
            data.path(),
            None,
            WorktreeBase::Origin,
            &ProjectWorktreeOptions {
                base_branch: Some("develop".into()),
                ..ProjectWorktreeOptions::default()
            },
        )
        .expect("create");
        assert_eq!(
            Upstream::rev(&created.path, "HEAD"),
            Upstream::rev(&fixture.upstream, "develop"),
            "the branch starts at the remote's develop, not trunk"
        );
    }

    #[test]
    fn a_project_base_branch_without_origin_starts_from_the_local_branch() {
        let fixture = Upstream::new();
        run(&fixture.project, &["branch", "release", "HEAD"]);
        run(
            &fixture.project,
            &["config", "user.email", "wt@example.invalid"],
        );
        run(&fixture.project, &["config", "user.name", "worktree test"]);
        std::fs::write(fixture.project.join("README.md"), "local\n").expect("readme");
        run(
            &fixture.project,
            &["commit", "-q", "-am", "ahead of release"],
        );
        let data = tempfile::tempdir().expect("data");
        let options = ProjectWorktreeOptions {
            base_branch: Some("release".into()),
            ..ProjectWorktreeOptions::default()
        };
        let created = create_blocking_with(
            &fixture.project,
            &WorktreeRequest::Generated(true),
            "From release",
            &settings(None),
            data.path(),
            None,
            WorktreeBase::Head,
            &options,
        )
        .expect("create");
        assert_eq!(
            Upstream::rev(&created.path, "HEAD"),
            Upstream::rev(&fixture.project, "release")
        );
        assert_ne!(
            Upstream::rev(&created.path, "HEAD"),
            Upstream::rev(&fixture.project, "HEAD")
        );

        let missing = create_blocking_with(
            &fixture.project,
            &WorktreeRequest::Generated(true),
            "From nowhere",
            &settings(None),
            data.path(),
            None,
            WorktreeBase::Head,
            &ProjectWorktreeOptions {
                base_branch: Some("gone".into()),
                ..ProjectWorktreeOptions::default()
            },
        )
        .expect_err("the base branch must exist");
        assert!(String::from(missing).contains("gone"));
    }

    #[test]
    fn starting_from_head_keeps_the_local_commit() {
        let fixture = Upstream::new();
        let data = tempfile::tempdir().expect("data");
        let created = create_blocking_from(
            &fixture.project,
            &WorktreeRequest::Generated(true),
            "Local start",
            &settings(None),
            data.path(),
            None,
            WorktreeBase::Head,
        )
        .expect("create");
        assert_eq!(
            Upstream::rev(&created.path, "HEAD"),
            Upstream::rev(&fixture.project, "HEAD")
        );
    }

    /// `Upstream` with pull request #7, whose head no branch names there and
    /// the project never fetched. The project's `core.hooksPath` is a folder of
    /// the checkout, and there is a post-checkout hook in its own and in the
    /// pull request's.
    fn with_pull_request() -> (Upstream, String) {
        let fixture = Upstream::new();
        run(&fixture.upstream, &["checkout", "-q", "-b", "alice/fix"]);
        for repo in [&fixture.upstream, &fixture.project] {
            std::fs::create_dir(repo.join("hooks")).expect("hooks");
            let hook = repo.join("hooks/post-checkout");
            std::fs::write(&hook, "#!/bin/sh\ntouch hook-ran\n").expect("hook");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755))
                    .expect("mode");
            }
        }
        run(&fixture.upstream, &["add", "."]);
        run(&fixture.upstream, &["commit", "-q", "-m", "fix"]);
        let head = Upstream::rev(&fixture.upstream, "HEAD");
        run(
            &fixture.upstream,
            &["update-ref", "refs/pull/7/head", &head],
        );
        run(&fixture.upstream, &["checkout", "-q", "trunk"]);
        run(&fixture.upstream, &["branch", "-q", "-D", "alice/fix"]);
        run(&fixture.project, &["config", "core.hooksPath", "hooks"]);
        (fixture, head)
    }

    fn start_on_pull_request(
        fixture: &Upstream,
        data: &Path,
        commit: &str,
        fork: bool,
    ) -> Result<CreatedWorktree, CreateError> {
        create_blocking_from(
            &fixture.project,
            &WorktreeRequest::Generated(true),
            "pr-7",
            &settings(None),
            data,
            None,
            WorktreeBase::PullRequest(PullRequestBase {
                number: 7,
                remote: "origin".into(),
                head_ref: "refs/pull/7/head".into(),
                commit: commit.into(),
                fork,
            }),
        )
    }

    fn refs(repo: &Path, prefix: &str) -> String {
        git::run_with_timeout(
            repo,
            ["for-each-ref", "--format=%(refname) %(objectname)", prefix],
            CREATE_TIMEOUT,
        )
        .expect("refs")
    }

    #[test]
    fn a_pull_request_starts_on_a_new_branch_and_local_ones_keep_their_commits() {
        let (fixture, head) = with_pull_request();
        let data = tempfile::tempdir().expect("data");
        // A clone that fetches one branch only still gets the pull request.
        run(
            &fixture.project,
            &[
                "config",
                "remote.origin.fetch",
                "+refs/heads/trunk:refs/remotes/origin/trunk",
            ],
        );
        // Local work under the request's own branch name and under rein's.
        let mine = Upstream::rev(&fixture.project, "HEAD");
        run(&fixture.project, &["branch", "alice/fix"]);
        run(&fixture.project, &["branch", "rein/pr-7"]);
        let before = refs(&fixture.project, "refs/heads/alice");

        // Bitbucket names a commit by its first twelve characters.
        let created =
            start_on_pull_request(&fixture, data.path(), &head[..12], false).expect("create");
        assert!(created.created_branch);
        assert_eq!(
            created.branch, "rein/pr-7-2",
            "a taken name is never reused"
        );
        assert_eq!(Upstream::rev(&created.path, "HEAD"), head);
        assert_eq!(Upstream::rev(&fixture.project, "rein/pr-7"), mine);
        assert_eq!(refs(&fixture.project, "refs/heads/alice"), before);
        assert_eq!(refs(&fixture.project, "refs/rein/pull"), "");

        let second = start_on_pull_request(&fixture, data.path(), &head, false).expect("again");
        assert_ne!(second.path, created.path, "each start has its own checkout");
        assert_eq!(second.branch, "rein/pr-7-3");
    }

    #[test]
    fn a_pull_request_that_moved_or_cannot_be_fetched_creates_nothing() {
        let (fixture, _head) = with_pull_request();
        let data = tempfile::tempdir().expect("data");
        let before = refs(&fixture.project, "refs");
        let seen = Upstream::rev(&fixture.upstream, "trunk");
        let error = start_on_pull_request(&fixture, data.path(), &seen, false)
            .expect_err("the head is another commit");
        assert!(matches!(error, CreateError::HeadMoved(_)), "{error:?}");

        run(&fixture.upstream, &["update-ref", "-d", "refs/pull/7/head"]);
        let error = start_on_pull_request(&fixture, data.path(), &seen, false)
            .expect_err("the ref is gone");
        let CreateError::Failed(message) = error else {
            panic!("expected Failed, got {error:?}");
        };
        assert!(message.contains("pull request #7"), "{message}");
        assert_eq!(refs(&fixture.project, "refs"), before);
        assert!(!data.path().join("worktrees").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_forks_checkout_runs_no_hook() {
        let (fixture, head) = with_pull_request();
        let data = tempfile::tempdir().expect("data");
        let own = start_on_pull_request(&fixture, data.path(), &head, false).expect("own");
        assert!(
            own.path.join("hook-ran").exists(),
            "a branch of the repository itself checks out as any other"
        );
        let fork = start_on_pull_request(&fixture, data.path(), &head, true).expect("fork");
        assert!(fork.path.join("hooks/post-checkout").exists());
        assert!(!fork.path.join("hook-ran").exists());
    }

    #[test]
    fn a_repository_without_a_remote_cannot_start_from_origin() {
        let repo = repo();
        let data = tempfile::tempdir().expect("data");
        let error = create_blocking_from(
            repo.path(),
            &WorktreeRequest::Generated(true),
            "No remote",
            &settings(None),
            data.path(),
            None,
            WorktreeBase::Origin,
        )
        .expect_err("no remote");
        let CreateError::OriginUnavailable(message) = error else {
            panic!("expected OriginUnavailable, got {error:?}");
        };
        assert!(message.contains("no remote"), "{message}");
        assert!(
            !data.path().join("worktrees").exists(),
            "nothing was claimed"
        );
    }

    #[test]
    fn an_unreachable_remote_is_reported_and_nothing_is_created() {
        let fixture = Upstream::new();
        let data = tempfile::tempdir().expect("data");
        let gone = fixture.project.join("..").join("missing-upstream");
        run(
            &fixture.project,
            &["remote", "set-url", "origin", &gone.to_string_lossy()],
        );
        let branches_before = git::run_with_timeout(
            &fixture.project,
            ["for-each-ref", "--format=%(refname)", "refs/heads"],
            CREATE_TIMEOUT,
        )
        .expect("branches");
        let error = create_blocking_from(
            &fixture.project,
            &WorktreeRequest::Named("feature/offline".into()),
            "Offline",
            &settings(None),
            data.path(),
            None,
            WorktreeBase::Origin,
        )
        .expect_err("unreachable");
        let CreateError::OriginUnavailable(message) = error else {
            panic!("expected OriginUnavailable, got {error:?}");
        };
        assert!(
            message.contains("could not reach the remote `origin`"),
            "{message}"
        );
        assert!(
            !data.path().join("worktrees").exists(),
            "nothing was claimed"
        );
        assert_eq!(
            git::run_with_timeout(
                &fixture.project,
                ["for-each-ref", "--format=%(refname)", "refs/heads"],
                CREATE_TIMEOUT,
            )
            .expect("branches"),
            branches_before,
            "no branch was made"
        );

        // The person can continue from the local branch instead.
        let created = create_blocking_from(
            &fixture.project,
            &WorktreeRequest::Named("feature/offline".into()),
            "Offline",
            &settings(None),
            data.path(),
            None,
            WorktreeBase::Head,
        )
        .expect("local start");
        assert_eq!(
            Upstream::rev(&created.path, "HEAD"),
            Upstream::rev(&fixture.project, "HEAD")
        );
    }

    #[test]
    fn an_existing_branch_is_attached_without_a_fetch() {
        let fixture = Upstream::new();
        let data = tempfile::tempdir().expect("data");
        run(&fixture.project, &["branch", "feature/kept"]);
        let kept = Upstream::rev(&fixture.project, "feature/kept");
        // No fetch can succeed, so success proves none was attempted.
        run(
            &fixture.project,
            &["remote", "set-url", "origin", "/nonexistent/rein-upstream"],
        );
        let created = create_blocking_from(
            &fixture.project,
            &WorktreeRequest::Named("feature/kept".into()),
            "Keep",
            &settings(None),
            data.path(),
            None,
            WorktreeBase::Origin,
        )
        .expect("attach");
        assert!(!created.created_branch);
        assert_eq!(Upstream::rev(&created.path, "HEAD"), kept);
    }

    #[test]
    fn the_remote_the_branch_tracks_wins_over_origin() {
        let fixture = Upstream::new();
        run(
            &fixture.project,
            &["remote", "rename", "origin", "upstream"],
        );
        run(
            &fixture.project,
            &[
                "remote",
                "add",
                "origin",
                "/nonexistent/rein-not-the-tracked-remote",
            ],
        );
        let base = resolve_origin_base(&fixture.project).expect("resolve");
        assert_eq!(base.remote, "upstream");
        assert_eq!(base.branch, "trunk");
        assert_eq!(base.commit, Upstream::rev(&fixture.upstream, "trunk"));
    }

    /// Several creates starting from origin at once all get the fresh base
    /// instead of racing for the remote-tracking ref (ADR-194).
    #[test]
    fn concurrent_starts_from_origin_all_succeed() {
        let fixture = Upstream::new();
        let expected = Upstream::rev(&fixture.upstream, "trunk");
        let bases: Vec<_> = std::thread::scope(|scope| {
            let starts: Vec<_> = (0..4)
                .map(|_| scope.spawn(|| resolve_origin_base(&fixture.project)))
                .collect();
            starts
                .into_iter()
                .map(|start| start.join().expect("joined"))
                .collect()
        });
        for base in bases {
            assert_eq!(base.expect("resolve").commit, expected);
        }
    }

    /// A create that arrives while the same branch is being fetched uses that
    /// fetch; a failed fetch is never shared.
    #[test]
    fn a_fetch_in_flight_is_shared_and_a_failure_is_not() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let repo = tempfile::tempdir().expect("repo");
        let runs = AtomicUsize::new(0);
        let (started, wait_started) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let first = scope.spawn(|| {
                fetch_coalesced(repo.path(), "origin", "shared", || {
                    runs.fetch_add(1, Ordering::SeqCst);
                    started.send(()).expect("signal");
                    std::thread::sleep(Duration::from_millis(300));
                    Ok(())
                })
            });
            wait_started.recv().expect("first fetch started");
            let second = fetch_coalesced(repo.path(), "origin", "shared", || {
                runs.fetch_add(1, Ordering::SeqCst);
                Ok(())
            });
            assert_eq!(second, Ok(()));
            assert_eq!(first.join().expect("joined"), Ok(()));
        });
        assert_eq!(runs.load(Ordering::SeqCst), 1, "one fetch served both");

        // Once nobody waits, the next create fetches afresh.
        fetch_coalesced(repo.path(), "origin", "shared", || {
            runs.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .expect("fetched");
        assert_eq!(runs.load(Ordering::SeqCst), 2);

        let (started, wait_started) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let first = scope.spawn(|| {
                fetch_coalesced(repo.path(), "origin", "failing", || {
                    started.send(()).expect("signal");
                    std::thread::sleep(Duration::from_millis(300));
                    Err("offline".to_owned())
                })
            });
            wait_started.recv().expect("first fetch started");
            let second = fetch_coalesced(repo.path(), "origin", "failing", || Ok(()));
            assert_eq!(second, Ok(()), "the second create tried for itself");
            assert!(first.join().expect("joined").is_err());
        });
    }
}
