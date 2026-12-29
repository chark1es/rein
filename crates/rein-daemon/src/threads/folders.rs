//! The project's other repositories and folders in a thread (ADR-278).
//!
//! A worktree thread gets its own checkout of each chosen repository, made by
//! the same creator as its workspace. The start is all or nothing: until the
//! thread's row is written, [`FolderRollback`] owns every checkout and rolls
//! them back, each with its own pending record, so a crash in the middle is
//! finished at the next start like any other unfinished create.

use std::path::PathBuf;

use rein_protocol::WorktreeRequest;

use super::*;
use crate::project_folders::{FolderPlan, ProjectFolderService, ThreadFolder, ThreadFolders};
use crate::worktrees::create::{CreateError, CreatedWorktree, WorktreeBase};

/// What a start asked for, settled before anything is made.
#[derive(Default)]
pub(super) struct FolderStart {
    plan: Option<FolderPlan>,
    /// The checkout asked of each repository; `None` uses folders in place.
    worktree: Option<WorktreeRequest>,
    from_origin: bool,
    /// The same model suggestion as the primary checkout (ADR-280).
    pub(super) suggested_name: Option<String>,
}

/// The folders of a thread that does not exist yet. Dropping it takes back
/// every checkout and the record.
#[derive(Default)]
pub(super) struct FolderRollback {
    created: Vec<CreatedWorktree>,
    recorded: Option<(Arc<ProjectFolderService>, ThreadId)>,
}

impl FolderRollback {
    /// The thread now owns its folders. Answers the new checkouts.
    pub(super) fn keep(mut self) -> Vec<PathBuf> {
        self.recorded = None;
        std::mem::take(&mut self.created)
            .into_iter()
            .filter_map(|created| {
                created.keep();
                (!created.is_foreign()).then(|| created.path.clone())
            })
            .collect()
    }
}

impl Drop for FolderRollback {
    fn drop(&mut self) {
        // The newest first, and off this worker: each shells out to git. The
        // creator's shutdown waits for them.
        for created in std::mem::take(&mut self.created).into_iter().rev() {
            created.rollback_detached();
        }
        if let Some((service, thread)) = self.recorded.take() {
            service.forget(&thread);
        }
    }
}

impl ThreadManager {
    /// Attaches the project folder lists. Called once by daemon assembly,
    /// before anything asks which checkouts are in use.
    pub fn set_project_folders(&self, service: Arc<ProjectFolderService>) {
        let _ = self.inner.project_folders.set(service);
    }

    /// The worktrees rein made of other project folders for `thread`.
    pub fn folder_checkouts(&self, thread: &ThreadId) -> Vec<String> {
        self.inner
            .project_folders
            .get()
            .map(|service| service.checkouts(thread))
            .unwrap_or_default()
    }

    /// Settles which project folders `request` gets, and puts its worktree
    /// request back into the form that names only a branch.
    ///
    /// Only a person's start can choose folders. A thread in the project's
    /// own checkout gets the folders the project includes; a worktree start
    /// that names none gets the project alone, as before.
    pub(super) async fn plan_folders(
        &self,
        request: &mut NewThread,
        person_started: bool,
    ) -> Result<FolderStart, ManagerError> {
        let service = self.inner.project_folders.get();
        if let Some(WorktreeRequest::Folders(chosen)) = &request.worktree {
            let ids = chosen.folders.clone();
            let plain = match chosen.branch.clone() {
                Some(branch) => WorktreeRequest::Named(branch),
                None => WorktreeRequest::Generated(true),
            };
            request.worktree = Some(plain.clone());
            if ids.is_empty() {
                return Ok(FolderStart::default());
            }
            let Some(service) = service.filter(|_| person_started) else {
                return Err(ManagerError::InvalidRequest(
                    "this start can't choose the project's other folders".into(),
                ));
            };
            let plan = service
                .plan_chosen(&request.workspace_path, &ids)
                .await
                .map_err(ManagerError::InvalidRequest)?;
            return Ok(FolderStart {
                plan,
                worktree: Some(plain),
                from_origin: request.start_from_origin,
                suggested_name: None,
            });
        }
        let in_worktree = request
            .worktree
            .as_ref()
            .is_some_and(WorktreeRequest::is_requested);
        let plan = match service {
            Some(service) if person_started && !request.chat && !in_worktree => {
                service.plan_in_place(&request.workspace_path).await
            }
            _ => None,
        };
        Ok(FolderStart {
            plan,
            ..FolderStart::default()
        })
    }

