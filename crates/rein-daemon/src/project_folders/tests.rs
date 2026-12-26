use rein_protocol::{HostId, ProjectSource};

use super::*;

struct Setup {
    _dir: tempfile::TempDir,
    root: PathBuf,
    projects: Arc<ProjectService>,
    service: ProjectFolderService,
    project: Project,
}

/// A project at `work/api`, with `work/web` (a repository by its `.git`
/// entry) and `work/designs` beside it.
async fn setup() -> Setup {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = std::fs::canonicalize(dir.path()).expect("canonical");
    for name in [
        "home",
        "data",
        "work/api/src",
        "work/web/.git",
        "work/designs",
    ] {
        std::fs::create_dir_all(root.join(name)).expect("mkdir");
    }
    let data = root.join("data");
    let projects = Arc::new(
        ProjectService::open_with_home(&data, HostId::new("h"), root.join("home"))
            .expect("projects"),
    );
    let project = add(&projects, &root.join("work/api")).await;
    let service = ProjectFolderService::open(&data);
    service.attach_projects(Arc::clone(&projects));
    Setup {
        _dir: dir,
        root,
        projects,
        service,
        project,
    }
}

async fn add(projects: &ProjectService, path: &Path) -> Project {
    projects
        .add(
            ProjectSource::Existing {
                path: path.display().to_string(),
            },
            None,
        )
        .await
        .expect("project")
}

fn input(path: &Path) -> ProjectFolderInput {
    ProjectFolderInput {
        id: None,
        path: path.display().to_string(),
        name: None,
        access: ProjectFolderAccess::ReadWrite,
        included: true,
    }
}

