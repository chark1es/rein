//! Removing the worktrees of finished threads by themselves (ADR-267).
//!
//! Off until a person turns it on for this computer. Then, once a day, every
//! worktree rein made for a thread is looked at, and one is removed only when
//! all of this is proven:
//!
//! - every thread that works there is settled, not pinned, waits on nothing
//!   and was last used longer ago than the person chose; no schedule and no
//!   project is in the folder;
//! - it is the very worktree rein made for them, and their records match what
//!   is checked out, so a message brings it back (ADR-264);
//! - nothing they started may still run there (ADR-250);
//! - its last commit is in a remote's default branch, or is the exact head of
//!   a linked pull request the forge reports merged, and none of its threads'
//!   linked pull requests is still open;
//! - everything a plain clear checks ([`preflight`], [`prepare`],
//!   [`execute`]), without force.
//!
//! What the threads and the branch say is looked at once more after the
//! folder was moved aside, when nothing can work in it any more, and just
//! before git forgets it ([`LastLook`]). Any doubt puts it back. The branch
//! is never touched.

use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use chrono::TimeDelta;
use rein_protocol::{
    CleanedWorktree, KeptWorktree, SettledOverride, ThreadSummary, WorktreeCleanupReport,
    WorktreeKept,
};

use super::create::WorktreeCreator;
use super::create::restore::{Target, checked_out};
use super::ownership;
use super::*;

/// How often the setting and the time of the last check are looked at.
const TICK: Duration = Duration::from_secs(10 * 60);

/// How long one check stands before the next.
const CHECK_EVERY: TimeDelta = TimeDelta::hours(24);

/// How many removals the report remembers.
const REMOVALS_KEPT: usize = 50;

/// The report's file in the data directory.
const REPORT_FILE: &str = "worktree-cleanup.json";

/// Looks once more at a checkout that was moved aside, given its admin dir;
/// an error puts it back.
pub(super) type LastLook = Box<dyn Fn(&Path) -> Result<(), String> + Send>;

/// What the forge says about a thread's linked pull requests.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MergedHeads {
    /// The head commits of the ones that merged.
    pub heads: Vec<String>,
    /// One that is still open, as `owner/name#7`.
    pub open: Option<String>,
    /// Why one of them could not be read.
    pub unread: Option<String>,
}

/// Reads the pull requests linked to a thread, from the forge, now.
#[async_trait]
pub trait MergedWork: Send + Sync {
    /// The heads of the thread's merged pull requests.
    async fn merged_heads(&self, thread_id: &ThreadId) -> MergedHeads;
}

/// What the cleanup asks beyond the tracker's own services.
#[derive(Clone)]
pub struct CleanupServices {
    /// Holds a folder against the restore of its threads' worktree.
    pub creator: Arc<WorktreeCreator>,
    /// The person's projects, which are never removed.
    pub projects: Arc<crate::projects::ProjectService>,
    /// The threads' pull requests.
    pub merged: Arc<dyn MergedWork>,
}

/// The cleanup's part of the tracker.
pub(super) struct Cleanup {
    path: PathBuf,
    report: std::sync::Mutex<WorktreeCleanupReport>,
    services: std::sync::Mutex<Option<CleanupServices>>,
    pub(super) task: std::sync::Mutex<Option<JoinHandle<()>>>,
    /// Test-only: runs once at the start of the next last look.
    #[cfg(test)]
    pub(super) before_last_look: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Cleanup {
    pub(super) fn open(data_dir: &Path) -> Self {
        let path = data_dir.join(REPORT_FILE);
        let report = crate::atomic_file::read_json(&path).unwrap_or_else(|error| {
            tracing::warn!(%error, "could not read the worktree cleanup's report");
            None
        });
        Self {
            path,
            report: std::sync::Mutex::new(report.unwrap_or_default()),
            services: std::sync::Mutex::default(),
            task: std::sync::Mutex::default(),
            #[cfg(test)]
            before_last_look: std::sync::Mutex::default(),
        }
    }

    /// Changes the report and saves it.
    fn note(&self, change: impl FnOnce(&mut WorktreeCleanupReport)) {
        let mut report = lock(&self.report);
        change(&mut report);
        let saved = serde_json::to_vec_pretty(&*report)
            .map_err(std::io::Error::from)
            .and_then(|bytes| crate::atomic_file::write_atomic(&self.path, &bytes));
        if let Err(error) = saved {
            tracing::warn!(%error, "could not save the worktree cleanup's report");
        }
    }
}

/// A worktree rein made, as the cleanup looks at it.
#[derive(Clone, Debug)]
struct Folder {
    /// The path as its threads recorded it.
    recorded: PathBuf,
    /// The same path as git names it.
    real: PathBuf,
    branch: Option<String>,
}

/// Preliminary only. A removal always takes a fresh inventory under the
/// folder lock, then another one after the folder moves aside.
#[derive(Default)]
struct Occupants {
    there: Vec<ThreadSummary>,
    scheduled: bool,
    project: bool,
}

fn containing_folders<'a>(
    folders: &'a BTreeMap<PathBuf, Occupants>,
    paths: impl Iterator<Item = &'a String>,
) -> BTreeSet<PathBuf> {
    let mut found = BTreeSet::new();
    for path in paths {
        for form in workspace_forms(Path::new(path)) {
            for parent in form.ancestors() {
                if folders.contains_key(parent) {
                    found.insert(parent.to_owned());
                }
            }
        }
    }
    found
}

