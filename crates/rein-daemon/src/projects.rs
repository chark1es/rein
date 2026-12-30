//! Registered projects: folders the sidebar lists before their first thread.
//!
//! The list is a small JSON file in the data directory, written atomically.
//! Adding a project can open an existing folder, create a new one (optionally
//! running `git init`), or clone a repository. Every git call runs without a
//! shell, with arguments as an array and `--` before user-supplied values, so
//! a URL or folder name can never become an option.
//!
//! Clones run in the background ([`ProjectService::start_clone`]) and report
//! progress as transient frames, so a big repository never meets a request
//! timeout. Repositories go into one rein-managed folder, `~/rein` unless the
//! person picks another ([`ProjectService::managed_root`]).

mod browse;
mod clone;
mod reclaim;
pub mod repo;

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::server::check_effect;
use chrono::Utc;
use rein_protocol::{
    CloneStage, CloneState, DirectoryListing, HostId, ProjectClone, ProjectCloneEvent,
    ProjectSettings, ProjectSource, ProtoError, ProtoErrorCode,
};
use serde::{Deserialize, Serialize};
use tokio::process::Command;
use tokio::sync::{Mutex, broadcast, watch};

pub use clone::{STALL_TIMEOUT, parse_progress};
pub use rein_protocol::Project;

const FILE: &str = "projects.json";
/// Clones rein started and has not finished tidying up, so a folder one
/// leaves behind (the daemon was killed mid-clone) is known to be rein's own.
const UNFINISHED_FILE: &str = "unfinished-clones.json";
/// The managed folder's name under the home folder.
pub const MANAGED_DIR: &str = "rein";
/// Folders listed per directory; enough for any picker.
const MAX_ENTRIES: usize = 500;
/// How long an ended clone stays listed for a client that reconnects.
const KEEP_ENDED: Duration = Duration::from_secs(10 * 60);
/// At most one progress frame per clone this often; stage changes go at once.
const FRAME_INTERVAL: Duration = Duration::from_millis(250);
/// How long a daemon shutdown waits, for all clones together, for cancelled
/// clones' folders to go. It runs alongside the rest of the shutdown and must
/// fit inside the desktop shell's quit budget (3.5 s, `shutdown.rs`); a folder
/// left behind can be reclaimed on retry only if it still matches Git’s template.
pub const SHUTDOWN_CLONE_WAIT: Duration = Duration::from_secs(2);
/// How long a Cancel request waits before it answers, well inside a client's
/// request timeout. git is signalled at once; removing a big partial folder
/// can take longer, and the clone's `Cancelled` frame reports the end.
const CANCEL_REPLY_WAIT: Duration = Duration::from_secs(3);

#[derive(Default, Serialize, Deserialize)]
struct ProjectsFile {
    projects: Vec<Project>,
    /// The folder clones go into; absent means `~/rein`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    managed_root: Option<String>,
}

/// A clone recorded in [`UNFINISHED_FILE`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Unfinished {
    path: PathBuf,
    /// Git exited successfully. Only removing the matching marker remains.
    #[serde(default)]
    checked_out: bool,
    /// Older records have no proof in the matching Git config. Leave them alone.
    #[serde(default)]
    owner: String,
    /// The clone made the folder (it was not there, empty, before).
    fresh: bool,
}

/// A late reply has no authority to forget a newer clone at the same path.
pub(crate) struct PendingClones(std::sync::mpsc::Receiver<Unfinished>);

impl PendingClones {
    pub(crate) fn finish(self, service: &ProjectService) {
        let mut records = lock(&service.unfinished);
        let before = records.len();
        for gone in self.0.try_iter() {
            records.retain(|record| record != &gone);
        }
        if records.len() != before {
            service.save_unfinished(&records);
        }
    }
}

/// One background clone.
struct CloneJob {
    clone: ProjectClone,
    /// Set to true to stop git.
    cancel: watch::Sender<bool>,
    /// Turns true once the clone has ended and its folder is settled.
    ended: watch::Receiver<bool>,
    /// The destination, compared while the clone runs.
    path: PathBuf,
    ended_at: Option<Instant>,
}

/// Owns `projects.json` for this host.
pub struct ProjectService {
    path: PathBuf,
    host: HostId,
    home: PathBuf,
    projects: Mutex<Vec<Project>>,
    // Remote names belong to the host and are never persisted in projects.json.
    repository_names: std::sync::Mutex<BTreeMap<String, String>>,
    /// The managed folder the person chose; `None` is `~/rein`.
    managed_root: std::sync::Mutex<Option<PathBuf>>,
    clones: std::sync::Mutex<BTreeMap<String, CloneJob>>,
    // Serializes destination reservations, never with Cancel.
    // Inline AddProject clones have no background job in `clones`.
    destinations: std::sync::Mutex<Vec<PathBuf>>,
    /// [`UNFINISHED_FILE`], as loaded and kept up to date.
    unfinished: std::sync::Mutex<Vec<Unfinished>>,
    clone_events: broadcast::Sender<ProjectCloneEvent>,
    #[cfg(test)]
    clone_config: Option<PathBuf>,
    stall_timeout: Duration,
    fs: Option<Arc<crate::fs::FsService>>,
}

/// An inline request can be dropped while Git is running. Release the
/// reservation even in that case, retaining the durable recovery record.
struct InlineClone<'a>(&'a ProjectService, PathBuf);

impl Drop for InlineClone<'_> {
    fn drop(&mut self) {
        lock(&self.0.destinations).retain(|path| path != &self.1);
    }
}

fn invalid(message: impl Into<String>, hint: impl Into<String>) -> ProtoError {
    ProtoError::new(ProtoErrorCode::InvalidRequest, message, hint)
}

fn internal(message: impl Into<String>) -> ProtoError {
    ProtoError::plain(ProtoErrorCode::Internal, message)
}

/// Canonicalizes `path` without the `\\?\` prefix Windows adds, so the folder
/// picker and the sidebar show `C:\Users\...` rather than `\\?\C:\Users\...`.
fn canonical(path: &Path) -> std::io::Result<PathBuf> {
    std::fs::canonicalize(path).map(crate::service::strip_verbatim_prefix)
}

impl ProjectService {
    /// Loads the list from `data_dir`, treating a missing file as empty.
    pub fn open(data_dir: &Path, host: HostId) -> anyhow::Result<Self> {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"));
        Self::open_with_home(data_dir, host, home)
    }

    /// Like [`Self::open`] with an explicit home directory (tests).
    pub fn open_with_home(data_dir: &Path, host: HostId, home: PathBuf) -> anyhow::Result<Self> {
        let path = data_dir.join(FILE);
        let file: ProjectsFile = crate::atomic_file::read_json(&path)?.unwrap_or_default();
        let unfinished: Vec<Unfinished> = std::fs::read(data_dir.join(UNFINISHED_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Ok(Self {
            path,
            host,
            home,
            projects: Mutex::new(file.projects),
            repository_names: Default::default(),
            unfinished: std::sync::Mutex::new(unfinished),
            managed_root: std::sync::Mutex::new(file.managed_root.map(PathBuf::from)),
            clones: std::sync::Mutex::new(BTreeMap::new()),
            destinations: Default::default(),
            clone_events: broadcast::channel(256).0,
            #[cfg(test)]
            clone_config: None,
            stall_timeout: STALL_TIMEOUT,
            fs: None,
        })
    }

    pub(crate) fn check_unfinished(
        &self,
        startup: &mut crate::fs::startup::StartupPaths,
    ) -> PendingClones {
        let (send, receive) = std::sync::mpsc::channel();
        for leftover in lock(&self.unfinished).iter().cloned() {
            let Some(path) = leftover.path.to_str() else {
                continue;
            };
            let send = send.clone();
            startup.also_check(
                path.to_owned(),
                Box::new(move |_, deadline| {
                    if leftover
                        .path
                        .symlink_metadata()
                        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                        && leftover.path.parent().is_some_and(Path::is_dir)
                        && Instant::now() < deadline
                    {
                        let _ = send.send(leftover);
                    }
                }),
            );
        }
        PendingClones(receive)
    }

    /// Stops a clone after this long without progress instead of
    /// [`STALL_TIMEOUT`] (tests).
    pub fn with_clone_stall_timeout(mut self, timeout: Duration) -> Self {
        self.stall_timeout = timeout;
        self
    }

    /// Lets the IDE browse every registered project folder.
    pub fn with_fs(mut self, fs: Arc<crate::fs::FsService>) -> Self {
        Self::authorise_all(&fs, &self.projects.get_mut().clone());
        self.fs = Some(fs);
        self
    }

    /// The daemon checks project and thread roots together under one deadline.
    pub(crate) fn with_startup_fs(mut self, fs: Arc<crate::fs::FsService>) -> Self {
        self.fs = Some(fs);
        self
    }

    fn authorise_all(fs: &crate::fs::FsService, projects: &[Project]) {
        for project in projects {
            if let Err(error) = fs.allow_root(&project.path) {
                tracing::warn!(path = %project.path, %error, "skipping an unreadable project folder");
            }
        }
    }

    /// The host this service answers for.
    pub fn host(&self) -> &HostId {
        &self.host
    }

    /// The home folder projects are named relative to.
    pub fn home(&self) -> &Path {
        &self.home
    }

    /// Registered projects, oldest first.
    pub async fn list(&self) -> Vec<Project> {
        self.projects.lock().await.clone()
    }

    pub(crate) fn known_repository(&self, id: &str) -> Option<String> {
        lock(&self.repository_names).get(id).cloned()
    }

    pub(crate) fn remember_repository(&self, project: &Project) {
        let mut names = lock(&self.repository_names);
        if let Some(name) = &project.repo {
            names.insert(project.id.clone(), name.clone());
        } else {
            names.remove(&project.id);
        }
    }

    fn describe(&self, mut project: Project) -> Project {
        if project.git {
            match repo::read_key(Path::new(&project.path)) {
                Ok(name) => {
                    project.repo = name;
                    self.remember_repository(&project);
                }
                Err(_) => project.repo = self.known_repository(&project.id),
            }
        }
        project
    }

    /// Adds a project, creating or cloning its folder first when asked.
    pub async fn add(
        &self,
        source: ProjectSource,
        name: Option<String>,
    ) -> Result<Project, ProtoError> {
        let (path, expected) = match source {
            ProjectSource::Existing { path } => {
                let path = self.expand(&path)?;
                if !path.is_dir() {
                    return Err(invalid(
                        format!("{} is not a folder", path.display()),
                        "Pick an existing folder, or choose New folder to create one.",
                    ));
                }
                let path = canonical(&path).map_err(|error| {
                    internal(format!("could not open {}: {error}", path.display()))
                })?;
                (path, None)
            }
            ProjectSource::NewFolder {
                parent,
                name: folder,
                git_init,
            } => {
                let parent = self.existing_parent(&parent)?;
                let folder = segment(&folder)?;
                let path = parent.join(folder);
                self.refuse_chats_root(&path)?;
                check_effect()?;
                match std::fs::create_dir(&path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                        if path.is_symlink() || !is_empty_dir(&path) {
                            return Err(invalid(
                                format!("{} already exists and is not empty", path.display()),
                                "Choose another name, or use Open folder for an existing project.",
                            ));
                        }
                    }
                    Err(error) => {
                        return Err(internal(format!(
                            "could not create {}: {error}",
                            path.display()
                        )));
                    }
                }
                let opened =
                    same_file::Handle::from_path(&path).map_err(|e| internal(e.to_string()))?;
                check_destination(&path, &opened)?;
                if !is_empty_dir(&path) {
                    return Err(changed_folder());
                }
                // This destination was just created or verified empty. A
                // record from before the folder disappeared no longer applies.
                self.forget_unfinished(&path, "");
                if git_init {
                    git_at(
                        &path,
                        &opened,
                        &["init", "--quiet"],
                        Duration::from_secs(30),
                    )
                    .await?;
                }
                (path, Some(opened))
            }
            ProjectSource::Clone {
                url,
                parent,
                name: folder,
            } => {
                let url = clone_url(&url)?;
                let parent = self.existing_parent(&parent)?;
                let folder = match folder.filter(|value| !value.trim().is_empty()) {
                    Some(folder) => segment(&folder)?.to_owned(),
                    None => {
                        let name = repo_name(&url).ok_or_else(|| {
                            invalid(
                                "could not tell the repository name from the URL",
                                "Type a folder name for the clone.",
                            )
                        })?;
                        derived_folder(&name)?
                    }
                };
                let path = parent.join(&folder);
                self.refuse_chats_root(&path)?;
                if path.is_symlink() || path.exists() && !is_empty_dir(&path) {
                    let Some(record) = self.unfinished_at(&path) else {
                        return Err(invalid(
                            format!("{} already exists", path.display()),
                            "Choose another folder name, or open the existing folder instead.",
                        ));
                    };
                    if !self.reclaim_leftover(&record, &url).await {
                        return Err(incomplete_checkout(&path));
                    }
                }
                self.reserve_destination(&path, None)?;
                let _reservation = InlineClone(self, path.clone());
                // No total deadline: only a clone that stops making progress
                // is stopped. Background clones report the same progress.
                let (_cancel, never) = watch::channel(false);
                let owner = format!("cln_{}", uuid::Uuid::now_v7().simple());
                let fresh = !path.exists();
                if fresh {
                    check_effect()?;
                    std::fs::create_dir(&path).map_err(|e| internal(e.to_string()))?;
                }
                let opened =
                    same_file::Handle::from_path(&path).map_err(|e| internal(e.to_string()))?;
                check_destination(&path, &opened)?;
                if !is_empty_dir(&path) {
                    return Err(changed_folder());
                }
                check_effect()?;
                let record = Unfinished {
                    checked_out: false,
                    owner: owner.clone(),
                    path: path.clone(),
                    fresh,
                };
                self.note_unfinished(record.clone());
                let result = clone::run(
                    &parent,
                    &url,
                    &path,
                    &owner,
                    #[cfg(test)]
                    None,
                    self.stall_timeout,
                    never,
                    |_| {},
                )
                .await;
                check_destination(&path, &opened)?;
                self.refuse_chats_root(&path)?;
                check_effect()?;
                if let Err(failure) = result {
                    let mut error = failure.into_error();
                    if !self.clean_failed_clone(&record, &url, &opened).await {
                        error.hint = Some(incomplete_checkout(&path).message);
                    }
                    return Err(error);
                }
                self.note_checkout(record);
                (path, Some(opened))
            }
        };
        self.register(path, name, expected).await
    }

    async fn register(
        &self,
        path: PathBuf,
        name: Option<String>,
        expected: Option<same_file::Handle>,
    ) -> Result<Project, ProtoError> {
        if let Some(opened) = &expected {
            check_destination(&path, opened)?;
        }
        let retry = self.unfinished_at(&path).filter(|r| r.checked_out);
        let recheck = expected.is_some() || retry.is_some();
        let opened = match expected {
            Some(handle) => handle,
            None => same_file::Handle::from_path(&path).map_err(|e| internal(e.to_string()))?,
        };
        if let Some(record) = &retry
            && pending_marker(&path, record)
        {
            picker_path(&path)?;
            self.refuse_chats_root(&path)?;
            finish_checkout(&path, &opened, &record.owner).await?;
        }
        let project = self.prepare_project(&path, name)?;
        if let Some(record) = retry {
            self.forget_unfinished(&path, &record.owner);
        }
        // Do the common case's lookups before taking the registry lock.
        // A wait for a competing edit can outlive the selected folder.
        let mut projects = match self.projects.try_lock() {
            Ok(projects) => {
                if recheck {
                    check_destination(&path, &opened)?;
                }
                projects
            }
            Err(_) => {
                let projects = self.projects.lock().await;
                check_effect()?;
                check_destination(&path, &opened)?;
                self.refuse_chats_root(&path)?;
                self.check_checkout(&path)?;
                projects
            }
        };
        check_effect()?;
        // Older Windows projects can still carry the verbatim path prefix.
        if let Some(existing) = projects.iter().find(|existing| {
            existing.path == project.path
                || crate::service::strip_verbatim_prefix(PathBuf::from(&existing.path)) == path
        }) {
            let existing = existing.clone();
            drop(projects);
            return Ok(self.describe(existing));
        }
        let mut next = projects.clone();
        next.push(project.clone());
        self.save(&next)?;
        *projects = next;
        drop(projects);
        if let Some(fs) = &self.fs
            && let Err(error) = fs.allow_project(&path)
        {
            tracing::warn!(path = %project.path, %error, "the IDE cannot browse the new project");
        }
        // Every project that leaves here names its repository (ADR-134): an
        // add, a finished clone and a clone that reopened a folder alike, so
        // a client groups it with the same repository on other computers
        // without listing again. The stored list keeps none; it is read anew.
        Ok(self.describe(project))
    }

    fn unfinished_at(&self, path: &Path) -> Option<Unfinished> {
        // Release the records lock before reading the selected drive.
        lock(&self.unfinished)
            .iter()
            .find(|r| r.path == path)
            .cloned()
    }

    fn check_checkout(&self, path: &Path) -> Result<(), ProtoError> {
        refuse_incomplete(path, self.unfinished_at(path).as_ref())
    }

    /// All lookups on the selected drive happen here for startup recovery.
    pub(crate) fn prepare_project(
        &self,
        path: &Path,
        name: Option<String>,
    ) -> Result<Project, ProtoError> {
        picker_path(path)?;
        self.refuse_chats_root(path)?;
        self.check_checkout(path)?;
        let path_text = path.display().to_string();
        let git = path.join(".git").exists();
        Ok(Project {
            id: format!("prj_{}", uuid::Uuid::now_v7().simple()),
            host: self.host.clone(),
            name: name
                .map(|name| name.trim().to_owned())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| folder_name(path)),
            path: path_text,
            created_at: Utc::now(),
            git,
            repo: None,
        })
    }

