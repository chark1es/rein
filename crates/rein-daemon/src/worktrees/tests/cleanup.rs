//! The automatic cleanup of finished threads' worktrees (ADR-267).

use chrono::{DateTime, TimeDelta};
use rein_protocol::{WorktreeCleanup, WorktreeCleanupReport, WorktreeKept, WorktreeSettings};

use super::super::cleanup::{CleanupServices, MergedHeads, MergedWork};
use super::super::create::WorktreeCreator;
use super::super::settings::WorktreeSettingsStore;
use super::*;

/// A forge that answers every thread the same.
#[derive(Default)]
struct Forge(std::sync::Mutex<MergedHeads>);

#[async_trait::async_trait]
impl MergedWork for Forge {
    async fn merged_heads(&self, _thread_id: &ThreadId) -> MergedHeads {
        self.0.lock().expect("lock").clone()
    }
}

/// A settled thread on `feat/x`, in the worktree rein made for it, with one
/// commit there, in a repository with a remote, and the cleanup set to a week.
struct Finished {
    fixture: Fixture,
    tracker: WorktreeTracker,
    threads: Arc<ThreadManager>,
    subagents: Arc<SubagentManager>,
    projects: Arc<crate::projects::ProjectService>,
    settings: Arc<WorktreeSettingsStore>,
    forge: Arc<Forge>,
    thread: ThreadId,
    path: PathBuf,
}

fn cleanup_after(after_days: Option<u16>) -> WorktreeSettings {
    WorktreeSettings {
        cleanup: Some(WorktreeCleanup { after_days }),
        ..WorktreeSettings::default()
    }
}

fn later(days: i64) -> DateTime<Utc> {
    Utc::now() + TimeDelta::days(days)
}

impl Finished {
    async fn new() -> Self {
        let fixture = Fixture::new();
        let remote = fixture.root.path().join("origin.git");
        let remote = remote.to_str().expect("utf-8");
        run(&fixture.repo, &["clone", "-q", "--bare", ".", remote]);
        run(&fixture.repo, &["remote", "add", "origin", remote]);
        run(&fixture.repo, &["fetch", "-q", "origin"]);
        run(&fixture.repo, &["remote", "set-head", "origin", "main"]);

        let (tracker, threads, subagents) =
            managers(&fixture, vec![Arc::new(FakeHarness::new())]).await;
        let settings = Arc::new(WorktreeSettingsStore::in_memory());
        let creator = Arc::new(WorktreeCreator::new(
            fixture.data_dir(),
            Arc::clone(&settings),
        ));
        threads.set_worktree_creator(Arc::clone(&creator));
        let projects = Arc::new(
            crate::projects::ProjectService::open_with_home(
                &fixture.data_dir(),
                HostId::new("host_local"),
                fixture.root.path().to_path_buf(),
            )
            .expect("projects"),
        );
        let forge = Arc::new(Forge::default());
        tracker.set_settings(Arc::clone(&settings));
        tracker.set_cleanup_services(CleanupServices {
            creator,
            projects: Arc::clone(&projects),
            merged: Arc::clone(&forge) as Arc<dyn MergedWork>,
        });
        settings.set(cleanup_after(Some(7))).expect("turn it on");

        let created = threads
            .create_thread(NewThread {
                thread_id: None,
                parent_thread_id: None,
                subagent_id: None,
                host: HostId::new("host_local"),
                harness: HarnessKind::ClaudeCode,
                agent_id: None,
                workspace_path: fixture.repo.to_string_lossy().into_owned(),
                model: "default".into(),
                prompt: "do the work".into(),
                attachments: Vec::new(),
                runtime_mode: RuntimeMode::ApprovalRequired,
                reasoning_effort: None,
                fast: false,
                worktree: Some(rein_protocol::WorktreeRequest::Named("feat/x".into())),
                start_from_origin: false,
                chat: false,
                start_id: None,
            })
            .await
            .expect("create thread");
        let finished = Self {
            path: git::norm(Path::new(&created.summary.workspace_path)),
            thread: created.thread_id,
            fixture,
            tracker,
            threads,
            subagents,
            projects,
            settings,
            forge,
        };
        finished.idle().await;
        finished.commit("work");
        finished
            .threads
            .settle_thread(&finished.thread)
            .await
            .expect("settle");
        finished
    }