/// Why a worktree stays.
#[derive(Debug)]
struct Keep {
    reason: WorktreeKept,
    title: String,
    detail: Option<String>,
}

impl Keep {
    fn new(reason: WorktreeKept, title: &str) -> Self {
        Self {
            reason,
            title: title.to_owned(),
            detail: None,
        }
    }

    fn refused(detail: impl Into<String>) -> Self {
        Self {
            detail: Some(detail.into()),
            ..Self::new(WorktreeKept::Refused, "")
        }
    }
}

/// The commit whose worktree may go.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Work {
    branch: String,
    head: String,
    /// The token of the worktree's registration, which says whose it is
    /// ([`Target`]).
    owner: String,
}

/// How a commit is known to be merged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Merged {
    /// A remote's default branch holds it, as this repository knows it.
    DefaultBranch,
    /// A merged pull request ended at it. A merge is final.
    PullRequest,
}

/// The reason for a checkout that cannot be moved aside, where the last look
/// would not be possible.
const NOT_ASIDE: &str = "it is outside the folders rein puts worktrees in now";

/// The reason for a folder that vanished before its removal.
const VANISHED: &str = "its folder is gone";

/// Refuses what the cleanup, unlike a person's clear, leaves alone.
pub(super) fn refuse_without_move(exists: bool, trash: Option<&PathBuf>) -> Result<(), String> {
    match (exists, trash) {
        (false, _) => Err(VANISHED.into()),
        (true, None) => Err(NOT_ASIDE.into()),
        (true, Some(_)) => Ok(()),
    }
}

/// [`refuse_without_move`] for a trash folder on another drive.
pub(super) fn cannot_move() -> String {
    NOT_ASIDE.into()
}

/// Whether a remote's default branch, as last fetched, holds `head`.
/// Blocking.
fn in_default_branch(repo: &Path, head: &str) -> Result<bool, String> {
    let defaults = git::run_with_timeout(
        repo,
        ["for-each-ref", "--format=%(symref)", "refs/remotes/*/HEAD"],
        CLEAR_GIT_TIMEOUT,
    )?;
    let holding = git::run_with_timeout(
        repo,
        [
            "for-each-ref",
            "--contains",
            head,
            "--format=%(refname)",
            "refs/remotes",
        ],
        CLEAR_GIT_TIMEOUT,
    )?;
    Ok(defaults
        .lines()
        .filter(|name| !name.is_empty())
        .any(|name| holding.lines().any(|holder| holder == name)))
}

/// Whether anything will start, or could go on, in the thread by itself or by
/// a click.
fn pending(summary: &ThreadSummary) -> bool {
    summary.active_turn_id.is_some()
        || summary.snoozed_until.is_some()
        || summary.queued_count > 0
        || summary.pending_guest_requests > 0
        || summary.resume_at.is_some()
        || !summary.waits.is_empty()
        || summary.restart_interrupted.is_some()
        || summary.computer_move.is_some()
}