    /// Makes every checkout the start needs and records what the thread got.
    /// The caller holds the create admission until it keeps or drops the
    /// answer. A failure takes back the checkouts already made.
    pub(super) async fn open_folders(
        &self,
        start: FolderStart,
        thread: &ThreadId,
        workspace: &str,
        prompt: &str,
    ) -> Result<FolderRollback, ManagerError> {
        let mut rollback = FolderRollback::default();
        let (Some(plan), Some(service)) = (start.plan, self.inner.project_folders.get()) else {
            return Ok(rollback);
        };
        let mut folders = Vec::with_capacity(plan.folders.len());
        for folder in plan.folders {
            let checkout = match &start.worktree {
                Some(request) if folder.worktree => {
                    let creator = self.inner.worktrees.get().ok_or_else(|| {
                        ManagerError::Internal("this daemon build has no worktree support".into())
                    })?;
                    let base = if start.from_origin {
                        WorktreeBase::Origin
                    } else {
                        WorktreeBase::Head
                    };
                    let source = folder.path.to_str().ok_or_else(|| {
                        ManagerError::Internal("a project folder path is not valid UTF-8".into())
                    })?;
                    // A folder can hold a fork's code of its own (ADR-266).
                    let foreign = self
                        .worktree_is_foreign(&folder.path, Some(request), start.from_origin)
                        .await;
                    let created = creator
                        .create_with_name(
                            source,
                            request,
                            prompt,
                            base,
                            foreign,
                            std::future::ready(start.suggested_name.clone()),
                        )
                        .await
                        .map_err(|error| match error {
                            CreateError::OriginUnavailable(message) => {
                                ManagerError::OriginUnavailable(format!(
                                    "{}: {message}",
                                    folder.name
                                ))
                            }
                            CreateError::HeadMoved(message) => {
                                ManagerError::Conflict(format!("{}: {message}", folder.name))
                            }
                            CreateError::Failed(message) => {
                                ManagerError::InvalidRequest(format!("{}: {message}", folder.name))
                            }
                        })?;
                    let path = created.path.to_str().map(str::to_owned);
                    rollback.created.push(created);
                    Some(path.ok_or_else(|| {
                        ManagerError::Internal("a new worktree path is not valid UTF-8".into())
                    })?)
                }
                _ => None,
            };
            folders.push(ThreadFolder {
                folder_id: folder.id,
                name: folder.name,
                checkout,
            });
        }
        service
            .record(
                thread,
                ThreadFolders {
                    project_id: plan.project_id,
                    workspace: workspace.to_owned(),
                    folders,
                },
            )
            .map_err(|error| ManagerError::Internal(error.message))?;
        rollback.recorded = Some((Arc::clone(service), thread.clone()));
        Ok(rollback)
    }
}

impl Inner {
    /// Hands the thread's project folders to a session about to start, as
    /// they stand now.
    pub(super) async fn hand_over_folders(&self, handle: &ThreadHandle, spec: &mut SessionSpec) {
        let Some(service) = self.project_folders.get() else {
            return;
        };
        let (thread, workspace, fork_of, parent) = {
            let record = handle.lock().await;
            (
                record.meta.thread_id.clone(),
                record.meta.workspace_path.clone(),
                record
                    .meta
                    .forked_from
                    .as_ref()
                    .map(|forked| forked.thread_id.clone()),
                record.meta.parent_thread_id.clone(),
            )
        };
        let dirs = service
            .open_session(&thread, &workspace, fork_of.as_ref(), parent.as_ref())
            .await;
        rein_harness::extra_dirs::put(&mut spec.env_overrides, &dirs);
    }

    /// Adds what the agent must know about its folders to its instructions.
    /// The same text goes in at the session's start and at every prompt, so
    /// it is sent once.
    pub(super) fn note_folders(
        &self,
        thread: &ThreadId,
        session: &mut crate::instructions::SessionInstructions,
    ) {
        if let Some(note) = self
            .project_folders
            .get()
            .and_then(|service| service.note(thread))
        {
            session.composed.append(&note);
        }
    }
}

#[cfg(test)]
mod tests {
    use rein_protocol::{HostId, ProjectFolderAccess, ProjectFolderInput, WorktreeFolders};

    use super::*;
    use crate::projects::ProjectService;
    use crate::worktrees::create::WorktreeCreator;
    use crate::worktrees::settings::WorktreeSettingsStore;

