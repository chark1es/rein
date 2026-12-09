//! Recursive filesystem watching with `notify`.
//!
//! One watcher runs per workspace root while anyone watches it, and fans
//! changes out through one broadcast channel; each connection filters what it
//! asked for (`FsWatch`). Events are hints, not truth: the UI re-reads the file
//! or directory it cares about and keeps its own etag, so a missed or
//! duplicated event cannot corrupt state.
//!
//! Every `FsWatch` holds a [`WatchLease`] for its root. The connection drops it
//! on `FsUnwatch`, on a replacing `FsWatch` and when it closes; the last lease
//! stops the watcher and its thread (ADR-123). Before that, a watcher started
//! for any workspace ever opened lived as long as the daemon.
//!
//! `.git`, `node_modules` and a Rust `target` (one with a `Cargo.toml` beside
//! it) are left out (ADR-123): a fetch, an install or a build writes thousands
//! of files there and none of them are edits the person made. A `target`
//! folder in any other project is watched like any other. On Linux, where a recursive watch costs one inotify
//! watch per directory, those trees are not watched at all; elsewhere one
//! recursive handle covers the root and their events are dropped before they
//! are sent on.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak, mpsc};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use rein_protocol::FsChangeKind;

use super::paths::FsError;

/// Directory names whose contents are never watched or reported.
const IGNORED_DIRS: [&str; 2] = [".git", "node_modules"];

/// Whether the entry `name` inside `parent` is left out of watching: an
/// [`IGNORED_DIRS`] name anywhere, or `target` beside a `Cargo.toml`.
fn ignored(parent: &Path, name: &OsStr) -> bool {
    IGNORED_DIRS
        .iter()
        .any(|ignored| name == OsStr::new(ignored))
        || (name == OsStr::new("target") && parent.join("Cargo.toml").is_file())
}

/// Whether `relative` (below `root`) lies in an ignored folder.
fn ignored_path(root: &Path, relative: &Path) -> bool {
    let mut parent = root.to_path_buf();
    for part in relative.components() {
        let name = part.as_os_str();
        if ignored(&parent, name) {
            return true;
        }
        parent.push(name);
    }
    false
}

/// One change the watcher observed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FsChange {
    /// Canonical workspace root.
    pub workspace: PathBuf,
    /// Workspace-relative path with `/` separators.
    pub path: String,
    /// What happened.
    pub change: FsChangeKind,
}

/// A running watcher for one root and how many leases hold it.
struct Root {
    /// Held so it keeps running; the forwarding thread has a weak handle.
    _watcher: Arc<Mutex<RecommendedWatcher>>,
    leases: usize,
}

type Roots = Arc<Mutex<HashMap<PathBuf, Root>>>;

/// Owns one recursive watcher per watched workspace and fans events out.
pub struct WatcherHub {
    sender: tokio::sync::broadcast::Sender<FsChange>,
    roots: Roots,
}

/// Keeps a root's watcher running; the last one dropped stops it.
#[must_use = "the watcher stops when the lease is dropped"]
pub struct WatchLease {
    roots: Weak<Mutex<HashMap<PathBuf, Root>>>,
    root: PathBuf,
}

impl Drop for WatchLease {
    fn drop(&mut self) {
        let Some(roots) = self.roots.upgrade() else {
            return;
        };
        let stopped = {
            let mut roots = roots
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let Some(entry) = roots.get_mut(&self.root) else {
                return;
            };
            entry.leases = entry.leases.saturating_sub(1);
            if entry.leases > 0 {
                return;
            }
            roots.remove(&self.root)
        };
        // Dropped outside the map lock: stopping a watcher waits on its
        // backend's thread.
        drop(stopped);
    }
}

