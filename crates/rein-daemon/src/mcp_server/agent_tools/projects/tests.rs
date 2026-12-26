//! The project tools over the real project, clone and settings services.

use std::time::Duration;

use rein_harness::FakeHarness;
use rein_protocol::{HarnessKind, HostId, ProjectConfigOverrides, RuntimeMode};

use super::clones::checked_url;
use super::*;
use crate::forge::ForgeService;
use crate::harnesses::StaticHarnessCatalog;
use crate::journal::{Journal, SqliteJournal};
use crate::mcp_server::{AgentToolSettingsStore, OAuthStore};
use crate::pr_links::{ForgePrSource, PrLinkService, ThreadWakeSink};
use crate::threads::{NewThread, ThreadManager, ThreadManagerOptions};

struct Setup {
    projects: Arc<ProjectService>,
    config: Arc<ProjectConfigStore>,
    fs: Arc<FsService>,
    redactor: Redactor,
    /// Canonical, so paths compare as the service reports them.
    home: PathBuf,
    data: PathBuf,
    _dirs: (tempfile::TempDir, tempfile::TempDir),
}

impl Setup {
    fn new() -> Self {
        let home = tempfile::tempdir().expect("home");
        let data = tempfile::tempdir().expect("data");
        let fs = Arc::new(FsService::new(data.path()).expect("fs"));
        let projects = ProjectService::open_with_home(
            data.path(),
            HostId::new("host_projects"),
            canonical(home.path()),
        )
        .expect("projects")
        .with_fs(Arc::clone(&fs));
        Self {
            projects: Arc::new(projects),
            config: Arc::new(ProjectConfigStore::in_memory()),
            fs,
            redactor: Redactor::new(),
            home: canonical(home.path()),
            data: canonical(data.path()),
            _dirs: (home, data),
        }
    }

    fn folder(&self, name: &str) -> PathBuf {
        let path = self.home.join(name);
        std::fs::create_dir_all(&path).expect("folder");
        path
    }

    fn desk(&self, caller: &str, workspace: Option<&Path>) -> Desk<'_> {
        Desk {
            projects: &self.projects,
            config: &self.config,
            fs: &self.fs,
            redactor: &self.redactor,
            data_dir: self.data.clone(),
            caller: ThreadId::new(caller),
            workspace: workspace.map(Path::to_path_buf),
        }
    }

    async fn ok(&self, name: &str, args: Value) -> Value {
        value(&self.desk("th_1", None), name, args).await
    }

    async fn refused(&self, name: &str, args: Value) -> String {
        match self.desk("th_1", None).call(name, &args).await {
            Ok(result) => panic!("{name} was not refused: {:?}", result.structured_content),
            Err(error) => error.message,
        }
    }

    /// Registers `<home>/<name>` and returns its id.
    async fn project(&self, name: &str) -> String {
        self.folder(name);
        let made = self
            .ok("projects_create", json!({"path": format!("~/{name}")}))
            .await;
        id(&made["project"])
    }
}

async fn value(desk: &Desk<'_>, name: &str, args: Value) -> Value {
    desk.call(name, &args)
        .await
        .unwrap_or_else(|error| panic!("{name}: {}", error.message))
        .structured_content
        .expect("structured")
}

fn id(project: &Value) -> String {
    project["project_id"].as_str().expect("id").to_owned()
}

fn git(folder: &Path, args: &[&str]) -> bool {
    std::process::Command::new("git")
        .args(args)
        .current_dir(folder)
        .env("GIT_AUTHOR_NAME", "rein")
        .env("GIT_AUTHOR_EMAIL", "rein@example.invalid")
        .env("GIT_COMMITTER_NAME", "rein")
        .env("GIT_COMMITTER_EMAIL", "rein@example.invalid")
        .status()
        .is_ok_and(|status| status.success())
}

/// A repository with one commit; false where git is not installed.
fn repository(folder: &Path) -> bool {
    std::fs::write(folder.join("README.md"), "hello").expect("write");
    git(folder, &["init", "--quiet"])
        && git(folder, &["add", "."])
        && git(folder, &["commit", "--quiet", "-m", "first"])
}

#[test]
fn every_name_has_one_closed_definition() {
    let defined: Vec<String> = definitions().into_iter().map(|tool| tool.name).collect();
    assert_eq!(defined, NAMES);
    for tool in definitions() {
        assert!(tool.description.is_some_and(|text| !text.is_empty()));
        assert_eq!(tool.input_schema["additionalProperties"], false);
        let hints = tool.annotations.unwrap_or_default();
        let reads = ["projects_list", "projects_read", "projects_clones"];
        assert_eq!(
            hints.read_only_hint == Some(true),
            reads.contains(&tool.name.as_str()),
            "{}",
            tool.name
        );
        assert_eq!(
            hints.destructive_hint == Some(true),
            tool.name == "projects_remove",
            "{}",
            tool.name
        );
    }
}