    /// StartupPaths handles filesystem access. Commit only the prepared
    /// rows here so a slow mount cannot hold the registry lock.
    pub(crate) async fn recover_imports(&self, ready: Vec<Project>) -> Result<(), ProtoError> {
        let mut projects = self.projects.lock().await;
        let mut known: std::collections::HashSet<_> = projects
            .iter()
            .map(|p| crate::service::strip_verbatim_prefix(PathBuf::from(&p.path)))
            .collect();
        let mut next = projects.clone();
        next.extend(
            ready
                .into_iter()
                .filter(|p| known.insert(PathBuf::from(&p.path))),
        );
        if next.len() != projects.len() {
            self.save(&next)?;
            *projects = next;
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // The rein-managed folder
    // ------------------------------------------------------------------

    /// The folder rein clones repositories into, `<root>/<repository>`:
    /// `~/rein` unless the person chose another in Settings. It may not exist
    /// yet; whatever writes into it creates it. Other rein-owned folders (such
    /// as a chat's working folder) belong under it too.
    pub fn managed_root(&self) -> PathBuf {
        lock(&self.managed_root)
            .clone()
            .unwrap_or_else(|| self.default_managed_root())
    }

    /// `~/rein`, the managed folder when none is set.
    pub fn default_managed_root(&self) -> PathBuf {
        self.home.join(MANAGED_DIR)
    }

    /// Where new chats get their folders, `<managed root>/chats`. It is never
    /// a clone's folder or a project: a repository named `chats` clones to
    /// `chats-<owner>` instead.
    pub fn chats_root(&self) -> PathBuf {
        crate::chats::chats_root(&self.managed_root())
    }

    /// Refuses the chats folder as a project or a clone's destination.
    fn refuse_chats_root(&self, path: &Path) -> Result<(), ProtoError> {
        // Chats a 1.x daemon made live under `~/h4rn/chats` (ADR-066).
        let legacy =
            crate::chats::chats_root(&self.home.join(rein_protocol::legacy::LEGACY_APP_DIR));
        if same_folder(path, &self.chats_root()) || same_folder(path, &legacy) {
            return Err(invalid(
                format!("{} is where rein keeps chats", path.display()),
                "Choose another folder. Chats are listed in the sidebar's Chats group.",
            ));
        }
        Ok(())
    }

    /// Where clones go, for Settings.
    pub fn settings(&self) -> ProjectSettings {
        ProjectSettings {
            managed_root: self.managed_root().display().to_string(),
            default_managed_root: self.default_managed_root().display().to_string(),
        }
    }

    /// Changes the managed folder; `None` or an empty path goes back to `~/rein`.
    /// Projects already cloned stay where they are.
    pub async fn set_managed_root(
        &self,
        root: Option<&str>,
    ) -> Result<ProjectSettings, ProtoError> {
        let root = match root.filter(|root| !root.trim().is_empty()) {
            Some(root) => Some(self.expand(root)?),
            None => None,
        };
        if let Some(root) = &root
            && root.exists()
            && !root.is_dir()
        {
            return Err(invalid(
                format!("{} is a file, not a folder", root.display()),
                "Choose a folder for cloned repositories.",
            ));
        }
        let root = root.filter(|root| *root != self.default_managed_root());
        let projects = self.projects.lock().await;
        check_effect()?;
        let previous = std::mem::replace(&mut *lock(&self.managed_root), root);
        if let Err(error) = self.save(&projects) {
            *lock(&self.managed_root) = previous;
            return Err(error);
        }
        Ok(self.settings())
    }

    // ------------------------------------------------------------------
    // Background clones
    // ------------------------------------------------------------------

    /// Progress frames for every background clone.
    pub fn subscribe_clones(&self) -> broadcast::Receiver<ProjectCloneEvent> {
        self.clone_events.subscribe()
    }

    /// Running clones and the ones that ended in the last minutes, oldest first.
    pub fn clones(&self) -> Vec<ProjectClone> {
        let mut jobs = lock(&self.clones);
        prune(&mut jobs);
        jobs.values().map(|job| job.clone.clone()).collect()
    }

    /// Starts cloning `url` into `parent` (the managed folder when `None`)
    /// and answers at once; progress arrives through [`Self::subscribe_clones`].
    ///
    /// The folder is `<parent>/<folder or repository name>`. When that folder
    /// already holds the same repository it is opened as a project instead.
    /// When it holds something else and no folder name was given,
    /// `<repository>-<owner>` is tried before giving up. `submission_id` is
    /// the client's id for this start; the clone carries it in every report.
    pub async fn start_clone(
        self: &Arc<Self>,
        url: &str,
        parent: Option<&str>,
        folder: Option<&str>,
        name: Option<String>,
        submission_id: Option<String>,
    ) -> Result<ProjectClone, ProtoError> {
        let url = clone_url(url)?;
        let parent = match parent.filter(|parent| !parent.trim().is_empty()) {
            Some(parent) => self.existing_parent(parent)?,
            None => {
                let root = self.managed_root();
                picker_path(&root)?;
                check_effect()?;
                std::fs::create_dir_all(&root).map_err(|error| {
                    ProtoError::new(
                        ProtoErrorCode::Internal,
                        format!("could not create {}: {error}", root.display()),
                        "Choose another folder for cloned repositories in Settings.",
                    )
                })?;
                let root = canonical(&root).map_err(|error| internal(error.to_string()))?;
                picker_path(&root)?;
                root
            }
        };
        let folder = folder
            .filter(|folder| !folder.is_empty())
            .map(|folder| segment(folder).map(str::to_owned))
            .transpose()?;
        let busy: Vec<PathBuf> = lock(&self.clones)
            .values()
            .filter(|job| job.clone.state == CloneState::Running)
            .map(|job| job.path.clone())
            .collect();
        let leftovers = lock(&self.unfinished).clone();
        let destination = clone_destination(
            self,
            &parent,
            &url,
            folder.as_deref(),
            &busy,
            &leftovers,
            &self.chats_root(),
        )
        .await?;

        let clone_id = format!("cln_{}", uuid::Uuid::now_v7().simple());
        let (path, fresh) = match destination {
            Destination::Reuse(path, opened) => {
                let project = self.register(path.clone(), name, Some(opened)).await?;
                let now = Utc::now();
                let clone = ProjectClone {
                    clone_id: clone_id.clone(),
                    host: self.host.clone(),
                    url: display_url(&url),
                    path: project.path.clone(),
                    state: CloneState::Done,
                    stage: CloneStage::Checkout,
                    stage_percent: Some(100),
                    percent: Some(100),
                    received_bytes: None,
                    bytes_per_second: None,
                    stalled: false,
                    error: None,
                    project: Some(project),
                    reused: true,
                    started_at: now,
                    finished_at: Some(now),
                    submission_id,
                };
                let (cancel, _) = watch::channel(false);
                let (_, ended) = watch::channel(true);
                let mut jobs = lock(&self.clones);
                prune(&mut jobs);
                jobs.insert(
                    clone_id,
                    CloneJob {
                        clone: clone.clone(),
                        cancel,
                        ended,
                        path,
                        ended_at: Some(Instant::now()),
                    },
                );
                drop(jobs);
                let _ = self.clone_events.send(ProjectCloneEvent {
                    clone: clone.clone(),
                });
                return Ok(clone);
            }
            Destination::Clone { path, existed } => (path, !existed),
        };

        let clone = ProjectClone {
            clone_id: clone_id.clone(),
            host: self.host.clone(),
            url: display_url(&url),
            path: path.display().to_string(),
            state: CloneState::Running,
            stage: CloneStage::Connecting,
            stage_percent: None,
            percent: None,
            received_bytes: None,
            bytes_per_second: None,
            stalled: false,
            error: None,
            project: None,
            reused: false,
            started_at: Utc::now(),
            finished_at: None,
            submission_id,
        };
        // A hung mount must not keep runtime shutdown waiting for a
        // blocking task. Bound detached clone workers across connections.
        static CLONES: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(16);
        let slot = CLONES.try_acquire().map_err(|_| {
            ProtoError::plain(
                ProtoErrorCode::RateLimited,
                "Too many clones in progress. Try again.",
            )
        })?;
        let (cancel, cancel_rx) = watch::channel(false);
        let (ended_tx, ended) = watch::channel(false);
        self.reserve_destination(
            &path,
            Some(CloneJob {
                clone: clone.clone(),
                cancel,
                ended,
                path: path.clone(),
                ended_at: None,
            }),
        )?;
        let service = Arc::clone(self);
        let permission = crate::server::current_permission();
        let runtime = tokio::runtime::Handle::current();
        let (begin, ready) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("rein-clone".into())
            .spawn(move || {
                let _slot = slot;
                if ready.recv().is_err() {
                    return;
                }
                runtime.block_on(crate::server::checked_task(permission, async move {
                    service
                        .run_clone(clone_id, parent, url, path, fresh, name, cancel_rx)
                        .await;
                    let _ = ended_tx.send(true);
                }))
            })
            .map_err(|e| {
                lock(&self.clones).remove(&clone.clone_id);
                internal(e.to_string())
            })?;
        let _ = self.clone_events.send(ProjectCloneEvent {
            clone: clone.clone(),
        });
        let _ = begin.send(());
        Ok(clone)
    }

    /// Stops a running clone, cleans up owned metadata and returns its
    /// state. It answers within [`CANCEL_REPLY_WAIT`]: a clone still tidying
    /// up then is returned as running, and its `Cancelled` frame follows. An
    /// ended clone is returned as it is.
    pub async fn cancel_clone(&self, clone_id: &str) -> Result<ProjectClone, ProtoError> {
        let mut ended = {
            let jobs = lock(&self.clones);
            let job = jobs.get(clone_id).ok_or_else(|| {
                ProtoError::plain(
                    ProtoErrorCode::NotFound,
                    format!("no clone {clone_id} on this host"),
                )
            })?;
            if job.clone.state != CloneState::Running {
                return Ok(job.clone.clone());
            }
            check_effect()?;
            let _ = job.cancel.send(true);
            job.ended.clone()
        };
        let _ = tokio::time::timeout(CANCEL_REPLY_WAIT, ended.wait_for(|ended| *ended)).await;
        lock(&self.clones)
            .get(clone_id)
            .map(|job| job.clone.clone())
            .ok_or_else(|| internal("the clone disappeared while it was being cancelled"))
    }

    pub(crate) fn cloning(&self) -> bool {
        lock(&self.clones)
            .values()
            .any(|job| job.clone.state == CloneState::Running)
    }

    /// Wait up to SHUTDOWN_CLONE_WAIT for all clones together.
    pub async fn shutdown(&self) {
        let running: Vec<watch::Receiver<bool>> = lock(&self.clones)
            .values()
            .filter(|job| job.clone.state == CloneState::Running)
            .map(|job| {
                let _ = job.cancel.send(true);
                job.ended.clone()
            })
            .collect();
        let all = async {
            for mut ended in running {
                let _ = ended.wait_for(|ended| *ended).await;
            }
        };
        let _ = tokio::time::timeout(SHUTDOWN_CLONE_WAIT, all).await;
    }

    /// A background job and a synchronous Add Project request must see
    /// one another before either creates the folder or records ownership.
    fn reserve_destination(&self, path: &Path, job: Option<CloneJob>) -> Result<(), ProtoError> {
        let mut inline = lock(&self.destinations);
        let mut jobs = lock(&self.clones);
        prune(&mut jobs);
        if inline.iter().any(|active| active == path)
            || jobs
                .values()
                .any(|job| job.clone.state == CloneState::Running && job.path == path)
        {
            return Err(already_cloning(path));
        }
        check_effect()?;
        if let Some(job) = job {
            jobs.insert(job.clone.clone_id.clone(), job);
        } else {
            inline.push(path.to_path_buf());
        }
        Ok(())
    }

    /// Records a clone as started; it stays recorded until its folder is a
    /// repository or is gone again.
    fn note_unfinished(&self, clone: Unfinished) {
        let mut unfinished = lock(&self.unfinished);
        unfinished.retain(|known| known.path != clone.path);
        unfinished.push(clone);
        self.save_unfinished(&unfinished);
    }

    // Keep proof of a successful checkout across a config lock, timeout or
    // restart. An interrupted checkout can have a valid HEAD too.
    fn note_checkout(&self, mut record: Unfinished) {
        record.checked_out = true;
        self.note_unfinished(record);
    }

    fn forget_unfinished(&self, path: &Path, owner: &str) {
        let mut unfinished = lock(&self.unfinished);
        let before = unfinished.len();
        unfinished.retain(|known| known.path != path || known.owner != owner);
        if unfinished.len() != before {
            self.save_unfinished(&unfinished);
        }
    }

    fn save_unfinished(&self, unfinished: &[Unfinished]) {
        let Some(dir) = self.path.parent() else {
            return;
        };
        let file = dir.join(UNFINISHED_FILE);
        let written = serde_json::to_vec(unfinished)
            .map_err(std::io::Error::other)
            .and_then(|body| crate::atomic_file::write_atomic(&file, &body));
        if let Err(error) = written {
            tracing::warn!(path = %file.display(), %error, "could not record unfinished clones");
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_clone(
        &self,
        clone_id: String,
        parent: PathBuf,
        url: String,
        path: PathBuf,
        fresh: bool,
        name: Option<String>,
        cancel: watch::Receiver<bool>,
    ) {
        let record = Unfinished {
            checked_out: false,
            path: path.clone(),
            fresh,
            owner: clone_id.clone(),
        };
        let mut last_frame: Option<Instant> = None;
        let mut kept = false;
        let outcome = async {
            if *cancel.borrow() {
                return Err(None);
            }
            self.refuse_chats_root(&path).map_err(Some)?;
            check_effect().map_err(Some)?;
            if fresh {
                std::fs::create_dir(&path).map_err(|e| {
                    Some(internal(format!(
                        "could not reserve {}: {e}",
                        path.display()
                    )))
                })?;
            }
            if canonical(&path).ok().as_ref() != Some(&path) || !is_empty_dir(&path) {
                return Err(Some(changed_folder()));
            }
            let opened =
                same_file::Handle::from_path(&path).map_err(|e| Some(internal(e.to_string())))?;
            check_effect().map_err(Some)?;
            self.note_unfinished(record.clone());
            let result = clone::run(
                &parent,
                &url,
                &path,
                &clone_id,
                #[cfg(test)]
                self.clone_config.as_deref(),
                self.stall_timeout,
                cancel,
                |tick| {
                    let mut jobs = lock(&self.clones);
                    let Some(job) = jobs.get_mut(&clone_id) else {
                        return;
                    };
                    let clone = &mut job.clone;
                    let urgent = match tick {
                        clone::Tick::Progress(line) => {
                            let changed = clone.stage != line.stage;
                            clone.stage = line.stage;
                            clone.stage_percent = line.percent;
                            if let Some(overall) = clone::overall_percent(line.stage, line.percent)
                            {
                                clone.percent =
                                    Some(clone.percent.map_or(overall, |old| old.max(overall)));
                            }
                            if line.bytes.is_some() {
                                clone.received_bytes = line.bytes;
                            }
                            if line.stage == CloneStage::Receiving {
                                clone.bytes_per_second = line.speed.or(clone.bytes_per_second);
                            } else {
                                clone.bytes_per_second = None;
                            }
                            clone.stalled = false;
                            changed
                        }
                        clone::Tick::Stalled(stalled) => {
                            clone.stalled = stalled;
                            true
                        }
                    };
                    let due = last_frame.is_none_or(|at| at.elapsed() >= FRAME_INTERVAL);
                    if urgent || due {
                        last_frame = Some(Instant::now());
                        let _ = self.clone_events.send(ProjectCloneEvent {
                            clone: clone.clone(),
                        });
                    }
                },
            )
            .await;

            let unchanged = canonical(&path).ok().as_ref() == Some(&path)
                && same_file::Handle::from_path(&path).ok().as_ref() == Some(&opened);
            if !unchanged || self.refuse_chats_root(&path).is_err() {
                self.forget_unfinished(&path, &clone_id);
                return Err(Some(changed_folder()));
            }
            check_effect().map_err(Some)?;
            if let Err(failure) = result {
                kept = !self.clean_failed_clone(&record, &url, &opened).await;
                return Err(match failure {
                    clone::CloneFailure::Cancelled => None,
                    failure => Some(failure.into_error()),
                });
            }
            // Git finished. Even if registration fails, this checkout may
            // already contain the person's work and must never be removed.
            self.note_checkout(record);
            self.register(path.clone(), name, Some(opened))
                .await
                .map_err(Some)
        }
        .await;
        let mut jobs = lock(&self.clones);
        let Some(job) = jobs.get_mut(&clone_id) else {
            return;
        };
        job.ended_at = Some(Instant::now());
        let clone = &mut job.clone;
        clone.finished_at = Some(Utc::now());
        clone.stalled = false;
        clone.bytes_per_second = None;
        match outcome {
            Ok(project) => {
                clone.state = CloneState::Done;
                clone.stage_percent = Some(100);
                clone.percent = Some(100);
                clone.path = project.path.clone();
                clone.project = Some(project);
            }
            Err(None) => {
                clone.state = CloneState::Cancelled;
                if kept {
                    clone.error = Some(incomplete_checkout(&path));
                }
            }
            Err(Some(mut error)) => {
                clone.state = CloneState::Failed;
                if kept {
                    error.hint = Some(incomplete_checkout(&path).message);
                }
                clone.error = Some(error);
            }
        }
        let _ = self.clone_events.send(ProjectCloneEvent {
            clone: clone.clone(),
        });
    }

    /// Renames one project.
    pub async fn rename(&self, project_id: &str, name: &str) -> Result<Project, ProtoError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(invalid("a project needs a name", "Type a name."));
        }
        let mut projects = self.projects.lock().await;
        let mut next = projects.clone();
        let project = next
            .iter_mut()
            .find(|project| project.id == project_id)
            .ok_or_else(|| not_found(project_id))?;
        project.name = name.to_owned();
        let project = project.clone();
        self.save(&next)?;
        *projects = next;
        drop(projects);
        Ok(self.describe(project))
    }

    /// Removes one project from the list. The folder is kept.
    pub async fn remove(&self, project_id: &str) -> Result<(), ProtoError> {
        let mut projects = self.projects.lock().await;
        let before = projects.len();
        let mut next = projects.clone();
        next.retain(|project| project.id != project_id);
        if next.len() == before {
            return Err(not_found(project_id));
        }
        self.save(&next)?;
        *projects = next;
        lock(&self.repository_names).remove(project_id);
        Ok(())
    }

    /// Lexical only. Use the same key before admitting a possibly blocking lookup.
    pub(crate) fn browse_path(&self, path: Option<&str>) -> Result<PathBuf, ProtoError> {
        match path.filter(|path| !path.trim().is_empty()) {
            Some(path) => self.expand(path),
            None => Ok(self.home.clone()),
        }
    }

    /// Lists the folders inside one directory.
    pub fn browse(&self, path: Option<&str>) -> Result<DirectoryListing, ProtoError> {
        let path = self.browse_path(path)?;
        let path = canonical(&path).map_err(|error| {
            invalid(
                format!("cannot open {}: {error}", path.display()),
                "Check the path, or start from your home folder.",
            )
        })?;
        picker_path(&path)?;
        if !path.is_dir() {
            return Err(invalid(
                format!("{} is not a folder", path.display()),
                "Pick a folder.",
            ));
        }
        let opened = same_file::Handle::from_path(&path).map_err(|error| {
            invalid(
                format!("cannot open {}: {error}", path.display()),
                "Choose a readable folder.",
            )
        })?;
        let reader = std::fs::read_dir(&path).map_err(|error| {
            invalid(
                format!("cannot read {}: {error}", path.display()),
                "rein needs read access to this folder.",
            )
        })?;
        let (entries, git) = browse::entries(&path, reader);
        if canonical(&path).ok().as_ref() != Some(&path)
            || same_file::Handle::from_path(&path).ok().as_ref() != Some(&opened)
        {
            return Err(invalid(
                "This folder changed during browsing.",
                "Open it again.",
            ));
        }
        Ok(DirectoryListing {
            git,
            parent: path.parent().map(|parent| parent.display().to_string()),
            home: self.home.display().to_string(),
            path: path.display().to_string(),
            entries,
        })
    }

    fn existing_parent(&self, parent: &str) -> Result<PathBuf, ProtoError> {
        let parent = self.expand(parent)?;
        if !parent.is_dir() {
            return Err(invalid(
                format!("{} does not exist", parent.display()),
                "Pick an existing folder to create the project in.",
            ));
        }
        let parent = canonical(&parent).map_err(|error| {
            invalid(
                format!("cannot resolve {}: {error}", parent.display()),
                "Pick an existing folder.",
            )
        })?;
        picker_path(&parent)?;
        Ok(parent)
    }

    /// Expands `~` and requires an absolute result.
    fn expand(&self, path: &str) -> Result<PathBuf, ProtoError> {
        let expanded = if path == "~" {
            self.home.clone()
        } else if let Some(rest) = path.strip_prefix("~/") {
            self.home.join(rest)
        } else {
            PathBuf::from(path)
        };
        // git cannot create a folder under a `\\?\C:\...` path, and a project
        // saved before paths were simplified still hands one back.
        let expanded = crate::service::strip_verbatim_prefix(expanded);
        if !expanded.is_absolute() {
            return Err(invalid(
                format!("{path} is not an absolute path"),
                "Start the path with / or ~.",
            ));
        }
        picker_path(&expanded)?;
        Ok(expanded)
    }

    fn save(&self, projects: &[Project]) -> Result<(), ProtoError> {
        let managed_root = lock(&self.managed_root)
            .as_ref()
            .map(|root| root.display().to_string());
        let body = serde_json::to_vec_pretty(&ProjectsFile {
            projects: projects.to_vec(),
            managed_root,
        })
        .map_err(|error| internal(format!("could not encode projects: {error}")))?;
        check_effect()?;
        crate::atomic_file::write_atomic(&self.path, &body)
            .map_err(|error| internal(format!("could not save projects: {error}")))
    }
}

// JavaScript trim includes BOM, and Rust additionally recognizes NEL.
fn workspace_space(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}

/// Older clients trim workspace keys. Refuse ambiguous roots before
/// browsing or registering them, including aliases and trailing separators.
pub(crate) fn picker_path(path: &Path) -> Result<(), ProtoError> {
    let Some(raw) = path.to_str() else {
        return Err(invalid(
            "The folder name is not valid UTF-8.",
            "Choose another folder.",
        ));
    };
    let trimmed = path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.trim_end_matches(workspace_space) != name);
    // Windows may normalize intermediate segments as well. A space inside
    // a POSIX path does not change the key of a nested project.
    let windows_alias = cfg!(windows) && path.components().any(|c| {
        matches!(c,Component::Normal(name) if name.to_str().is_some_and(|name|name.ends_with([' ','.'])))
    });
    if raw.trim_start_matches(workspace_space) != raw || trimmed || windows_alias {
        return Err(invalid(
            "This path contains a folder name that could open a different folder.",
            "Choose a folder without trailing spaces or a Windows trailing dot.",
        ));
    }
    Ok(())
}

fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Drops ended clones nobody needs any more.
fn prune(jobs: &mut BTreeMap<String, CloneJob>) {
    jobs.retain(|_, job| job.ended_at.is_none_or(|at| at.elapsed() < KEEP_ENDED));
}

fn already_cloning(path: &Path) -> ProtoError {
    ProtoError::new(
        ProtoErrorCode::Conflict,
        format!("{} is already being cloned", path.display()),
        "Wait for that clone to finish, or cancel it first.",
    )
}

fn changed_folder() -> ProtoError {
    ProtoError::plain(
        ProtoErrorCode::Conflict,
        "The project folder changed before registration.",
    )
}

fn check_destination(path: &Path, opened: &same_file::Handle) -> Result<(), ProtoError> {
    if canonical(path).ok().as_deref() != Some(path)
        || same_file::Handle::from_path(path).ok().as_ref() != Some(opened)
    {
        return Err(changed_folder());
    }
    Ok(())
}

fn pending_marker(path: &Path, record: &Unfinished) -> bool {
    record.checked_out
        && !record.owner.is_empty()
        && !path.join(".git").is_symlink()
        && !path.join(".git/config").is_symlink()
        && crate::worktrees::git::read_config(&path.join(".git/config"))
            .is_some_and(|bytes| marker(&bytes) == Some(record.owner.as_bytes()))
}

async fn finish_checkout(
    path: &Path,
    opened: &same_file::Handle,
    owner: &str,
) -> Result<(), ProtoError> {
    check_destination(path, opened)?;
    let result = git_at(
        path,
        opened,
        &[
            "config",
            "--local",
            "--unset",
            "rein.incomplete",
            &format!("^{owner}$"),
        ],
        Duration::from_secs(10),
    )
    .await;
    check_destination(path, opened)?;
    result.map_err(|mut error| {
        error.hint = Some(
            "The checkout finished. Open the folder again to retry clearing its marker.".into(),
        );
        error
    })
}

fn incomplete_checkout(path: &Path) -> ProtoError {
    ProtoError::new(
        ProtoErrorCode::Conflict,
        format!("An unfinished clone was kept in {}.", path.display()),
        "Keep any work you need and clone into another folder.",
    )
}

// Git writes the marker in the local [rein] section before checkout.
// A commit may exist long before Git writes the index or the last file.
fn marker(config: &[u8]) -> Option<&[u8]> {
    let mut rein = false;
    for raw in config.split(|b| *b == b'\n') {
        let line = raw.trim_ascii();
        if line.starts_with(b"[") {
            rein = line
                .split_inclusive(|b| *b == b']')
                .next()?
                .eq_ignore_ascii_case(b"[rein]");
        } else if rein {
            let mut parts = line.splitn(2, |b| *b == b'=');
            if parts
                .next()?
                .trim_ascii()
                .eq_ignore_ascii_case(b"incomplete")
            {
                return Some(parts.next().unwrap_or_default().trim_ascii());
            }
        }
    }
    None
}

fn refuse_incomplete(path: &Path, record: Option<&Unfinished>) -> Result<(), ProtoError> {
    // Older daemons recorded the destination but wrote no Git marker.
    // HEAD alone cannot distinguish a finished checkout from a partial one.
    if record.is_some_and(|record| record.owner.is_empty()) {
        return Err(incomplete_checkout(path));
    }
    let config = path.join(".git/config");
    if config.symlink_metadata().is_err_and(|e| {
        matches!(
            e.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
        )
    }) {
        return Ok(());
    }
    let contents = crate::worktrees::git::read_config(&config).ok_or_else(|| {
        invalid(
            format!(
                "Could not check {} for an unfinished clone.",
                path.display()
            ),
            "Check the local Git configuration.",
        )
    })?;
    if marker(&contents).is_some() {
        let mut error = incomplete_checkout(path);
        error.hint = Some(
            "The local Git config still marks this clone as unfinished. Remove rein.incomplete only after verifying the checkout is complete, or clone into another folder.".into(),
        );
        return Err(error);
    }
    Ok(())
}

/// A marker proves who started the clone, not that nobody has used it
/// since. Only reclaim the initial, unborn Git layout. A detached HEAD,
/// loose or packed refs, a different ref store or an unreadable directory
/// could all hide local history. Check again after moving the metadata.
fn unborn_clone(git: &Path) -> bool {
    crate::worktrees::git::read_bounded(&git.join("HEAD"))
        .is_some_and(|head| head.starts_with(b"ref: refs/heads/"))
        && ["packed-refs", "reftable", "commondir", "logs", "index"]
            .iter()
            .all(|name| {
                git.join(name)
                    .symlink_metadata()
                    .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
            })
        && git
            .join("refs")
            .symlink_metadata()
            .is_ok_and(|m| m.is_dir())
        && std::fs::read_dir(git.join("refs")).is_ok_and(|mut entries| {
            entries.all(|entry| {
                entry.is_ok_and(|entry| {
                    entry.file_type().is_ok_and(|kind| kind.is_dir()) && is_empty_dir(&entry.path())
                })
            })
        })
}

/// Only remove Git metadata carrying this clone's marker, never the
/// checkout recursively. A concurrent chat or a person's files survive.
fn discard_if(
    record: &Unfinished,
    deadline: Option<Instant>,
    verified: impl Fn(&Path) -> bool,
) -> bool {
    let path = &record.path;
    let git = path.join(".git");
    if check_effect().is_err()
        || record.checked_out
        || record.owner.is_empty()
        || canonical(path).ok().as_ref() != Some(path)
        || !holds_only_git(path)
        || git.is_symlink()
        || !verified(&git)
    {
        return false;
    }
    let Some(config) = crate::worktrees::git::read_bounded(&git.join("config")) else {
        return false;
    };
    if marker(&config) != Some(record.owner.as_bytes()) || !unborn_clone(&git) {
        return false;
    }
    // Move just this metadata aside. Never recurse over the destination.
    // A late replacement must still have the same identity before removal.
    let Ok(opened) = same_file::Handle::from_path(&git) else {
        return false;
    };
    if check_effect().is_err() {
        return false;
    }
    let Ok(temp) = tempfile::Builder::new()
        .prefix(".rein-cleanup-")
        .tempdir_in(path)
    else {
        return false;
    };
    let quarantine = temp.keep();
    let moved = quarantine.join("partial");
    // Once moved, finish the identity and contents checks. A timeout must
    // leave an unverified clone at its original path for the next retry.
    if check_effect().is_err()
        || !verified(&git)
        || deadline.is_some_and(|end| Instant::now() >= end)
        || std::fs::rename(&git, &moved).is_err()
    {
        let _ = std::fs::remove_dir(&quarantine);
        return false;
    }
    if check_effect().is_err()
        || moved.is_symlink()
        || same_file::Handle::from_path(&moved).ok().as_ref() != Some(&opened)
        || crate::worktrees::git::read_bounded(&moved.join("config")).as_ref() != Some(&config)
        || !unborn_clone(&moved)
        || !verified(&moved)
        || std::fs::remove_dir_all(&moved).is_err()
    {
        return false;
    }
    let _ = std::fs::remove_dir(&quarantine);
    !record.fresh || std::fs::remove_dir(path).is_ok()
}

/// Where a clone goes.
#[derive(Debug, PartialEq, Eq)]
enum Destination {
    /// Clone into this folder; `existed` when it was already there, empty.
    Clone { path: PathBuf, existed: bool },
    /// The folder already holds this repository.
    Reuse(PathBuf, same_file::Handle),
}

/// What a candidate folder holds.
enum Occupant {
    Free {
        existed: bool,
    },
    Same(same_file::Handle),
    /// A checkout still marked incomplete, or without a commit.
    Partial,
    Other,
}

/// Compare folders through links, including the parent of a missing child.
fn same_folder(left: &Path, right: &Path) -> bool {
    // A reserved child (especially chats) need not exist yet. Compare
    // the actual parent even when one spelling passes through a link.
    let resolve = |path: &Path| {
        canonical(path)
            .ok()
            .or_else(|| Some(canonical(path.parent()?).ok()?.join(path.file_name()?)))
            .unwrap_or_else(|| path.to_path_buf())
    };
    if left == right {
        return true;
    }
    let (left, right) = (resolve(left), resolve(right));
    left == right
        || (cfg!(windows)
            && left.parent() == right.parent()
            && left
                .file_name()
                .zip(right.file_name())
                .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b)))
}