/// When the thread was last used, its settling included. The sweep that
/// settles by itself dates that back, so every other sign counts too.
fn last_used(summary: &ThreadSummary) -> DateTime<Utc> {
    let life = &summary.lifecycle;
    [
        life.settled_at,
        life.unsettled_at,
        life.last_user_message_at,
        life.last_turn_requested_at,
        life.last_turn_completed_at,
        life.returned_at,
        life.last_visited_at,
    ]
    .into_iter()
    .flatten()
    .fold(summary.last_activity, Ord::max)
}

impl WorktreeTracker {
    /// Starts the daily check. It does nothing while the setting is off.
    pub fn start_cleanup(&self, services: CleanupServices) {
        let cleanup = &self.inner.cleanup;
        *lock(&cleanup.services) = Some(services);
        let mut task = lock(&cleanup.task);
        if task.is_some() {
            return;
        }
        let weak = Arc::downgrade(&self.inner);
        *task = Some(tokio::spawn(async move {
            loop {
                tokio::time::sleep(TICK).await;
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                if inner.closed.load(Ordering::Relaxed) {
                    return;
                }
                inner.clean_up_if_due(Utc::now()).await;
            }
        }));
    }

    /// What the cleanup removed, and what its last check kept.
    pub fn cleanup_report(&self) -> WorktreeCleanupReport {
        lock(&self.inner.cleanup.report).clone()
    }

    /// Installs the services without the timer.
    #[cfg(test)]
    pub(super) fn set_cleanup_services(&self, services: CleanupServices) {
        *lock(&self.inner.cleanup.services) = Some(services);
    }
}

impl Inner {
    /// The days the person chose; `None` while the cleanup is off.
    fn cleanup_days(&self) -> Option<u16> {
        let store = lock(&self.settings).clone()?;
        store.get().cleanup?.after_days
    }

    pub(super) async fn clean_up_if_due(self: &Arc<Self>, now: DateTime<Utc>) {
        let Some(days) = self.cleanup_days() else {
            return;
        };
        let last = lock(&self.cleanup.report).checked_at;
        // A clock that went backwards must not stop the checks.
        if last.is_some_and(|last| last <= now && now - last < CHECK_EVERY) {
            return;
        }
        self.clean_up(days, now).await;
    }

    /// One check of every worktree rein made for a thread.
    async fn clean_up(self: &Arc<Self>, days: u16, now: DateTime<Utc>) {
        let Some(services) = lock(&self.cleanup.services).clone() else {
            return;
        };
        let mut kept = Vec::new();
        let threads = self.threads.list_threads(&thread_filter()).await;
        let folders = self.made_folders(&threads).await;
        let Ok(mut inventory) = self.inventory(&services, &folders, threads).await else {
            tracing::warn!("could not inventory worktree occupants");
            return;
        };
        for folder in folders {
            // Turned off or changed meanwhile: a later tick starts over.
            if self.closed.load(Ordering::Relaxed) || self.cleanup_days() != Some(days) {
                return;
            }
            let path = folder.real.display().to_string();
            let occupants = inventory
                .remove(&folder.real)
                .expect("one entry per folder");
            match self
                .clean_folder(&services, &folder, occupants, days, now)
                .await
            {
                Ok(cleaned) => {
                    tracing::info!(%path, branch = %cleaned.branch, "removed a finished thread's worktree");
                    self.cleanup.note(|report| {
                        report.removed.insert(0, cleaned);
                        report.removed.truncate(REMOVALS_KEPT);
                    });
                }
                Err(keep) => {
                    tracing::info!(%path, reason = ?keep.reason, detail = ?keep.detail, "kept a thread's worktree");
                    kept.push(KeptWorktree {
                        path,
                        branch: folder.branch,
                        title: keep.title,
                        reason: keep.reason,
                        detail: keep.detail,
                    });
                }
            }
        }
        self.cleanup.note(|report| {
            report.checked_at = Some(now);
            report.kept = kept;
        });
    }