    async fn idle(&self) {
        for _ in 0..500 {
            if !self.threads.turn_in_flight(&self.thread).await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the turn never ended");
    }

    fn commit(&self, name: &str) {
        std::fs::write(self.path.join(name), name).expect("write");
        run(&self.path, &["add", "."]);
        run(&self.path, &["commit", "-q", "-m", name]);
    }

    fn head(&self) -> String {
        git::run(&self.path, ["rev-parse", "HEAD"]).expect("head")
    }

    /// Merges the branch into the remote's default branch.
    fn merge(&self) {
        run(&self.path, &["push", "-q", "origin", "HEAD:main"]);
    }

    /// The forge says a pull request with this head was merged.
    fn squash(&self, head: String) {
        self.forge.0.lock().expect("lock").heads = vec![head];
    }

    /// The daily check, that many days from now.
    async fn check(&self, days: i64) -> WorktreeCleanupReport {
        self.tracker.inner.clean_up_if_due(later(days)).await;
        self.tracker.cleanup_report()
    }

    async fn kept(&self, days: i64) -> WorktreeKept {
        let report = self.check(days).await;
        assert!(self.path.is_dir(), "{report:?}");
        assert!(report.removed.is_empty(), "{report:?}");
        assert_eq!(report.kept.len(), 1, "{report:?}");
        assert!(registered(&self.fixture.repo, &self.path), "{report:?}");
        report.kept[0].reason
    }

    fn before_last_look(&self, hook: impl FnOnce() + Send + 'static) {
        *self
            .tracker
            .inner
            .cleanup
            .before_last_look
            .lock()
            .expect("lock") = Some(Box::new(hook));
    }
}

#[tokio::test]
async fn a_merged_worktree_goes_its_branch_stays_and_a_message_brings_it_back() {
    let finished = Finished::new().await;
    finished.merge();
    let head = finished.head();
    std::fs::write(finished.fixture.repo.join(".git/info/exclude"), "cache/\n").expect("ignore");
    std::fs::create_dir(finished.path.join("cache")).expect("cache");
    std::fs::write(finished.path.join("cache/big"), "x").expect("ignored file");

    let report = finished.check(8).await;
    assert_eq!(report.removed.len(), 1, "{report:?}");
    assert_eq!(report.removed[0].branch, "feat/x");
    assert_eq!(Path::new(&report.removed[0].path), finished.path);
    assert!(report.kept.is_empty(), "{report:?}");
    assert!(!finished.path.exists());
    assert!(!registered(&finished.fixture.repo, &finished.path));
    assert_eq!(
        branch_tip(&finished.fixture.repo, "feat/x").expect("tip"),
        Some(head)
    );
    // The report outlives the daemon.
    let reopened = WorktreeTracker::in_memory(
        Arc::clone(&finished.threads),
        Arc::clone(&finished.subagents),
        finished.fixture.data_dir(),
    )
    .await
    .expect("reopen");
    assert_eq!(reopened.cleanup_report(), report);

    finished
        .threads
        .send_message(&finished.thread, "go on".into(), Vec::new())
        .await
        .expect("send");
    finished.idle().await;
    assert!(finished.path.join("work").is_file());
}

/// A squash merge leaves the commit in no branch of the remote. Only the exact
/// head the forge names counts.
#[tokio::test]
async fn a_squash_merge_counts_for_its_exact_head_only() {
    let finished = Finished::new().await;
    assert_eq!(finished.kept(8).await, WorktreeKept::NotMerged);

    finished.squash(finished.head());
    finished.commit("after the merge");
    assert_eq!(finished.kept(10).await, WorktreeKept::NotMerged);
    // Pushed is not merged.
    run(&finished.path, &["push", "-q", "origin", "HEAD:feat/x"]);
    assert_eq!(finished.kept(12).await, WorktreeKept::NotMerged);

    finished.squash(finished.head());
    let report = finished.check(14).await;
    assert_eq!(report.removed.len(), 1, "{report:?}");
}

/// A thread on a pull request from the default branch to a release branch is at
/// a commit the default branch holds (ADR-266).
#[tokio::test]
async fn an_open_pull_request_keeps_the_worktree_of_its_thread() {
    let finished = Finished::new().await;
    finished.merge();
    finished.forge.0.lock().expect("lock").open = Some("acme/widget#7".into());
    let report = finished.check(8).await;
    assert!(finished.path.is_dir(), "{report:?}");
    assert_eq!(report.kept[0].reason, WorktreeKept::NotMerged);
    assert_eq!(
        report.kept[0].detail.as_deref(),
        Some("pull request acme/widget#7 is still open")
    );

    // Another one merged at the same commit changes nothing.
    finished.squash(finished.head());
    assert_eq!(finished.kept(10).await, WorktreeKept::NotMerged);

    finished.forge.0.lock().expect("lock").open = None;
    assert_eq!(finished.check(12).await.removed.len(), 1);
}

#[tokio::test]
async fn nothing_happens_while_it_is_off_and_once_a_day_while_it_is_on() {
    let finished = Finished::new().await;
    finished.settings.set(cleanup_after(None)).expect("off");
    finished.merge();
    let report = finished.check(400).await;
    assert_eq!(report, WorktreeCleanupReport::default());
    assert!(finished.path.is_dir());

    finished.settings.set(cleanup_after(Some(30))).expect("on");
    assert_eq!(finished.kept(20).await, WorktreeKept::UsedRecently);
    // The next check is a day after the last one.
    let checked = finished.tracker.cleanup_report().checked_at;
    finished.settings.set(cleanup_after(Some(7))).expect("on");
    let soon = checked.expect("checked") + TimeDelta::hours(23);
    finished.tracker.inner.clean_up_if_due(soon).await;
    assert_eq!(finished.tracker.cleanup_report().checked_at, checked);
    assert!(finished.path.is_dir());
    assert_eq!(finished.check(22).await.removed.len(), 1);
}

#[tokio::test]
async fn a_thread_that_is_not_finished_keeps_its_worktree() {
    let finished = Finished::new().await;
    finished.merge();
    let (threads, thread) = (&finished.threads, &finished.thread);
    threads
        .unsettle_thread(thread, false, None)
        .await
        .expect("unsettle");
    assert_eq!(finished.kept(8).await, WorktreeKept::NotSettled);
    threads.pin_thread(thread, None).await.expect("pin");
    assert_eq!(finished.kept(10).await, WorktreeKept::Pinned);
    threads.unpin_thread(thread).await.expect("unpin");
    threads.settle_thread(thread).await.expect("settle");

    // Another thread in the same folder counts as much, and rein could not
    // bring the folder back for one it did not make it for.
    let other = start_thread(threads, &finished.path, "look around").await;
    wait_idle(threads, &other).await;
    assert_eq!(finished.kept(12).await, WorktreeKept::NotSettled);
    threads.settle_thread(&other).await.expect("settle");
    assert_eq!(finished.kept(14).await, WorktreeKept::NotRestorable);
}

#[tokio::test]
async fn work_that_would_be_lost_keeps_the_worktree() {
    let finished = Finished::new().await;
    finished.forge.0.lock().expect("lock").unread = Some("no answer".into());
    let report = finished.check(8).await;
    assert_eq!(report.kept[0].reason, WorktreeKept::MergeUnknown);
    assert_eq!(report.kept[0].detail.as_deref(), Some("no answer"));

    // In the default branch, but the pull request may still be open.
    finished.merge();
    assert_eq!(finished.kept(9).await, WorktreeKept::MergeUnknown);
    finished.forge.0.lock().expect("lock").unread = None;

    std::fs::write(finished.path.join("notes.txt"), "mine").expect("untracked");
    let report = finished.check(10).await;
    assert_eq!(report.kept[0].reason, WorktreeKept::Refused, "{report:?}");
    assert_eq!(
        report.kept[0].detail.as_deref(),
        Some("has uncommitted changes")
    );
    assert!(finished.path.join("notes.txt").is_file());
    std::fs::remove_file(finished.path.join("notes.txt")).expect("remove");

    // On no branch, nothing says what to check out again.
    run(&finished.path, &["checkout", "-q", "--detach"]);
    assert_eq!(finished.kept(12).await, WorktreeKept::NotRestorable);
    run(&finished.path, &["checkout", "-q", "feat/x"]);
    assert_eq!(finished.check(14).await.removed.len(), 1);
}

/// Answers whether something still runs, one look after the other; the last
/// answer stays.
struct Running(std::sync::Mutex<Vec<bool>>);

#[async_trait::async_trait]
impl crate::threads::AgentServers for Running {
    async fn listening(
        &self,
        _threads: &[ThreadId],
    ) -> Option<std::collections::HashSet<ThreadId>> {
        Some(std::collections::HashSet::new())
    }

