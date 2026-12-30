use std::time::{Duration, SystemTime};

use rein_harness::FakeHarness;
use rein_protocol::{Event, Item, RuntimeMode, ThreadFilter};

use super::*;
use crate::harnesses::StaticHarnessCatalog;
use crate::journal::SqliteJournal;
use crate::threads::ThreadManagerOptions;

struct Fixture {
    import: ImportService,
    journal: SqliteJournal,
    manager: Arc<ThreadManager>,
    projects: Arc<ProjectService>,
    home: PathBuf,
    workspace: PathBuf,
    /// A thread no conversation here belongs to.
    caller: ThreadId,
    _dir: tempfile::TempDir,
}

impl Fixture {
    async fn new() -> Self {
        Self::with_database(None).await
    }

    async fn with_database(path: Option<&Path>) -> Self {
        let dir = tempfile::tempdir().expect("home");
        let home = std::fs::canonicalize(dir.path()).expect("canonical home");
        let workspace = home.join("code/api");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let host = HostId::new("host_import");
        let sqlite = match path {
            Some(path) => SqliteJournal::connect(path).await,
            None => SqliteJournal::in_memory().await,
        }
        .expect("journal");
        let journal: Arc<dyn Journal> = Arc::new(sqlite.clone());
        let catalog = StaticHarnessCatalog::with(Arc::new(FakeHarness::new()))
            .and(Arc::new(FakeHarness::new().with_kind(HarnessKind::Codex)));
        let manager = Arc::new(
            ThreadManager::open(
                Arc::clone(&journal),
                Arc::new(catalog),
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
        std::fs::create_dir_all(home.join("data")).expect("daemon data directory");
        let projects = Arc::new(
            ProjectService::open_with_home(&home.join("data"), host.clone(), home.clone())
                .expect("projects"),
        );
        let import = ImportService::with_homes(
            journal,
            Arc::clone(&projects),
            Arc::clone(&manager),
            host,
            home.clone(),
            home.join(".claude"),
            home.join(".codex"),
        );
        Self {
            import,
            journal: sqlite,
            manager,
            projects,
            home,
            workspace,
            caller: ThreadId::new("th_caller"),
            _dir: dir,
        }
    }

    fn key(&self) -> String {
        format!("path:{}", self.workspace.display())
    }

    /// Saves a Claude Code conversation last written `age` seconds ago.
    fn claude(&self, file: &str, session: Option<&str>, prompt: &str, age: u64) -> PathBuf {
        self.claude_in(&self.workspace, file, session, prompt, age)
    }

    fn claude_in(
        &self,
        cwd: &Path,
        file: &str,
        session: Option<&str>,
        prompt: &str,
        age: u64,
    ) -> PathBuf {
        let mut records = vec![
            serde_json::json!({
                "type": "user",
                "cwd": cwd.display().to_string(),
                "timestamp": "2026-11-20T10:00:00Z",
                "message": {"role": "user", "content": [{"type": "text", "text": prompt}]},
            }),
            serde_json::json!({
                "type": "assistant",
                "cwd": cwd.display().to_string(),
                "timestamp": "2026-11-20T10:00:01Z",
                "message": {
                    "role": "assistant",
                    "model": "claude-sonnet-5",
                    "content": [{"type": "text", "text": "done"}],
                },
            }),
        ];
        if let Some(session) = session {
            for record in &mut records {
                record["sessionId"] = serde_json::json!(session);
            }
        }
        write(
            &self.home.join(format!(".claude/projects/api/{file}.jsonl")),
            &records,
            age,
        )
    }

    fn codex(&self, session: Option<&str>, prompt: &str, age: u64) -> PathBuf {
        let name = session.unwrap_or("nameless");
        let mut meta = serde_json::json!({"cwd": self.workspace.display().to_string()});
        if let Some(session) = session {
            meta["id"] = serde_json::json!(session);
        }
        write(
            &self.home.join(format!(
                ".codex/sessions/2026/11/20/rollout-2026-11-20T10-00-00-{name}.jsonl"
            )),
            &[
                serde_json::json!({
                    "timestamp": "2026-11-20T10:00:00Z",
                    "type": "session_meta",
                    "payload": meta,
                }),
                serde_json::json!({
                    "timestamp": "2026-11-20T10:00:01Z",
                    "type": "event_msg",
                    "payload": {"type": "user_message", "message": prompt},
                }),
            ],
            age,
        )
    }

    async fn find(&self, session: Option<&str>) -> Result<FoundSession, ProtoError> {
        self.import
            .find_session(&self.key(), session, &self.caller)
            .await
    }

    async fn import(&self, session: Option<&str>) -> ImportedSession {
        let found = self.find(session).await.expect("found");
        self.import.import_session(found).await.expect("imported")
    }

    async fn page(&self, offset: usize, limit: usize) -> SessionPage {
        self.import
            .sessions(&self.key(), offset, limit)
            .await
            .expect("sessions")
            .expect("the project")
    }

    async fn recover_projects(&self) {
        let mut startup = crate::fs::startup::StartupPaths::default();
        let pending =
            registration::queue(self.import.journal.as_ref(), &self.projects, &mut startup).await;
        startup.probe(std::iter::empty()).await;
        pending
            .finish(self.import.journal.as_ref(), &self.projects)
            .await;
    }

    async fn threads(&self) -> usize {
        let every = ThreadFilter::default();
        self.manager.list_threads(&every).await.len()
    }

    /// Imports the whole project the way the person does.
    async fn import_project(&self) {
        self.import_projects(vec![self.key()]).await;
    }

    async fn import_projects(&self, keys: Vec<String>) {
        let mut events = self.import.subscribe();
        self.import.start(keys, None).await.expect("start");
        loop {
            match events.recv().await {
                Ok(event) if !event.progress.running => break,
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(error) => panic!("progress stopped: {error}"),
            }
        }
    }
}

fn write(path: &Path, records: &[serde_json::Value], age: u64) -> PathBuf {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("folder");
    let body: String = records.iter().map(|record| format!("{record}\n")).collect();
    std::fs::write(path, body).expect("transcript");
    written(path, age);
    path.to_path_buf()
}

/// Dates a transcript's last write `age` seconds back.
fn written(path: &Path, age: u64) {
    File::options()
        .write(true)
        .open(path)
        .expect("open")
        .set_modified(SystemTime::now() - Duration::from_secs(age))
        .expect("mtime");
}

fn ids(page: &SessionPage) -> Vec<&str> {
    page.sessions
        .iter()
        .map(|session| session.session_id.as_deref().unwrap_or("-"))
        .collect()
}

#[tokio::test]
async fn one_conversation_is_imported_and_the_others_are_left_alone() {
    let fixture = Fixture::new().await;
    fixture.claude("one", Some("one"), "Write the parser", 300);
    fixture.claude("two", Some("two"), "Tune the cache", 200);
    fixture.codex(Some("three"), "Port the importer", 100);

    let done = fixture.import(Some("one")).await;
    assert!(done.created);
    assert_eq!(done.warnings, Vec::<String>::new());
    assert_eq!(fixture.threads().await, 1, "only the named one");
    let meta = fixture.manager.thread_meta(&done.thread_id).await.unwrap();
    assert_eq!(meta.title, "Write the parser");
    assert_eq!(meta.resume_id.as_deref(), Some("one"));
    let project = fixture.workspace.display().to_string();
    assert!(
        fixture
            .projects
            .list()
            .await
            .iter()
            .any(|registered| registered.path == project),
        "a new project is added as by the person's import"
    );
    let scan = fixture.import.scan().await;
    assert_eq!(scan.projects[0].importable, 2, "the others stay on offer");
    assert!(
        fixture.import.status().await.is_none(),
        "the person's import dialog shows no run of theirs"
    );

    // Codex goes the same way.
    let done = fixture.import(Some("three")).await;
    let meta = fixture.manager.thread_meta(&done.thread_id).await.unwrap();
    assert_eq!(meta.harness, HarnessKind::Codex);
    assert_eq!(fixture.threads().await, 2);
    fixture.manager.shutdown().await;
}

#[tokio::test]
async fn an_agents_import_is_marked_and_the_persons_is_not() {
    let fixture = Fixture::new().await;
    fixture.claude("one", Some("one"), "Write the parser", 300);
    let done = fixture.import(None).await;
    let meta = fixture.manager.thread_meta(&done.thread_id).await.unwrap();
    let start_id = meta.start_id.expect("a start id");
    assert!(start_id.starts_with(AGENT_LAUNCH_PREFIX), "{start_id}");
    assert!(crate::thread_starts::valid_start_id(&start_id));
    assert_eq!(meta.runtime_mode, RuntimeMode::ApprovalRequired);

    fixture.claude("two", Some("two"), "Tune the cache", 200);
    fixture.import_project().await;
    let done = fixture.import(Some("two")).await;
    assert!(!done.created);
    let meta = fixture.manager.thread_meta(&done.thread_id).await.unwrap();
    assert_eq!(
        meta.start_id, None,
        "finding it does not make it an agent's"
    );
    fixture.manager.shutdown().await;
}

#[tokio::test]
async fn the_newest_stays_the_newest_once_it_is_imported() {
    let fixture = Fixture::new().await;
    fixture.claude("older", Some("older"), "Write the parser", 300);
    fixture.claude("newer", Some("newer"), "Tune the cache", 200);
    let first = fixture.import(None).await;
    assert!(first.created);
    let again = fixture.import(None).await;
    assert_eq!(again.thread_id, first.thread_id);
    assert!(!again.created);
    assert_eq!(fixture.threads().await, 1, "never the next older one");

    // For the thread it became, the newest is another conversation: its own
    // transcript is being written while it asks.
    let other = fixture
        .import
        .find_session(&fixture.key(), None, &first.thread_id)
        .await
        .expect("another");
    assert_eq!(other.session.session_id.as_deref(), Some("older"));
    fixture.manager.shutdown().await;
}

#[tokio::test]
async fn overlapping_imports_of_one_conversation_make_one_thread() {
    let fixture = Fixture::new().await;
    fixture.claude("one", Some("one"), "Write the parser", 300);
    // Both found it before either imported it.
    let first = fixture.find(Some("one")).await.unwrap();
    let second = fixture.find(Some("one")).await.unwrap();
    let (first, second) = tokio::join!(
        fixture.import.import_session(first),
        fixture.import.import_session(second)
    );
    let (first, second) = (first.unwrap(), second.unwrap());
    assert_eq!(first.thread_id, second.thread_id);
    assert!(first.created != second.created);
    assert_eq!(fixture.threads().await, 1);
    fixture.manager.shutdown().await;
}

#[tokio::test]
async fn a_refused_claim_leaves_the_project_unregistered() {
    let fixture = Fixture::new().await;
    fixture.claude("T", Some("T"), "Help", 10);
    let found = fixture.find(Some("T")).await.unwrap();
    let pause = fixture.manager.pause_next_import_commit();
    let (result, ()) = tokio::join!(fixture.import.import_session(found), async {
        tokio::time::timeout(Duration::from_secs(10), pause.arrived())
            .await
            .unwrap();
        let mut owner = crate::journal::ThreadMeta::for_tests(
            ThreadId::new("th_owner"),
            HostId::new("host_import"),
            HarnessKind::ClaudeCode,
            Utc::now(),
        );
        owner.resume_id = Some("T".into());
        fixture.journal.upsert_thread(&owner).await.unwrap();
        pause.release();
    });
    assert_eq!(result.unwrap_err().code, ProtoErrorCode::Conflict);
    assert!(fixture.projects.list().await.is_empty());
    assert!(fixture.import.claims().await.unwrap().keys.is_empty());
    fixture.manager.shutdown().await;
}

#[tokio::test]
async fn a_claim_cannot_send_a_rewinds_prompt_to_a_different_project() {
    let fixture = Fixture::new().await;
    let original = fixture.codex(Some("T"), "Original", 200);
    fixture.import(Some("T")).await;
    let elsewhere = fixture.home.join("other");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let other_key = format!("path:{}", elsewhere.display());
    let rewind = original.with_file_name("rollout-2026-11-20T10-00-00-T_R.jsonl");
    write(
        &rewind,
        &[
            serde_json::json!({"type":"session_meta","payload":{"id":"T","cwd":elsewhere}}),
            serde_json::json!({"type":"event_msg","payload":{"type":"user_message","message":"Other"}}),
        ],
        10,
    );
    let found = fixture
        .import
        .find_session(&other_key, Some("T"), &fixture.caller)
        .await
        .unwrap();
    let error = fixture.import.import_session(found).await.unwrap_err();
    assert_eq!(error.code, ProtoErrorCode::Conflict);
    assert_eq!(fixture.threads().await, 1);
    // With the newer rewind removed, the original is authoritative again.
    std::fs::remove_file(rewind).unwrap();
    // Even when the claim and head agree, verify the rest before reuse.
    let found = fixture.find(Some("T")).await.unwrap();
    let body = std::fs::read_to_string(&original).unwrap();
    let last = serde_json::json!({"type":"turn_context","payload":{"cwd":elsewhere}});
    std::fs::write(original, format!("{body}{last}\n")).unwrap();
    let error = fixture.import.import_session(found).await.unwrap_err();
    assert_eq!(error.code, ProtoErrorCode::Conflict);
    fixture.manager.shutdown().await;
}

#[tokio::test]
async fn a_batch_rejects_other_projects_even_in_the_middle_of_a_transcript() {
    let fixture = Fixture::new().await;
    let elsewhere = fixture.home.join("other");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let folder = fixture.home.join(".claude/projects/api");
    for id in ["ends-elsewhere", "returns"] {
        let mut records = vec![
            serde_json::json!({"type":"user","cwd":fixture.workspace,"sessionId":id,
                "message":{"content":"Help"}}),
            serde_json::json!({"type":"assistant","cwd":elsewhere,
                "message":{"content":"Another project"}}),
        ];
        if id == "returns" {
            records.push(serde_json::json!({"type":"progress","cwd":fixture.workspace}));
        }
        write(&folder.join(format!("{id}.jsonl")), &records, 10);
    }
    let rollout = fixture.codex(Some("moved"), "Help", 20);
    let body = std::fs::read_to_string(&rollout).unwrap();
    let last = serde_json::json!({"type":"turn_context","payload":{"cwd":elsewhere}});
    std::fs::write(rollout, format!("{body}{last}\n")).unwrap();
    let mut events = fixture.import.subscribe();
    fixture.import_project().await;
    let mut saw_warning = false;
    while let Ok(event) = events.try_recv() {
        let warnings = &event.progress.warnings;
        let count = warnings
            .iter()
            .filter(|warning| warning.as_str() == SkipReason::DifferentProject.message())
            .count();
        assert!(count <= 1, "a progress update repeated a warning");
        saw_warning |= event.progress.running && count == 1;
    }
    assert!(saw_warning);
    assert_eq!(fixture.threads().await, 0);
    assert!(fixture.import.claims().await.unwrap().keys.is_empty());
    assert_eq!(fixture.import.status().await.unwrap().skipped, 3);
    assert!(fixture.projects.list().await.is_empty());
    fixture.manager.shutdown().await;
}

#[tokio::test]
async fn a_named_import_cannot_be_redirected_to_another_session_or_project() {
    let fixture = Fixture::new().await;
    let other = fixture.home.join("other");
    std::fs::create_dir_all(&other).unwrap();
    for (id, cwd) in [("B", &fixture.workspace), ("A", &other)] {
        fixture.claude("saved", Some("A"), "Original", 300);
        let found = fixture.find(Some("A")).await.unwrap();
        fixture.claude_in(cwd, "saved", Some(id), "Replacement", 10);
        let error = fixture.import.import_session(found).await.unwrap_err();
        assert_eq!(error.code, ProtoErrorCode::Conflict);
        assert_eq!(fixture.threads().await, 0);
        assert!(fixture.projects.list().await.is_empty());
        assert!(fixture.import.claims().await.unwrap().keys.is_empty());
    }
    fixture.manager.shutdown().await;
}

#[tokio::test]
async fn an_id_past_the_head_and_a_copy_still_import_once() {
    let fixture = Fixture::new().await;
    // The id comes after the ordinary 200-record head.
    let cwd = fixture.workspace.display().to_string();
    let mut records = vec![serde_json::json!({
        "type": "user", "cwd": cwd, "timestamp": "2026-11-20T10:00:00Z",
        "message": {"role": "user", "content": "Write the parser"},
    })];
    records.extend((0..220).map(|_| serde_json::json!({"type": "progress"})));
    records.push(serde_json::json!({
        "type": "assistant", "cwd": cwd, "sessionId": "late", "timestamp": "2026-11-20T10:00:01Z",
        "message": {"role": "assistant", "model": "claude-sonnet-5", "content": "done"},
    }));
    let folder = fixture.home.join(".claude/projects/api");
    write(&folder.join("copy-a.jsonl"), &records, 300);
    write(&folder.join("copy-b.jsonl"), &records, 200);

    fixture.claude("newest", Some("newest"), "Unrelated", 20);
    assert_eq!(ids(&fixture.page(0, 10).await), ["newest", "late"]);
    assert_eq!(
        fixture.find(Some("copy-a")).await.unwrap_err().code,
        ProtoErrorCode::NotFound
    );
    assert_eq!(fixture.threads().await, 0);
    let first = fixture.import(Some("late")).await;
    assert!(first.created);
    written(&folder.join("copy-a.jsonl"), 10);
    let copy = fixture.import(None).await;
    assert_eq!(copy.thread_id, first.thread_id);
    assert!(!copy.created);
    let again = fixture.import(Some("late")).await;
    assert_eq!(again.thread_id, first.thread_id);
    assert!(!again.created);
    assert_eq!(fixture.threads().await, 1);
    fixture.manager.shutdown().await;
}

#[tokio::test]
async fn command_only_files_leave_room_for_older_requests_and_are_rechecked() {
    let fixture = Fixture::new().await;
    fixture.claude("older", Some("older"), "Write the parser", 300);
    for n in 0..MAX_CONVERSATIONS_PER_PROJECT {
        let id = format!("clear-{n}");
        write(
            &fixture
                .home
                .join(format!(".claude/projects/api/{id}.jsonl")),
            &[serde_json::json!({
                "type": "user", "cwd": fixture.workspace, "sessionId": id,
                "message": {"content": "<command-name>/clear</command-name>"},
            })],
            100,
        );
    }
    assert_eq!(fixture.import.scan().await.projects[0].importable, 1);
    fixture.import_project().await;
    assert!(!fixture.import(Some("older")).await.created);
    fixture.claude("clear-0", Some("clear-0"), "Follow up", 10);
    assert_eq!(fixture.import.scan().await.projects[0].importable, 1);
    fixture.import_project().await;
    assert_eq!(fixture.threads().await, 2);
    fixture.manager.shutdown().await;
}

#[tokio::test]
async fn other_projects_cannot_evict_a_projects_place_in_the_retry_order() {
    let fixture = Fixture::new().await;
    fixture.claude("old", Some("old"), "Oldest", 300);
    let root = fixture.home.join(".claude/projects");
    let elsewhere = fixture.home.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let mut keys = vec![fixture.key()];
    // Fill the former shared history with failures in other projects.
    let batches = MAX_DEFERRED / MAX_CONVERSATIONS_PER_PROJECT as usize;
    for n in 0..=batches {
        let (folder, workspace) = if n == 0 {
            (root.join("api"), fixture.workspace.clone())
        } else {
            let workspace = fixture.home.join(format!("other-{n}"));
            std::fs::create_dir_all(&workspace).unwrap();
            keys.push(format!("path:{}", workspace.display()));
            (root.join(format!("other-{n}")), workspace)
        };
        for index in 0..MAX_CONVERSATIONS_PER_PROJECT {
            let id = format!("failed-{n}-{index}");
            write(
                &folder.join(format!("{id}.jsonl")),
                &[
                    serde_json::json!({"type":"user","sessionId":id,"cwd":workspace,"message":{"content":"Help"}}),
                    serde_json::json!({"type":"progress","cwd":elsewhere}),
                ],
                50,
            );
        }
    }
    fixture.import_projects(keys).await;
    assert_eq!(fixture.threads().await, 0);
    for n in 1..=batches {
        std::fs::remove_dir_all(root.join(format!("other-{n}"))).unwrap();
    }
    let scan = fixture.import.scan_outcome().await;
    assert!(
        scan.groups[&fixture.key()].files[0]
            .candidate
            .path
            .ends_with("old.jsonl")
    );
    fixture.manager.shutdown().await;
}

#[tokio::test]
async fn a_retry_reaches_older_files_even_when_the_failure_is_past_the_head() {
    let fixture = Fixture::new().await;
    fixture.claude("older", Some("older"), "Bring me in", 300);
    let folder = fixture.home.join(".claude/projects/api");
    let forbidden = fixture.home.join("Downloads");
    std::fs::create_dir_all(&forbidden).unwrap();
    for n in 0..MAX_CONVERSATIONS_PER_PROJECT {
        let id = format!("late-{n}");
        let path = folder.join(format!("{id}.jsonl"));
        let first = serde_json::json!({
            "type": "user", "cwd": fixture.workspace, "sessionId": id,
            "message": {"content": "Help"},
        });
        let last = serde_json::json!({"type":"progress", "cwd":forbidden});
        std::fs::write(&path, format!("{first}\n{}{last}\n", "{}\n".repeat(200))).unwrap();
        written(&path, 100);
    }
    fixture.import_project().await;
    assert_eq!(fixture.threads().await, 0);
    assert!(fixture.import.claims().await.unwrap().keys.is_empty());
    fixture.claude("late-0", Some("late-0"), "Fixed", 10);
    let scan = fixture.import.scan_outcome().await;
    let files = &scan.groups[&fixture.key()].files;
    assert_eq!(files.len(), MAX_CONVERSATIONS_PER_PROJECT as usize);
    assert!(files[0].candidate.path.ends_with("late-0.jsonl"));
    assert!(files[1].candidate.path.ends_with("older.jsonl"));
    fixture.import_project().await;
    assert_eq!(fixture.threads().await, 2);
    fixture.manager.shutdown().await;
}

#[tokio::test]
async fn a_conversation_beyond_the_project_quota_can_be_named() {
    let fixture = Fixture::new().await;
    for index in 0..=u64::from(MAX_CONVERSATIONS_PER_PROJECT) {
        let session = format!("session-{index:03}");
        fixture.claude(&session, Some(&session), "Filler", 100 + index);
    }
    fixture.claude("oldest", Some("oldest"), "Write the parser", 9_000);
    let done = fixture.import(Some("oldest")).await;
    assert!(done.created);
    assert_eq!(fixture.threads().await, 1);
    fixture.manager.shutdown().await;
}

#[tokio::test]
async fn never_another_conversation_than_the_one_named() {
    let fixture = Fixture::new().await;
    fixture.claude("one", Some("one"), "Write the parser", 300);
    let elsewhere = fixture.home.join("code/web");
    std::fs::create_dir_all(&elsewhere).unwrap();
    fixture.claude_in(&elsewhere, "web", Some("web"), "Fix the page", 200);
    let gone = fixture.home.join("code/gone");
    fixture.claude_in(&gone, "gone", Some("gone"), "Lost", 100);

    // The end of an id is not the id.
    for missing in ["two", "ne", "web"] {
        let error = fixture.find(Some(missing)).await.unwrap_err();
        assert_eq!(error.code, ProtoErrorCode::NotFound, "{missing}");
    }
    let error = fixture.find(Some("gone")).await.unwrap_err();
    assert!(error.message.contains("no longer exists"), "{error:?}");
    let error = fixture
        .import
        .find_session("path:/nowhere", None, &fixture.caller)
        .await
        .unwrap_err();
    assert_eq!(error.code, ProtoErrorCode::NotFound);
    let none = fixture.import.sessions("path:/nowhere", 0, 10).await;
    assert!(none.unwrap().is_none());
    assert_eq!(fixture.threads().await, 0);
    fixture.manager.shutdown().await;
}

#[tokio::test]
async fn the_project_imports_protections_hold_for_one_conversation() {
    let fixture = Fixture::new().await;
    let downloads = fixture.home.join("Downloads/thing");
    std::fs::create_dir_all(&downloads).unwrap();
    fixture.claude_in(&downloads, "bad", Some("bad"), "From the web", 100);
    let key = format!("path:{}", downloads.display());
    for session in [None, Some("bad")] {
        let found = fixture
            .import
            .find_session(&key, session, &fixture.caller)
            .await;
        assert!(found.is_err(), "nothing under Downloads");
    }

    let token = format!("ghp_{}", "a1B2c3D4e5F6".repeat(3));
    fixture.claude("one", Some("one"), &format!("Use {token}"), 200);
    let page = fixture.page(0, 10).await;
    let title = page.sessions[0].title.clone().unwrap();
    assert!(!title.contains(&token), "{title}");
    let done = fixture.import(Some("one")).await;
    let snapshot = fixture
        .manager
        .get_thread(&done.thread_id, 0)
        .await
        .unwrap();
    let texts: Vec<String> = snapshot
        .events
        .iter()
        .filter_map(|entry| match &entry.event {
            Event::ItemCompleted {
                item: Item::Message { text, .. },
                ..
            } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(texts.len(), 2);
    assert!(texts.iter().all(|text| !text.contains(&token)), "{texts:?}");

    // A transcript with only commands has no conversation in it.
    fixture.claude(
        "clear",
        Some("clear"),
        "<command-name>/clear</command-name>",
        50,
    );
    let path = fixture.home.join(".claude/projects/api/clear.jsonl");
    let first = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, format!("{}\n", first.lines().next().unwrap())).unwrap();
    let error = fixture.find(Some("clear")).await.unwrap_err();
    assert!(error.message.contains("only commands"), "{error:?}");
    assert_eq!(fixture.threads().await, 1);
    fixture.manager.shutdown().await;
}

#[tokio::test]
async fn a_batch_reads_the_whole_ownership_list_once() {
    for count in [1, MAX_CONVERSATIONS_PER_PROJECT] {
        let fixture = Fixture::new().await;
        for n in 0..count {
            let id = format!("session-{n}");
            fixture.claude(&id, Some(&id), "Help", 100);
        }
        let reads = || {
            fixture
                .journal
                .ownership_reads
                .load(std::sync::atomic::Ordering::Relaxed)
        };
        let before = reads();
        fixture.import_project().await;
        assert_eq!(reads() - before, 1);
        assert_eq!(fixture.threads().await, count as usize);
        fixture.manager.shutdown().await;
    }
}

#[tokio::test]
async fn ownership_acquired_or_retired_after_discovery_uses_the_parsed_id() {
    let fixture = Fixture::new().await;
    fixture.claude("one", Some("one"), "Help", 100);
    let first = fixture.import(Some("one")).await;
    let mut meta = fixture.manager.thread_meta(&first.thread_id).await.unwrap();
    fixture.claude("copy", Some("late"), "Continue", 20);
    let found = fixture.find(None).await.unwrap();
    for resume in [Some("late".to_owned()), None] {
        meta.resume_id = resume;
        fixture.journal.upsert_thread(&meta).await.unwrap();
        let error = fixture
            .import
            .import_session(found.clone())
            .await
            .unwrap_err();
        assert_eq!(error.code, ProtoErrorCode::Conflict);
        assert!(
            !fixture
                .journal
                .owns_session(ImportSource::Codex, "late")
                .await
                .unwrap()
        );
    }
    assert_eq!(fixture.threads().await, 1);
    fixture.manager.shutdown().await;
}

#[tokio::test]
async fn a_rein_threads_own_session_is_not_imported() {
    let fixture = Fixture::new().await;
    fixture.claude("one", Some("one"), "Write the parser", 300);
    let imported = fixture.import(Some("one")).await;
    // The thread went on under a new id, as after a handoff.
    let mut meta = fixture
        .manager
        .thread_meta(&imported.thread_id)
        .await
        .unwrap();
    meta.resume_id = Some("live".into());
    fixture.import.journal.upsert_thread(&meta).await.unwrap();
    fixture.claude("live", Some("live"), "Write the parser", 100);
    fixture.claude("other", Some("other"), "Tune the cache", 200);

    assert_eq!(ids(&fixture.page(0, 10).await), ["other", "one"]);
    let newest = fixture.find(None).await.unwrap();
    assert_eq!(newest.session.session_id.as_deref(), Some("other"));
    let error = fixture.find(Some("live")).await.unwrap_err();
    assert_eq!(error.code, ProtoErrorCode::Conflict);
    fixture.manager.shutdown().await;
}

#[tokio::test]
async fn a_codex_rename_is_used_for_discovery_and_both_import_paths() {
    let fixture = Fixture::new().await;
    fixture.codex(Some("a"), "First request", 50);
    fixture.codex(Some("b"), "Second request", 100);
    fixture.claude("a", Some("a"), "Claude request", 200);
    let index = fixture.home.join(".codex/session_index.jsonl");
    write(
        &index,
        &[
            serde_json::json!({"id":"a","thread_name":"Saved A"}),
            serde_json::json!({"id":"b","thread_name":"Saved B"}),
        ],
        10,
    );
    let page = fixture.page(0, 10).await;
    let titles: Vec<_> = page
        .sessions
        .iter()
        .map(|s| s.title.as_deref().unwrap())
        .collect();
    assert_eq!(titles, ["Saved A", "Saved B", "Claude request"]);
    let first = fixture.import(Some("a")).await;
    assert_eq!(
        fixture
            .manager
            .thread_meta(&first.thread_id)
            .await
            .unwrap()
            .title,
        "Saved A"
    );
    fixture.import_project().await;
    let second = fixture.import(Some("b")).await;
    assert!(!second.created);
    assert_eq!(
        fixture
            .manager
            .thread_meta(&second.thread_id)
            .await
            .unwrap()
            .title,
        "Saved B"
    );
    fixture.manager.shutdown().await;
}

#[tokio::test]
async fn the_choices_are_listed_newest_first_in_pages() {
    let fixture = Fixture::new().await;
    fixture.claude("a", Some("a"), "Write the parser\nwith care", 400);
    fixture.codex(Some("b"), "Port the importer", 300);
    fixture.claude("c", Some("c"), "Tune the cache", 200);
    // A second copy of `a` and a rollout without an id.
    fixture.claude("a-copy", Some("a"), "Write the parser", 500);
    fixture.codex(None, "Nameless", 100);
    let imported = fixture.import(Some("c")).await;

    let page = fixture.page(0, 3).await;
    assert_eq!(ids(&page), ["-", "c", "b"]);
    assert!(page.more);
    assert_eq!(page.sessions[1].thread_id, Some(imported.thread_id));
    assert_eq!(page.sessions[2].thread_id, None);
    assert_eq!(page.sessions[2].source, ImportSource::Codex);
    assert_eq!(page.sessions[2].title.as_deref(), Some("Port the importer"));
    let rest = fixture.page(3, 3).await;
    assert_eq!(ids(&rest), ["a"], "a copy is not a second choice");
    assert_eq!(rest.sessions[0].title.as_deref(), Some("Write the parser"));
    assert!(!rest.more);

    // The one without an id is still the newest, and imports once.
    let first = fixture.import(None).await;
    assert!(first.created);
    let again = fixture.import(None).await;
    assert_eq!(again.thread_id, first.thread_id);
    assert_eq!(fixture.threads().await, 2, "listing imported nothing");
    fixture.manager.shutdown().await;
}

#[tokio::test]
async fn a_lookup_reads_a_bounded_number_of_heads_and_says_so() {
    let fixture = Fixture::new().await;
    fixture.claude("a", Some("a"), "Write the parser", 400);
    fixture.claude("b", Some("b"), "Port the importer", 300);
    fixture.claude("c", Some("c"), "Tune the cache", 200);
    let mut lookup = fixture.import.lookup().await.unwrap();
    lookup.window = 2;
    let page = lookup.page(&fixture.key(), 0, 10).unwrap();
    assert_eq!(ids(&page), ["c", "b"]);
    assert!(
        page.warnings
            .iter()
            .any(|warning| warning.contains("2 newest"))
    );
    // A file named after the session remains reachable beyond the window.
    assert!(
        lookup
            .find(&fixture.key(), Some("a"), &fixture.caller)
            .is_ok()
    );
    let error = lookup
        .find(&fixture.key(), Some("z"), &fixture.caller)
        .unwrap_err();
    assert!(error.hint.unwrap().contains("2 newest"));
    fixture.manager.shutdown().await;
}

#[test]
fn a_file_name_carries_the_whole_session_id() {
    let named = |name: &str, id: &str| file_names_session(Path::new(name), id);
    assert!(named("/p/abc.jsonl", "abc"));
    assert!(named("/p/rollout-2026-11-20T10-00-00-abc.jsonl", "abc"));
    assert!(named("/p/base_abc.jsonl", "abc"));
    assert!(named("/p/base_abc.jsonl.zst", "abc"));
    assert!(named("/p/rollout-abc_rewound.jsonl.zst", "abc"));
    assert!(!named("/p/rollout-xabc_rewound.jsonl", "abc"));
    assert!(!named("/p/xabc.jsonl", "abc"));
    assert!(!named("/p/abc-2.jsonl", "abc"));
}

#[tokio::test]
async fn an_equal_time_rewind_wins_in_the_picker_and_both_import_paths() {
    for batch in [false, true] {
        let fixture = Fixture::new().await;
        let original = fixture.codex(Some("T"), "Discarded", 10);
        let rewind = original.with_file_name("rollout-2026-11-20T10-00-00-T_R.jsonl");
        let body = std::fs::read_to_string(&original).unwrap();
        let prefix = body.find('\n').unwrap() + 1;
        write(
            &rewind,
            &[
                serde_json::json!({"type":"session_meta","payload":{
                    "id":"T","cwd":fixture.workspace,
                    "history_base":{"thread_id":"T","end_byte_offset":prefix}
                }}),
                serde_json::json!({"type":"event_msg","payload":{"type":"user_message","message":"Rewound"}}),
            ],
            10,
        );
        let time = std::fs::metadata(&original).unwrap().modified().unwrap();
        File::options()
            .write(true)
            .open(&rewind)
            .unwrap()
            .set_modified(time)
            .unwrap();
        let page = fixture.page(0, 10).await;
        assert_eq!(ids(&page), ["T"]);
        assert_eq!(page.sessions[0].title.as_deref(), Some("Rewound"));
        if batch {
            fixture.import_project().await;
        }
        let imported = fixture.import(Some("T")).await;
        assert_eq!(imported.created, !batch);
        let meta = fixture
            .manager
            .thread_meta(&imported.thread_id)
            .await
            .unwrap();
        assert_eq!(meta.title, "Rewound");
        assert_eq!(fixture.threads().await, 1);
        fixture.manager.shutdown().await;
    }
}

#[tokio::test]
async fn importing_by_id_uses_the_rewind_shown_in_the_picker() {
    for compressed in [false, true] {
        let fixture = Fixture::new().await;
        let original = fixture.codex(Some("T"), "After rewind", 10);
        let rewind = original.with_file_name("rollout-2026-11-20T10-00-00-T_R.jsonl");
        std::fs::rename(&original, &rewind).unwrap();
        if compressed {
            input::compressed_copy(&rewind);
            std::fs::remove_file(&rewind).unwrap();
        }
        fixture.codex(Some("T"), "Discarded", 300);
        let page = fixture.page(0, 10).await;
        assert_eq!(ids(&page), ["T"]);
        assert_eq!(page.sessions[0].title.as_deref(), Some("After rewind"));
        let imported = fixture.import(Some("T")).await;
        let meta = fixture
            .manager
            .thread_meta(&imported.thread_id)
            .await
            .unwrap();
        assert_eq!(meta.title, "After rewind");
        fixture.manager.shutdown().await;
    }
}

#[tokio::test]
async fn plain_and_compressed_copies_share_one_session_and_claim() {
    let fixture = Fixture::new().await;
    let path = fixture.codex(Some("older"), "Port the importer", 300);
    let compressed = input::compressed_copy(&path);
    let found = fixture.find(Some("older")).await.unwrap();
    assert_eq!(found.file.candidate.path, compressed);
    assert_eq!(ids(&fixture.page(0, 10).await), ["older"]);
    fixture.import_project().await;
    assert_eq!(fixture.threads().await, 1);
    assert!(!fixture.import(Some("older")).await.created);
    fixture.manager.shutdown().await;
}

#[tokio::test]
async fn a_bad_compressed_tail_cannot_claim_a_valid_head() {
    let fixture = Fixture::new().await;
    let path = fixture.codex(Some("damaged"), "Try again", 10);
    let compressed = input::compressed_copy(&path);
    std::fs::remove_file(&path).unwrap();
    let found = fixture
        .find(Some("damaged"))
        .await
        .expect("zstd must decode the valid fixture");
    let data = std::fs::read(&compressed).unwrap();
    let mut broken = data.clone();
    broken.extend_from_slice(&[0x28, 0xb5, 0x2f, 0xfd]);
    std::fs::write(&compressed, broken).unwrap();
    assert!(fixture.import.import_session(found).await.is_err());
    assert!(fixture.import.claims().await.unwrap().keys.is_empty());
    assert_eq!(fixture.threads().await, 0);
    std::fs::write(&compressed, data).unwrap();
    assert!(fixture.import(Some("damaged")).await.created);
    fixture.manager.shutdown().await;
}

#[tokio::test]
async fn a_cut_is_journaled_but_never_part_of_handoff_history() {
    let fixture = Fixture::new().await;
    let path = fixture.claude("long", Some("long"), "Write the parser", 300);
    let pair = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, pair.repeat(101)).unwrap();
    written(&path, 300);
    let done = fixture.import(Some("long")).await;
    let meta = fixture.manager.thread_meta(&done.thread_id).await.unwrap();
    assert_eq!(meta.title, "Write the parser");
    let wire = fixture
        .import
        .journal
        .read_wire_since(&done.thread_id, 0)
        .await
        .unwrap();
    let messages: Vec<_> = wire
        .iter()
        .filter_map(|entry| match &entry.event {
            Event::ItemCompleted {
                item: Item::Message { role, text, .. },
                ..
            } => Some((*role, text.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(messages.len(), 201);
    assert_eq!(
        messages[1],
        (
            rein_protocol::MessageRole::System,
            "Import skipped messages 2–3 of 202."
        )
    );
    let handoff = fixture
        .manager
        .readable_history(&done.thread_id)
        .await
        .unwrap();
    assert_eq!(handoff.len(), 200);
    assert!(
        handoff
            .iter()
            .all(|message| !message.text.contains("Import skipped"))
    );
    fixture.manager.shutdown().await;
}

#[tokio::test]
async fn clones_of_the_same_remote_are_separate_for_lookup_and_import() {
    let f = Fixture::new().await;
    let other = f.home.join("clone");
    for path in [&f.workspace, &other] {
        std::fs::create_dir_all(path.join(".git")).unwrap();
        std::fs::write(
            path.join(".git/config"),
            "[remote \"origin\"]\nurl = https://github.com/acme/api.git\n",
        )
        .unwrap();
    }
    f.claude("one", Some("one"), "First checkout", 200);
    f.claude_in(&other, "two", Some("two"), "Other checkout", 10);
    let scan = f.import.scan().await;
    assert_eq!(scan.projects.len(), 2);
    assert!(
        scan.projects
            .iter()
            .all(|p| p.name == "acme/api" && p.importable == 1)
    );
    assert_eq!(ids(&f.page(0, 10).await), ["one"]);
    assert_eq!(
        f.find(None).await.unwrap().session.session_id.as_deref(),
        Some("one")
    );
    assert!(f.find(Some("two")).await.is_err());
    f.import_project().await;
    assert_eq!(f.threads().await, 1);
    let registered = f.projects.list().await;
    assert_eq!(registered.len(), 1);
    assert_eq!(normalise_path(Path::new(&registered[0].path)), f.workspace);
    f.manager.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_non_git_folder_and_its_alias_are_one_project() {
    let f = Fixture::new().await;
    let alias = f.home.join("alias");
    std::os::unix::fs::symlink(&f.workspace, &alias).unwrap();
    let file = f.claude_in(&alias, "via-link", Some("via-link"), "Through alias", 10);
    f.claude("direct", Some("direct"), "Direct", 200);
    let body = std::fs::read_to_string(&file).unwrap();
    let last = serde_json::json!({"type":"progress", "cwd":f.workspace});
    std::fs::write(&file, format!("{body}{last}\n")).unwrap();
    let scan = f.import.scan().await;
    assert_eq!(scan.projects.len(), 1);
    assert_eq!(scan.projects[0].key, f.key());
    f.import_project().await;
    assert_eq!(f.threads().await, 2);
    assert_eq!(f.projects.list().await.len(), 1);
    std::fs::remove_file(alias).unwrap();
    assert!(
        f.import
            .scan()
            .await
            .warnings
            .iter()
            .any(|w| w.contains("could not be resolved"))
    );
    f.manager.shutdown().await;
}

#[tokio::test]
async fn a_refused_rewind_never_falls_back_to_discarded_turns() {
    let f = Fixture::new().await;
    let original = f.codex(Some("T"), "Discarded", 200);
    let rewind = original.with_file_name("rollout-2026-11-20T10-00-00-T_R.jsonl");
    let other = f.home.join("elsewhere");
    std::fs::create_dir_all(&other).unwrap();
    let mut rows = vec![
        serde_json::json!({"type":"session_meta","payload":{"id":"T","cwd":f.workspace}}),
        serde_json::json!({"type":"event_msg","payload":{"type":"user_message","message":"Repaired"}}),
        serde_json::json!({"type":"turn_context","payload":{"cwd":other}}),
    ];
    write(&rewind, &rows, 10);
    for _ in 0..2 {
        assert_eq!(f.import.scan().await.projects[0].importable, 1);
        f.import_project().await;
        assert_eq!(f.threads().await, 0);
        assert!(f.import.claims().await.unwrap().keys.is_empty());
        assert!(!f.import.status().await.unwrap().warnings.is_empty());
    }
    rows.pop();
    write(&rewind, &rows, 10);
    f.import_project().await;
    let done = f.import(Some("T")).await;
    assert!(!done.created);
    assert_eq!(
        f.manager.thread_meta(&done.thread_id).await.unwrap().title,
        "Repaired"
    );
    f.manager.shutdown().await;
}

#[tokio::test]
async fn an_unreadable_compressed_rewind_withholds_its_original() {
    let f = Fixture::new().await;
    let original = f.codex(Some("T"), "Discarded", 200);
    let rewind = original.with_file_name("rollout-2026-11-20T10-00-00-T_R.jsonl.zst");
    std::fs::write(&rewind, b"broken").unwrap();
    f.claude("other", Some("T"), "Same id in another harness", 20);
    let scan = f.import.scan().await;
    assert!(!scan.warnings.is_empty());
    assert_eq!(scan.projects[0].importable, 1);
    f.import_project().await;
    assert_eq!(f.threads().await, 1);
    assert!(
        !f.journal
            .owns_session(ImportSource::Codex, "T")
            .await
            .unwrap()
    );
    f.manager.shutdown().await;
}

#[tokio::test]
async fn an_unchanged_idless_preview_is_read_once_across_list_lookup_and_start() {
    let f = Fixture::new().await;
    let file = f.claude("copy", None, "Before", 200);
    let old = std::fs::metadata(&file).unwrap().modified().unwrap();
    assert_eq!(f.import.scan().await.projects.len(), 1);
    assert_eq!(
        f.page(0, 10).await.sessions[0].title.as_deref(),
        Some("Before")
    );
    f.find(Some("copy")).await.unwrap();
    assert_eq!(f.import.cache.reads(), 1);
    f.claude("copy", None, "Longer prompt", 100);
    File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(old)
        .unwrap();
    assert_eq!(
        f.page(0, 10).await.sessions[0].title.as_deref(),
        Some("Longer prompt")
    );
    f.claude("copy", None, "Newest prompt", 10);
    assert_eq!(
        f.page(0, 10).await.sessions[0].title.as_deref(),
        Some("Newest prompt")
    );
    f.import_project().await;
    assert_eq!(f.import.cache.reads(), 3);
    assert_eq!(f.threads().await, 1);
    f.manager.shutdown().await;
}

#[tokio::test]
async fn a_cached_head_cannot_claim_another_session_at_the_same_size_and_time() {
    let f = Fixture::new().await;
    let path = f.claude("copy", Some("A"), "Help", 10);
    let old = std::fs::metadata(&path).unwrap().modified().unwrap();
    assert_eq!(ids(&f.page(0, 10).await), ["A"]);
    f.claude("copy", Some("B"), "Help", 10);
    File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(old)
        .unwrap();
    f.import_project().await;
    assert!(f.import.claims().await.unwrap().keys.is_empty());
    assert_eq!(f.threads().await, 0);
    assert_eq!(ids(&f.page(0, 10).await), ["B"]);
    f.manager.shutdown().await;
}

#[tokio::test]
async fn a_grant_revoked_during_discovery_cannot_start_a_batch() {
    let f = Fixture::new().await;
    f.claude("one", Some("one"), "Hello", 10);
    let error = f
        .import
        .start_checked(vec![f.key()], None, || {
            assert_eq!(f.import.cache.reads(), 1);
            Err(ProtoError::plain(
                ProtoErrorCode::Forbidden,
                "grant revoked",
            ))
        })
        .await
        .unwrap_err();
    assert_eq!(error.code, ProtoErrorCode::Forbidden);
    assert!(f.import.status().await.is_none());
    assert_eq!(f.threads().await, 0);
    f.manager.shutdown().await;
}

#[tokio::test]
async fn named_lookup_uses_the_newer_renamed_copy_shown_in_the_picker() {
    let f = Fixture::new().await;
    f.claude("T", Some("T"), "Original", 300);
    let copy = f.claude("renamed", Some("T"), "Updated", 200);
    f.claude("other", Some("other"), "Other", 10);
    let mut lookup = f.import.lookup().await.unwrap();
    lookup.window = 2;
    let page = lookup.page(&f.key(), 0, 10).unwrap();
    assert_eq!(page.sessions[1].title.as_deref(), Some("Updated"));
    // Selection cannot depend on whether the preview is still cached.
    lookup.cache = cache::HeadCache::default();
    assert_eq!(
        lookup
            .find(&f.key(), Some("T"), &f.caller)
            .unwrap()
            .file
            .candidate
            .path,
        copy
    );
    let imported = f.import(Some("T")).await;
    let meta = f.manager.thread_meta(&imported.thread_id).await.unwrap();
    assert_eq!(meta.title, "Updated");
    f.manager.shutdown().await;
}

#[tokio::test]
async fn a_restart_finishes_the_registration_after_the_import_commit() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("import.db");
    let mut f = Fixture::with_database(Some(&db)).await;
    std::fs::create_dir_all(f.workspace.join(".git")).unwrap();
    let subfolder = f.workspace.join("src");
    std::fs::create_dir_all(&subfolder).unwrap();
    let path = f.claude_in(&subfolder, "one", Some("one"), "Help", 10);
    let found = f.find(Some("one")).await.unwrap();
    let mut remaining = MAX_PROJECT_BYTES;
    let (request, _) = prepare(
        &found.file,
        &f.import.host,
        &f.home,
        &mut remaining,
        &f.import.cache,
    )
    .await
    .ok()
    .flatten()
    .unwrap();
    assert!(f.manager.import_thread(request).await.unwrap());
    // Stop between the journal commit and the separate project-list write.
    assert!(f.projects.list().await.is_empty());
    f.manager.shutdown().await;
    std::fs::remove_file(path).unwrap();
    f.import.journal = Arc::new(SqliteJournal::connect(&db).await.unwrap());
    f.recover_projects().await;
    let projects = f.projects.list().await;
    assert_eq!(projects.len(), 1);
    assert_eq!(normalise_path(Path::new(&projects[0].path)), f.workspace);
    assert_eq!(f.import.journal.list_threads().await.unwrap().len(), 1);
    f.projects.remove(&projects[0].id).await.unwrap();
    f.recover_projects().await;
    assert!(
        f.projects.list().await.is_empty(),
        "the user removed this project"
    );
}

#[tokio::test]
async fn completed_imports_never_restore_a_removed_project_on_startup() {
    for batch in [true, false] {
        let f = Fixture::new().await;
        f.claude("one", Some("one"), "Help", 10);
        if batch {
            f.import_project().await;
        } else {
            f.import(Some("one")).await;
        }
        let projects = f.projects.list().await;
        f.projects.remove(&projects[0].id).await.unwrap();
        f.recover_projects().await;
        assert!(f.projects.list().await.is_empty());
        f.manager.shutdown().await;
    }
}

#[tokio::test]
async fn discovery_keeps_looking_after_a_deleted_first_folder_even_for_cached_heads() {
    let f = Fixture::new().await;
    let old = f.home.join("old");
    std::fs::create_dir(&old).unwrap();
    let claude = f.claude_in(&old, "early", Some("early"), "First", 10);
    let codex = f.codex(Some("later"), "Second", 20);
    let mut records = vec![
        serde_json::json!({"type":"session_meta","payload":{"id":"later","cwd":old}}),
        serde_json::json!({"type":"event_msg","payload":{"type":"user_message","message":"Second"}}),
    ];
    // The usable folder is well past the ordinary 200-line preview.
    records.extend((0..500).map(|_| serde_json::json!({"type":"progress"})));
    records.push(serde_json::json!({"type":"turn_context","payload":{"cwd":f.workspace}}));
    write(&codex, &records, 20);
    let body = std::fs::read_to_string(&claude).unwrap();
    let visit = serde_json::json!({"type":"progress","cwd":f.workspace});
    let filler = "{\"type\":\"progress\"}\n".repeat(500);
    std::fs::write(claude, format!("{body}{filler}{visit}\n")).unwrap();
    assert_eq!(
        f.import.scan().await.projects[0].path,
        old.display().to_string()
    );
    std::fs::remove_dir(&old).unwrap();
    let scan = f.import.scan().await;
    assert_eq!(scan.projects[0].key, f.key());
    assert_eq!(scan.projects[0].importable, 2);
    assert_eq!(scan.warnings, [FOLDER_WARNING]);
    let reads = f.import.cache.reads();
    assert_eq!(ids(&f.page(0, 10).await), ["early", "later"]);
    assert_eq!(f.import.cache.reads(), reads);
    assert_eq!(f.import(Some("later")).await.warnings, [FOLDER_WARNING]);
    let mut events = f.import.subscribe();
    f.import_project().await;
    let mut saw_import = false;
    while let Ok(event) = events.try_recv() {
        if event.progress.running && event.progress.imported > 0 {
            saw_import = true;
            assert_eq!(event.progress.warnings, [FOLDER_WARNING]);
        }
    }
    assert!(saw_import);
    assert_eq!(f.threads().await, 2);
    f.manager.shutdown().await;
}

#[tokio::test]
async fn discovery_stops_when_the_late_folder_completes_the_preview() {
    let mut f = Fixture::new().await;
    let later = f.workspace.clone();
    f.workspace = f.home.join("gone");
    let claude = f.claude("first", Some("first"), "First", 10);
    let codex = f.codex(Some("second"), "Second", 20);
    for path in [&claude, &codex] {
        let body = std::fs::read_to_string(path).unwrap();
        let visit = serde_json::json!({"type":"progress","cwd":later});
        let preview = format!("{body}{}{visit}\n", "{}\n".repeat(198));
        // Exactly enough decoded bytes for the folder on line 201.
        // Even probing the next record would fail with ByteLimit.
        std::fs::write(path, format!("{preview}{{}}\n")).unwrap();
        let budget = Budget::new(preview.len() as u64);
        let head = if path == &claude {
            claude::peek(path, &budget)
        } else {
            codex::peek(path, &budget)
        };
        assert_eq!(head.unwrap().cwd, later);
    }
    f.manager.shutdown().await;
}

#[tokio::test]
async fn one_folder_search_budget_serves_both_harnesses_newest_first() {
    let mut f = Fixture::new().await;
    let later = f.workspace.clone();
    f.workspace = f.home.join("gone");
    let visit = serde_json::json!({"type":"progress","cwd":later});
    let tail = format!("{visit}\n");
    let claude = f.claude("first", Some("first"), "First", 10);
    let codex = f.codex(Some("second"), "Second", 20);
    for (path, age) in [(&claude, 10), (&codex, 20)] {
        let body = std::fs::read_to_string(path).unwrap();
        let filler = "bad\n".repeat(198);
        std::fs::write(path, format!("{body}{filler}{tail}")).unwrap();
        written(path, age);
    }
    let scan = || {
        scan_blocking(
            &f.home,
            &f.home.join(".claude"),
            &f.home.join(".codex"),
            &ImportedSources::default(),
            &HashSet::new(),
            Heads {
                cache: f.import.cache.clone(),
                search_spent: FOLDER_SEARCH_BYTES - tail.len() as u64,
                ..Heads::default()
            },
        )
    };
    let first = scan();
    assert_eq!(first.scan.projects[0].importable, 1);
    let newest = &first.groups.values().next().unwrap().files[0].candidate;
    assert_eq!(newest.source, ImportSource::ClaudeCode);
    assert_eq!(f.import.cache.reads(), 2);
    assert_eq!(scan().scan.projects[0].importable, 2);
    assert_eq!(f.import.cache.reads(), 3);

    // Even if the newest search cannot finish in a whole scan, it must
    // not take the allowance every time and starve the older transcript.
    let body = std::fs::read_to_string(&claude).unwrap();
    std::fs::write(&claude, body.replace(&tail, &format!("{{}}\n{tail}"))).unwrap();
    written(&claude, 5);
    written(&codex, 30);
    assert!(scan().scan.projects.is_empty());
    let next = scan();
    let older = &next.groups.values().next().unwrap().files[0].candidate;
    assert_eq!(older.source, ImportSource::Codex);
    f.manager.shutdown().await;
}

#[tokio::test]
async fn a_spent_folder_search_never_selects_an_older_conversation() {
    let f = Fixture::new().await;
    let other = f.claude_in(&f.home.join("gone"), "other", Some("other"), "Other", 10);
    let body = std::fs::read_to_string(&other).unwrap();
    let visit = serde_json::json!({"type":"progress","cwd":f.home.join("data")});
    let tail = format!("{visit}\n");
    std::fs::write(&other, format!("{body}{}{tail}", "{}\n".repeat(198))).unwrap();
    written(&other, 10);

    let latest = f.codex(Some("latest"), "Latest", 20);
    let body = std::fs::read_to_string(&latest).unwrap();
    let setup = "{\"type\":\"turn_context\"}\n".repeat(205);
    std::fs::write(&latest, format!("{setup}{body}")).unwrap();
    written(&latest, 20);
    f.claude("older", Some("older"), "Older", 30);

    // The unrelated transcript can spend the last byte finding its
    // folder. Reading setup in the next file must still reach its prompt.
    let mut lookup = f.import.lookup().await.unwrap();
    lookup.search_spent = FOLDER_SEARCH_BYTES - tail.len() as u64;
    let found = lookup.find(&f.key(), None, &f.caller).unwrap();
    assert_eq!(found.session.session_id.as_deref(), Some("latest"));

    // Cut the unrelated search short. It could belong to this project,
    // so only an explicit, different id is safe to continue.
    lookup.cache = cache::HeadCache::default();
    lookup.search_spent += 1;
    let error = lookup.find(&f.key(), None, &f.caller).unwrap_err();
    assert_eq!(error.code, ProtoErrorCode::Conflict);
    assert!(error.message.contains("newer"));
    // The picker must continue through setup, warn, and still withhold
    // an older copy of the unchecked conversation.
    f.claude("copy", Some("other"), "Stale", 40);
    let page = lookup.page(&f.key(), 0, 10).unwrap();
    assert_eq!(ids(&page), ["latest", "older"]);
    assert!(page.warnings.contains(&error.message));
    lookup.cache = cache::HeadCache::default();
    let found = lookup.find(&f.key(), Some("latest"), &f.caller).unwrap();
    assert_eq!(found.session.session_id.as_deref(), Some("latest"));
    f.manager.shutdown().await;
}

#[tokio::test]
async fn a_partial_folder_search_returns_the_original_preview() {
    let f = Fixture::new().await;
    let old = f.home.join("gone");
    let path = f.claude_in(&old, "copy", None, "Start", 10);
    let body = std::fs::read_to_string(&path).unwrap();
    let id = serde_json::json!({"type":"progress","sessionId":"late"});
    let visit = serde_json::json!({"type":"progress","cwd":f.workspace});
    let tail = format!("{id}\n{visit}");
    // The cut lands after a valid JSON prefix of a malformed line.
    std::fs::write(&path, format!("{body}{}{tail}broken\n", "{}\n".repeat(198))).unwrap();
    let budget = Budget::new(MAX_FILE_BYTES);
    budget.search.set(tail.len() as u64);
    let preview = claude::peek(&path, &budget).unwrap();
    assert_eq!(preview.cwd, old);
    assert!(!preview.named_session);
    assert_eq!(budget.search.get(), 0);
    assert!(budget.deferred.get());
    f.manager.shutdown().await;
}

#[tokio::test]
async fn a_transcript_without_a_folder_is_read_once_until_it_grows() {
    let f = Fixture::new().await;
    let path = f.claude("late", Some("late"), "Start", 10);
    let prompt =
        serde_json::json!({"type":"user","sessionId":"late","message":{"content":"Start"}});
    let body = format!("{prompt}\n{}", "{}\n".repeat(200));
    std::fs::write(&path, &body).unwrap();
    for _ in 0..2 {
        assert!(f.import.scan().await.projects.is_empty());
        assert_eq!(f.import.cache.reads(), 1);
    }
    let visit = serde_json::json!({"type":"progress","cwd":f.workspace});
    std::fs::write(path, format!("{body}{visit}\n")).unwrap();
    assert_eq!(f.import.scan().await.projects[0].key, f.key());
    f.manager.shutdown().await;
}

#[tokio::test]
async fn missing_folders_past_line_200_stay_cached_until_one_returns() {
    let mut f = Fixture::new().await;
    f.workspace = f.home.join("gone");
    let second = f.home.join("also-gone");
    for path in [
        f.claude("first", None, "First", 10),
        f.codex(Some("second"), "Second", 20),
    ] {
        let body = std::fs::read_to_string(&path).unwrap();
        let missing = serde_json::json!({"type":"progress","cwd":second});
        // The second missing path is on line 201, after malformed input.
        let filler = "bad\n".repeat(198);
        std::fs::write(path, format!("{body}{filler}{missing}\n")).unwrap();
    }
    for _ in 0..2 {
        assert!(f.import.scan().await.projects.is_empty());
        assert_eq!(f.import.cache.reads(), 2);
    }
    std::fs::create_dir(&second).unwrap();
    let scan = f.import.scan().await;
    assert_eq!(scan.projects[0].path, second.display().to_string());
    assert_eq!(scan.projects[0].importable, 2);
    std::fs::create_dir(&f.workspace).unwrap();
    assert_eq!(f.import.scan().await.projects[0].key, f.key());
    f.manager.shutdown().await;
}

#[tokio::test]
async fn a_conversation_started_at_home_cannot_enter_downloads() {
    let mut f = Fixture::new().await;
    f.workspace = f.home.clone();
    let folder = f.home.join("Downloads/example");
    std::fs::create_dir_all(&folder).unwrap();
    for path in [
        f.claude("first", Some("first"), "First", 10),
        f.codex(Some("second"), "Second", 20),
    ] {
        let body = std::fs::read_to_string(&path).unwrap();
        let visit = serde_json::json!({"type":"progress","cwd":folder});
        std::fs::write(path, format!("{body}{visit}\n")).unwrap();
    }
    for id in ["first", "second"] {
        let found = f.find(Some(id)).await.unwrap();
        assert_eq!(
            f.import.import_session(found).await.unwrap_err().code,
            ProtoErrorCode::Conflict
        );
    }
    f.import_project().await;
    assert_eq!(f.threads().await, 0);
    assert!(f.import.claims().await.unwrap().keys.is_empty());
    f.manager.shutdown().await;
}

#[tokio::test]
async fn a_plain_project_keeps_its_subfolders_but_rejects_a_nested_repository() {
    let f = Fixture::new().await;
    let child = f.workspace.join("notes");
    let nested = f.workspace.join("repo");
    std::fs::create_dir(&child).unwrap();
    std::fs::create_dir_all(nested.join(".git")).unwrap();
    for (id, folder) in [("plain", child), ("nested", nested)] {
        let file = f.claude(id, Some(id), "Start", 10);
        let body = std::fs::read_to_string(&file).unwrap();
        let visit = serde_json::json!({"type":"progress","cwd":folder});
        std::fs::write(file, format!("{body}{visit}\n")).unwrap();
    }
    let done = f.import(Some("plain")).await;
    assert!(done.warnings.is_empty());
    let meta = f.manager.thread_meta(&done.thread_id).await.unwrap();
    assert_eq!(Path::new(&meta.workspace_path), f.workspace);
    let found = f.find(Some("nested")).await.unwrap();
    assert_eq!(
        f.import.import_session(found).await.unwrap_err().code,
        ProtoErrorCode::Conflict
    );
    assert_eq!(f.threads().await, 1);
    f.manager.shutdown().await;
}

#[tokio::test]
async fn a_removed_subfolder_preserves_the_conversation_and_reports_the_uncertainty() {
    let f = Fixture::new().await;
    std::fs::create_dir(f.workspace.join(".git")).unwrap();
    let sub = f.workspace.join("old");
    std::fs::create_dir(&sub).unwrap();
    let path = f.claude("one", Some("one"), "Start", 10);
    let body = std::fs::read_to_string(&path).unwrap();
    let middle = serde_json::json!({"cwd":sub,"type":"user","message":{"content":"In old"}});
    let back = serde_json::json!({"cwd":f.workspace,"type":"progress"});
    std::fs::write(&path, format!("{body}{middle}\n{back}\n")).unwrap();
    std::fs::remove_dir(sub).unwrap();

    f.import_project().await;
    let status = f.import.status().await.unwrap();
    assert_eq!(status.imported, 1);
    assert_eq!(status.warnings, [FOLDER_WARNING]);
    assert_eq!(f.threads().await, 1);
    f.manager.shutdown().await;
}

#[tokio::test]
async fn a_removed_linked_worktree_does_not_hide_the_last_usable_folder() {
    let f = Fixture::new().await;
    let worktree = f.home.join("linked");
    let git = f.workspace.join(".git/worktrees/linked");
    std::fs::create_dir_all(&git).unwrap();
    std::fs::create_dir(&worktree).unwrap();
    std::fs::write(
        worktree.join(".git"),
        format!("gitdir: {}\n", git.display()),
    )
    .unwrap();
    std::fs::write(git.join("commondir"), "../..\n").unwrap();
    assert_eq!(checkout(&worktree).unwrap().path, f.workspace);
    let path = f.codex(Some("one"), "Start", 10);
    let body = std::fs::read_to_string(&path).unwrap();
    let visit = serde_json::json!({"type":"turn_context","payload":{"cwd":worktree}});
    let back = serde_json::json!({"type":"turn_context","payload":{"cwd":f.workspace}});
    std::fs::write(&path, format!("{body}{visit}\n{back}\n")).unwrap();
    std::fs::remove_dir_all(worktree).unwrap();
    std::fs::remove_dir_all(git).unwrap();

    let done = f.import(Some("one")).await;
    assert_eq!(done.warnings, [FOLDER_WARNING]);
    let meta = f.manager.thread_meta(&done.thread_id).await.unwrap();
    assert_eq!(Path::new(&meta.workspace_path), f.workspace);
    f.manager.shutdown().await;
}

#[tokio::test]
async fn an_invisible_claude_sidechain_cannot_claim_the_main_transcripts_id() {
    let f = Fixture::new().await;
    let main = f.claude("main", Some("shared"), "Main request", 200);
    write(
        &main.with_file_name("side.jsonl"),
        &[serde_json::json!({
            "type":"user", "sessionId":"shared", "isSidechain":true,
            "cwd":f.workspace, "message":{"content":"Side request"}
        })],
        10,
    );
    let page = f.page(0, 10).await;
    assert_eq!(ids(&page), ["shared"]);
    assert_eq!(page.sessions[0].title.as_deref(), Some("Main request"));
    assert_eq!(
        f.find(Some("shared")).await.unwrap().file.candidate.path,
        main
    );
    f.import_project().await;
    assert_eq!(f.import.status().await.unwrap().imported, 1);
    f.manager.shutdown().await;
}

#[tokio::test]
async fn refusing_a_replacement_refreshes_the_project_even_with_an_unchanged_stamp() {
    let f = Fixture::new().await;
    let other = f.home.join("code/web");
    std::fs::create_dir(&other).unwrap();
    let path = f.claude("copy", Some("T"), "Help", 10);
    let stamp = std::fs::metadata(&path).unwrap();
    let found = f.find(Some("T")).await.unwrap();
    f.claude_in(&other, "copy", Some("T"), "Help", 10);
    assert_eq!(std::fs::metadata(&path).unwrap().len(), stamp.len());
    let file = File::options().write(true).open(&path).unwrap();
    file.set_modified(stamp.modified().unwrap()).unwrap();
    assert_eq!(
        f.import.import_session(found).await.unwrap_err().code,
        ProtoErrorCode::Conflict
    );
    let scan = f.import.scan().await;
    assert_eq!(scan.projects.len(), 1);
    let key = format!("path:{}", other.display());
    assert_eq!(scan.projects[0].key, key);
    // A second replacement cannot even be parsed. Clear that preview too.
    let found = f
        .import
        .find_session(&key, Some("T"), &f.caller)
        .await
        .unwrap();
    let body = std::fs::read(&path).unwrap();
    std::fs::write(&path, vec![b' '; body.len()]).unwrap();
    file.set_modified(stamp.modified().unwrap()).unwrap();
    assert!(f.import.import_session(found).await.is_err());
    assert!(f.import.scan().await.projects.is_empty());
    assert_eq!(f.threads().await, 0);
    f.manager.shutdown().await;
}

#[tokio::test]
async fn startup_retires_removed_import_folders_but_keeps_unreachable_ones_pending() {
    let f = Fixture::new().await;
    let gone = f.home.join("removed");
    let offline = f.home.join("offline/checkout");
    let pool = f.import.journal.sql_pool().unwrap();
    for path in [&f.workspace, &gone, &offline] {
        sqlx::query("INSERT INTO daemon_pending_import_projects (root) VALUES (?)")
            .bind(path.display().to_string())
            .execute(pool)
            .await
            .unwrap();
    }
    f.recover_projects().await;
    let pending =
        sqlx::query_scalar::<_, String>("SELECT root FROM daemon_pending_import_projects")
            .fetch_all(pool)
            .await
            .unwrap();
    assert_eq!(pending, [offline.display().to_string()]);
    assert_eq!(f.projects.list().await.len(), 1);

    // Creating another project at the deleted name must not register it.
    std::fs::create_dir(&gone).unwrap();
    std::fs::create_dir_all(&offline).unwrap();
    f.recover_projects().await;
    let registered = f.projects.list().await;
    assert_eq!(registered.len(), 2);
    assert_eq!(normalise_path(Path::new(&registered[1].path)), offline);
    f.manager.shutdown().await;
}