#[test]
fn null_is_told_from_a_field_left_out() {
    let args: UpdateArgs = parse(&json!({"project": "api"})).expect("args");
    assert_eq!(args.base_branch, None);
    assert_eq!(args.submodules, None);
    let args: UpdateArgs =
        parse(&json!({"project": "api", "base_branch": null, "submodules": "top_level"}))
            .expect("args");
    assert_eq!(args.base_branch, Some(None));
    assert_eq!(args.submodules, Some(Some(WorktreeSubmodules::TopLevel)));
    assert!(parse::<UpdateArgs>(&json!({"project": "api", "trust": true})).is_err());
}

#[test]
fn a_clone_url_with_a_credential_or_a_helper_is_refused_without_quoting_it() {
    let redactor = Redactor::new();
    for good in [
        "acme/api",
        "https://github.com/acme/api.git",
        "https://acme@dev.azure.com/acme/_git/api",
        "ssh://git@example.com:2222/acme/api",
        "git@github.com:acme/api.git",
        "git@[::1]:acme/api.git",
    ] {
        assert_eq!(checked_url(good, &redactor).expect(good), good);
    }
    let token = format!("ghp_{}", "a".repeat(36));
    for bad in [
        "https://me:hunter2@github.com/acme/api".to_owned(),
        // Too odd for a URL parser, but git would still take it.
        "https://me:hunter2@github.com:99999/acme/api".to_owned(),
        format!("https://{token}@github.com/acme/api"),
        "https://example.com/acme/api?access_token=hunter2".to_owned(),
        "ext::sh -c hunter2 git@x:y".to_owned(),
        "https://example.com/hunter2\nx".to_owned(),
        "  ".to_owned(),
    ] {
        let error = checked_url(&bad, &redactor).expect_err(&bad);
        assert!(!error.message.contains("hunter2"), "{}", error.message);
        assert!(!error.message.contains(&token), "{}", error.message);
    }
}

#[tokio::test]
async fn folders_are_registered_listed_and_unregistered() {
    let setup = Setup::new();
    let folder = setup.folder("api");
    let made = setup
        .ok(
            "projects_create",
            json!({"path": "~/api", "name": " The API "}),
        )
        .await;
    assert_eq!(made["already_registered"], false);
    assert_eq!(made["project"]["name"], "The API");
    assert_eq!(made["project"]["path"], json!(folder));

    let again = setup
        .ok("projects_create", json!({"path": folder, "name": "Other"}))
        .await;
    assert_eq!(again["already_registered"], true);
    assert_eq!(again["project"], made["project"]);

    let web = setup.project("web").await;
    let inside = setup.folder("web/src");
    let desk = setup.desk("th_1", Some(&inside));
    let listed = value(&desk, "projects_list", json!({})).await;
    assert_eq!(listed["total"], 2);
    assert_eq!(listed["projects"][0]["current"], false);
    assert_eq!(listed["projects"][1]["current"], true);
    assert_eq!(listed["next"], Value::Null);
    let page = setup.ok("projects_list", json!({"limit": 1})).await;
    assert_eq!(page["projects"].as_array().expect("rows").len(), 1);
    assert_eq!(page["next"]["offset"], 1);
    assert!(
        setup
            .refused("projects_list", json!({"limit": 0}))
            .await
            .contains("limit")
    );

    // A name does not remove anything; the id does, and the folder stays.
    let error = setup
        .refused("projects_remove", json!({"project_id": "web"}))
        .await;
    assert!(error.contains("project_id"), "{error}");
    let removed = setup
        .ok("projects_remove", json!({"project_id": web}))
        .await;
    assert_eq!(removed["folder_kept"], true);
    assert!(inside.is_dir());
    let left = setup.projects.list().await;
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].name, "The API");

    // A project whose folder is gone is still listed, and says so.
    std::fs::remove_dir(&folder).expect("remove");
    let listed = setup.ok("projects_list", json!({})).await;
    assert_eq!(listed["projects"][0]["available"], false);
    setup
        .refused("projects_read", json!({"project": "The API"}))
        .await;
}

