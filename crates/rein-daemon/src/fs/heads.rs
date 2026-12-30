//! Invalidate explicit Git status readers on a terminal checkout. The
//! workspace watcher deliberately skips .git; a linked checkout's HEAD
//! can also live entirely outside its workspace.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use notify::{EventKind, RecursiveMode, Watcher};
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::worktrees::git;

type Updates = broadcast::Sender<(u64, String)>;

#[derive(Default)]
pub(crate) struct Heads(Mutex<HashMap<PathBuf, Weak<Watch>>>);

struct Watch {
    workspaces: Mutex<HashMap<String, Weak<Lease>>>,
    // Dropping the final interested workspace ends the task, even while idle.
    _keep: oneshot::Sender<()>,
}

pub(crate) struct Lease {
    _watch: Arc<Watch>,
}

impl Heads {
    // Called only on the blocking pool. Concurrent registrations may both
    // start watching, but only one ever forwards events for this directory.
    fn subscribe(&self, workspace: String, updates: Updates) -> Option<Arc<Lease>> {
        let head = git::run_path_with_timeout(
            Path::new(&workspace),
            ["rev-parse", "--path-format=absolute", "--git-path", "HEAD"],
            git::observation_timeout(),
        )
        .ok()?;
        if !head.is_absolute() {
            return None;
        }
        let existing = self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&head)
            .and_then(Weak::upgrade);
        let watch = match existing {
            Some(watch) => watch,
            None => {
                let candidate = start(&head, updates)?;
                let mut all = self.0.lock().unwrap_or_else(|e| e.into_inner());
                all.retain(|_, watch| watch.strong_count() > 0);
                if let Some(watch) = all.get(&head).and_then(Weak::upgrade) {
                    watch
                } else {
                    all.insert(head, Arc::downgrade(&candidate));
                    candidate
                }
            }
        };
        let mut paths = watch.workspaces.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(lease) = paths.get(&workspace).and_then(Weak::upgrade) {
            return Some(lease);
        }
        paths.retain(|_, lease| lease.strong_count() > 0);
        let lease = Arc::new(Lease {
            _watch: watch.clone(),
        });
        paths.insert(workspace, Arc::downgrade(&lease));
        Some(lease)
    }
}

impl super::FsService {
    pub(crate) async fn watch_head(self: &Arc<Self>, workspace: String) -> Option<Arc<Lease>> {
        let fs = self.clone();
        let setup = crate::git_actions::reads::admitted(true, move || {
            fs.heads.subscribe(workspace, fs.git_changes.clone())
        })
        .await;
        tokio::task::spawn_blocking(setup).await.ok().flatten()
    }
}

fn start(head: &Path, updates: Updates) -> Option<Arc<Watch>> {
    let (signal, mut changes) = mpsc::channel(1);
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        let Ok(event) = event else { return };
        // Reading HEAD or probing a held lock must not trigger another read.
        if matches!(event.kind, EventKind::Access(_)) {
            return;
        }
        let unlock = matches!(
            event.kind,
            EventKind::Remove(_) | EventKind::Modify(notify::event::ModifyKind::Name(_))
        );
        if event
            .paths
            .iter()
            .any(|path| path.ends_with("HEAD") || (unlock && path.ends_with("index.lock")))
        {
            let _ = signal.try_send(());
        }
    })
    .ok()?;
    let directory = head.parent()?;
    watcher.watch(directory, RecursiveMode::NonRecursive).ok()?;
    // A commit on an attached branch can update only logs/HEAD after a
    // slow hook. Watch its parent through replacements, when logs exist.
    let _ = watcher.watch(&directory.join("logs"), RecursiveMode::NonRecursive);
    let (keep, mut closed) = oneshot::channel();
    let watch = Arc::new(Watch {
        workspaces: Mutex::default(),
        _keep: keep,
    });
    let weak = Arc::downgrade(&watch);
    let head = head.to_owned();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                biased;
                _ = &mut closed => break,
                change = changes.recv() => if change.is_none() { break; },
            }
            // A checkout may replace HEAD through a sequence of writes and
            // renames. Let them settle and retry a temporarily unreadable HEAD.
            for delay in [100, 200, 400] {
                tokio::time::sleep(Duration::from_millis(delay)).await;
                let _ = changes.try_recv();
                let path = head.clone();
                if tokio::task::spawn_blocking(move || git::read_head(&path))
                    .await
                    .is_ok_and(|value| !matches!(value, git::Head::Unknown))
                {
                    break;
                }
            }
            let Some(watch) = weak.upgrade() else {
                break;
            };
            let paths = watch.workspaces.lock().unwrap_or_else(|e| e.into_inner());
            for (workspace, lease) in paths.iter() {
                if lease.strong_count() > 0 {
                    let _ = updates.send((u64::MAX, workspace.clone()));
                }
            }
        }
        // Stopping the backend may join its OS thread.
        let _ = tokio::task::spawn_blocking(move || drop(watcher)).await;
    });
    Some(watch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_reflog_write_alone_invalidates_head_diffs() {
        let dir = tempfile::tempdir().unwrap();
        let git_dir = dir.path().join(".git");
        let logs = git_dir.join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::create_dir(git_dir.join("objects")).unwrap();
        std::fs::create_dir(git_dir.join("refs")).unwrap();
        let root = dir.path().display().to_string();
        let (updates, mut rx) = broadcast::channel(1);
        let heads = Heads::default();
        let _lease = heads.subscribe(root.clone(), updates).unwrap();
        std::fs::write(logs.join("HEAD"), "reflog entry\n").unwrap();
        let update = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(update, (u64::MAX, root));
    }

    #[tokio::test]
    async fn linked_checkout_switch_notifies_both_readers_and_releases_the_last_watch() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("main");
        let linked = dir.path().join("linked");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |at: &Path, args: &[&str]| {
            let output = git::command(at).args(args).output().unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&repo, &["init", "-b", "main"]);
        git(
            &repo,
            &[
                "-c",
                "user.name=rein",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "--no-gpg-sign",
                "--allow-empty",
                "-m",
                "initial",
            ],
        );
        git(
            &repo,
            &["worktree", "add", "-b", "linked", linked.to_str().unwrap()],
        );
        git(&repo, &["branch", "same-tip"]);
        let root = linked.display().to_string();
        let heads = Heads::default();
        let (updates, mut one) = broadcast::channel(8);
        let mut two = updates.subscribe();
        let first = heads.subscribe(root.clone(), updates.clone()).unwrap();
        let second = heads.subscribe(root.clone(), updates.clone()).unwrap();
        let _main = heads
            .subscribe(repo.display().to_string(), updates)
            .unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        let weak = Arc::downgrade(&first._watch);
        git(&linked, &["switch", "same-tip"]);
        for rx in [&mut one, &mut two] {
            let (_, changed) = tokio::time::timeout(Duration::from_secs(10), rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(changed, root);
        }
        drop(first);
        assert!(weak.upgrade().is_some());
        drop(second);
        assert!(weak.upgrade().is_none());
    }
}