    /// The folders on disk of the worktrees rein made for a thread, that of a
    /// deleted thread included.
    async fn made_folders(&self, threads: &[ThreadSummary]) -> Vec<Folder> {
        let mut recorded = Vec::new();
        for summary in threads {
            if let Some(meta) = self.threads.thread_meta(&summary.thread_id).await
                && let Some(target) = Target::of(&meta)
            {
                recorded.push(target.path);
            }
        }
        match self.store.load().await {
            Ok(stored) => recorded.extend(
                stored
                    .into_iter()
                    .filter(|row| row.origin == WorktreeOrigin::Thread)
                    .map(|row| PathBuf::from(row.path)),
            ),
            Err(error) => tracing::warn!(%error, "could not load worktree observations"),
        }
        tokio::task::spawn_blocking(move || {
            let mut folders: BTreeMap<PathBuf, Folder> = BTreeMap::new();
            for recorded in recorded {
                if !is_real_dir(&recorded) {
                    continue;
                }
                let real = git::norm(&recorded);
                folders.entry(real.clone()).or_insert_with(|| Folder {
                    // A label for the report only. Removal checks Git again.
                    branch: crate::fs::git::head_facts(&real)
                        .map(|(branch, _)| branch)
                        .unwrap_or_else(|| {
                            git::current_branch(&real, CLEAR_GIT_TIMEOUT).ok().flatten()
                        }),
                    recorded,
                    real,
                });
            }
            folders.into_values().collect()
        })
        .await
        .unwrap_or_default()
    }

    /// The threads that work in `folder`, when all of them are finished and
    /// nothing else of the person's is there.
    async fn finished_threads(
        &self,
        services: &CleanupServices,
        folder: &Folder,
        days: u16,
        now: DateTime<Utc>,
    ) -> Result<Vec<ThreadSummary>, Keep> {
        if self.threads.recovery_holds_folder(&folder.real).await {
            return Err(Keep::refused("a thread using this folder needs repair"));
        }
        let threads = self.threads.list_threads(&thread_filter()).await;
        let mut inventory = self
            .inventory(services, std::slice::from_ref(folder), threads)
            .await?;
        let occupants = inventory
            .remove(&folder.real)
            .expect("one entry per folder");
        self.eligible(occupants, days, now).await
    }

    async fn inventory(
        &self,
        services: &CleanupServices,
        folders: &[Folder],
        threads: Vec<ThreadSummary>,
    ) -> Result<BTreeMap<PathBuf, Occupants>, Keep> {
        let mut occupants: BTreeMap<_, _> = folders
            .iter()
            .map(|folder| (folder.real.clone(), Occupants::default()))
            .collect();
        if occupants.is_empty() {
            return Ok(occupants);
        }
        let schedules = lock(&self.schedules).clone();
        let tasks = match schedules {
            Some(schedules) => schedules.list().await,
            None => Vec::new(),
        };
        let projects = services.projects.list().await;
        // A thread's checkouts of other project folders (ADR-278) are its
        // workspaces too, and keep the folder as its own does.
        let threads: Vec<_> = threads
            .into_iter()
            .map(|summary| {
                let checkouts = self.threads.folder_checkouts(&summary.thread_id);
                (summary, checkouts)
            })
            .collect();
        tokio::task::spawn_blocking(move || {
            // Paused tasks count too. A schedule may reference a thread
            // directly even when its recorded workspace is elsewhere.
            let scheduled: BTreeSet<_> = tasks
                .iter()
                .filter_map(|task| task.thread_id.as_ref())
                .collect();
            for (summary, checkouts) in threads {
                let paths = std::iter::once(&summary.workspace_path).chain(&checkouts);
                for root in containing_folders(&occupants, paths) {
                    let entry = occupants.get_mut(&root).expect("matched folder");
                    entry.scheduled |= scheduled.contains(&summary.thread_id);
                    entry.there.push(summary.clone());
                }
            }
            for root in
                containing_folders(&occupants, tasks.iter().map(|task| &task.workspace_path))
            {
                occupants.get_mut(&root).expect("matched folder").scheduled = true;
            }
            for root in containing_folders(&occupants, projects.iter().map(|project| &project.path))
            {
                occupants.get_mut(&root).expect("matched folder").project = true;
            }
            occupants
        })
        .await
        .map_err(|_| Keep::refused("could not compare the folder with the threads"))
    }