#[tokio::test]
async fn a_new_folder_is_made_only_when_asked() {
    let setup = Setup::new();
    let path = setup.home.join("fresh");
    setup
        .refused("projects_create", json!({"path": path}))
        .await;
    assert!(!path.exists());
    let error = setup
        .refused(
            "projects_create",
            json!({"path": "~/fresh", "git_init": true}),
        )
        .await;
    assert!(error.contains("create"), "{error}");

    let made = setup
        .ok(
            "projects_create",
            json!({"path": "~/fresh", "create": true}),
        )
        .await;
    assert_eq!(made["project"]["path"], json!(path));
    assert_eq!(made["project"]["git"], false);

    // Neither a folder in use nor one without a parent is touched.
    std::fs::write(setup.folder("full").join("a"), "x").expect("write");
    for path in ["~/full", "~/no/where", "~", "relative", "~/a/.."] {
        setup
            .refused("projects_create", json!({"path": path, "create": true}))
            .await;
    }
    assert!(!setup.home.join("no").exists());
    assert_eq!(setup.projects.list().await.len(), 1);

    if git(&setup.home, &["--version"]) {
        let made = setup
            .ok(
                "projects_create",
                json!({"path": "~/repo", "create": true, "git_init": true}),
            )
            .await;
        assert_eq!(made["project"]["git"], true);
    }
}

#[tokio::test]
async fn folders_that_hold_more_than_a_project_are_refused() {
    let setup = Setup::new();
    let parent = setup.home.parent().expect("parent").to_path_buf();
    let inner = setup.data.join("blobs");
    std::fs::create_dir_all(&inner).expect("inner");
    for path in [Path::new("/"), &parent, &setup.home, &setup.data, &inner] {
        setup
            .refused("projects_create", json!({"path": path}))
            .await;
    }
    setup
        .refused(
            "projects_create",
            json!({"path": setup.data.join("new"), "create": true}),
        )
        .await;
    assert!(!setup.data.join("new").exists());
    for parent in [&setup.data, &parent] {
        setup
            .refused(
                "projects_clone",
                json!({"url": "acme/api", "parent": parent}),
            )
            .await;
    }
    // A link to one of them is no way around it.
    #[cfg(unix)]
    {
        let link = setup.home.join("link");
        std::os::unix::fs::symlink(&setup.data, &link).expect("link");
        setup
            .refused("projects_create", json!({"path": link}))
            .await;
    }
    assert!(setup.projects.list().await.is_empty());
    assert!(setup.projects.clones().is_empty());
}

#[tokio::test]
async fn a_name_two_projects_share_must_be_told_apart() {
    let setup = Setup::new();
    let one = setup.project("one/app").await;
    setup.project("two/app").await;
    let error = setup
        .refused("projects_read", json!({"project": "APP"}))
        .await;
    assert!(error.contains("project_id"), "{error}");
    let read = setup.ok("projects_read", json!({"project": one})).await;
    assert_eq!(read["project"]["project_id"], json!(one));
    let folder = setup.home.join("two/app");
    let read = setup.ok("projects_read", json!({"project": folder})).await;
    assert_eq!(read["project"]["path"], json!(folder));
    // Without a project named, the thread's own; here it has none.
    let error = setup.refused("projects_read", json!({})).await;
    assert!(error.contains("projects_list"), "{error}");
}

#[tokio::test]
async fn reading_shows_the_file_its_approval_and_no_secrets() {
    let setup = Setup::new();
    let api = setup.project("api").await;
    let folder = setup.home.join("api");
    let read = setup.ok("projects_read", json!({"project": api})).await;
    assert_eq!(read["config"]["present"], false);
    assert_eq!(read["config"]["approval"], Value::Null);

    let token = format!("ghp_{}", "b".repeat(36));
    let long = format!("echo {} {token}", "x".repeat(COMMAND_CHARS));
    std::fs::write(
        folder.join("rein.json"),
        json!({
            "scripts": [
                {"name": "Serve", "command": format!("TOKEN={token} serve")},
                {"name": "Long", "command": long},
            ],
            "worktree": {"baseBranch": "develop"}
        })
        .to_string(),
    )
    .expect("write");
    let desk = setup.desk("th_1", Some(&folder));
    let read = value(&desk, "projects_read", json!({})).await;
    let config = &read["config"];
    assert_eq!(config["present"], true, "{config}");
    assert_eq!(config["approval"], "untrusted");
    assert_eq!(config["settings"]["base_branch"], "develop");
    assert_eq!(config["settings"]["base_branch_source"], "file");
    assert_eq!(config["actions"][0]["name"], "Serve");
    assert_eq!(config["actions"][0]["command_cut"], false);
    assert_eq!(config["actions"][1]["command_cut"], true);
    assert!(!read.to_string().contains("ghp_"), "{read}");
}

