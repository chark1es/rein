//! ADR-278 on a real manager: a worktree start that chooses other project
//! folders makes every checkout or none.

use rein_protocol::{
    ProjectFolderAccess, ProjectFolderInput, ProjectSource, WorktreeFolders, WorktreeRequest,
};

use super::*;
use crate::project_folders::ProjectFolderService;
use crate::projects::ProjectService;
use crate::worktrees::create::WorktreeCreator;
use crate::worktrees::git::list_worktrees;
use crate::worktrees::settings::WorktreeSettingsStore;

struct Setup {
    api: tempfile::TempDir,
    web: tempfile::TempDir,
    _data: tempfile::TempDir,
    journal: Arc<FlakyJournal>,
    creator: Arc<WorktreeCreator>,
    manager: ThreadManager,
    web_id: String,
}

/// A project `api` that lists the repository `web`.
async fn setup() -> Setup {
    let host = HostId::new("host_test");
    let (api, web) = (worktree_repo(), worktree_repo());
    let data = tempfile::tempdir().expect("data");
    let home = data.path().join("home");
    std::fs::create_dir_all(&home).expect("home");
    let projects = Arc::new(
        ProjectService::open_with_home(data.path(), host.clone(), home).expect("projects"),
    );
    let project = projects
        .add(
            ProjectSource::Existing {
                path: api.path().display().to_string(),
            },
            None,
        )
        .await
        .expect("project");
    let service = Arc::new(ProjectFolderService::open(data.path()));
    service.attach_projects(projects);
    let view = service
        .set(
            &project.id,
            0,
            vec![ProjectFolderInput {
                id: None,
                path: web.path().display().to_string(),
                name: Some("web".into()),
                access: ProjectFolderAccess::ReadWrite,
                included: true,
            }],
        )
        .await
        .expect("folders");
    let journal = FlakyJournal::in_memory().await;
    let manager = open_test_manager_with_journal(FakeHarness::new(), host, journal.clone()).await;
    let creator = Arc::new(WorktreeCreator::new(
        data.path().to_path_buf(),
        Arc::new(WorktreeSettingsStore::in_memory()),
    ));
    manager.set_worktree_creator(Arc::clone(&creator));
    manager.set_project_folders(service);
    Setup {
        api,
        web,
        _data: data,
        journal,
        creator,
        manager,
        web_id: view.folders[0].id.clone(),
    }
}

impl Setup {
    fn request(&self, branch: Option<&str>) -> NewThread {
        let mut request = new_thread(HostId::new("host_test"), self.api.path(), "Fix the login");
        request.worktree = Some(WorktreeRequest::Folders(WorktreeFolders {
            branch: branch.map(str::to_owned),
            folders: vec![self.web_id.clone()],
        }));
        request
    }

    /// Waits for the rollbacks, then asserts that nothing is left of a start.
    async fn assert_nothing_left(&self) {
        self.creator.shutdown(&[]).await;
        for repo in [&self.api, &self.web] {
            assert!(list_worktrees(repo.path()).expect("worktrees").is_empty());
        }
        let threads = self.manager.list_threads(&ThreadFilter::default()).await;
        assert!(threads.is_empty());
    }
}

#[tokio::test]
async fn a_worktree_thread_gets_its_own_checkout_of_a_chosen_repository() {
    let setup = setup().await;
    let created = setup
        .manager
        .create_thread(setup.request(None))
        .await
        .expect("created");
    let checkouts = setup.manager.folder_checkouts(&created.thread_id);
    assert_eq!(checkouts.len(), 1);
    assert!(Path::new(&checkouts[0]).join("README.md").is_file());
    for repo in [&setup.api, &setup.web] {
        assert_eq!(list_worktrees(repo.path()).expect("worktrees").len(), 1);
    }
    // Counted as in use, so neither a sweep nor a shutdown removes it.
    let in_use = setup.manager.workspace_paths().await;
    assert!(in_use.contains(&checkouts[0]));
    // The journal keeps only the form an older rein reads.
    let meta = setup
        .manager
        .thread_meta(&created.thread_id)
        .await
        .expect("meta");
    assert_eq!(meta.worktree, Some(WorktreeRequest::Generated(true)));
    setup.manager.shutdown().await;
}

#[tokio::test]
async fn a_repository_that_cannot_be_checked_out_takes_back_the_ones_already_made() {
    let setup = setup().await;
    // `busy` is free in `api` and checked out in `web`.
    let switched = std::process::Command::new("git")
        .args(["checkout", "-q", "-b", "busy"])
        .current_dir(setup.web.path())
        .status()
        .expect("run git");
    assert!(switched.success());
    let error = setup
        .manager
        .create_thread(setup.request(Some("busy")))
        .await
        .expect_err("refused");
    assert!(error.to_string().starts_with("web: "), "{error}");
    setup.assert_nothing_left().await;
}

#[tokio::test]
async fn a_thread_that_fails_to_start_takes_back_every_checkout() {
    let setup = setup().await;
    setup.journal.fail_next_appends(1);
    setup
        .manager
        .create_thread(setup.request(None))
        .await
        .expect_err("the first write fails");
    setup.assert_nothing_left().await;
}