async fn occupant(path: &Path, url: &str, record: Option<&Unfinished>) -> Occupant {
    if path.is_symlink() {
        return Occupant::Other;
    }
    if !path.exists() {
        return Occupant::Free { existed: false };
    }
    if !path.is_dir() {
        return Occupant::Other;
    }
    if is_empty_dir(path) {
        return Occupant::Free { existed: true };
    }
    let git = path.join(".git");
    // Never ask Git to interpret a marked clone's config, includes or
    // linked metadata. The retry compares the URL in the raw bytes.
    if let Some(record) = record
        && !record.checked_out
        && (record.owner.is_empty()
            || !git.symlink_metadata().is_ok_and(|meta| meta.is_dir())
            || crate::worktrees::git::read_bounded(&git.join("config"))
                .is_none_or(|bytes| marker(&bytes).is_some()))
    {
        return Occupant::Partial;
    }
    if !git.exists() {
        return Occupant::Other;
    }
    let Ok(opened) = same_file::Handle::from_path(path) else {
        return Occupant::Other;
    };
    match git_output(
        path,
        &["remote", "get-url", "origin"],
        Duration::from_secs(10),
    )
    .await
    {
        Ok(origin) if same_repository(origin.trim(), url) => {}
        _ => return Occupant::Other,
    }
    if refuse_incomplete(path, record).is_err()
        && !record.is_some_and(|record| pending_marker(path, record))
    {
        return Occupant::Partial;
    }
    // A clone killed part-way (the daemon quit or crashed) leaves `.git` with
    // origin set and nothing checked out; that folder is not the repository.
    match git_output(
        path,
        &["rev-parse", "--verify", "-q", "HEAD^{commit}"],
        Duration::from_secs(10),
    )
    .await
    {
        Ok(_) => Occupant::Same(opened),
        Err(_) => Occupant::Partial,
    }
}