    async fn eligible(
        &self,
        occupants: Occupants,
        days: u16,
        now: DateTime<Utc>,
    ) -> Result<Vec<ThreadSummary>, Keep> {
        let Occupants {
            there,
            scheduled: tasks,
            project,
        } = occupants;
        let title = there
            .first()
            .map(|summary| summary.title.clone())
            .unwrap_or_default();
        if project {
            return Err(Keep::new(WorktreeKept::Project, &title));
        }
        if tasks {
            return Err(Keep::new(WorktreeKept::Scheduled, &title));
        }
        if there.is_empty() {
            return Err(Keep::new(WorktreeKept::ThreadDeleted, ""));
        }
        for summary in &there {
            let keep = |reason| Err(Keep::new(reason, &summary.title));
            if summary.pinned {
                return keep(WorktreeKept::Pinned);
            }
            let working = self.threads.working_without_grace(&summary.thread_id).await;
            if is_busy(false, summary.agent_state, working)
                || pending(summary)
                || self.threads.owes_turn(&summary.thread_id).await
            {
                return keep(WorktreeKept::Busy);
            }
            if summary.lifecycle.settled_override != Some(SettledOverride::Settled)
                || summary.lifecycle.settled_at.is_none()
            {
                return keep(WorktreeKept::NotSettled);
            }
            if last_used(summary) > now - TimeDelta::days(i64::from(days)) {
                return keep(WorktreeKept::UsedRecently);
            }
        }
        Ok(there)
    }

    /// What is checked out in `folder`, when it is the worktree of every
    /// thread there, and each recorded exactly that and so can bring it back
    /// (ADR-264).
    async fn restorable_work(
        &self,
        folder: &Folder,
        there: &[ThreadSummary],
    ) -> Result<Work, Keep> {
        let path = folder.recorded.clone();
        let found = tokio::task::spawn_blocking(move || checked_out(&path))
            .await
            .ok()
            .flatten();
        let first = there.first().map_or("", |summary| summary.title.as_str());
        let Some((found, _)) = found else {
            return Err(Keep::new(WorktreeKept::NotRestorable, first));
        };
        let mut targets = Vec::new();
        for summary in there {
            let not_there = || Keep::new(WorktreeKept::NotRestorable, &summary.title);
            let meta = self.threads.thread_meta(&summary.thread_id).await;
            let meta = meta.ok_or_else(not_there)?;
            // A subagent that shared its parent's folder goes on only through
            // the parent, which is one of the other threads here.
            if meta.subagent_id.is_some() {
                continue;
            }
            // Whose code it is does not matter to what comes back. A restore
            // that is not finished does: its record differs.
            let expected = found.clone().of_same_code(meta.checkout.as_ref());
            match Target::of(&meta).filter(|target| target.path == folder.recorded) {
                Some(target) if meta.checkout.as_ref() == Some(&expected) => targets.push(target),
                _ => return Err(not_there()),
            }
        }
        let own = tokio::task::spawn_blocking(move || {
            !targets.is_empty() && targets.iter().all(Target::is_own)
        })
        .await
        .unwrap_or(false);
        match (own, found.branch, found.head, found.owner) {
            (true, Some(branch), Some(head), Some(owner)) => Ok(Work {
                branch,
                head,
                owner,
            }),
            _ => Err(Keep::new(WorktreeKept::NotRestorable, first)),
        }
    }

    /// Whether the forge or the repository says `work` is merged.
    ///
    /// The linked pull requests are read even when the default branch holds the
    /// commit: a thread started on one that goes from there to a release branch
    /// (ADR-266) is at such a commit from its first minute.
    async fn merged_work(
        &self,
        services: &CleanupServices,
        repo: &Path,
        work: &Work,
        there: &[ThreadSummary],
    ) -> Result<Merged, Keep> {
        let mut merged = false;
        let mut unread = None;
        for summary in there {
            let found = services.merged.merged_heads(&summary.thread_id).await;
            if let Some(open) = found.open {
                return Err(Keep {
                    detail: Some(format!("pull request {open} is still open")),
                    ..Keep::new(WorktreeKept::NotMerged, &summary.title)
                });
            }
            merged |= found.heads.contains(&work.head);
            unread = unread.or(found.unread);
        }
        let first = there.first().map_or("", |summary| summary.title.as_str());
        // One that could not be read may be open.
        if let Some(why) = unread {
            return Err(Keep {
                detail: Some(why),
                ..Keep::new(WorktreeKept::MergeUnknown, first)
            });
        }
        if merged {
            return Ok(Merged::PullRequest);
        }
        if default_branch_holds(repo, work).await? {
            return Ok(Merged::DefaultBranch);
        }
        Err(Keep::new(WorktreeKept::NotMerged, first))
    }

