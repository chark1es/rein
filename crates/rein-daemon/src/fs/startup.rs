//! Workspace access and Git hints at startup. Never block a Tokio worker
//! (including its shared blocking pool) on an unresponsive mount.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::FsService;
use crate::projects::ProjectService;
use crate::threads::ThreadManager;

const BUDGET: Duration = Duration::from_secs(3);
const WORKERS: usize = 8;
const MAX_STUCK: usize = 32;

type Facts = (Option<String>, bool);
type ExtraCheck = Box<dyn FnOnce(Option<&Path>, Instant) + Send + Sync>;
struct Answer {
    root: PathBuf,
    facts: Option<Facts>,
}

#[derive(Default)]
pub(crate) struct StartupPaths {
    // Only the daemon supplies projects and extra checkouts. A manager
    // opened on its own needs just the thread workspaces.
    pub(crate) folders: Option<Arc<crate::project_folders::ProjectFolderService>>,
    pub(crate) roots: HashSet<String>,
    extra: HashMap<String, Vec<ExtraCheck>>,
    workspaces: HashSet<String>,
    ready: HashMap<String, Answer>,
    running: HashMap<String, tokio::sync::oneshot::Receiver<Option<Answer>>>,
    // A sender dropped before the worker began does not mean the
    // filesystem answered. Startup cleanup must skip those paths too.
    unprobed: bool,
    deadline: Option<Instant>,
}

fn configured() -> impl Iterator<Item = String> {
    std::env::var("REIN_WORKSPACE_ROOTS")
        .unwrap_or_default()
        .split(':')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>()
        .into_iter()
}

impl StartupPaths {
    pub(crate) async fn with_projects(
        projects: &ProjectService,
        folders: Arc<crate::project_folders::ProjectFolderService>,
    ) -> Self {
        Self {
            folders: Some(folders),
            roots: projects
                .list()
                .await
                .into_iter()
                .map(|p| p.path)
                .chain(configured())
                .collect(),
            ..Self::default()
        }
    }

    /// An interrupted import or clone checks its project under the same
    /// deadline as the workspace. Only registered paths survive finish.
    pub(crate) fn also_check(&mut self, path: String, check: ExtraCheck) {
        self.roots.insert(path.clone());
        self.extra.entry(path).or_default().push(check);
    }

    pub(crate) fn deadline(&self) -> Instant {
        self.deadline.unwrap_or_else(Instant::now)
    }

    pub(crate) async fn probe(
        &mut self,
        workspaces: impl Iterator<Item = String>,
    ) -> HashMap<String, Facts> {
        self.workspaces.extend(workspaces.filter(|p| !p.is_empty()));
        self.roots.extend(self.workspaces.iter().cloned());
        self.deadline = Some(Instant::now() + BUDGET);
        self.check(BUDGET, Self::inspect).await;
        self.ready
            .iter()
            .filter_map(|(path, answer)| Some((path.clone(), answer.facts.clone()?)))
            .collect()
    }

    fn inspect(path: &Path, git: bool) -> Option<Answer> {
        let root = FsService::check_root(path).ok()?;
        let facts = git.then(|| super::git::branch_and_linked(path));
        Some(Answer { root, facts })
    }