    fn git(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?}");
    }

    fn repository(path: &Path) {
        std::fs::create_dir_all(path).expect("mkdir");
        git(path, &["init", "--quiet", "--initial-branch=main"]);
        std::fs::write(path.join("README.md"), "hi").expect("write");
        git(path, &["add", "."]);
        git(path, &["commit", "--quiet", "-m", "first"]);
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        root: PathBuf,
        creator: Arc<WorktreeCreator>,
        service: Arc<ProjectFolderService>,
        /// Folder ids: the web repository, then the designs folder.
        ids: Vec<String>,
    }

    /// A project `api` with a repository `web` and a plain folder `designs`.
    async fn fixture() -> Fixture {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path()).expect("canonical");
        for name in ["home", "data", "work/designs"] {
            std::fs::create_dir_all(root.join(name)).expect("mkdir");
        }
        repository(&root.join("work/api"));
        repository(&root.join("work/web"));
        let data = root.join("data");
        let projects = Arc::new(
            ProjectService::open_with_home(&data, HostId::new("h"), root.join("home"))
                .expect("projects"),
        );
        let project = projects
            .add(
                rein_protocol::ProjectSource::Existing {
                    path: root.join("work/api").display().to_string(),
                },
                None,
            )
            .await
            .expect("project");
        let service = Arc::new(ProjectFolderService::open(&data));
        service.attach_projects(projects);
        let input = |name: &str| ProjectFolderInput {
            id: None,
            path: root.join("work").join(name).display().to_string(),
            name: None,
            access: ProjectFolderAccess::ReadWrite,
            included: true,
        };
        let view = service
            .set(&project.id, 0, vec![input("web"), input("designs")])
            .await
            .expect("folders");
        let creator = Arc::new(WorktreeCreator::new(
            data.clone(),
            Arc::new(WorktreeSettingsStore::open(&data).expect("settings")),
        ));
        Fixture {
            _dir: dir,
            root,
            creator,
            service,
            ids: view.folders.into_iter().map(|folder| folder.id).collect(),
        }
    }

    async fn checkout(fixture: &Fixture) -> CreatedWorktree {
        fixture
            .creator
            .create_for_thread(
                fixture.root.join("work/web").to_str().expect("utf-8"),
                &WorktreeRequest::Generated(true),
                "fix the login",
            )
            .await
            .expect("a worktree")
    }

    #[tokio::test]
    async fn a_start_that_never_became_a_thread_leaves_no_checkout_and_no_record() {
        let fixture = fixture().await;
        let created = checkout(&fixture).await;
        let path = created.path.clone();
        let thread = ThreadId::new("th_1");
        fixture
            .service
            .record(
                &thread,
                ThreadFolders {
                    project_id: "prj".into(),
                    workspace: "/w".into(),
                    folders: vec![ThreadFolder {
                        folder_id: fixture.ids[0].clone(),
                        name: "web".into(),
                        checkout: Some(path.display().to_string()),
                    }],
                },
            )
            .expect("record");
        assert!(path.is_dir());
        drop(FolderRollback {
            created: vec![created],
            recorded: Some((Arc::clone(&fixture.service), thread.clone())),
        });
        // A shutdown waits for the rollback it started.
        fixture.creator.shutdown(&[]).await;
        assert!(!path.exists());
        assert!(fixture.service.checkouts(&thread).is_empty());
    }

    #[tokio::test]
    async fn a_kept_checkout_outlives_a_shutdown() {
        let fixture = fixture().await;
        let created = checkout(&fixture).await;
        let path = created.path.clone();
        let kept = FolderRollback {
            created: vec![created],
            recorded: None,
        }
        .keep();
        assert_eq!(kept, std::slice::from_ref(&path));
        fixture
            .creator
            .shutdown(&[path.display().to_string()])
            .await;
        assert!(path.is_dir());
    }

    #[tokio::test]
    async fn only_the_chosen_folders_are_planned_and_only_a_repository_is_checked_out() {
        let fixture = fixture().await;
        let api = fixture.root.join("work/api").display().to_string();
        let plan = fixture
            .service
            .plan_chosen(&api, &fixture.ids)
            .await
            .expect("plan")
            .expect("folders");
        let checked_out: Vec<bool> = plan.folders.iter().map(|folder| folder.worktree).collect();
        assert_eq!(checked_out, [true, false]);
        let one = fixture
            .service
            .plan_chosen(&api, &fixture.ids[1..])
            .await
            .expect("plan")
            .expect("folders");
        assert_eq!(one.folders.len(), 1);
        assert!(
            fixture
                .service
                .plan_chosen(&api, &["pfd_other".to_owned()])
                .await
                .is_err()
        );
        // The object form keeps the branch the older forms carry.
        let chosen = WorktreeRequest::Folders(WorktreeFolders {
            branch: Some("fix".into()),
            folders: Vec::new(),
        });
        assert_eq!(chosen.branch(), Some("fix"));
    }
}