#[tokio::test]
async fn an_update_changes_only_what_it_names() {
    let setup = Setup::new();
    let api = setup.project("api").await;
    let folder = setup.home.join("api");
    let overrides = || {
        setup
            .config
            .view(setup.projects.host(), &read_folder(&folder))
            .overrides
    };

    let updated = setup
        .ok(
            "projects_update",
            json!({"project": api, "base_branch": "release/2", "submodules": "none"}),
        )
        .await;
    assert_eq!(updated["config"]["settings"]["base_branch"], "release/2");
    assert_eq!(
        updated["config"]["settings"]["submodules_source"],
        "project"
    );

    let updated = setup
        .ok(
            "projects_update",
            json!({"project": api, "name": "Server", "base_branch": null}),
        )
        .await;
    assert_eq!(updated["project"]["name"], "Server");
    assert_eq!(
        overrides(),
        ProjectConfigOverrides {
            base_branch: None,
            submodules: Some(WorktreeSubmodules::None),
        }
    );

    // A bad value in any field leaves every field as it was.
    for args in [
        json!({"project": api}),
        json!({"project": api, "name": "New", "base_branch": "a..b"}),
        json!({"project": api, "name": "New", "base_branch": ""}),
        json!({"project": api, "name": "two\nlines", "submodules": null}),
        json!({"project": api, "name": "n".repeat(MAX_NAME_CHARS + 1)}),
        json!({"project": api, "submodules": "some"}),
        json!({"project": "missing", "name": "New"}),
    ] {
        setup.refused("projects_update", args).await;
    }
    assert_eq!(setup.projects.list().await[0].name, "Server");
    assert_eq!(overrides().submodules, Some(WorktreeSubmodules::None));
    // Nothing here approves or writes the file.
    assert!(!folder.join("rein.json").exists());
}

#[tokio::test]
async fn a_worktree_thread_belongs_to_its_main_checkouts_project() {
    let setup = Setup::new();
    let folder = setup.folder("api");
    if !repository(&folder) {
        eprintln!("git is not available; skipping the worktree test");
        return;
    }
    let api = setup.project("api").await;
    let tree = setup.home.join("trees/api-fix");
    let path = tree.display().to_string();
    assert!(git(
        &folder,
        &["worktree", "add", "--quiet", "-b", "fix", &path]
    ));
    let desk = setup.desk("th_1", Some(&tree));
    let read = value(&desk, "projects_read", json!({})).await;
    assert_eq!(read["project"]["project_id"], json!(api));
}

#[tokio::test]
async fn a_clone_is_followed_until_it_is_registered() {
    let setup = Setup::new();
    let origin = setup.folder("src/acme/api");
    if !repository(&origin) {
        eprintln!("git is not available; skipping the clone test");
        return;
    }
    let url = format!("file://{}", origin.display());
    let started = setup
        .ok("projects_clone", json!({"url": url, "name": "Copy"}))
        .await;
    let clone_id = started["clone"]["clone_id"].clone();
    assert_eq!(started["clone"]["started_by_this_thread"], true);

    let mut clone = started["clone"].clone();
    for _ in 0..3 {
        if clone["state"] != "running" {
            break;
        }
        clone = setup
            .ok(
                "projects_clones",
                json!({"clone_id": clone_id, "wait_secs": 20}),
            )
            .await["clone"]
            .clone();
    }
    assert_eq!(clone["state"], "done", "{clone}");
    assert_eq!(clone["project"]["name"], "Copy");
    assert!(setup.home.join("rein/api/README.md").exists());
    assert_eq!(setup.projects.list().await.len(), 1);

    let again = setup.ok("projects_clone", json!({"url": url})).await;
    assert_eq!(again["clone"]["reused"], true);
    assert_eq!(again["clone"]["project"], clone["project"]);
    let all = setup.ok("projects_clones", json!({})).await;
    assert_eq!(all["clones"].as_array().expect("clones").len(), 2);
}