/// Picks the folder for a clone of `url` under `parent`.
///
/// `reserved` (the chats folder) is never a destination: a repository named
/// like it moves on to `<repository>-<owner>`, and a typed folder name that
/// lands on it is refused.
///
/// An incomplete checkout is occupied unless the original job is gone
/// and every entry still matches a fresh clone of the same repository.
async fn clone_destination(
    projects: &ProjectService,
    parent: &Path,
    url: &str,
    folder: Option<&str>,
    busy: &[PathBuf],
    leftovers: &[Unfinished],
    reserved: &Path,
) -> Result<Destination, ProtoError> {
    let explicit = folder.is_some();
    let name = match folder {
        Some(folder) => folder.to_owned(),
        None => {
            let name = repo_name(url).ok_or_else(|| {
                invalid(
                    "could not tell the repository name from the URL",
                    "Type a folder name for the clone.",
                )
            })?;
            derived_folder(&name)?
        }
    };
    let mut candidates = vec![name.clone()];
    if !explicit && let Some(owner) = repo_owner(url) {
        candidates.push(format!("{name}-{owner}"));
    }
    for candidate in candidates {
        let candidate = if explicit {
            candidate
        } else {
            derived_folder(&candidate)?
        };
        let path = parent.join(&candidate);
        if same_folder(&path, reserved) {
            if explicit {
                return Err(invalid(
                    format!("{} is where rein keeps chats", path.display()),
                    "Choose another folder name.",
                ));
            }
            continue;
        }
        if busy.contains(&path) {
            return Err(already_cloning(&path));
        }
        let record = leftovers.iter().find(|known| known.path == path);
        match occupant(&path, url, record).await {
            Occupant::Free { existed } => return Ok(Destination::Clone { path, existed }),
            Occupant::Same(opened) => return Ok(Destination::Reuse(path, opened)),
            Occupant::Partial => {
                if let Some(record) = record
                    && projects.reclaim_leftover(record, url).await
                {
                    return Ok(Destination::Clone {
                        path,
                        existed: !record.fresh,
                    });
                }
                if explicit {
                    return Err(incomplete_checkout(&path));
                }
            }
            Occupant::Other => {}
        }
    }
    let path = parent.join(&name);
    Err(invalid(
        format!("{} already exists and holds something else", path.display()),
        "Choose another folder name.",
    ))
}

/// Use the same forge, port and path rules as the project list. A file
/// URL names an actual directory, where even a .git suffix can matter.
fn same_repository(left: &str, right: &str) -> bool {
    let left = left.trim().trim_end_matches('/');
    let right = right.trim().trim_end_matches('/');
    if left.starts_with("file://") || right.starts_with("file://") {
        if left == right {
            return true;
        }
        if left.strip_suffix(".git") != Some(right) && right.strip_suffix(".git") != Some(left) {
            return false;
        }
        // Accept the optional suffix unless it names a different local
        // directory. An inaccessible path is not proof of a missing one.
        let local = |value: &str| {
            let url = url::Url::parse(value).ok()?;
            if url.host().is_some() || url.query().is_some() || url.fragment().is_some() {
                return None;
            }
            url.to_file_path().ok()
        };
        let (Some(a), Some(b)) = (local(left), local(right)) else {
            return false;
        };
        use std::io::ErrorKind::NotFound;
        return match (canonical(&a), canonical(&b)) {
            (Ok(a), Ok(b)) => a == b,
            (Err(e), Ok(_)) | (Ok(_), Err(e)) => e.kind() == NotFound,
            (Err(a), Err(b)) => a.kind() == NotFound && b.kind() == NotFound,
        };
    }
    repo::checkout_key(left).is_some_and(|key| repo::checkout_key(right).as_ref() == Some(&key))
}

/// `https://user:token@host/owner/repo` without the credentials.
fn display_url(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest)) => {
            let (authority, path) = rest
                .split_once('/')
                .map_or((rest, None), |(a, p)| (a, Some(p)));
            let host = authority.rsplit('@').next().unwrap_or(authority);
            match path {
                Some(path) => format!("{scheme}://{host}/{path}"),
                None => format!("{scheme}://{host}"),
            }
        }
        None => url.to_owned(),
    }
}

/// The repository's owner, for a `<repo>-<owner>` folder name.
fn repo_owner(url: &str) -> Option<String> {
    let trimmed = url.trim().trim_end_matches('/');
    let mut parts = trimmed.rsplit(['/', ':']);
    parts.next()?;
    let owner = parts.next()?;
    segment(owner).ok().map(str::to_owned)
}

fn not_found(project_id: &str) -> ProtoError {
    ProtoError::plain(
        ProtoErrorCode::NotFound,
        format!("no project {project_id} on this host"),
    )
}

fn folder_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// Whether `path` is a folder whose only entry is `.git`.
fn holds_only_git(path: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(path) else {
        return false;
    };
    let mut saw_git = false;
    for entry in entries {
        let Ok(entry) = entry else {
            return false;
        };
        if entry.file_name() != ".git" {
            return false;
        }
        saw_git = true;
    }
    saw_git
}

fn is_empty_dir(path: &Path) -> bool {
    std::fs::read_dir(path).is_ok_and(|mut entries| entries.next().is_none())
}

/// One plain folder name every platform accepts: no separators, no
/// `.`/`..`, no leading dash, and nothing Windows refuses.
fn segment(name: &str) -> Result<&str, ProtoError> {
    let mut components = Path::new(name).components();
    let single = matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(_)), None)
    );
    if name.trim_matches(workspace_space) != name
        || name.is_empty()
        || !single
        || name.starts_with('-')
        || name.contains(['/', '\\'])
    {
        return Err(invalid(
            format!("“{name}” is not a folder name"),
            "Use one folder name without slashes.",
        ));
    }
    if !windows_safe(name) {
        return Err(invalid(
            format!("“{name}” cannot be used as a folder name"),
            "Use a name that does not end in a dot or space, has none of < > : \" | ? *, and is not a reserved name such as CON or NUL.",
        ));
    }
    Ok(name)
}