    /// Removes one worktree, or says why it stays.
    async fn clean_folder(
        self: &Arc<Self>,
        services: &CleanupServices,
        folder: &Folder,
        occupants: Occupants,
        days: u16,
        now: DateTime<Utc>,
    ) -> Result<CleanedWorktree, Keep> {
        let there = self.eligible(occupants, days, now).await?;
        let title = there
            .first()
            .map(|summary| summary.title.clone())
            .unwrap_or_default();
        let removed = async {
            let path = folder
                .real
                .to_str()
                .ok_or_else(|| Keep::refused("its path is not valid text"))?;
            // A row from before the record existed gets one here.
            self.note_checkouts(path).await;
            let work = self.restorable_work(folder, &there).await?;
            let real = folder.real.clone();
            let repo = tokio::task::spawn_blocking(move || git::repo_of(&real))
                .await
                .ok()
                .flatten()
                .ok_or_else(|| Keep::refused("its repository could not be found"))?;
            // The forge is asked before anything is held.
            let merged = self.merged_work(services, &repo, &work, &there).await?;
            self.remove_finished(services, folder, days, now, &repo, &work, merged)
                .await?;
            Ok::<_, Keep>(work)
        }
        .await;
        match removed {
            Ok(work) => Ok(CleanedWorktree {
                path: folder.real.display().to_string(),
                branch: work.branch,
                title,
                removed_at: now,
            }),
            Err(keep) if keep.title.is_empty() => Err(Keep { title, ..keep }),
            Err(keep) => Err(keep),
        }
    }

    /// Proves everything again with the folder held, and removes it.
    #[allow(clippy::too_many_arguments)]
    async fn remove_finished(
        self: &Arc<Self>,
        services: &CleanupServices,
        folder: &Folder,
        days: u16,
        now: DateTime<Utc>,
        repo: &Path,
        work: &Work,
        merged: Merged,
    ) -> Result<(), Keep> {
        let _clearing = self.clear_lock.lock().await;
        // A thread that starts from here on waits, and then finds its folder
        // or brings it back.
        let held = services.creator.hold_folder(&folder.recorded).await;
        let entry = TrackedWorktree {
            // Read with the checks below, as git has it registered then.
            identity: None,
            path: folder.real.display().to_string(),
            repo: repo.display().to_string(),
            branch: Some(work.branch.clone()),
            origin: WorktreeOrigin::Thread,
            status: WorktreeStatus::Settled,
            exists: true,
            dirty: None,
            // Never rein's to delete the branch of.
            owned: false,
            subagent_id: None,
            task: None,
            accessed_by: Vec::new(),
            first_seen: now,
            last_seen: now,
        };
        let mut checked = entry.clone();
        let project_config = lock(&self.project_config).clone();
        let (plan, mut prepared, commons) = tokio::task::spawn_blocking(move || {
            // The last look needs the folder moved aside, which a project's own
            // remove command does not do; without one, git is not to replace
            // that command quietly (ADR-280).
            if remove_command::declared(project_config.as_ref(), Path::new(&checked.repo)) {
                return Err(remove_command::LEFT_TO_A_PERSON.to_owned());
            }
            let commons = git::CommonDirs::default();
            let (_, registrations) = snapshot(Path::new(&checked.repo), &commons)?;
            checked.identity = row_identity(&registrations, Path::new(&checked.path));
            let plan = preflight(&checked, false, &commons)?;
            // Nobody is asked here, so nobody gave up what a scan did not see.
            let prepared = prepare(&checked, false, false, &commons)?;
            Ok::<_, String>((plan, prepared, commons))
        })
        .await
        .map_err(|_| Keep::refused("the clear task failed"))?
        .map_err(Keep::refused)?;
        // The live check only warns when it cannot read who used the folder.
        if let Err(error) = self.store.load().await {
            tracing::warn!(%error, "could not load worktree observations");
            return Err(Keep::refused("could not read who used the folder"));
        }
        match self.still_active(&entry, false).await {
            Some(LiveUse::ScheduledThread) => {
                return Err(Keep::new(WorktreeKept::Scheduled, ""));
            }
            Some(LiveUse::Active(active)) => return Err(Keep::refused(in_use_reason(&active))),
            Some(LiveUse::ThreadWorkspace) => return Err(Keep::refused(THREAD_WORKSPACE)),
            None => {}
        }
        let there = self.finished_threads(services, folder, days, now).await?;
        if self.restorable_work(folder, &there).await? != *work {
            return Err(Keep::refused(CHANGED));
        }
        if self.threads.folder_in_use(&folder.recorded).await {
            return Err(Keep::refused(STILL_RUNS));
        }
        if merged == Merged::DefaultBranch && !default_branch_holds(repo, work).await? {
            return Err(Keep::new(WorktreeKept::NotMerged, ""));
        }
        prepared.last_look =
            Some(self.last_look(services.clone(), folder.clone(), days, now, repo, work));
        let data_dir = self.data_dir.clone();
        let trash_roots = self.trash_roots();
        tokio::task::spawn_blocking(move || {
            // Held to the end even when nobody waits for the answer any more.
            let _held = held;
            execute(
                &entry,
                false,
                &data_dir,
                &trash_roots,
                &plan,
                &prepared,
                &commons,
            )
        })
        .await
        .map_err(|_| Keep::refused("the clear task failed"))?
        .map_err(Keep::refused)?;
        let path = folder.real.display().to_string();
        if let Err(error) = self.store.delete(&path).await {
            tracing::warn!(%error, %path, "could not forget a cleared worktree");
        }
        self.repo_cache.clear();
        self.listing.invalidate_all();
        Ok(())
    }