impl Setup {
    fn at(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    async fn save(&self, folders: Vec<ProjectFolderInput>) -> ProjectFoldersView {
        let revision = self.service.stored(&self.project.id).revision;
        self.service
            .set(&self.project.id, revision, folders)
            .await
            .expect("saved")
    }

    async fn refused(&self, folder: ProjectFolderInput) -> String {
        self.service
            .set(&self.project.id, 0, vec![folder])
            .await
            .expect_err("refused")
            .message
    }

    fn give(&self, thread: &ThreadId, view: &ProjectFoldersView, checkout: Option<&Path>) {
        let folders = view
            .folders
            .iter()
            .map(|folder| ThreadFolder {
                folder_id: folder.id.clone(),
                name: folder.name.clone(),
                checkout: checkout.map(|path| path.display().to_string()),
            })
            .collect();
        self.service
            .record(
                thread,
                ThreadFolders {
                    project_id: self.project.id.clone(),
                    workspace: self.project.path.clone(),
                    folders,
                },
            )
            .expect("recorded");
    }

    async fn open(&self, thread: &ThreadId) -> Vec<ExtraDir> {
        self.service
            .open_session(thread, &self.project.path, None, None)
            .await
    }
}

#[tokio::test]
async fn a_list_survives_a_restart_and_a_stale_save_is_refused() {
    let setup = setup().await;
    let saved = setup
        .save(vec![
            input(&setup.at("work/web")),
            input(&setup.at("work/designs")),
        ])
        .await;
    let names: Vec<(&str, bool)> = saved
        .folders
        .iter()
        .map(|folder| (folder.name.as_str(), folder.git))
        .collect();
    assert_eq!(names, [("web", true), ("designs", false)]);

    let again = ProjectFolderService::open(&setup.at("data"));
    again.attach_projects(Arc::clone(&setup.projects));
    assert_eq!(again.view(&setup.project.id).await.expect("view"), saved);

    let stale = again.set(&setup.project.id, 0, Vec::new()).await;
    assert_eq!(stale.expect_err("refused").code, ProtoErrorCode::Conflict);
    assert_eq!(again.view(&setup.project.id).await.expect("view"), saved);
}

#[tokio::test]
async fn a_folder_that_reaches_past_a_project_is_refused() {
    let setup = setup().await;
    for (path, why) in [
        ("work/api", "overlaps the project's own folder"),
        ("work/api/src", "overlaps the project's own folder"),
        ("work", "overlaps the project's own folder"),
        ("home", "too broad"),
        ("data", "rein's own files"),
        ("work/none", "is not a folder"),
    ] {
        let message = setup.refused(input(&setup.at(path))).await;
        assert!(message.contains(why), "{path}: {message}");
    }
    let relative = setup.refused(input(Path::new("web"))).await;
    assert!(relative.contains("not an absolute path"), "{relative}");
    let twice = setup
        .service
        .set(
            &setup.project.id,
            0,
            vec![
                input(&setup.at("work/web")),
                input(&setup.at("work/web/.git")),
            ],
        )
        .await;
    assert!(twice.expect_err("refused").message.contains("overlaps"));
}

#[cfg(unix)]
#[tokio::test]
async fn a_link_is_stored_as_what_it_names_and_a_swapped_folder_stops_counting() {
    let setup = setup().await;
    let link = setup.at("work/link");
    std::os::unix::fs::symlink(setup.at("work/designs"), &link).expect("link");
    let view = setup.save(vec![input(&link)]).await;
    assert_eq!(
        view.folders[0].path,
        setup.at("work/designs").display().to_string()
    );

    let thread = ThreadId::new("th_1");
    setup.give(&thread, &view, None);
    assert_eq!(setup.open(&thread).await.len(), 1);

    // Someone puts a link to a private folder where the saved one was.
    std::fs::create_dir_all(setup.at("private")).expect("mkdir");
    std::fs::remove_dir(setup.at("work/designs")).expect("rmdir");
    std::os::unix::fs::symlink(setup.at("private"), setup.at("work/designs")).expect("link");
    assert!(setup.open(&thread).await.is_empty());
    assert!(
        setup
            .service
            .view(&setup.project.id)
            .await
            .expect("view")
            .folders[0]
            .missing
    );
    assert!(
        setup
            .service
            .plan_chosen(&setup.project.path, &[view.folders[0].id.clone()])
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_session_follows_the_list_as_it_is_now() {
    let setup = setup().await;
    let view = setup.save(vec![input(&setup.at("work/designs"))]).await;
    let thread = ThreadId::new("th_1");
    setup.give(&thread, &view, None);
    assert!(!setup.open(&thread).await[0].read_only);

    let mut kept = input(&setup.at("work/designs"));
    kept.id = Some(view.folders[0].id.clone());
    kept.access = ProjectFolderAccess::ReadOnly;
    let view = setup.save(vec![kept]).await;
    assert!(setup.open(&thread).await[0].read_only);
    let note = setup.service.note(&thread).expect("a note");
    assert!(note.contains("read only"), "{note}");
    assert_eq!(view.folders.len(), 1);

    setup.save(Vec::new()).await;
    assert!(setup.open(&thread).await.is_empty());
    assert_eq!(setup.service.note(&thread), None);
}

#[tokio::test]
async fn a_threads_own_checkout_stays_with_it_when_the_folder_leaves_the_project() {
    let setup = setup().await;
    let view = setup.save(vec![input(&setup.at("work/web"))]).await;
    let checkout = setup.at("data/worktrees/web/fix");
    std::fs::create_dir_all(&checkout).expect("mkdir");
    let thread = ThreadId::new("th_1");
    setup.give(&thread, &view, Some(&checkout));
    setup.save(Vec::new()).await;
    let dirs = setup.open(&thread).await;
    assert_eq!(dirs[0].path, checkout);
    assert!(!dirs[0].read_only);

    // Known before the project list is, so nothing sweeps it at startup.
    let restarted = ProjectFolderService::open(&setup.at("data"));
    assert_eq!(
        restarted.checkouts(&thread),
        [checkout.display().to_string()]
    );
}

#[tokio::test]
async fn a_fork_and_a_sharing_subagent_get_the_folders_and_an_isolated_one_does_not() {
    let setup = setup().await;
    let view = setup.save(vec![input(&setup.at("work/designs"))]).await;
    let source = ThreadId::new("th_source");
    setup.give(&source, &view, None);
    let here = setup.project.path.as_str();
    let service = &setup.service;
    let [fork, shared, isolated] = ["th_fork", "th_shared", "th_own"].map(ThreadId::new);
    let dirs = service.open_session(&fork, here, Some(&source), None).await;
    assert_eq!(dirs.len(), 1);
    let dirs = service
        .open_session(&shared, here, None, Some(&source))
        .await;
    assert_eq!(dirs.len(), 1);
    let dirs = service
        .open_session(&isolated, "/elsewhere", None, Some(&source))
        .await;
    assert!(dirs.is_empty());
}

#[tokio::test]
async fn a_thread_that_moved_to_another_project_leaves_the_folders_behind() {
    let setup = setup().await;
    let view = setup.save(vec![input(&setup.at("work/designs"))]).await;
    let other = add(&setup.projects, &setup.at("work/web")).await;
    let thread = ThreadId::new("th_1");
    setup.give(&thread, &view, None);
    let moved = setup.service.open_session(&thread, &other.path, None, None);
    assert!(moved.await.is_empty());
    assert!(setup.open(&thread).await.is_empty());
}

#[tokio::test]
async fn a_local_thread_gets_the_included_folders_where_they_are() {
    let setup = setup().await;
    let mut left_out = input(&setup.at("work/designs"));
    left_out.included = false;
    setup
        .save(vec![input(&setup.at("work/web")), left_out])
        .await;
    let inside = setup.at("work/api/src").display().to_string();
    let plan = setup.service.plan_in_place(&inside).await.expect("a plan");
    assert_eq!(plan.folders.len(), 1);
    assert_eq!(plan.folders[0].name, "web");
    assert!(!plan.folders[0].worktree);
    // Another folder on this computer is no part of the project.
    let elsewhere = setup.at("work/designs").display().to_string();
    assert_eq!(setup.service.plan_in_place(&elsewhere).await, None);
}

#[test]
fn an_unreadable_file_is_set_aside_not_overwritten() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join(FILE), "{broken").expect("write");
    let service = ProjectFolderService::open(dir.path());
    assert!(service.checkouts(&ThreadId::new("th_1")).is_empty());
    let kept = dir.path().join("project-folders.json.unreadable");
    assert_eq!(std::fs::read_to_string(kept).expect("kept"), "{broken");
}