    async fn works_in(&self, _threads: &[ThreadId], _dir: &Path) -> Option<bool> {
        let mut answers = self.0.lock().expect("lock");
        match answers.len() {
            0 => Some(false),
            1 => Some(answers[0]),
            _ => Some(answers.remove(0)),
        }
    }
}

/// What a thread's agent left running keeps the folder, also when it is only
/// seen once the folder was moved aside (ADR-250).
#[tokio::test]
async fn work_that_goes_on_keeps_the_worktree() {
    let finished = Finished::new().await;
    finished.merge();
    let running = Arc::new(Running(std::sync::Mutex::new(vec![true])));
    finished
        .threads
        .set_agent_servers(Arc::clone(&running) as Arc<dyn crate::threads::AgentServers>);
    for (days, answers) in [(8, vec![true]), (10, vec![false, true])] {
        *running.0.lock().expect("lock") = answers;
        let report = finished.check(days).await;
        assert!(finished.path.join("work").is_file(), "{report:?}");
        assert!(registered(&finished.fixture.repo, &finished.path));
        assert_eq!(report.kept[0].reason, WorktreeKept::Refused, "{report:?}");
        assert_eq!(
            report.kept[0].detail.as_deref(),
            Some("something its threads started may still run there")
        );
    }
    *running.0.lock().expect("lock") = vec![false];
    assert_eq!(finished.check(12).await.removed.len(), 1);
}

/// Only the worktree rein made for the thread goes, and only when its restore
/// is over (ADR-264).
#[tokio::test]
async fn only_the_threads_own_whole_worktree_goes() {
    let finished = Finished::new().await;
    finished.merge();
    let at = finished.path.to_str().expect("utf-8").to_owned();
    let repo = finished.fixture.repo.clone();
    run(&repo, &["worktree", "remove", "--force", &at]);
    run(&repo, &["worktree", "add", "-q", &at, "feat/x"]);
    assert_eq!(
        finished.kept(8).await,
        WorktreeKept::NotRestorable,
        "somebody checked it out by hand"
    );

    run(&repo, &["worktree", "remove", "--force", &at]);
    super::super::create::test_hooks::kill_at(finished.path.clone(), "whole");
    let restore = |choice| finished.threads.restore_worktree(&finished.thread, choice);
    restore(Default::default()).await.expect_err("killed");
    assert_eq!(finished.kept(10).await, WorktreeKept::NotRestorable);
    // Until the person says what becomes of it.
    let missing = finished.threads.missing_worktree(&finished.thread).await;
    let left = missing.and_then(|missing| missing.interrupted);
    let choice = crate::worktrees::create::restore::RestoreChoice {
        as_it_is: Some(left.expect("the choice").identity),
        ..Default::default()
    };
    restore(choice).await.expect("used as it is");
    assert_eq!(finished.check(12).await.removed.len(), 1);
}

#[tokio::test]
async fn a_project_or_a_schedule_in_the_folder_keeps_it() {
    let finished = Finished::new().await;
    finished.merge();
    let project = finished
        .projects
        .add(
            rein_protocol::ProjectSource::Existing {
                path: finished.path.to_string_lossy().into_owned(),
            },
            None,
        )
        .await
        .expect("add the folder as a project");
    assert_eq!(Path::new(&project.path), finished.path);
    assert_eq!(finished.kept(8).await, WorktreeKept::Project);

    let scheduled = Finished::new().await;
    scheduled.merge();
    let schedules = Arc::new(
        crate::schedules::ScheduleService::open(
            Arc::new(SqliteJournal::in_memory().await.expect("schedule journal")),
            Arc::clone(&scheduled.threads),
            HostId::new("host_local"),
            Arc::new(crate::threads::SystemClock),
        )
        .await
        .expect("schedule service"),
    );
    let task = schedules
        .create(scheduled_draft(&scheduled.path))
        .await
        .expect("create");
    // A paused task can be turned on again.
    schedules
        .set_enabled(&task.task_id, false)
        .await
        .expect("pause");
    scheduled.tracker.set_schedule_service(schedules);
    assert_eq!(scheduled.kept(8).await, WorktreeKept::Scheduled);
}

#[tokio::test]
async fn the_worktree_of_a_deleted_thread_is_kept() {
    let finished = Finished::new().await;
    finished.merge();
    let left = finished.fixture.add_worktree("wt-left", "left-branch");
    finished
        .tracker
        .register_thread_worktree(&ThreadId::new("th_gone"), &left.to_string_lossy())
        .await;
    let report = finished.check(8).await;
    assert_eq!(report.removed.len(), 1, "{report:?}");
    assert_eq!(report.kept.len(), 1, "{report:?}");
    assert_eq!(report.kept[0].reason, WorktreeKept::ThreadDeleted);
    assert_eq!(report.kept[0].branch.as_deref(), Some("left-branch"));
    assert!(left.is_dir());
}

/// A worktree outside the folders whose trash rein keeps could only be deleted
/// in place, with no last look.
#[tokio::test]
async fn a_worktree_in_a_former_location_is_kept() {
    let finished = Finished::new().await;
    let elsewhere = tempfile::tempdir().expect("elsewhere");
    finished
        .settings
        .set(WorktreeSettings {
            location: Some(elsewhere.path().to_string_lossy().into_owned()),
            ..cleanup_after(Some(7))
        })
        .expect("location");
    let created = finished
        .threads
        .create_thread(NewThread {
            thread_id: None,
            parent_thread_id: None,
            subagent_id: None,
            host: HostId::new("host_local"),
            harness: HarnessKind::ClaudeCode,
            agent_id: None,
            workspace_path: finished.fixture.repo.to_string_lossy().into_owned(),
            model: "default".into(),
            prompt: "elsewhere".into(),
            attachments: Vec::new(),
            runtime_mode: RuntimeMode::ApprovalRequired,
            reasoning_effort: None,
            fast: false,
            worktree: Some(rein_protocol::WorktreeRequest::Named("feat/y".into())),
            start_from_origin: false,
            chat: false,
            start_id: None,
        })
        .await
        .expect("create");
    wait_idle(&finished.threads, &created.thread_id).await;
    finished
        .threads
        .settle_thread(&created.thread_id)
        .await
        .expect("settle");
    finished
        .settings
        .set(cleanup_after(Some(7)))
        .expect("the default location again");

    let report = finished.check(8).await;
    let kept = report
        .kept
        .iter()
        .find(|kept| kept.branch.as_deref() == Some("feat/y"))
        .unwrap_or_else(|| panic!("{report:?}"));
    assert_eq!(kept.reason, WorktreeKept::Refused, "{report:?}");
    assert!(Path::new(&created.summary.workspace_path).is_dir());
}

/// The folder is already moved aside when the last look happens, so each of
/// these has to bring it back whole.
#[tokio::test]
async fn a_change_during_the_removal_puts_the_worktree_back() {
    let finished = Finished::new().await;
    finished.merge();
    let head = finished.head();

    let settings = Arc::clone(&finished.settings);
    finished.before_last_look(move || {
        settings.set(cleanup_after(None)).expect("turn it off");
    });
    assert_eq!(finished.kept(8).await, WorktreeKept::Refused);
    finished.settings.set(cleanup_after(Some(7))).expect("on");

    let repo = finished.fixture.repo.clone();
    finished.before_last_look(move || {
        run(&repo, &["update-ref", "refs/heads/feat/x", "main"]);
    });
    assert_eq!(finished.kept(10).await, WorktreeKept::Refused);
    run(
        &finished.fixture.repo,
        &["update-ref", "refs/heads/feat/x", &head],
    );

    let threads = Arc::clone(&finished.threads);
    let thread = finished.thread.clone();
    let runtime = tokio::runtime::Handle::current();
    finished.before_last_look(move || {
        let (sender, to) = (Arc::clone(&threads), thread.clone());
        runtime.spawn(async move { sender.send_message(&to, "go on".into(), Vec::new()).await });
        for _ in 0..500 {
            let used = runtime
                .block_on(threads.thread_summary(&thread))
                .is_some_and(|summary| {
                    summary.lifecycle.settled_override
                        != Some(rein_protocol::SettledOverride::Settled)
                });
            if used {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the message never arrived");
    });
    assert_eq!(finished.kept(12).await, WorktreeKept::Refused);
    finished.idle().await;
    assert!(finished.path.join("work").is_file());
}