/// Whether Windows can create a folder with this name: no trailing dot or
/// space, none of `<>:"|?*` or control characters, and not a device name
/// (`CON`, `NUL`, `COM1`, …), with or without an extension.
pub(crate) fn windows_safe(name: &str) -> bool {
    if name.ends_with(['.', ' '])
        || name
            .chars()
            .any(|char| char.is_control() || "<>:\"|?*".contains(char))
    {
        return false;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or(name)
        .trim_end()
        .to_ascii_uppercase();
    let numbered = |prefix: &str| {
        stem.strip_prefix(prefix).is_some_and(|rest| {
            let mut chars = rest.chars();
            matches!(
                (chars.next(), chars.next()),
                (Some('1'..='9' | '¹' | '²' | '³'), None)
            )
        })
    };
    !(["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str())
        || numbered("COM")
        || numbered("LPT"))
}

/// A folder name worked out from the URL (not typed), checked like a typed
/// one. A name no platform can use is refused rather than changed, with a
/// hint to type one.
fn derived_folder(name: &str) -> Result<String, ProtoError> {
    segment(name).map(str::to_owned).map_err(|_| {
        invalid(
            format!("the repository name “{name}” cannot be used as a folder name"),
            "Type a folder name for the clone.",
        )
    })
}

/// Normalises a clone source: `owner/repo` becomes a GitHub HTTPS URL; other
/// values must look like a git URL and never start with `-`.
fn clone_url(url: &str) -> Result<String, ProtoError> {
    let url = url.trim();
    let shorthand = url.split('/').count() == 2
        && !url.contains(':')
        && !url.starts_with('.')
        && url
            .chars()
            .all(|char| char.is_ascii_alphanumeric() || "-_./".contains(char));
    if shorthand {
        return Ok(format!(
            "https://github.com/{}.git",
            url.trim_end_matches(".git")
        ));
    }
    let looks_like_git = url.starts_with("https://")
        || url.starts_with("http://")
        || url.starts_with("ssh://")
        || url.starts_with("git://")
        || url.starts_with("file://")
        || (url.contains('@') && url.contains(':'));
    if url.is_empty() || url.starts_with('-') || !looks_like_git {
        return Err(invalid(
            format!("“{url}” is not a repository URL"),
            "Paste an HTTPS or SSH clone URL, or type owner/repo for GitHub.",
        ));
    }
    Ok(url.to_owned())
}

/// The folder a plain `git clone` would create.
fn repo_name(url: &str) -> Option<String> {
    let tail = url
        .trim_end_matches('/')
        .rsplit(['/', ':'])
        .next()?
        .trim_end_matches(".git");
    (!tail.is_empty() && tail != "." && tail != "..").then(|| tail.to_owned())
}

#[cfg(test)]
async fn git(cwd: &Path, args: &[&str], timeout: Duration) -> Result<(), ProtoError> {
    let cwd = canonical(cwd).map_err(|e| internal(e.to_string()))?;
    let opened = same_file::Handle::from_path(&cwd).map_err(|e| internal(e.to_string()))?;
    git_at(&cwd, &opened, args, timeout).await
}

/// Run the write in the directory we opened. Another name lookup in the
/// child would let a replacement receive the write after the last check.
async fn git_at(
    cwd: &Path,
    opened: &same_file::Handle,
    args: &[&str],
    timeout: Duration,
) -> Result<(), ProtoError> {
    let mut command = Command::new(crate::worktrees::git::program());
    for name in crate::worktrees::git::LOCATION_VARS {
        command.env_remove(name);
    }
    command
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    check_effect()?;
    #[cfg(windows)]
    let _held = {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        // Deny delete sharing (and thus rename) until the child exits.
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(cwd)
            .and_then(same_file::Handle::from_file)
            .map_err(|_| changed_folder())?;
        if &held != opened {
            return Err(changed_folder());
        }
        held
    };
    check_destination(cwd, opened)?;
    #[cfg(not(unix))]
    command.current_dir(cwd);
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        let fd = opened.as_file().as_raw_fd();
        // SAFETY: the borrowed handle stays open through spawn. fchdir
        // is async-signal-safe and we allocate nothing before exec.
        unsafe {
            command.pre_exec(move || {
                if libc::fchdir(fd) == 0 {
                    Ok(())
                } else {
                    Err(std::io::Error::last_os_error())
                }
            });
        }
    }
    let output = tokio::time::timeout(timeout, command.output())
        .await
        .map_err(|_| internal(format!("git {} took too long and was stopped", args[0])))?
        .map_err(|error| {
            ProtoError::new(
                ProtoErrorCode::Internal,
                format!("could not run git: {error}"),
                "Install git on the host and make sure it is on the daemon's PATH.",
            )
        })?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let message = stderr
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("git failed")
        .trim()
        .to_owned();
    Err(ProtoError::new(
        ProtoErrorCode::InvalidRequest,
        message,
        "Check the URL and that this host can reach it; private repositories need git credentials on the host.",
    ))
}

/// Runs git and returns its standard output.
async fn git_output(cwd: &Path, args: &[&str], timeout: Duration) -> Result<String, ProtoError> {
    let mut command = Command::new(crate::worktrees::git::program());
    command
        .args(args)
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    check_effect()?;
    let output = tokio::time::timeout(timeout, command.output())
        .await
        .map_err(|_| internal(format!("git {} took too long and was stopped", args[0])))?
        .map_err(|error| internal(format!("could not run git: {error}")))?;
    if !output.status.success() {
        return Err(internal(format!("git {} failed", args[0])));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service(dir: &Path, home: &Path) -> ProjectService {
        ProjectService::open_with_home(dir, HostId::new("host_test"), home.to_path_buf()).unwrap()
    }

    /// The next add must not overwrite what is left of a damaged list.
    #[tokio::test]
    async fn a_damaged_list_is_set_aside_before_the_next_save() {
        for damaged in crate::atomic_file::DAMAGED {
            let data = tempfile::tempdir().unwrap();
            let home = tempfile::tempdir().unwrap();
            std::fs::create_dir(home.path().join("api")).unwrap();
            std::fs::write(data.path().join(FILE), damaged).unwrap();
            let projects = service(data.path(), home.path());
            assert!(projects.list().await.is_empty());
            let source = ProjectSource::Existing {
                path: "~/api".into(),
            };
            projects.add(source, None).await.unwrap();
            assert_eq!(
                crate::atomic_file::set_aside_in(data.path()),
                [damaged.to_vec()]
            );
            let reopened = service(data.path(), home.path());
            assert_eq!(reopened.list().await.len(), 1);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_shared_git_config_is_read_but_cannot_authorize_cleanup() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let path = canonical(home.path()).unwrap().join("checkout");
        std::fs::create_dir_all(path.join(".git")).unwrap();
        let config = data.path().join("shared");
        std::os::unix::fs::symlink(&config, path.join(".git/config")).unwrap();
        let service = service(data.path(), home.path());
        let open = || {
            service.add(
                ProjectSource::Existing {
                    path: path.display().to_string(),
                },
                None,
            )
        };
        std::fs::write(
            &config,
            "[remote \"origin\"]\n url = https://github.com/acme/api\n",
        )
        .unwrap();
        let project = open().await.unwrap();
        assert_eq!(project.repo.as_deref(), Some("github.com/acme/api"));
        assert_eq!(service.known_repository(&project.id), project.repo);
        std::fs::write(&config, "[rein]\n incomplete = mine\n").unwrap();
        assert_eq!(open().await.unwrap_err().code, ProtoErrorCode::Conflict);
        let record = Unfinished {
            checked_out: false,
            path: path.clone(),
            owner: "mine".into(),
            fresh: true,
        };
        assert!(!discard_if(&record, None, |_| true));
        std::fs::write(&config, vec![b' '; 1024 * 1024 + 1]).unwrap();
        assert!(open().await.is_err());
        assert!(config.is_file());
    }

    /// Every project the service hands back names its repository, the way a
    /// list does (ADR-134): a clone that finishes or reopens a folder goes
    /// through the same registration as an add, so none comes back without it.
    #[tokio::test]
    async fn a_registered_project_names_its_repository_however_it_was_added() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join("api");
        std::fs::create_dir_all(folder.join(".git")).unwrap();
        std::fs::write(
            folder.join(".git/config"),
            "[remote \"origin\"]\n\turl = git@github.com:Acme/API.git\n",
        )
        .unwrap();
        let projects = service(data.path(), home.path());
        let existing = || ProjectSource::Existing {
            path: "~/api".into(),
        };

        let added = projects.add(existing(), None).await.unwrap();
        assert_eq!(added.repo.as_deref(), Some("github.com/acme/api"));
        // Registering the same folder again (a clone that reopened it).
        let reopened = projects.add(existing(), None).await.unwrap();
        assert_eq!(reopened.id, added.id);
        assert_eq!(reopened.repo.as_deref(), Some("github.com/acme/api"));
        let renamed = projects.rename(&added.id, "API").await.unwrap();
        assert_eq!(renamed.repo.as_deref(), Some("github.com/acme/api"));
        // The saved list keeps none; it is read each time projects are listed.
        assert_eq!(projects.list().await[0].repo, None);
    }

    #[tokio::test]
    async fn adds_lists_renames_and_removes_an_existing_folder() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join("api")).unwrap();
        let projects = service(data.path(), home.path());

        let project = projects
            .add(
                ProjectSource::Existing {
                    path: "~/api".into(),
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(project.name, "api");
        assert!(project.path.ends_with("/api"));
        // The same folder again returns the same project.
        let again = projects
            .add(
                ProjectSource::Existing {
                    path: project.path.clone(),
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(again.id, project.id);

        let renamed = projects.rename(&project.id, "API").await.unwrap();
        assert_eq!(renamed.name, "API");
        // A reopened service reads the saved list.
        let reopened = service(data.path(), home.path());
        assert_eq!(reopened.list().await[0].name, "API");

        projects.remove(&project.id).await.unwrap();
        assert!(projects.list().await.is_empty());
        assert!(
            home.path().join("api").is_dir(),
            "removing keeps the folder"
        );
    }

    #[tokio::test]
    async fn losing_files_before_creation_or_registration_stops_the_change() {
        use crate::server::{Permission, checked_task};
        use std::sync::atomic::{AtomicBool, Ordering};
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let projects = service(data.path(), home.path());
        let allowed = Arc::new(AtomicBool::new(false));
        let permission = Permission::new({
            let allowed = allowed.clone();
            move || {
                if allowed.load(Ordering::Acquire) {
                    Ok(())
                } else {
                    Err(ProtoError::plain(ProtoErrorCode::Forbidden, "revoked"))
                }
            }
        });
        let source = ProjectSource::NewFolder {
            parent: "~".into(),
            name: "fresh".into(),
            git_init: false,
        };
        let result = checked_task(Some(permission.clone()), projects.add(source, None)).await;
        assert_eq!(result.unwrap_err().code, ProtoErrorCode::Forbidden);
        assert!(!home.path().join("fresh").exists());
        let created = home.path().join("only-folder");
        let revoke_before_init = Permission::new(move || {
            if created.exists() {
                Err(ProtoError::plain(ProtoErrorCode::Forbidden, "revoked"))
            } else {
                Ok(())
            }
        });
        let source = ProjectSource::NewFolder {
            parent: "~".into(),
            name: "only-folder".into(),
            git_init: true,
        };
        let result = checked_task(Some(revoke_before_init), projects.add(source, None)).await;
        assert_eq!(result.unwrap_err().code, ProtoErrorCode::Forbidden);
        assert!(home.path().join("only-folder").exists());
        assert!(!home.path().join("only-folder/.git").exists());
        let held = projects.projects.lock().await;
        allowed.store(true, Ordering::Release);
        let add = checked_task(
            Some(permission),
            projects.add(ProjectSource::Existing { path: "~".into() }, None),
        );
        tokio::pin!(add);
        tokio::select! {biased; _=&mut add=>panic!("registration passed its lock"), _=tokio::task::yield_now()=>{}}
        allowed.store(false, Ordering::Release);
        drop(held);
        assert_eq!(add.await.unwrap_err().code, ProtoErrorCode::Forbidden);
        assert!(projects.list().await.is_empty());
        assert!(!data.path().join(FILE).exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_new_project_cannot_register_a_replacement_during_git_init() {
        use crate::server::{Permission, checked_task};
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let projects = service(data.path(), home.path());
        let created = home.path().join("fresh");
        let moved = home.path().join("moved");
        // Git checks the request's permission just before it starts.
        // Replace the directory there, without racing the child process.
        let swap = Permission::new(move || {
            if created.exists() && !moved.exists() {
                std::fs::rename(&created, &moved).unwrap();
                std::fs::create_dir(&created).unwrap();
            }
            Ok(())
        });
        let source = ProjectSource::NewFolder {
            parent: "~".into(),
            name: "fresh".into(),
            git_init: true,
        };
        let error = checked_task(Some(swap), projects.add(source, None))
            .await
            .unwrap_err();
        assert_eq!(error.code, ProtoErrorCode::Conflict);
        assert!(home.path().join("moved").is_dir());
        assert!(!home.path().join("fresh/.git").exists());
        assert!(projects.list().await.is_empty());
    }

    #[tokio::test]
    async fn creates_a_new_folder_with_git_init() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let projects = service(data.path(), home.path());
        let project = projects
            .add(
                ProjectSource::NewFolder {
                    parent: "~".into(),
                    name: "fresh".into(),
                    git_init: true,
                },
                Some("Fresh".into()),
            )
            .await
            .unwrap();
        assert_eq!(project.name, "Fresh");
        assert!(project.git);
        assert!(home.path().join("fresh/.git").exists());

        // A non-empty folder of the same name is refused.
        std::fs::write(home.path().join("fresh/README"), "x").unwrap();
        let error = projects
            .add(
                ProjectSource::NewFolder {
                    parent: "~".into(),
                    name: "fresh".into(),
                    git_init: false,
                },
                None,
            )
            .await;
        // Already registered paths short-circuit before the emptiness check
        // only for Existing; NewFolder must refuse to reuse a full folder.
        assert!(error.is_err());
    }

    #[tokio::test]
    async fn clones_a_local_repository() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let origin = home.path().join("origin");
        std::fs::create_dir(&origin).unwrap();
        let ok = std::process::Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(&origin)
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        if !ok {
            eprintln!("git is not available; skipping the clone test");
            return;
        }
        let projects = service(data.path(), home.path());
        let url = format!("file://{}", origin.display());
        let project = projects
            .add(
                ProjectSource::Clone {
                    url,
                    parent: "~".into(),
                    name: Some("copy".into()),
                },
                None,
            )
            .await
            .unwrap();
        assert!(project.git);
        assert!(home.path().join("copy/.git").exists());
    }

    #[test]
    fn folder_names_and_urls_are_validated() {
        assert!(segment("ok-name").is_ok());
        assert!(segment("v1.2").is_ok());
        assert!(segment("console").is_ok());
        assert!(segment("com10").is_ok());
        for bad in [
            "", "..", "a/b", "-rf", ".", "a\\b", "api.", "con", "NUL", "nul.txt", "Com1", "lpt9",
            "a:b", "what?", "a|b", "a\u{1}b",
        ] {
            assert!(segment(bad).is_err(), "{bad} should be refused");
        }
        assert_eq!(
            clone_url("acme/api").unwrap(),
            "https://github.com/acme/api.git"
        );
        assert!(clone_url("--upload-pack=evil").is_err());
        assert!(clone_url("not a url").is_err());
        assert_eq!(
            clone_url("git@github.com:acme/api.git").unwrap(),
            "git@github.com:acme/api.git"
        );
        assert_eq!(
            repo_name("git@github.com:acme/api.git").as_deref(),
            Some("api")
        );
        assert_eq!(
            repo_name("https://github.com/acme/web/").as_deref(),
            Some("web")
        );
    }

    /// `git init` plus one commit, so a clone has something to check out.
    fn origin_repo(path: &Path) -> bool {
        std::fs::create_dir_all(path).unwrap();
        std::fs::write(path.join("README.md"), "hello").unwrap();
        let run = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(path)
                .env("GIT_AUTHOR_NAME", "rein")
                .env("GIT_AUTHOR_EMAIL", "rein@example.invalid")
                .env("GIT_COMMITTER_NAME", "rein")
                .env("GIT_COMMITTER_EMAIL", "rein@example.invalid")
                .status()
                .is_ok_and(|status| status.success())
        };
        run(&["init", "--quiet"])
            && run(&["add", "."])
            && run(&["commit", "--quiet", "-m", "first"])
    }

    async fn until_ended(
        events: &mut broadcast::Receiver<ProjectCloneEvent>,
        clone_id: &str,
    ) -> ProjectClone {
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                let event = events.recv().await.unwrap();
                if event.clone.clone_id == clone_id && event.clone.state != CloneState::Running {
                    return event.clone;
                }
            }
        })
        .await
        .expect("the clone ended")
    }

    /// A server that accepts connections and never answers, so git waits.
    async fn silent_server() -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((socket, _)) = listener.accept().await {
                held.push(socket);
            }
        });
        (format!("http://127.0.0.1:{port}/acme/huge.git"), task)
    }

    // Stop only once Git has written the origin. Before that the repository
    // cannot be identified and cleanup must leave it in place.
    async fn wait_for_origin(path: &Path, url: &str) {
        for _ in 0..100 {
            if std::fs::read_to_string(path.join(".git/config")).is_ok_and(|s| s.contains(url)) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the clone never wrote its origin");
    }

    #[tokio::test]
    async fn clones_in_the_background_into_the_managed_folder() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let origin = home.path().join("src/acme/api");
        if !origin_repo(&origin) {
            eprintln!("git is not available; skipping the clone test");
            return;
        }
        let projects = Arc::new(service(data.path(), home.path()));
        let mut events = projects.subscribe_clones();
        let url = format!("file://{}", origin.display());

        let started = projects
            .start_clone(&url, None, None, None, None)
            .await
            .unwrap();
        assert_eq!(started.state, CloneState::Running);
        assert_eq!(started.stage, CloneStage::Connecting);
        assert_eq!(Path::new(&started.path), home.path().join("rein/api"));

        let done = until_ended(&mut events, &started.clone_id).await;
        assert_eq!(done.state, CloneState::Done, "{:?}", done.error);
        assert_eq!(done.percent, Some(100));
        assert!(!done.reused);
        let project = done.project.expect("registered");
        assert!(project.git);
        assert!(home.path().join("rein/api/README.md").exists());
        assert_eq!(projects.list().await, vec![project.clone()]);
        assert_eq!(projects.clones().len(), 1, "ended clones stay listed");

        // The same repository again opens the folder it is already in.
        let again = projects
            .start_clone(&format!("{url}.git"), None, None, None, None)
            .await
            .unwrap();
        assert_eq!(again.state, CloneState::Done);
        assert!(again.reused);
        assert_eq!(again.project.unwrap().id, project.id);
        assert_eq!(projects.list().await.len(), 1);
    }

    /// A client that loses the start's reply finds its own clone by the id it
    /// sent, so the start reply, the list and every frame carry it.
    #[tokio::test]
    async fn a_clone_carries_the_submission_id_it_was_started_with() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let origin = home.path().join("src/acme/api");
        if !origin_repo(&origin) {
            eprintln!("git is not available; skipping the clone test");
            return;
        }
        let projects = Arc::new(service(data.path(), home.path()));
        let mut events = projects.subscribe_clones();
        let url = format!("file://{}", origin.display());

        let started = projects
            .start_clone(&url, None, None, None, Some("sub_desk".into()))
            .await
            .unwrap();
        assert_eq!(started.submission_id.as_deref(), Some("sub_desk"));
        let listed = projects.clones();
        assert_eq!(listed[0].clone_id, started.clone_id);
        assert_eq!(listed[0].submission_id.as_deref(), Some("sub_desk"));
        let done = until_ended(&mut events, &started.clone_id).await;
        assert_eq!(done.state, CloneState::Done, "{:?}", done.error);
        assert_eq!(done.submission_id.as_deref(), Some("sub_desk"));

        // A start that reopens the folder echoes its own id, not the first's.
        let again = projects
            .start_clone(&url, None, None, None, Some("sub_phone".into()))
            .await
            .unwrap();
        assert!(again.reused);
        assert_eq!(again.submission_id.as_deref(), Some("sub_phone"));
        let listed = projects.clones();
        let reused = listed
            .iter()
            .find(|clone| clone.clone_id == again.clone_id)
            .unwrap();
        assert_eq!(reused.submission_id.as_deref(), Some("sub_phone"));
    }

    #[tokio::test]
    async fn a_folder_holding_something_else_gets_the_owner_suffix() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let origin = home.path().join("src/acme/api");
        if !origin_repo(&origin) {
            eprintln!("git is not available; skipping the clone test");
            return;
        }
        std::fs::create_dir_all(home.path().join("rein/api")).unwrap();
        std::fs::write(home.path().join("rein/api/notes.txt"), "mine").unwrap();
        let projects = Arc::new(service(data.path(), home.path()));
        let mut events = projects.subscribe_clones();
        let url = format!("file://{}", origin.display());

        let started = projects
            .start_clone(&url, None, None, None, None)
            .await
            .unwrap();
        assert_eq!(Path::new(&started.path), home.path().join("rein/api-acme"));
        let done = until_ended(&mut events, &started.clone_id).await;
        assert_eq!(done.state, CloneState::Done, "{:?}", done.error);
        assert!(home.path().join("rein/api/notes.txt").exists(), "untouched");

        // A folder name the person typed is never renamed behind their back.
        let error = projects
            .start_clone(&url, None, Some("api"), None, None)
            .await
            .unwrap_err();
        assert!(error.message.contains("holds something else"), "{error:?}");
    }

    #[tokio::test]
    async fn a_repository_name_no_platform_can_use_is_refused() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let projects = Arc::new(service(data.path(), home.path()));
        for url in [
            "https://example.invalid/acme/CON.git",
            "https://example.invalid/acme/api.",
        ] {
            let error = projects
                .start_clone(url, None, None, None, None)
                .await
                .unwrap_err();
            assert_eq!(error.code, ProtoErrorCode::InvalidRequest);
            assert!(
                error.message.contains("cannot be used as a folder name"),
                "{error:?}"
            );
            assert!(projects.clones().is_empty(), "nothing started for {url}");
            let error = projects
                .add(
                    ProjectSource::Clone {
                        url: url.into(),
                        parent: "~".into(),
                        name: None,
                    },
                    None,
                )
                .await
                .unwrap_err();
            assert!(
                error.message.contains("cannot be used as a folder name"),
                "{error:?}"
            );
        }
    }

    #[tokio::test]
    async fn registration_refuses_a_replacement_even_without_a_lock_wait() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let projects = service(data.path(), home.path());
        let path = canonical(home.path()).unwrap().join("repo");
        std::fs::create_dir(&path).unwrap();
        let opened = same_file::Handle::from_path(&path).unwrap();
        check_destination(&path, &opened).unwrap();
        std::fs::rename(&path, home.path().join("moved")).unwrap();
        std::fs::create_dir(&path).unwrap();
        let error = projects
            .register(path, None, Some(opened))
            .await
            .unwrap_err();
        assert_eq!(error.code, ProtoErrorCode::Conflict);
        assert!(projects.list().await.is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancel_during_checkout_keeps_and_refuses_a_partial_tree_even_with_head() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let origin = home.path().join("src/acme/api");
        std::fs::create_dir_all(&origin).unwrap();
        std::fs::write(origin.join(".gitattributes"), "zz.txt filter=hold\n").unwrap();
        std::fs::write(origin.join("zz.txt"), "last").unwrap();
        if !origin_repo(&origin) {
            eprintln!("git is not available; skipping the clone test");
            return;
        }
        // The filter stops the real checkout after README.md, before the
        // index is published. Only the child sees this Git configuration.
        let config = data.path().join("config");
        std::fs::write(
            &config,
            "[filter \"hold\"]\n smudge = touch .git/paused && exec sleep 120\n required = true\n",
        )
        .unwrap();
        let mut projects = service(data.path(), home.path());
        projects.clone_config = Some(config);
        let projects = Arc::new(projects);
        let mut events = projects.subscribe_clones();
        let url = format!("file://{}", origin.display());
        let started = projects
            .start_clone(&url, None, Some("api"), None, None)
            .await
            .unwrap();
        let path = PathBuf::from(&started.path);
        tokio::time::timeout(Duration::from_secs(30), async {
            while !path.join(".git/paused").exists() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("checkout reached the holding filter");
        projects.cancel_clone(&started.clone_id).await.unwrap();
        let stopped = until_ended(&mut events, &started.clone_id).await;
        assert_eq!(stopped.state, CloneState::Cancelled);
        assert!(stopped.error.unwrap().message.contains(&started.path));
        assert!(path.join("README.md").is_file());
        assert!(!path.join(".git/index").exists());
        git(
            &path,
            &["rev-parse", "--verify", "HEAD^{commit}"],
            Duration::from_secs(10),
        )
        .await
        .unwrap();
        assert!(matches!(
            occupant(&path, &url, None).await,
            Occupant::Partial
        ));
        assert!(
            projects
                .start_clone(&url, None, Some("api"), None, None)
                .await
                .is_err()
        );
        let error = projects
            .add(ProjectSource::Existing { path: started.path }, None)
            .await
            .unwrap_err();
        assert_eq!(error.code, ProtoErrorCode::Conflict);
        assert!(projects.list().await.is_empty());
        assert_eq!(
            std::fs::read_to_string(path.join("README.md")).unwrap(),
            "hello"
        );
    }

    #[tokio::test]
    async fn opening_a_marked_folder_explains_what_blocks_it() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let projects = service(data.path(), home.path());
        let git = home.path().join("api/.git");
        std::fs::create_dir_all(&git).unwrap();
        let config = git.join("config");
        let contents = "[rein]\n incomplete = cln_fixture\n";
        std::fs::write(&config, contents).unwrap();
        let source = ProjectSource::Existing {
            path: "~/api".into(),
        };
        let error = projects.add(source, None).await.unwrap_err();
        assert_eq!(error.code, ProtoErrorCode::Conflict);
        assert!(error.hint.unwrap().contains("rein.incomplete"));
        assert_eq!(std::fs::read_to_string(config).unwrap(), contents);
        assert!(projects.list().await.is_empty());
    }

    #[tokio::test]
    async fn a_legacy_unfinished_checkout_with_head_is_preserved_and_never_reused() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let root = canonical(home.path()).unwrap();
        let origin = root.join("src/acme/api");
        if !origin_repo(&origin) {
            eprintln!("git is not available; skipping the clone test");
            return;
        }
        let url = format!("file://{}", origin.display());
        let partial = root.join("rein/api");
        std::fs::create_dir_all(&partial).unwrap();
        git(
            &partial,
            &["clone", "--no-checkout", "--", &url, "."],
            Duration::from_secs(30),
        )
        .await
        .unwrap();
        std::fs::write(partial.join("notes.md"), "mine").unwrap();
        // The old file has no owner field. Git already knows the right
        // origin and commit but has yet to write the index.
        std::fs::write(
            data.path().join(UNFINISHED_FILE),
            serde_json::to_vec(&serde_json::json!([{"path": partial, "fresh": true}])).unwrap(),
        )
        .unwrap();
        let projects = Arc::new(service(data.path(), home.path()));
        let mut events = projects.subscribe_clones();
        assert!(matches!(
            occupant(&partial, &url, None).await,
            Occupant::Same(_)
        ));
        let error = projects
            .add(
                ProjectSource::Existing {
                    path: partial.display().to_string(),
                },
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, ProtoErrorCode::Conflict);
        let error = projects
            .start_clone(&url, None, Some("api"), None, None)
            .await
            .unwrap_err();
        assert_eq!(error.code, ProtoErrorCode::Conflict);
        assert!(projects.list().await.is_empty());

        let started = projects
            .start_clone(&url, None, None, None, None)
            .await
            .unwrap();
        assert_eq!(Path::new(&started.path), root.join("rein/api-acme"));
        let done = until_ended(&mut events, &started.clone_id).await;
        assert_eq!(done.state, CloneState::Done, "{:?}", done.error);
        let again = projects
            .start_clone(&url, None, None, None, None)
            .await
            .unwrap();
        assert!(again.reused);
        assert_eq!(again.path, done.path);
        assert_eq!(projects.list().await.len(), 1);
        assert_eq!(
            std::fs::read_to_string(partial.join("notes.md")).unwrap(),
            "mine"
        );
        assert!(!partial.join(".git/index").exists());
        assert!(!partial.join("README.md").exists());
    }

    #[tokio::test]
    async fn a_half_cloned_folder_is_not_reused() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let origin = home.path().join("src/acme/api");
        if !origin_repo(&origin) {
            eprintln!("git is not available; skipping the clone test");
            return;
        }
        let url = format!("file://{}", origin.display());
        // Not recorded as rein's own: someone else's half clone stays.
        half_clone(&home.path().join("rein/api"), &url);
        let projects = Arc::new(service(data.path(), home.path()));
        let mut events = projects.subscribe_clones();

        let started = projects
            .start_clone(&url, None, None, None, None)
            .await
            .unwrap();
        assert!(!started.reused, "the empty repository is not registered");
        assert_eq!(Path::new(&started.path), home.path().join("rein/api-acme"));
        let done = until_ended(&mut events, &started.clone_id).await;
        assert_eq!(done.state, CloneState::Done, "{:?}", done.error);
        assert!(home.path().join("rein/api-acme/README.md").exists());
    }

    /// What a clone killed part-way leaves: `.git` with origin set and no
    /// commit.
    fn half_clone(path: &Path, url: &str) {
        std::fs::create_dir_all(path).unwrap();
        for args in [
            &["init", "--quiet"][..],
            &["config", "rein.incomplete", "cln_fixture"][..],
            &["remote", "add", "origin", url][..],
        ] {
            assert!(
                std::process::Command::new("git")
                    .args(args)
                    .current_dir(path)
                    .status()
                    .unwrap()
                    .success()
            );
        }
    }

    #[tokio::test]
    async fn opening_a_finished_clone_retries_only_its_own_marker_after_restart() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let path = canonical(home.path()).unwrap().join("api");
        if !origin_repo(&path) {
            return;
        }
        let owner = "cln_done";
        let mark = |value| {
            std::process::Command::new("git")
                .args(["config", "rein.incomplete", value])
                .current_dir(&path)
                .status()
                .unwrap()
                .success()
        };
        assert!(mark(owner));
        let projects = service(data.path(), home.path());
        projects.note_checkout(Unfinished {
            checked_out: false,
            path: path.clone(),
            owner: owner.into(),
            fresh: true,
        });
        let open = || ProjectSource::Existing {
            path: path.display().to_string(),
        };
        let lock = path.join(".git/config.lock");
        std::fs::write(&lock, b"").unwrap();
        assert!(projects.add(open(), None).await.is_err());
        std::fs::remove_file(lock).unwrap();
        drop(projects);
        let reopened = service(data.path(), home.path());
        assert!(mark("cln_other"));
        assert!(reopened.add(open(), None).await.is_err());
        assert!(mark(owner));
        reopened.add(open(), None).await.unwrap();
        assert!(reopened.unfinished_at(&path).is_none());
        assert!(refuse_incomplete(&path, None).is_ok());
    }

    #[tokio::test]
    async fn retry_never_discards_local_history_in_a_marked_checkout_without_files() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let path = canonical(home.path()).unwrap().join("rein/api");
        let url = "https://git.example/team/api.git";
        if !origin_repo(&path) {
            return;
        }
        let timeout = Duration::from_secs(10);
        git(&path, &["remote", "add", "origin", url], timeout)
            .await
            .unwrap();
        git(
            &path,
            &["config", "rein.incomplete", "cln_fixture"],
            timeout,
        )
        .await
        .unwrap();
        std::fs::remove_file(path.join("README.md")).unwrap();
        std::fs::remove_file(path.join(".git/index")).unwrap();
        let _ = std::fs::remove_dir_all(path.join(".git/logs"));
        let projects = Arc::new(service(data.path(), home.path()));
        let record = Unfinished {
            checked_out: false,
            path: path.clone(),
            owner: "cln_fixture".into(),
            fresh: true,
        };
        projects.note_unfinished(record.clone());
        let opened = same_file::Handle::from_path(&path).unwrap();
        assert!(!projects.clean_failed_clone(&record, url, &opened).await);
        let retry = projects
            .start_clone(url, None, Some("api"), None, None)
            .await;
        assert!(retry.is_err());
        git(&path, &["rev-parse", "--verify", "HEAD^{commit}"], timeout)
            .await
            .unwrap();
        assert!(projects.check_checkout(&path).is_err());
    }

    #[tokio::test]
    async fn retry_reclaims_an_untouched_clone_under_its_original_name() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let root = canonical(home.path()).unwrap();
        let origin = root.join("src/acme/api");
        if !origin_repo(&origin) {
            return;
        }
        let url = format!("file://{}", origin.display());
        let path = root.join("rein/api");
        half_clone(&path, &url);
        // The daemon went while objects still arrived.
        let packs = path.join(".git/objects/pack");
        std::fs::create_dir_all(&packs).unwrap();
        std::fs::write(packs.join("tmp_pack_Ab12cD"), "half a pack").unwrap();
        service(data.path(), home.path()).note_unfinished(Unfinished {
            checked_out: false,
            owner: "cln_fixture".into(),
            path: path.clone(),
            fresh: true,
        });
        let projects = Arc::new(service(data.path(), home.path()));
        let mut events = projects.subscribe_clones();
        let started = projects
            .start_clone(&url, None, None, None, None)
            .await
            .unwrap();
        assert_eq!(Path::new(&started.path), path);
        let done = until_ended(&mut events, &started.clone_id).await;
        assert_eq!(done.state, CloneState::Done, "{:?}", done.error);
        assert!(path.join("README.md").exists());
        assert!(projects.unfinished_at(&path).is_none());
    }

    #[tokio::test]
    async fn retry_recognizes_the_temporary_head_before_a_remote_answers() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        if !origin_repo(&home.path().join("probe")) {
            return;
        }
        let projects = service(data.path(), home.path());
        let path = canonical(home.path()).unwrap().join("api");
        let url = "https://example.invalid/acme/api.git";
        half_clone(&path, url);
        let git_dir = path.join(".git");
        std::fs::remove_dir(git_dir.join("refs/heads")).unwrap();
        std::fs::remove_dir(git_dir.join("refs/tags")).unwrap();
        std::fs::write(git_dir.join("HEAD"), b"ref: refs/heads/.invalid\n").unwrap();
        let config = git_dir.join("config");
        let bytes = std::fs::read(&config).unwrap();
        let before_fetch = bytes
            .strip_suffix(b"\tfetch = +refs/heads/*:refs/remotes/origin/*\n")
            .unwrap();
        // As Git 2.56 leaves it, until it knows the remote's hash.
        let started = std::str::from_utf8(before_fetch)
            .unwrap()
            .replace("repositoryformatversion = 0", "repositoryformatversion = 1");
        std::fs::write(config, started).unwrap();
        let record = Unfinished {
            checked_out: false,
            owner: "cln_fixture".into(),
            path: path.clone(),
            fresh: false,
        };
        projects.note_unfinished(record.clone());
        assert!(projects.reclaim_leftover(&record, url).await);
        assert!(is_empty_dir(&path), "the pre-existing folder stays");
    }

    #[tokio::test]
    async fn retry_keeps_extra_files_config_and_modified_templates() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        if !origin_repo(&home.path().join("probe")) {
            return;
        }
        let projects = service(data.path(), home.path());
        let url = "https://example.invalid/acme/api.git";
        let path = canonical(home.path()).unwrap().join("api");
        half_clone(&path, url);
        let record = Unfinished {
            checked_out: false,
            owner: "cln_fixture".into(),
            path: path.clone(),
            fresh: true,
        };
        projects.note_unfinished(record.clone());
        assert!(
            !projects
                .reclaim_leftover(&record, "https://else.invalid/api.git")
                .await
        );
        for (name, bytes) in [
            ("notes", "mine"),
            ("objects/pack/notes", "mine"),
            ("objects/pack/tmp_pack_notes.txt", "mine"),
            ("hooks/pre-commit.sample", "my hook"),
            ("info/exclude", "my exclusions"),
            ("HEAD", "ref: refs/heads/mine\n"),
            ("config", "[user]\n\tname = Mine\n"),
        ] {
            let file = path.join(".git").join(name);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            let original = std::fs::read(&file).ok();
            let mut changed = original.clone().unwrap_or_default();
            if name != "config" {
                changed.clear();
            }
            changed.extend_from_slice(bytes.as_bytes());
            std::fs::write(&file, &changed).unwrap();
            assert!(!projects.reclaim_leftover(&record, url).await, "{name}");
            assert_eq!(std::fs::read(&file).unwrap(), changed);
            if let Some(original) = original {
                std::fs::write(file, original).unwrap();
            } else {
                std::fs::remove_file(file).unwrap();
            }
        }
        #[cfg(unix)]
        {
            let hooks = path.join(".git/hooks");
            let outside = home.path().join("outside");
            std::fs::rename(&hooks, &outside).unwrap();
            std::os::unix::fs::symlink(&outside, &hooks).unwrap();
            assert!(!projects.reclaim_leftover(&record, url).await);
            assert!(hooks.is_symlink());
            assert!(outside.is_dir());
        }
    }

    #[tokio::test]
    async fn retry_keeps_files_inside_an_interrupted_clones_git_directory() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let origin = home.path().join("src/acme/api");
        if !origin_repo(&origin) {
            eprintln!("git is not available; skipping the clone test");
            return;
        }
        let url = format!("file://{}", origin.display());
        let partial = home.path().join("rein/api");
        half_clone(&partial, &url);
        // The daemon that started it recorded it, then was killed.
        // Even a standard Git filename may now hold the person's work.
        let notes = partial.join(".git/description");
        std::fs::write(&notes, "mine").unwrap();
        service(data.path(), home.path()).note_unfinished(Unfinished {
            checked_out: false,
            owner: "cln_fixture".into(),
            path: partial.clone(),
            fresh: true,
        });

        let projects = Arc::new(service(data.path(), home.path()));
        let mut events = projects.subscribe_clones();
        let started = projects
            .start_clone(&url, None, None, None, None)
            .await
            .unwrap();
        let other = home.path().join("rein/api-acme");
        assert_eq!(Path::new(&started.path), other);
        let done = until_ended(&mut events, &started.clone_id).await;
        assert_eq!(done.state, CloneState::Done, "{:?}", done.error);
        assert!(other.join("README.md").exists());
        assert!(projects.unfinished_at(&other).is_none());
        assert!(projects.unfinished_at(&partial).is_some());
        let error = projects
            .start_clone(&url, None, Some("api"), None, None)
            .await
            .unwrap_err();
        assert_eq!(error.code, ProtoErrorCode::Conflict);
        assert_eq!(std::fs::read_to_string(notes).unwrap(), "mine");
    }

    fn running_job(path: &Path) -> CloneJob {
        let (cancel, _) = watch::channel(false);
        let (_, ended) = watch::channel(false);
        CloneJob {
            clone: ProjectClone {
                clone_id: "cln_running".into(),
                host: HostId::new("host_test"),
                url: "https://example.invalid/acme/api.git".into(),
                path: path.display().to_string(),
                state: CloneState::Running,
                stage: CloneStage::Receiving,
                stage_percent: None,
                percent: None,
                received_bytes: None,
                bytes_per_second: None,
                stalled: false,
                error: None,
                project: None,
                reused: false,
                started_at: Utc::now(),
                finished_at: None,
                submission_id: None,
            },
            cancel,
            ended,
            path: path.to_path_buf(),
            ended_at: None,
        }
    }

    #[tokio::test]
    async fn a_recorded_half_clone_with_the_persons_files_in_it_is_never_removed() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let origin = home.path().join("src/acme/api");
        if !origin_repo(&origin) {
            eprintln!("git is not available; skipping the clone test");
            return;
        }
        let url = format!("file://{}", origin.display());
        let partial = home.path().join("rein/api");
        // rein recorded a clone here once; the person has since made the
        // folder again, with the same origin, and put their own work in it.
        half_clone(&partial, &url);
        std::fs::write(partial.join("notes.md"), "mine").unwrap();
        service(data.path(), home.path()).note_unfinished(Unfinished {
            checked_out: false,
            owner: "cln_fixture".into(),
            path: partial.clone(),
            fresh: true,
        });

        let projects = Arc::new(service(data.path(), home.path()));
        let mut events = projects.subscribe_clones();
        let started = projects
            .start_clone(&url, None, None, None, None)
            .await
            .unwrap();
        assert_eq!(Path::new(&started.path), home.path().join("rein/api-acme"));
        let done = until_ended(&mut events, &started.clone_id).await;
        assert_eq!(done.state, CloneState::Done, "{:?}", done.error);
        assert_eq!(
            std::fs::read_to_string(partial.join("notes.md")).unwrap(),
            "mine"
        );
    }

    #[tokio::test]
    async fn records_of_folders_that_are_gone_are_dropped_at_start() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let kept = home.path().join("rein/kept");
        std::fs::create_dir_all(&kept).unwrap();
        let first = service(data.path(), home.path());
        for path in [kept.clone(), home.path().join("rein/gone")] {
            first.note_unfinished(Unfinished {
                checked_out: false,
                path,
                fresh: true,
                owner: "cln_fixture".into(),
            });
        }
        drop(first);

        let reopened = service(data.path(), home.path());
        let mut startup = crate::fs::startup::StartupPaths::default();
        reopened.check_unfinished(&mut startup).finish(&reopened);
        assert_eq!(lock(&reopened.unfinished).len(), 2, "no answers yet");

        let pending = reopened.check_unfinished(&mut startup);
        let (sent, received) = tokio::sync::oneshot::channel();
        startup.also_check(
            home.path().join("rein/gone").display().to_string(),
            Box::new(move |_, _| {
                let _ = sent.send(());
            }),
        );
        startup.probe(std::iter::empty()).await;
        received.await.expect("an import can check the same root");
        pending.finish(&reopened);
        assert_eq!(
            *lock(&reopened.unfinished),
            vec![Unfinished {
                checked_out: false,
                owner: "cln_fixture".into(),
                path: kept.clone(),
                fresh: true
            }]
        );
        let stored: Vec<Unfinished> =
            serde_json::from_slice(&std::fs::read(data.path().join(UNFINISHED_FILE)).unwrap())
                .unwrap();
        assert_eq!(stored.len(), 1, "the file is rewritten without it");
    }

    #[tokio::test]
    async fn a_running_clone_folder_is_never_reclaimed_as_a_leftover() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let url = "https://example.invalid/acme/api.git";
        let partial = home.path().join("rein/api");
        if std::process::Command::new("git")
            .arg("--version")
            .status()
            .is_err()
        {
            eprintln!("git is not available; skipping the clone test");
            return;
        }
        half_clone(&partial, url);
        let projects = service(data.path(), home.path());
        let leftover = Unfinished {
            checked_out: false,
            owner: "cln_fixture".into(),
            path: partial.clone(),
            fresh: true,
        };
        projects.note_unfinished(leftover.clone());
        // A clone into the folder started after the caller listed the busy
        // folders: it is running now, and its folder looks half-cloned.
        assert!(!projects.cloning());
        lock(&projects.clones).insert("cln_running".into(), running_job(&partial));
        assert!(projects.cloning());

        let destination = clone_destination(
            &projects,
            &home.path().join("rein"),
            url,
            None,
            &[],
            &[leftover],
            &home.path().join("rein/chats"),
        )
        .await;

        assert!(
            !matches!(&destination, Ok(Destination::Clone { path, .. }) if *path == partial),
            "{destination:?}"
        );
        assert!(
            partial.join(".git").exists(),
            "the running clone's folder is left alone"
        );
    }

    #[tokio::test]
    async fn shutdown_waits_for_all_clones_within_one_short_budget() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let projects = service(data.path(), home.path());
        // Clones that never finish tidying up.
        let mut keep = Vec::new();
        for index in 0..3 {
            let (cancel, _) = watch::channel(false);
            let (ended_tx, ended) = watch::channel(false);
            keep.push(ended_tx);
            let clone_id = format!("cln_{index}");
            lock(&projects.clones).insert(
                clone_id.clone(),
                CloneJob {
                    clone: ProjectClone {
                        clone_id,
                        host: HostId::new("host_test"),
                        url: "https://example.invalid/acme/api.git".into(),
                        path: home.path().join("rein/api").display().to_string(),
                        state: CloneState::Running,
                        stage: CloneStage::Receiving,
                        stage_percent: None,
                        percent: None,
                        received_bytes: None,
                        bytes_per_second: None,
                        stalled: false,
                        error: None,
                        project: None,
                        reused: false,
                        started_at: Utc::now(),
                        finished_at: None,
                        submission_id: None,
                    },
                    cancel,
                    ended,
                    path: home.path().join(format!("rein/api-{index}")),
                    ended_at: None,
                },
            );
        }
        let started = Instant::now();
        projects.shutdown().await;
        let took = started.elapsed();
        assert!(took >= SHUTDOWN_CLONE_WAIT, "{took:?}");
        // The shell gives the whole daemon 3.5 s to stop.
        assert!(took < Duration::from_millis(2_500), "{took:?}");
        drop(keep);
    }

    #[tokio::test]
    async fn shutdown_stops_clones_and_removes_their_partial_folders() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        if !origin_repo(&home.path().join("probe")) {
            eprintln!("git is not available; skipping the clone test");
            return;
        }
        let (url, server) = silent_server().await;
        let projects = Arc::new(service(data.path(), home.path()));
        let started = projects
            .start_clone(&url, None, None, None, None)
            .await
            .unwrap();
        let target = PathBuf::from(&started.path);
        wait_for_origin(&target, &url).await;

        projects.shutdown().await;
        assert!(!target.exists(), "the partial folder is removed");
        assert_eq!(projects.clones()[0].state, CloneState::Cancelled);
        assert!(
            lock(&projects.unfinished).is_empty(),
            "nothing is left over"
        );
        server.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_managed_link_reserves_chats_before_the_first_chat() {
        let home = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let real = home.path().join("actual");
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, home.path().join("rein")).unwrap();
        let projects = service(data.path(), home.path());
        let parent = canonical(&real).unwrap();
        let chosen = clone_destination(
            &projects,
            &parent,
            "https://example.org/acme/chats",
            None,
            &[],
            &[],
            &projects.chats_root(),
        )
        .await
        .unwrap();
        assert_eq!(
            chosen,
            Destination::Clone {
                path: parent.join("chats-acme"),
                existed: false
            }
        );
        assert!(projects.refuse_chats_root(&parent.join("chats")).is_err());
    }

    #[test]
    fn cleanup_leaves_a_replacement_repository_and_new_files_alone() {
        let home = tempfile::tempdir().unwrap();
        let path = canonical(home.path()).unwrap().join("target");
        std::fs::create_dir_all(path.join(".git")).unwrap();
        let record = Unfinished {
            checked_out: false,
            path: path.clone(),
            fresh: true,
            owner: "cln_a".into(),
        };
        let config = path.join(".git/config");
        std::fs::write(&config, "[rein]\n incomplete = cln_b\n").unwrap();
        assert!(!discard_if(&record, None, |_| true));
        assert!(config.exists());
        std::fs::write(&config, "[rein]\n incomplete = cln_a\n").unwrap();
        std::fs::create_dir(path.join("first-chat")).unwrap();
        assert!(!discard_if(&record, None, |_| true));
        assert!(path.join("first-chat").is_dir());
    }

    #[tokio::test]
    async fn a_repository_named_chats_never_takes_the_chats_folder() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let origin = home.path().join("src/acme/chats");
        if !origin_repo(&origin) {
            eprintln!("git is not available; skipping the clone test");
            return;
        }
        let projects = Arc::new(service(data.path(), home.path()));
        assert_eq!(projects.chats_root(), home.path().join("rein/chats"));
        let mut events = projects.subscribe_clones();
        let url = format!("file://{}", origin.display());

        // Even before any chat made the folder, the clone goes next to it.
        let started = projects
            .start_clone(&url, None, None, None, None)
            .await
            .unwrap();
        assert_eq!(
            Path::new(&started.path),
            home.path().join("rein/chats-acme")
        );
        let done = until_ended(&mut events, &started.clone_id).await;
        assert_eq!(done.state, CloneState::Done, "{:?}", done.error);
        assert!(!home.path().join("rein/chats").exists());

        // A typed folder name that lands on it is refused, not renamed.
        let error = projects
            .start_clone(&url, None, Some("chats"), None, None)
            .await
            .unwrap_err();
        assert!(error.message.contains("keeps chats"), "{error:?}");
    }

    #[tokio::test]
    async fn the_chats_folder_a_1x_daemon_used_is_never_a_project() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let legacy = home.path().join("h4rn/chats");
        std::fs::create_dir_all(legacy.join("plan-a-trip")).unwrap();
        let projects = service(data.path(), home.path());
        let error = projects
            .add(
                ProjectSource::Existing {
                    path: legacy.display().to_string(),
                },
                None,
            )
            .await
            .unwrap_err();
        assert!(error.message.contains("keeps chats"), "{error:?}");
        // Projects a 1.x daemon cloned under `~/h4rn` stay ordinary projects.
        let clone = home.path().join("h4rn/api");
        std::fs::create_dir_all(&clone).unwrap();
        projects
            .add(
                ProjectSource::Existing {
                    path: clone.display().to_string(),
                },
                None,
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn the_chats_folder_is_never_a_project() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let chats = home.path().join("rein/chats");
        std::fs::create_dir_all(chats.join("plan-a-trip")).unwrap();
        let projects = service(data.path(), home.path());

        let error = projects
            .add(
                ProjectSource::Existing {
                    path: chats.display().to_string(),
                },
                None,
            )
            .await
            .unwrap_err();
        assert!(error.message.contains("keeps chats"), "{error:?}");
        let error = projects
            .add(
                ProjectSource::NewFolder {
                    parent: home.path().join("rein").display().to_string(),
                    name: "chats".into(),
                    git_init: false,
                },
                None,
            )
            .await
            .unwrap_err();
        assert!(error.message.contains("keeps chats"), "{error:?}");
        assert!(projects.list().await.is_empty());

        // The chats folder follows the managed folder; the old one is just a folder.
        projects.set_managed_root(Some("~/code")).await.unwrap();
        assert_eq!(projects.chats_root(), home.path().join("code/chats"));
        let old = projects
            .add(
                ProjectSource::Existing {
                    path: chats.display().to_string(),
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(Path::new(&old.path), canonical(&chats).unwrap());
    }

    #[tokio::test]
    async fn cancel_stops_git_and_removes_the_partial_folder() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        if !origin_repo(&home.path().join("probe")) {
            eprintln!("git is not available; skipping the clone test");
            return;
        }
        let (url, server) = silent_server().await;
        let projects = Arc::new(service(data.path(), home.path()));
        let started = projects
            .start_clone(&url, None, None, None, None)
            .await
            .unwrap();
        let target = PathBuf::from(&started.path);
        wait_for_origin(&target, &url).await;

        // A second clone into the same folder is refused while one runs.
        let busy = projects
            .start_clone(&url, None, None, None, None)
            .await
            .unwrap_err();
        assert_eq!(busy.code, ProtoErrorCode::Conflict);

        let cancelled = projects.cancel_clone(&started.clone_id).await.unwrap();
        assert_eq!(cancelled.state, CloneState::Cancelled);
        assert!(cancelled.error.is_none());
        assert!(!target.exists(), "the partial folder is removed");
        assert!(projects.list().await.is_empty());
        server.abort();
    }

    #[tokio::test]
    async fn cancel_keeps_a_persons_file_inside_git_and_the_unfinished_record() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        if !origin_repo(&home.path().join("probe")) {
            return;
        }
        let (url, server) = silent_server().await;
        let projects = Arc::new(service(data.path(), home.path()));
        let started = projects
            .start_clone(&url, None, None, None, None)
            .await
            .unwrap();
        let target = Path::new(&started.path);
        wait_for_origin(target, &url).await;
        let notes = target.join(".git/description");
        std::fs::write(&notes, "mine").unwrap();
        let cancelled = projects.cancel_clone(&started.clone_id).await.unwrap();
        assert_eq!(cancelled.state, CloneState::Cancelled);
        assert!(cancelled.error.is_some());
        assert_eq!(std::fs::read_to_string(notes).unwrap(), "mine");
        let reopened = service(data.path(), home.path());
        assert_eq!(
            reopened.unfinished_at(target).unwrap().owner,
            started.clone_id
        );
        server.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn cancel_answers_before_a_client_gives_up() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let projects = service(data.path(), home.path());
        // A clone that has been told to stop but is still removing a big
        // partial folder: its `ended` never turns true during the request.
        let (cancel, mut cancel_rx) = watch::channel(false);
        let (_ended_tx, ended) = watch::channel(false);
        let clone = ProjectClone {
            clone_id: "cln_slow".into(),
            host: HostId::new("host_test"),
            url: "https://example.invalid/acme/huge.git".into(),
            path: home.path().join("rein/huge").display().to_string(),
            state: CloneState::Running,
            stage: CloneStage::Receiving,
            stage_percent: None,
            percent: None,
            received_bytes: None,
            bytes_per_second: None,
            stalled: false,
            error: None,
            project: None,
            reused: false,
            started_at: Utc::now(),
            finished_at: None,
            submission_id: None,
        };
        lock(&projects.clones).insert(
            clone.clone_id.clone(),
            CloneJob {
                clone,
                cancel,
                ended,
                path: home.path().join("rein/huge"),
                ended_at: None,
            },
        );

        let started = tokio::time::Instant::now();
        let answer = projects.cancel_clone("cln_slow").await.unwrap();
        // The UI gives a request 10 seconds.
        assert!(started.elapsed() < Duration::from_secs(10));
        assert_eq!(
            answer.state,
            CloneState::Running,
            "the end comes as a frame"
        );
        assert!(*cancel_rx.borrow_and_update(), "git was told to stop");
    }

    #[tokio::test]
    async fn an_inline_clone_is_recorded_and_protected_until_git_stops() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        if !origin_repo(&home.path().join("probe")) {
            return;
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/acme/api.git", listener.local_addr().unwrap());
        let projects = service(data.path(), home.path());
        let target = canonical(home.path()).unwrap().join("api");
        let add = projects.add(
            ProjectSource::Clone {
                url,
                parent: "~".into(),
                name: None,
            },
            None,
        );
        tokio::pin!(add);
        let (socket, _) = tokio::select! {
            connected = listener.accept() => connected.unwrap(),
            result = &mut add => panic!("Git ended before connecting: {result:?}"),
        };
        let recorded = service(data.path(), home.path())
            .unfinished_at(&target)
            .unwrap();
        assert!(!recorded.owner.is_empty());
        let other = running_job(&target);
        assert_eq!(
            projects
                .reserve_destination(&target, Some(other))
                .unwrap_err()
                .code,
            ProtoErrorCode::Conflict
        );
        assert_eq!(projects.unfinished_at(&target), Some(recorded));
        assert!(target.join(".git").is_dir());
        // Git is waiting for an HTTP reply. Advance the stall timer only
        // after the real connection exists, without a wall-clock race.
        tokio::time::pause();
        tokio::time::advance(STALL_TIMEOUT + Duration::from_secs(1)).await;
        // Cleanup runs real Git commands under its own short deadline.
        tokio::time::resume();
        let error = add.await.unwrap_err();
        assert!(error.message.contains("no progress"), "{error:?}");
        drop(socket);
        drop(listener);
        assert!(!target.exists());
        assert!(projects.unfinished_at(&target).is_none());
    }

    #[tokio::test]
    async fn a_silent_clone_is_stopped_by_the_stall_timeout() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        if !origin_repo(&home.path().join("probe")) {
            eprintln!("git is not available; skipping the clone test");
            return;
        }
        let (url, server) = silent_server().await;
        let projects = Arc::new(
            service(data.path(), home.path()).with_clone_stall_timeout(Duration::from_secs(1)),
        );
        let mut events = projects.subscribe_clones();
        let parent = home.path().join("elsewhere");
        std::fs::create_dir(&parent).unwrap();
        let started = projects
            .start_clone(&url, Some(&parent.display().to_string()), None, None, None)
            .await
            .unwrap();
        assert_eq!(Path::new(&started.path), parent.join("huge"));
        let ended = until_ended(&mut events, &started.clone_id).await;
        assert_eq!(ended.state, CloneState::Failed);
        let error = ended.error.unwrap();
        assert!(error.message.contains("no progress"), "{error:?}");
        assert!(!parent.join("huge").exists());
        server.abort();
    }

    #[tokio::test]
    async fn the_managed_folder_can_move_and_come_back() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let projects = service(data.path(), home.path());
        assert_eq!(projects.managed_root(), home.path().join("rein"));
        let settings = projects.set_managed_root(Some("~/code")).await.unwrap();
        assert_eq!(Path::new(&settings.managed_root), home.path().join("code"));
        assert_eq!(
            Path::new(&settings.default_managed_root),
            home.path().join("rein")
        );
        // Saved with the project list.
        assert_eq!(
            service(data.path(), home.path()).managed_root(),
            home.path().join("code")
        );
        assert!(projects.set_managed_root(Some("relative")).await.is_err());
        std::fs::write(home.path().join("file"), "x").unwrap();
        assert!(projects.set_managed_root(Some("~/file")).await.is_err());
        projects.set_managed_root(None).await.unwrap();
        assert_eq!(
            service(data.path(), home.path()).managed_root(),
            home.path().join("rein")
        );
    }

    /// Clones a very large public repository until it is downloading, then
    /// cancels. Needs the network: `cargo test -p rein-daemon -- --ignored big_clone`.
    #[tokio::test]
    #[ignore = "needs the network and downloads a large repository"]
    async fn big_clone_reports_real_progress_and_cancels() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let projects = Arc::new(service(data.path(), home.path()));
        let mut events = projects.subscribe_clones();
        let started = projects
            .start_clone("torvalds/linux", None, None, None, None)
            .await
            .unwrap();
        let receiving = tokio::time::timeout(Duration::from_secs(240), async {
            loop {
                let clone = events.recv().await.unwrap().clone;
                assert_eq!(clone.state, CloneState::Running, "{:?}", clone.error);
                if clone.stage == CloneStage::Receiving
                    && clone.received_bytes.unwrap_or(0) > 20 * 1024 * 1024
                {
                    return clone;
                }
            }
        })
        .await
        .expect("the download started");
        assert!(receiving.percent.is_some());
        assert!(receiving.bytes_per_second.unwrap_or(0) > 0);
        let cancelled = projects.cancel_clone(&started.clone_id).await.unwrap();
        assert_eq!(cancelled.state, CloneState::Cancelled);
        assert!(!Path::new(&started.path).exists());
    }

    #[test]
    fn repository_urls_compare_across_forms() {
        assert!(!same_repository(
            "alice@host:repos/api",
            "bob@host:repos/api"
        ));
        assert!(same_repository(
            "alice@host:repos/api",
            "alice@HOST:repos/api.git"
        ));
        assert!(same_repository(
            "git@github.com:Acme/API.git",
            "https://github.com/acme/api"
        ));
        assert!(same_repository(
            "ssh://git@github.com:22/acme/api.git",
            "https://github.com/acme/api.git/"
        ));
        assert!(!same_repository(
            "https://github.com/acme/api",
            "https://github.com/other/api"
        ));
        assert!(!same_repository(
            "https://gitlab.com/acme/api",
            "https://github.com/acme/api"
        ));
        let server = "https://git.example:8443/Team/api.git";
        assert!(same_repository(
            server,
            "ssh://git@git.example:8443/Team/api"
        ));
        assert!(!same_repository(
            server,
            "https://git.example:9443/Team/api"
        ));
        assert!(!same_repository(
            server,
            "https://git.example:8443/team/api"
        ));
        assert!(!same_repository("file:///src/API", "file:///src/api"));
        assert!(!same_repository("not a URL", "another non-URL"));
        let with_token = format!("https://{}:{}@github.com/acme/api.git", "user", "fake");
        assert_eq!(display_url(&with_token), "https://github.com/acme/api.git");
        assert!(same_repository(&with_token, "https://github.com/acme/api"));
        assert_eq!(
            repo_owner("https://github.com/acme/api.git").as_deref(),
            Some("acme")
        );
        assert_eq!(
            repo_owner("git@github.com:acme/api.git").as_deref(),
            Some("acme")
        );
    }

    #[test]
    fn a_local_git_suffix_is_optional_unless_it_names_another_folder() {
        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("my api");
        let bare = dir.path().join("my api.git");
        let url = url::Url::from_file_path(&plain).unwrap();
        let suffixed = url::Url::from_file_path(&bare).unwrap();
        std::fs::create_dir(&plain).unwrap();
        assert!(same_repository(url.as_str(), suffixed.as_str()));
        assert!(same_repository(suffixed.as_str(), url.as_str()));
        std::fs::create_dir(&bare).unwrap();
        assert!(!same_repository(url.as_str(), suffixed.as_str()));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_picked_folder_cannot_be_trimmed_to_its_sibling() {
        use std::os::unix::ffi::OsStrExt;
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let projects = service(data.path(), home.path());
        for name in ["app", "app ", "app\u{feff}", "app\u{85}"] {
            std::fs::create_dir(home.path().join(name)).unwrap();
        }
        std::os::unix::fs::symlink(home.path().join("app "), home.path().join("alias")).unwrap();
        std::fs::create_dir(
            home.path()
                .join(std::ffi::OsStr::from_bytes(b"invalid\xff")),
        )
        .unwrap();
        let listing = projects.browse(Some("  ")).unwrap();
        assert!(!listing.entries.iter().any(|e| e.name.contains('�')));
        let spaced = listing.entries.iter().find(|e| e.name == "app ").unwrap();
        for path in [
            spaced.path.as_str(),
            "~/app ",
            "~/app\u{feff}",
            "~/app\u{85}",
            "~/app /",
            "~/app /.",
            "~/alias",
        ] {
            assert!(projects.browse(Some(path)).is_err(), "{path}");
            assert!(
                projects
                    .add(ProjectSource::Existing { path: path.into() }, None)
                    .await
                    .is_err()
            );
            assert!(projects.existing_parent(path).is_err());
        }
        assert!(
            projects
                .add(
                    ProjectSource::NewFolder {
                        parent: "~/alias".into(),
                        name: "new".into(),
                        git_init: false
                    },
                    None
                )
                .await
                .is_err()
        );
        assert!(!home.path().join("app /new").exists());
        assert!(projects.list().await.is_empty());
        assert!(projects.browse(Some("~/app")).is_ok());
        std::fs::create_dir(home.path().join("app /child")).unwrap();
        let child = projects.browse(Some("~/app /child")).unwrap();
        assert!(child.parent.unwrap().ends_with("app "));
    }

    #[test]
    fn browse_lists_visible_folders() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join("code")).unwrap();
        std::fs::create_dir(home.path().join(".hidden")).unwrap();
        std::fs::create_dir_all(home.path().join("repo/.git")).unwrap();
        std::fs::write(home.path().join("file.txt"), "x").unwrap();
        let projects = service(data.path(), home.path());
        let listing = projects.browse(None).unwrap();
        let names: Vec<_> = listing
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(names, ["code", "repo"]);
        assert!(listing.entries[1].git);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(home.path().join("code"), home.path().join("Link")).unwrap();
            for i in 0..1000 {
                std::fs::write(home.path().join(format!("f{i}")), []).unwrap();
            }
            assert_eq!(projects.browse(None).unwrap().entries[1].name, "Link");
        }
        assert!(projects.browse(Some("relative/path")).is_err());
    }
}
