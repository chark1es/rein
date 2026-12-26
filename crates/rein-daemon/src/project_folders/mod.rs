//! A project's other repositories and folders, and the ones each thread got
//! (ADR-261).
//!
//! Both live in `<data_dir>/project-folders.json`, written atomically. The
//! project half is what the person set up. The thread half is written before
//! the thread's own row, so a daemon killed in between leaves a record that
//! names no thread (harmless) and never a thread that lost its checkouts.
//!
//! **What an agent may reach** is decided when its session starts, from the
//! project's list as it is then: a folder taken off the project, made read
//! only, moved, or replaced by a link is not handed over on the strength of
//! an older choice. A checkout rein made for the thread is the thread's own
//! and stays with it.

mod rules;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use rein_harness::extra_dirs::ExtraDir;
use rein_protocol::{
    Project, ProjectFolder, ProjectFolderAccess, ProjectFolderInput, ProjectFoldersView,
    ProtoError, ProtoErrorCode, ThreadId,
};
use serde::{Deserialize, Serialize};

use crate::projects::ProjectService;

const FILE: &str = "project-folders.json";

/// One folder as saved. Whether it is a repository, and whether it is there,
/// is read each time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct StoredFolder {
    id: String,
    path: String,
    name: String,
    access: ProjectFolderAccess,
    included: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct StoredProject {
    #[serde(default)]
    revision: u64,
    #[serde(default)]
    folders: Vec<StoredFolder>,
}

/// One folder a thread was given.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadFolder {
    /// The project folder it came from.
    pub folder_id: String,
    /// The folder's name when the thread started.
    pub name: String,
    /// The worktree rein made of it; absent when the thread uses the folder
    /// itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout: Option<String>,
}

/// Every folder a thread was given, besides its workspace.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadFolders {
    /// The project the folders belong to.
    pub project_id: String,
    /// The thread's workspace when it got them.
    pub workspace: String,
    /// The folders, in the project's order.
    pub folders: Vec<ThreadFolder>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Saved {
    #[serde(default)]
    projects: BTreeMap<String, StoredProject>,
    #[serde(default)]
    threads: BTreeMap<String, ThreadFolders>,
}

/// One folder a starting thread should get.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedFolder {
    /// The project folder's id.
    pub id: String,
    /// Its name.
    pub name: String,
    /// Its canonical path.
    pub path: PathBuf,
    /// A repository the thread may change, so a worktree thread gets its own
    /// checkout of it. Any other folder is used where it is.
    pub worktree: bool,
}

/// The folders a starting thread should get, checked on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderPlan {
    /// The project they belong to.
    pub project_id: String,
    /// The folders, in the project's order.
    pub folders: Vec<PlannedFolder>,
}

/// A folder as a live session was told about it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Told {
    name: String,
    dir: ExtraDir,
    checkout: bool,
}