    fn collect(&mut self) {
        self.running.retain(|path, rx| match rx.try_recv() {
            Ok(Some(answer)) => {
                self.ready.insert(path.clone(), answer);
                false
            }
            Ok(None) => false,
            Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                self.unprobed = true;
                false
            }
            Err(tokio::sync::oneshot::error::TryRecvError::Empty) => true,
        });
    }

    /// A pending create can be inside any checkout, including one reached
    /// by a different spelling or through a symlink. Never probe it again
    /// during the same startup while the first pass is still outstanding.
    pub(crate) fn cleanup_deferred(&self) -> bool {
        self.unprobed || !self.running.is_empty()
    }

    // Keep late replies for the next pass. The receiver doubles as a
    // per-path reservation. Even eight stuck syscalls leave room to probe
    // other paths later, without creating a thread per folder.
    async fn check(&mut self, wait: Duration, inspect: fn(&Path, bool) -> Option<Answer>) {
        self.collect();
        let deadline = Instant::now() + wait;
        let slots = MAX_STUCK.saturating_sub(self.running.len());
        let mut work = VecDeque::new();
        for path in &self.roots {
            if self.ready.contains_key(path) || self.running.contains_key(path) {
                continue;
            }
            let (send, rx) = tokio::sync::oneshot::channel();
            self.running.insert(path.clone(), rx);
            work.push_back((
                path.clone(),
                self.workspaces.contains(path),
                send,
                self.extra.remove(path),
            ));
        }
        let workers = slots.min(WORKERS).min(work.len());
        if workers == 0 {
            drop(work);
            self.collect();
            return;
        }
        let work = Arc::new(Mutex::new(work));
        let (done, mut finished) = tokio::sync::mpsc::channel(workers);
        for _ in 0..workers {
            let work = work.clone();
            let done = done.clone();
            let _ = std::thread::Builder::new()
                .name("workspace-startup".into())
                .spawn(move || {
                    while Instant::now() < deadline {
                        let Some((path, git, send, extra)) =
                            work.lock().unwrap_or_else(|e| e.into_inner()).pop_front()
                        else {
                            break;
                        };
                        if !send.is_closed() {
                            let answer = inspect(Path::new(&path), git);
                            for check in extra.into_iter().flatten() {
                                if Instant::now() >= deadline {
                                    break;
                                }
                                check(answer.as_ref().map(|a| a.root.as_path()), deadline);
                            }
                            let _ = send.send(answer);
                        }
                    }
                    let _ = done.try_send(());
                });
        }
        drop(done);
        let _ = tokio::time::timeout_at(deadline.into(), async {
            while finished.recv().await.is_some() {}
        })
        .await;
        work.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.collect();
    }

    async fn retain_current(&mut self, manager: &ThreadManager, projects: &ProjectService) {
        let mut current: HashSet<_> = manager.workspace_paths().await.into_iter().collect();
        current.extend(projects.list().await.into_iter().map(|p| p.path));
        current.extend(configured());
        self.retain_paths(&current);
    }

    fn retain_paths(&mut self, current: &HashSet<String>) {
        self.roots.retain(|p| current.contains(p));
        self.ready.retain(|p, _| self.roots.contains(p));
        self.running.retain(|p, _| self.roots.contains(p));
    }

    fn register(&mut self, fs: &FsService) -> HashMap<String, Facts> {
        let mut facts = HashMap::new();
        for (path, answer) in self.ready.drain() {
            if self.roots.remove(&path) {
                fs.register_root(answer.root);
                if let Some(git) = answer.facts {
                    facts.insert(path, git);
                }
            }
        }
        facts
    }

    pub(crate) async fn finish(
        mut self,
        manager: &Arc<ThreadManager>,
        projects: &Arc<ProjectService>,
        fs: &Arc<FsService>,
    ) {
        self.folders = None;
        self.retain_current(manager, projects).await;
        self.register(fs);
        if self.roots.is_empty() {
            return;
        }
        tracing::warn!(
            remaining = self.roots.len(),
            "workspace checks deferred until after startup"
        );
        let (manager, projects, fs) = (
            Arc::downgrade(manager),
            Arc::downgrade(projects),
            Arc::downgrade(fs),
        );
        tokio::spawn(async move {
            for delay in [10, 60].into_iter().chain(std::iter::repeat(300)) {
                tokio::time::sleep(Duration::from_secs(delay)).await;
                let (Some(manager), Some(projects), Some(fs)) =
                    (manager.upgrade(), projects.upgrade(), fs.upgrade())
                else {
                    break;
                };
                if manager.is_closing() {
                    break;
                }
                self.retain_current(&manager, &projects).await;
                if self.roots.is_empty() {
                    break;
                }
                self.check(BUDGET, Self::inspect).await;
                // Neither a late reply nor the pre-probe list grants access.
                self.retain_current(&manager, &projects).await;
                if manager.is_closing() {
                    break;
                }
                let facts = self.register(&fs);
                manager.publish_workspace_facts(&facts).await;
                if self.roots.is_empty() {
                    break;
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[test]
    fn startup_cleanup_does_not_repeat_an_open_or_unattempted_probe() {
        let mut checks = StartupPaths::default();
        let (send, rx) = tokio::sync::oneshot::channel();
        checks.running.insert("offline".into(), rx);
        checks.collect();
        assert!(checks.cleanup_deferred());
        drop(send);
        checks.collect();
        assert!(checks.cleanup_deferred());
        let mut checked = StartupPaths::default();
        let (send, rx) = tokio::sync::oneshot::channel();
        checked.running.insert("missing".into(), rx);
        assert!(send.send(None).is_ok());
        checked.collect();
        assert!(!checked.cleanup_deferred());
    }

    #[tokio::test]
    async fn pending_imports_share_the_workspace_deadline() {
        let mut checks = StartupPaths::default();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        for i in 0..WORKERS * 2 {
            let tx = tx.clone();
            checks.also_check(
                format!("pending-{i}"),
                Box::new(move |_, deadline| {
                    let _ = tx.send(deadline);
                }),
            );
        }
        drop(tx);
        checks.check(Duration::ZERO, StartupPaths::inspect).await;
        assert!(checks.extra.is_empty());
        assert!(matches!(
            rx.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)
        ));
    }

    #[tokio::test]
    async fn eight_blocked_mounts_leave_room_for_a_new_path_and_do_not_run_twice() {
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        static RELEASE: AtomicBool = AtomicBool::new(false);
        fn inspect(path: &Path, _: bool) -> Option<Answer> {
            if path != Path::new("healthy") {
                CALLS.fetch_add(1, Ordering::SeqCst);
                let until = Instant::now() + Duration::from_secs(5);
                while !RELEASE.load(Ordering::SeqCst) && Instant::now() < until {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            Some(Answer {
                root: path.to_owned(),
                facts: Some((Some("main".into()), true)),
            })
        }
        let mut checks = StartupPaths::default();
        checks.roots.extend((0..8).map(|n| format!("mount{n}")));
        checks.check(Duration::from_millis(300), inspect).await;
        assert_eq!(checks.running.len(), 8);
        checks.roots.insert("healthy".into());
        checks.check(Duration::from_millis(300), inspect).await;
        RELEASE.store(true, Ordering::SeqCst);
        assert!(checks.ready.contains_key("healthy"));
        assert_eq!(CALLS.load(Ordering::SeqCst), 8);
        // A project removed during the wait can no longer register a root.
        checks.retain_paths(&HashSet::from(["mount1".to_owned()]));
        tokio::time::timeout(Duration::from_secs(2), async {
            while !checks.running.is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
                checks.collect();
            }
        })
        .await
        .unwrap();
        let data = tempfile::tempdir().unwrap();
        let fs = FsService::new(data.path()).unwrap();
        let facts = checks.register(&fs);
        assert_eq!(fs.roots(), vec![PathBuf::from("mount1")]);
        assert_eq!(facts["mount1"], (Some("main".to_owned()), true));
    }
}