    /// The checks repeated on the folder that was moved aside.
    fn last_look(
        self: &Arc<Self>,
        services: CleanupServices,
        folder: Folder,
        days: u16,
        now: DateTime<Utc>,
        repo: &Path,
        work: &Work,
    ) -> LastLook {
        let inner = Arc::clone(self);
        let runtime = tokio::runtime::Handle::current();
        let (repo, work) = (repo.to_path_buf(), work.clone());
        Box::new(move |admin: &Path| {
            #[cfg(test)]
            {
                let hook = lock(&inner.cleanup.before_last_look).take();
                if let Some(hook) = hook {
                    hook();
                }
            }
            if ownership::token_of(admin).as_ref() != Some(&work.owner)
                || git::read_head(&admin.join("HEAD")) != git::Head::Branch(work.branch.clone())
                || branch_tip(&repo, &work.branch)?.as_deref() != Some(work.head.as_str())
            {
                return Err(CHANGED.into());
            }
            // On the blocking pool, where waiting for the runtime is allowed.
            let finished = runtime.block_on(inner.finished_threads(&services, &folder, days, now));
            if finished.is_err() {
                return Err("its threads were used during the check".into());
            }
            // Programs that work in the folder itself were looked for already.
            if runtime.block_on(inner.threads.folder_in_use(&folder.recorded)) {
                return Err(STILL_RUNS.into());
            }
            if inner.closed.load(Ordering::Relaxed) || inner.cleanup_days() != Some(days) {
                return Err("the cleanup was turned off or changed during the check".into());
            }
            Ok(())
        })
    }
}

/// The reason for a checkout whose commit moved while it was looked at.
const CHANGED: &str = "its branch or last commit changed during the check";

/// The reason for a folder where work of a finished thread may go on.
const STILL_RUNS: &str = "something its threads started may still run there";

/// [`in_default_branch`] off the runtime.
async fn default_branch_holds(repo: &Path, work: &Work) -> Result<bool, Keep> {
    let (repo, head) = (repo.to_path_buf(), work.head.clone());
    tokio::task::spawn_blocking(move || in_default_branch(&repo, &head))
        .await
        .map_err(|_| Keep::refused("the clear task failed"))?
        .map_err(Keep::refused)
}

#[cfg(test)]
#[test]
fn inventory_matches_each_containing_worktree_once_even_for_missing_checkouts() {
    let dir = tempfile::tempdir().unwrap();
    let outer = git::norm(dir.path());
    let inner = outer.join("wt");
    let other = outer.join("wt2");
    let folders = [outer.clone(), inner.clone(), other]
        .into_iter()
        .map(|root| (root, Occupants::default()))
        .collect();
    let paths = [inner.join("removed/file"), inner.join("removed/../other")]
        .map(|path| path.display().to_string());
    assert_eq!(
        containing_folders(&folders, paths.iter()),
        BTreeSet::from([outer, inner])
    );
}