/// Owns [`FILE`] for this host.
pub struct ProjectFolderService {
    path: PathBuf,
    data_dir: PathBuf,
    projects: OnceLock<Arc<ProjectService>>,
    saved: Mutex<Saved>,
    /// What each live session was started with, so what its agent is told
    /// matches what its harness allows.
    told: Mutex<HashMap<String, Vec<Told>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ProjectFolderService {
    /// Loads the lists from `data_dir`. A file that cannot be read is set
    /// aside, never overwritten: it says which checkouts threads own.
    pub fn open(data_dir: &Path) -> Self {
        let path = data_dir.join(FILE);
        let saved = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
                let aside = path.with_extension("json.unreadable");
                tracing::warn!(%error, kept = %aside.display(), "setting aside an unreadable project folder list");
                if let Err(error) = std::fs::rename(&path, &aside) {
                    tracing::warn!(%error, "could not set it aside");
                }
                Saved::default()
            }),
            Err(error) => {
                if error.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!(%error, path = %path.display(), "could not read the project folder list");
                }
                Saved::default()
            }
        };
        Self {
            path,
            data_dir: data_dir.to_path_buf(),
            projects: OnceLock::new(),
            saved: Mutex::new(saved),
            told: Mutex::new(HashMap::new()),
        }
    }

    /// Attaches the project list. Until then no project has other folders;
    /// what threads already own is known from the start.
    pub fn attach_projects(&self, projects: Arc<ProjectService>) {
        let _ = self.projects.set(projects);
    }

    // ------------------------------------------------------------------
    // The project's list
    // ------------------------------------------------------------------

    /// A project's other folders.
    pub async fn view(&self, project_id: &str) -> Result<ProjectFoldersView, ProtoError> {
        self.project(project_id).await?;
        self.described(project_id).await
    }

    /// Replaces a project's list, made from `revision` of it.
    pub async fn set(
        &self,
        project_id: &str,
        revision: u64,
        folders: Vec<ProjectFolderInput>,
    ) -> Result<ProjectFoldersView, ProtoError> {
        let (projects, project) = self.project(project_id).await?;
        let current = self.stored(project_id);
        let place = rules::Place {
            project: PathBuf::from(&project.path),
            home: projects.home().to_path_buf(),
            data_dir: self.data_dir.clone(),
            chats: projects.chats_root(),
        };
        let kept = current.folders;
        let checked = blocking(move || rules::check(&place, &kept, folders)).await??;
        {
            let mut saved = lock(&self.saved);
            let mut next = saved.clone();
            let entry = next.projects.entry(project_id.to_owned()).or_default();
            if entry.revision != revision {
                return Err(ProtoError::new(
                    ProtoErrorCode::Conflict,
                    "this project's folders changed somewhere else",
                    "Look at the current list, then make the change again.",
                ));
            }
            entry.revision += 1;
            entry.folders = checked;
            self.save(&next)?;
            *saved = next;
        }
        self.described(project_id).await
    }

    fn stored(&self, project_id: &str) -> StoredProject {
        lock(&self.saved)
            .projects
            .get(project_id)
            .cloned()
            .unwrap_or_default()
    }

    async fn described(&self, project_id: &str) -> Result<ProjectFoldersView, ProtoError> {
        let stored = self.stored(project_id);
        let folders = blocking(move || {
            stored
                .folders
                .into_iter()
                .map(|folder| {
                    let there = rules::still_there(&folder.path);
                    ProjectFolder {
                        git: there.as_deref().is_ok_and(rules::is_repository),
                        missing: there.is_err(),
                        id: folder.id,
                        path: folder.path,
                        name: folder.name,
                        access: folder.access,
                        included: folder.included,
                    }
                })
                .collect()
        })
        .await?;
        Ok(ProjectFoldersView {
            project_id: project_id.to_owned(),
            revision: stored.revision,
            folders,
        })
    }

    async fn project(
        &self,
        project_id: &str,
    ) -> Result<(Arc<ProjectService>, Project), ProtoError> {
        if let Some(projects) = self.projects.get()
            && let Some(project) = projects
                .list()
                .await
                .into_iter()
                .find(|project| project.id == project_id)
        {
            return Ok((Arc::clone(projects), project));
        }
        Err(ProtoError::plain(
            ProtoErrorCode::NotFound,
            format!("no project {project_id} on this host"),
        ))
    }

    // ------------------------------------------------------------------
    // Starting a thread
    // ------------------------------------------------------------------

    /// The project `workspace` is, or is inside: the innermost one.
    async fn project_at(&self, workspace: &str) -> Option<Project> {
        let list = self.projects.get()?.list().await;
        let workspace = PathBuf::from(workspace);
        blocking(move || {
            let workspace = rules::canonical(&workspace).unwrap_or(workspace);
            list.into_iter()
                .filter(|project| workspace.starts_with(&project.path))
                .max_by_key(|project| Path::new(&project.path).components().count())
        })
        .await
        .ok()
        .flatten()
    }

    /// The named folders of the project at `workspace`. An id the project
    /// does not list, or a folder that is gone, refuses the start: the person
    /// asked for it by name.
    pub async fn plan_chosen(
        &self,
        workspace: &str,
        ids: &[String],
    ) -> Result<Option<FolderPlan>, String> {
        if ids.is_empty() {
            return Ok(None);
        }
        let Some(project) = self.project_at(workspace).await else {
            return Err(format!("{workspace} is not a project with other folders"));
        };
        let listed = self.stored(&project.id).folders;
        if ids
            .iter()
            .any(|id| !listed.iter().any(|folder| folder.id == *id))
        {
            return Err(format!(
                "a chosen folder is no longer part of {}; choose the folders again",
                project.name
            ));
        }
        let ids = ids.to_vec();
        let folders = blocking(move || {
            listed
                .iter()
                .filter(|folder| ids.contains(&folder.id))
                .map(planned)
                .collect::<Result<Vec<_>, String>>()
        })
        .await
        .map_err(|error| error.message)??;
        Ok(Some(FolderPlan {
            project_id: project.id,
            folders,
        }))
    }

    /// The folders a thread in the project's own checkout gets: the ones the
    /// project includes, used where they are. One that is gone is left out.
    pub async fn plan_in_place(&self, workspace: &str) -> Option<FolderPlan> {
        let project = self.project_at(workspace).await?;
        let listed = self.stored(&project.id).folders;
        let folders: Vec<PlannedFolder> = blocking(move || {
            listed
                .iter()
                .filter(|folder| folder.included)
                .filter_map(|folder| match planned(folder) {
                    Ok(folder) => Some(PlannedFolder {
                        worktree: false,
                        ..folder
                    }),
                    Err(error) => {
                        tracing::warn!(%error, "a thread starts without a project folder");
                        None
                    }
                })
                .collect()
        })
        .await
        .ok()?;
        (!folders.is_empty()).then_some(FolderPlan {
            project_id: project.id,
            folders,
        })
    }

    /// Records what a thread was given. Called before the thread's own row
    /// is written.
    pub fn record(&self, thread: &ThreadId, given: ThreadFolders) -> Result<(), ProtoError> {
        let mut saved = lock(&self.saved);
        let mut next = saved.clone();
        next.threads.insert(thread.as_str().to_owned(), given);
        self.save(&next)?;
        *saved = next;
        Ok(())
    }

    /// Forgets a thread that was never made, or one that left the project.
    pub fn forget(&self, thread: &ThreadId) {
        lock(&self.told).remove(thread.as_str());
        let mut saved = lock(&self.saved);
        if saved.threads.remove(thread.as_str()).is_some()
            && let Err(error) = self.save(&saved)
        {
            tracing::warn!(%thread, error = %error.message, "could not save that a thread has no project folders");
        }
    }

    /// The worktrees rein made of project folders for `thread`.
    pub fn checkouts(&self, thread: &ThreadId) -> Vec<String> {
        lock(&self.saved)
            .threads
            .get(thread.as_str())
            .map(|given| {
                given
                    .folders
                    .iter()
                    .filter_map(|folder| folder.checkout.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    // ------------------------------------------------------------------
    // A session
    // ------------------------------------------------------------------

    /// The folders a session of `thread` in `workspace` may use now.
    ///
    /// A fork (of `fork_of`) runs in its source's folders, and a subagent that
    /// shares its `parent`'s workspace in the parent's: each gets a record of
    /// its own the first time. A subagent with its own worktree gets none.
    pub async fn open_session(
        &self,
        thread: &ThreadId,
        workspace: &str,
        fork_of: Option<&ThreadId>,
        parent: Option<&ThreadId>,
    ) -> Vec<ExtraDir> {
        let own = lock(&self.saved).threads.get(thread.as_str()).cloned();
        let mut changed = own.is_none();
        let given = own.or_else(|| {
            let saved = lock(&self.saved);
            let of = |thread: &ThreadId| saved.threads.get(thread.as_str());
            fork_of
                .and_then(of)
                .or_else(|| {
                    parent
                        .and_then(of)
                        .filter(|given| given.workspace == workspace)
                })
                .cloned()
        });
        let Some(mut given) = given else {
            lock(&self.told).remove(thread.as_str());
            return Vec::new();
        };
        if given.workspace != workspace {
            // Moved to another project: these folders are the old one's. A
            // new worktree of the same one is under no project.
            if let Some(project) = self.project_at(workspace).await
                && project.id != given.project_id
            {
                self.forget(thread);
                return Vec::new();
            }
            workspace.clone_into(&mut given.workspace);
            changed = true;
        }
        if changed && let Err(error) = self.record(thread, given.clone()) {
            tracing::warn!(%thread, error = %error.message, "could not record a thread's project folders");
        }
        // A project that is gone from the list lends nothing any more.
        let listed = match self.project(&given.project_id).await {
            Ok(_) => self.stored(&given.project_id).folders,
            Err(_) => Vec::new(),
        };
        let told = blocking(move || {
            given
                .folders
                .iter()
                .filter_map(|folder| tell(folder, &listed))
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();
        let dirs = told.iter().map(|told| told.dir.clone()).collect();
        lock(&self.told).insert(thread.as_str().to_owned(), told);
        dirs
    }

    /// What the agent of `thread`'s live session is told about its folders.
    pub fn note(&self, thread: &ThreadId) -> Option<String> {
        let told = lock(&self.told);
        let folders = told.get(thread.as_str()).filter(|list| !list.is_empty())?;
        let mut note = String::from(
            "<rein_project_folders>\nThis project has more than one folder. Your working \
             directory is the main one. You can also use:\n",
        );
        for folder in folders {
            let how = match (folder.dir.read_only, folder.checkout) {
                (true, _) => "read only: do not change anything in it",
                (false, true) => "its own git worktree, only for this thread",
                (false, false) => "the original folder, shared with other work",
            };
            note.push_str(&format!(
                "- {} ({how}): {}\n",
                crate::instructions::compose::escape(&folder.name),
                crate::instructions::compose::escape(&folder.dir.path.display().to_string()),
            ));
        }
        note.push_str(
            "Each one is separate: run git inside the folder you change, and commit there.\n\
             </rein_project_folders>",
        );
        Some(note)
    }

    fn save(&self, saved: &Saved) -> Result<(), ProtoError> {
        let write = || -> std::io::Result<()> {
            use std::io::Write as _;
            let body = serde_json::to_vec_pretty(saved)?;
            let tmp = self.path.with_extension("json.tmp");
            let mut file = std::fs::File::create(&tmp)?;
            file.write_all(&body)?;
            // On disk before the thread's row is: a checkout must not lose
            // its owner to a power cut.
            file.sync_all()?;
            drop(file);
            std::fs::rename(&tmp, &self.path)
        };
        write().map_err(|error| {
            ProtoError::new(
                ProtoErrorCode::Internal,
                format!("could not save the project's folders: {error}"),
                "Check that rein can write to its data folder, then try again.",
            )
        })
    }
}

/// A listed folder, checked on disk for a start.
fn planned(folder: &StoredFolder) -> Result<PlannedFolder, String> {
    let path = rules::still_there(&folder.path)
        .map_err(|why| format!("the project folder {} {why}", folder.name))?;
    Ok(PlannedFolder {
        id: folder.id.clone(),
        name: folder.name.clone(),
        worktree: folder.access == ProjectFolderAccess::ReadWrite && rules::is_repository(&path),
        path,
    })
}

/// What a session may do with one folder its thread was given, if anything.
fn tell(given: &ThreadFolder, listed: &[StoredFolder]) -> Option<Told> {
    if let Some(checkout) = &given.checkout {
        // The thread's own copy. Settings may have cleared it since.
        let path = PathBuf::from(checkout);
        return path.is_dir().then(|| Told {
            name: given.name.clone(),
            dir: ExtraDir {
                path,
                read_only: false,
            },
            checkout: true,
        });
    }
    let folder = listed.iter().find(|folder| folder.id == given.folder_id)?;
    match rules::still_there(&folder.path) {
        Ok(path) => Some(Told {
            name: folder.name.clone(),
            dir: ExtraDir {
                path,
                read_only: folder.access == ProjectFolderAccess::ReadOnly,
            },
            checkout: false,
        }),
        Err(why) => {
            tracing::warn!(folder = %folder.path, "a project folder {why}; the session starts without it");
            None
        }
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, ProtoError> {
    tokio::task::spawn_blocking(work).await.map_err(|error| {
        ProtoError::plain(
            ProtoErrorCode::Internal,
            format!("could not look at the project's folders: {error}"),
        )
    })
}