#[tokio::test]
async fn only_the_thread_that_started_a_clone_can_cancel_it() {
    let setup = Setup::new();
    if !git(&setup.home, &["--version"]) {
        eprintln!("git is not available; skipping the cancel test");
        return;
    }
    // Accepts connections and never answers, so git waits.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener");
    let port = listener.local_addr().expect("address").port();
    let server = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            held.push(socket);
        }
    });
    let started = setup
        .ok(
            "projects_clone",
            json!({"url": format!("http://127.0.0.1:{port}/acme/huge.git")}),
        )
        .await;
    let clone_id = started["clone"]["clone_id"].clone();
    let args = json!({"clone_id": clone_id});

    let waited = setup
        .ok(
            "projects_clones",
            json!({"clone_id": clone_id, "wait_secs": 1}),
        )
        .await;
    assert_eq!(waited["clone"]["state"], "running");

    // `th_1` starts another thread's id too, and still does not match it.
    let other = setup.desk("th_11", None);
    let seen = value(&other, "projects_clones", args.clone()).await;
    assert_eq!(seen["clone"]["started_by_this_thread"], false);
    assert!(other.call("projects_clone_cancel", &args).await.is_err());

    let mut clone = setup.ok("projects_clone_cancel", args.clone()).await["clone"].clone();
    if clone["state"] == "running" {
        clone = setup
            .ok(
                "projects_clones",
                json!({"clone_id": clone_id, "wait_secs": 20}),
            )
            .await["clone"]
            .clone();
    }
    assert_eq!(clone["state"], "cancelled");
    assert!(!setup.home.join("rein/huge").exists());
    assert!(setup.projects.list().await.is_empty());
    server.abort();

    for args in [
        json!({"clone_id": "cln_missing"}),
        json!({"wait_secs": 1}),
        json!({"clone_id": clone_id, "wait_secs": clones::MAX_WAIT_SECS + 1}),
    ] {
        setup.refused("projects_clones", args).await;
    }
}

#[tokio::test]
async fn only_a_full_access_thread_on_this_computer_gets_through() {
    let setup = Setup::new();
    let folder = setup.folder("api");
    let api = setup.project("api").await;
    let host = HostId::new("host_projects");
    let journal: Arc<dyn Journal> = Arc::new(SqliteJournal::in_memory().await.expect("journal"));
    let manager = Arc::new(
        ThreadManager::open(
            Arc::clone(&journal),
            Arc::new(StaticHarnessCatalog::with(Arc::new(FakeHarness::new()))),
            host.clone(),
            ThreadManagerOptions {
                tick_interval: Duration::from_secs(3600),
                ..ThreadManagerOptions::default()
            },
            None,
        )
        .await
        .expect("manager"),
    );
    let forge = ForgeService::open(&setup.data).expect("forge");
    let grants = Arc::new(OAuthStore::open(&setup.data).expect("grants"));
    let pr_links = PrLinkService::new(
        journal,
        Arc::new(ForgePrSource::new(Arc::clone(&forge))),
        Arc::new(ThreadWakeSink::new(Arc::clone(&manager), grants)),
    );
    let mut provider = AgentToolsProvider::new(
        Arc::clone(&manager),
        pr_links,
        forge,
        Arc::new(AgentToolSettingsStore::open(&setup.data, host.clone())),
        Arc::new(Redactor::new()),
        host.clone(),
    );
    let mut scopes = Vec::new();
    for runtime_mode in [RuntimeMode::FullAccess, RuntimeMode::ApprovalRequired] {
        let thread = manager
            .create_thread(NewThread {
                thread_id: None,
                parent_thread_id: None,
                subagent_id: None,
                host: host.clone(),
                harness: HarnessKind::ClaudeCode,
                agent_id: None,
                workspace_path: folder.display().to_string(),
                model: "fake-model".into(),
                prompt: "Look at the project".into(),
                attachments: Vec::new(),
                runtime_mode,
                reasoning_effort: None,
                fast: false,
                worktree: None,
                start_from_origin: false,
                chat: false,
                start_id: None,
            })
            .await
            .expect("create");
        scopes.push(McpScope::harness(
            HarnessKind::ClaudeCode,
            host.clone(),
            Some(thread.thread_id),
        ));
    }
    let limited = scopes.pop().expect("limited");
    let full = scopes.pop().expect("full");
    let read = json!({});

    // Not wired up: an answer, not a panic.
    let error = provider
        .call_projects(&full, "projects_read", &read)
        .await
        .expect_err("no services");
    assert!(error.message.contains("not available"), "{}", error.message);

    provider.projects = Some(Arc::clone(&setup.projects));
    provider.project_config = Some(Arc::clone(&setup.config));
    provider.fs = Some(Arc::clone(&setup.fs));
    let found = provider
        .call_projects(&full, "projects_read", &read)
        .await
        .expect("read")
        .structured_content
        .expect("structured");
    assert_eq!(found["project"]["project_id"], json!(api));

    let mut elsewhere = full.clone();
    elsewhere.machine = HostId::new("host_other");
    let mut nobody = full.clone();
    nobody.thread_id = None;
    for scope in [&limited, &elsewhere, &nobody] {
        assert!(
            provider
                .call_projects(scope, "projects_remove", &json!({"project_id": api}))
                .await
                .is_err()
        );
    }
    assert_eq!(setup.projects.list().await.len(), 1);
    manager.shutdown().await;
}