impl WatcherHub {
    /// Creates the hub with a bounded broadcast channel.
    pub fn new() -> Result<Self, FsError> {
        let (sender, _) = tokio::sync::broadcast::channel(1_024);
        Ok(Self {
            sender,
            roots: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    /// Subscribes to every workspace's changes.
    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<FsChange> {
        self.sender.subscribe()
    }

    /// How many roots are being watched right now.
    pub fn watched_roots(&self) -> usize {
        self.roots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    /// Starts a recursive watcher for `root` unless one is already running,
    /// and returns a lease that keeps it running.
    pub fn ensure(&self, root: &Path) -> Result<WatchLease, FsError> {
        let mut roots = self
            .roots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let lease = WatchLease {
            roots: Arc::downgrade(&self.roots),
            root: root.to_path_buf(),
        };
        if let Some(entry) = roots.get_mut(root) {
            entry.leases += 1;
            return Ok(lease);
        }
        let sender = self.sender.clone();
        let workspace = root.to_path_buf();
        let callback_root = workspace.clone();
        let (events_tx, events_rx) = mpsc::channel::<notify::Result<Event>>();
        let mut watcher = notify::recommended_watcher(move |event| {
            // `notify`'s callback is synchronous; forwarding through a channel
            // keeps slow consumers off the inotify thread. The sender lives in
            // the watcher, so dropping the watcher ends the thread below.
            let _ = events_tx.send(event);
        })
        .map_err(|error| FsError::Io(format!("start watcher: {error}")))?;
        watch_root(&mut watcher, &workspace)
            .map_err(|error| FsError::Io(format!("watch {}: {error}", workspace.display())))?;
        let watcher = Arc::new(Mutex::new(watcher));
        // Weak: the thread must not keep the watcher (and so itself) alive
        // after the last lease is gone.
        let thread_watcher = Arc::downgrade(&watcher);

        std::thread::Builder::new()
            .name("rein-fswatch".into())
            .spawn(move || {
                for result in events_rx {
                    let Ok(event) = result else { continue };
                    follow_new_dirs(&thread_watcher, &callback_root, &event);
                    for change in translate(&callback_root, &event) {
                        // A send error only means nobody is watching yet.
                        let _ = sender.send(change);
                    }
                }
            })
            .map_err(|error| FsError::Io(format!("spawn watcher: {error}")))?;

        roots.insert(
            root.to_path_buf(),
            Root {
                _watcher: watcher,
                leases: 1,
            },
        );
        Ok(lease)
    }
}

/// Watches `root` and everything below it except the ignored directories.
#[cfg(target_os = "linux")]
fn watch_root(watcher: &mut RecommendedWatcher, root: &Path) -> notify::Result<()> {
    watcher.watch(root, RecursiveMode::NonRecursive)?;
    watch_children(watcher, root);
    Ok(())
}

/// Watches `root` and everything below it; ignored directories are filtered
/// when their events arrive (one recursive handle costs the same either way).
#[cfg(not(target_os = "linux"))]
fn watch_root(watcher: &mut RecommendedWatcher, root: &Path) -> notify::Result<()> {
    watcher.watch(root, RecursiveMode::Recursive)
}

/// Adds one non-recursive inotify watch per directory below `dir`, skipping
/// the ignored trees and never following a symlink. Returns how many
/// directories were added. A directory that vanished or that the watch
/// limit refuses is skipped: events are hints, and the rest still work.
#[cfg(target_os = "linux")]
fn watch_children(watcher: &mut RecommendedWatcher, dir: &Path) -> usize {
    let mut added = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
            if !is_dir || ignored(&dir, &entry.file_name()) {
                continue;
            }
            let path = entry.path();
            match watcher.watch(&path, RecursiveMode::NonRecursive) {
                Ok(()) => {
                    added += 1;
                    stack.push(path);
                }
                Err(error) => {
                    tracing::debug!(%error, path = %path.display(), "a directory could not be watched");
                }
            }
        }
    }
    added
}

/// Starts watching a directory that appeared below the root (created or
/// moved in), and its subdirectories.
#[cfg(target_os = "linux")]
fn follow_new_dirs(watcher: &Weak<Mutex<RecommendedWatcher>>, root: &Path, event: &Event) {
    let appeared = matches!(
        event.kind,
        EventKind::Create(_) | EventKind::Modify(notify::event::ModifyKind::Name(_))
    );
    if !appeared {
        return;
    }
    for path in &event.paths {
        let Ok(relative) = path.strip_prefix(root) else {
            continue;
        };
        if relative.as_os_str().is_empty()
            || ignored_path(root, relative)
            || !std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
        {
            continue;
        }
        let Some(watcher) = watcher.upgrade() else {
            return;
        };
        let mut watcher = watcher
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if watcher.watch(path, RecursiveMode::NonRecursive).is_ok() {
            watch_children(&mut watcher, path);
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn follow_new_dirs(_watcher: &Weak<Mutex<RecommendedWatcher>>, _root: &Path, _event: &Event) {}

fn translate(root: &Path, event: &Event) -> Vec<FsChange> {
    let mut changes = Vec::new();
    let kind = match event.kind {
        EventKind::Create(_) => FsChangeKind::Created,
        EventKind::Modify(notify::event::ModifyKind::Name(_)) => FsChangeKind::Renamed,
        EventKind::Modify(_) => FsChangeKind::Modified,
        EventKind::Remove(_) => FsChangeKind::Deleted,
        EventKind::Access(_) | EventKind::Other | EventKind::Any => return changes,
    };
    for (index, path) in event.paths.iter().enumerate() {
        let Ok(relative) = path.strip_prefix(root) else {
            continue;
        };
        let rel = relative
            .components()
            .map(|component| component.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        if rel.is_empty() || ignored_path(root, relative) {
            continue;
        }
        // A rename carries both paths: the first is gone, the last appeared.
        let change = if kind == FsChangeKind::Renamed {
            if index + 1 == event.paths.len() {
                FsChangeKind::Renamed
            } else {
                FsChangeKind::Deleted
            }
        } else {
            kind
        };
        changes.push(FsChange {
            workspace: root.to_path_buf(),
            path: rel,
            change,
        });
    }
    changes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_internals_and_outside_paths_are_ignored() {
        let root = Path::new("/repo");
        let event = Event {
            kind: EventKind::Modify(notify::event::ModifyKind::Any),
            paths: vec![
                root.join(".git").join("index"),
                PathBuf::from("/elsewhere/secret"),
                root.join("src").join("main.rs"),
            ],
            attrs: Default::default(),
        };
        let changes = translate(root, &event);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].path, "src/main.rs");
        assert_eq!(changes[0].change, FsChangeKind::Modified);
    }

    #[test]
    fn build_and_dependency_trees_are_ignored_at_any_depth() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("crates").join("core")).unwrap();
        std::fs::write(root.join("crates").join("core").join("Cargo.toml"), "").unwrap();
        let event = Event {
            kind: EventKind::Create(notify::event::CreateKind::File),
            paths: vec![
                root.join("node_modules").join("left-pad").join("index.js"),
                root.join("crates")
                    .join("core")
                    .join("target")
                    .join("debug"),
                root.join("web").join(".git").join("HEAD"),
                root.join("targets.md"),
                // No Cargo.toml beside it: an ordinary folder.
                root.join("site").join("target").join("index.html"),
            ],
            attrs: Default::default(),
        };
        let changes = translate(root, &event);
        let paths: Vec<&str> = changes.iter().map(|change| change.path.as_str()).collect();
        assert_eq!(paths, vec!["targets.md", "site/target/index.html"]);
    }

    #[test]
    fn the_last_lease_stops_the_watcher() {
        let dir = tempfile::tempdir().expect("tempdir");
        let hub = WatcherHub::new().expect("hub");
        let first = hub.ensure(dir.path()).expect("watch");
        let second = hub.ensure(dir.path()).expect("watch again");
        assert_eq!(hub.watched_roots(), 1, "one watcher per root");
        drop(first);
        assert_eq!(hub.watched_roots(), 1, "a lease still holds it");
        drop(second);
        assert_eq!(hub.watched_roots(), 0, "the last lease stopped it");
    }

    #[tokio::test]
    async fn an_aborted_forwarding_task_releases_its_lease() {
        // A connection's FsUnwatch, a replacing FsWatch and its close all
        // abort the task that holds the lease.
        let dir = tempfile::tempdir().expect("tempdir");
        let hub = WatcherHub::new().expect("hub");
        let lease = hub.ensure(dir.path()).expect("watch");
        let task = tokio::spawn(async move {
            let _lease = lease;
            std::future::pending::<()>().await;
        });
        tokio::task::yield_now().await;
        assert_eq!(hub.watched_roots(), 1);
        task.abort();
        let _ = task.await;
        assert_eq!(hub.watched_roots(), 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_skips_ignored_trees_when_adding_watches() {
        let dir = tempfile::tempdir().expect("tempdir");
        for path in [
            "src/app",
            "node_modules/a/b/c",
            "target/debug/deps",
            ".git/objects",
            "docs/target",
        ] {
            std::fs::create_dir_all(dir.path().join(path)).expect("mkdir");
        }
        std::fs::write(dir.path().join("Cargo.toml"), "").expect("manifest");
        let mut watcher = notify::recommended_watcher(|_| {}).expect("watcher");
        assert_eq!(
            watch_children(&mut watcher, dir.path()),
            4,
            "src, src/app, docs and docs/target are watched"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_follows_a_directory_created_after_the_watch_started() {
        let dir = tempfile::tempdir().expect("tempdir");
        let hub = WatcherHub::new().expect("hub");
        let mut changes = hub.subscribe();
        let _lease = hub.ensure(dir.path()).expect("watch");
        std::fs::create_dir(dir.path().join("fresh")).expect("mkdir");
        // The new directory is watched once its creation is seen; wait for it.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            match changes.try_recv() {
                Ok(change) if change.path == "fresh" => break,
                Ok(_) | Err(tokio::sync::broadcast::error::TryRecvError::Empty) => {}
                Err(error) => panic!("watch channel failed: {error}"),
            }
            assert!(std::time::Instant::now() < deadline, "no event for fresh");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let nested = dir.path().join("fresh").join("file.txt");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            // Rewritten until seen: the watch on `fresh` is added by the
            // forwarding thread right after the creation event.
            std::fs::write(&nested, "x").expect("write");
            std::thread::sleep(std::time::Duration::from_millis(50));
            let mut seen = false;
            while let Ok(change) = changes.try_recv() {
                seen |= change.path == "fresh/file.txt";
            }
            if seen {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "no event inside fresh"
            );
        }
    }
}
