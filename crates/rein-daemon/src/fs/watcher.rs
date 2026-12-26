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
//! watch per directory, those trees are not watched at all, and neither are
//! folders the repository ignores (`.gitignore`, `.git/info/exclude`, the
//! global excludes: `dist/`, `.venv/`, `build/`; ADR-209). Elsewhere one
//! recursive handle covers the root and events from the fixed trees are
//! dropped before they are sent on.
//!
//! Adding the inotify watches walks the whole tree, so it happens outside the
//! map lock: a root being set up holds a placeholder. Other roots and dropped
//! leases never wait for the walk; another watch of the same root waits for
//! its outcome outside the lock, so a failed setup fails it too instead of
//! leaving a watch that never hears anything (ADR-209).
//!
//! A connection gathers what it receives into batches ([`next_batch`]): one
//! event per ~100 ms with each path once, and a `rescan` flag when the
//! channel overflowed and changes were lost.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, Weak, mpsc};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use rein_protocol::FsChangeKind;

use super::paths::FsError;

/// Directory names whose contents are never watched or reported. The
/// worktree trash holds checkouts on their way out (ADR-208).
const IGNORED_DIRS: [&str; 3] = [".git", "node_modules", crate::worktrees::trash::TRASH_DIR];

/// Whether the entry `name` inside `parent` is left out of watching: an
/// [`IGNORED_DIRS`] name anywhere, or `target` beside a `Cargo.toml`.
pub(super) fn ignored(parent: &Path, name: &OsStr) -> bool {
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

/// The outcome of one root's setup, which leases taken on its placeholder
/// wait for.
#[derive(Default)]
struct Setup {
    outcome: Mutex<Option<Result<(), String>>>,
    finished: Condvar,
}

impl Setup {
    fn finish(&self, outcome: Result<(), String>) {
        *self
            .outcome
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(outcome);
        self.finished.notify_all();
    }

    fn wait(&self) -> Result<(), String> {
        let mut outcome = self
            .outcome
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            if let Some(outcome) = outcome.as_ref() {
                return outcome.clone();
            }
            outcome = self
                .finished
                .wait(outcome)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }
}

/// A running watcher for one root and how many leases hold it.
struct Root {
    /// Held so it keeps running; the forwarding thread has a weak handle.
    /// `None` while the first lease is still adding the watches.
    _watcher: Option<Arc<Mutex<RecommendedWatcher>>>,
    leases: usize,
    /// Tells this entry from a later one for the same path: a lease counts
    /// only on the entry it was taken from, so a lease left over from a
    /// setup that failed never releases a newer watcher.
    generation: u64,
    /// Finished once the first lease's setup succeeds or fails.
    setup: Arc<Setup>,
}

type Roots = Arc<Mutex<HashMap<PathBuf, Root>>>;

/// Owns one recursive watcher per watched workspace and fans events out.
pub struct WatcherHub {
    sender: tokio::sync::broadcast::Sender<FsChange>,
    roots: Roots,
    generations: std::sync::atomic::AtomicU64,
}

/// Keeps a root's watcher running; the last one dropped stops it.
#[must_use = "the watcher stops when the lease is dropped"]
pub struct WatchLease {
    roots: Weak<Mutex<HashMap<PathBuf, Root>>>,
    root: PathBuf,
    generation: u64,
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
            let Some(entry) = roots
                .get_mut(&self.root)
                .filter(|entry| entry.generation == self.generation)
            else {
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
            generations: std::sync::atomic::AtomicU64::new(0),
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
    ///
    /// The first lease sets the watcher up without holding the map lock (on
    /// Linux that walks the tree). Another `ensure` for the same root counts
    /// a lease on the placeholder, then waits for the setup's outcome without
    /// the lock: it fails if the setup failed. A dropped lease never waits.
    /// Callers run this on the blocking pool.
    pub fn ensure(&self, root: &Path) -> Result<WatchLease, FsError> {
        self.ensure_with(root, start_watcher)
    }

    /// [`Self::ensure`] with the setup step passed in, so tests can make it
    /// fail or panic.
    fn ensure_with(
        &self,
        root: &Path,
        start: impl FnOnce(
            tokio::sync::broadcast::Sender<FsChange>,
            &Path,
        ) -> Result<Arc<Mutex<RecommendedWatcher>>, FsError>,
    ) -> Result<WatchLease, FsError> {
        let lease = |generation| WatchLease {
            roots: Arc::downgrade(&self.roots),
            root: root.to_path_buf(),
            generation,
        };
        let (generation, setup) = {
            let mut roots = self.lock_roots();
            if let Some(entry) = roots.get_mut(root) {
                entry.leases += 1;
                let joined = lease(entry.generation);
                let setup = Arc::clone(&entry.setup);
                drop(roots);
                return match setup.wait() {
                    Ok(()) => Ok(joined),
                    Err(error) => {
                        // The failed entry is gone, so this lease's drop
                        // releases nothing.
                        drop(joined);
                        Err(FsError::Io(error))
                    }
                };
            }
            let generation = self
                .generations
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let setup = Arc::<Setup>::default();
            roots.insert(
                root.to_path_buf(),
                Root {
                    _watcher: None,
                    leases: 1,
                    generation,
                    setup: Arc::clone(&setup),
                },
            );
            (generation, setup)
        };
        // This lease is counted on the placeholder, so the entry stays until
        // the watcher is attached or the setup fails. If the setup panics,
        // the guard takes the placeholder away and fails the leases waiting
        // on it, so the next `ensure` starts over instead of waiting forever.
        let guard = SetupGuard {
            roots: &self.roots,
            root,
            generation,
            setup: &setup,
        };
        let started = start(self.sender.clone(), root);
        std::mem::forget(guard);
        let mut roots = self.lock_roots();
        let current = roots
            .get_mut(root)
            .filter(|entry| entry.generation == generation);
        match (started, current) {
            (Ok(watcher), Some(entry)) => {
                entry._watcher = Some(watcher);
                entry.setup.finish(Ok(()));
                Ok(lease(generation))
            }
            (Ok(watcher), None) => {
                // Unreachable while this lease holds the placeholder; if the
                // entry is gone anyway, nobody keeps the watcher, so fail
                // this call and any waiting on it.
                drop(roots);
                drop(watcher);
                let error = "watcher stopped during setup".to_string();
                setup.finish(Err(error.clone()));
                Err(FsError::Io(error))
            }
            (Err(error), current) => {
                // Leases waiting on the placeholder fail with this setup; the
                // next `ensure` sets the root up again.
                if current.is_some()
                    && let Some(entry) = roots.remove(root)
                {
                    entry.setup.finish(Err(error.to_string()));
                }
                Err(error)
            }
        }
    }

    fn lock_roots(&self) -> std::sync::MutexGuard<'_, HashMap<PathBuf, Root>> {
        self.roots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Undoes a root's placeholder when its setup unwinds; forgotten once the
/// setup returns.
struct SetupGuard<'a> {
    roots: &'a Roots,
    root: &'a Path,
    generation: u64,
    setup: &'a Setup,
}

impl Drop for SetupGuard<'_> {
    fn drop(&mut self) {
        let removed = {
            let mut roots = self
                .roots
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let matches = roots
                .get(self.root)
                .is_some_and(|entry| entry.generation == self.generation);
            if matches {
                roots.remove(self.root)
            } else {
                None
            }
        };
        drop(removed);
        self.setup.finish(Err("watcher setup panicked".to_string()));
    }
}

/// Creates the watcher for `root`, adds its watches and starts the thread
/// that forwards its events to `sender`.
fn start_watcher(
    sender: tokio::sync::broadcast::Sender<FsChange>,
    root: &Path,
) -> Result<Arc<Mutex<RecommendedWatcher>>, FsError> {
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
    Ok(watcher)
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

/// The directories below `dir` worth watching: never an ignored tree or a
/// folder the repository ignores, never through a symlink. `dir` itself is
/// not included.
#[cfg(target_os = "linux")]
fn watched_dirs(dir: &Path) -> impl Iterator<Item = PathBuf> {
    ignore::WalkBuilder::new(dir)
        .hidden(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .parents(true)
        .ignore(false)
        .follow_links(false)
        .filter_entry(|entry| {
            let is_dir = entry.file_type().is_some_and(|kind| kind.is_dir());
            is_dir
                && entry
                    .path()
                    .parent()
                    .is_none_or(|parent| !ignored(parent, entry.file_name()))
        })
        .build()
        .flatten()
        .filter(|entry| entry.depth() > 0)
        .map(ignore::DirEntry::into_path)
}

/// Whether the repository ignores the directory `dir` (its `.gitignore`s,
/// `.git/info/exclude` and the global excludes), asked of its parent's
/// listing so the rules match the initial walk's.
#[cfg(target_os = "linux")]
fn repository_ignores(dir: &Path) -> bool {
    let Some(parent) = dir.parent() else {
        return false;
    };
    !ignore::WalkBuilder::new(parent)
        .hidden(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .parents(true)
        .ignore(false)
        .max_depth(Some(1))
        .build()
        .flatten()
        .any(|entry| entry.depth() == 1 && entry.path() == dir)
}

/// Adds one non-recursive inotify watch per directory below `dir` (see
/// [`watched_dirs`]). Returns how many directories were added. A directory
/// that vanished or that the watch limit refuses is skipped: events are
/// hints, and the rest still work.
#[cfg(target_os = "linux")]
fn watch_children(watcher: &mut RecommendedWatcher, dir: &Path) -> usize {
    let mut added = 0;
    for path in watched_dirs(dir) {
        match watcher.watch(&path, RecursiveMode::NonRecursive) {
            Ok(()) => added += 1,
            Err(error) => {
                tracing::debug!(%error, path = %path.display(), "a directory could not be watched");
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
            || repository_ignores(path)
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

/// How long a connection gathers changes before sending them (ADR-209).
pub const BATCH_WINDOW: std::time::Duration = std::time::Duration::from_millis(100);

/// The most paths one batch carries. A burst past it (a branch switch, a
/// build into a watched folder) is sent as a rescan instead: the client
/// re-reads what it shows either way, and one frame stays small.
pub const BATCH_MAX_PATHS: usize = 1_000;

/// Changes gathered for one `fs_changed_batch` event.
#[derive(Debug, Default)]
pub struct ChangeBatch {
    /// Each changed path once, in the order first seen, with its last change.
    pub changes: Vec<rein_protocol::FsChange>,
    /// Some changes were lost: the channel overflowed or the batch was full.
    pub rescan: bool,
    index: HashMap<String, usize>,
}

impl ChangeBatch {
    fn add(&mut self, path: String, change: FsChangeKind) {
        if let Some(&at) = self.index.get(&path) {
            let entry = &mut self.changes[at].change;
            // A write right after a creation or a move is still news of the
            // new path; anything else replaces what came before.
            *entry = match (*entry, change) {
                (FsChangeKind::Created | FsChangeKind::Renamed, FsChangeKind::Modified) => *entry,
                (_, change) => change,
            };
            return;
        }
        if self.changes.len() >= BATCH_MAX_PATHS {
            self.rescan = true;
            return;
        }
        self.index.insert(path.clone(), self.changes.len());
        self.changes.push(rein_protocol::FsChange { path, change });
    }

    fn is_empty(&self) -> bool {
        self.changes.is_empty() && !self.rescan
    }
}

/// Waits for the next change `accept` keeps, then gathers more for `window`
/// and returns them as one batch. A lagged receiver (the hub's channel
/// overflowed in a burst) marks the batch `rescan`, so the client learns that
/// it missed changes instead of staying stale. `None` once the hub is gone
/// and nothing is left to send.
pub async fn next_batch(
    rx: &mut tokio::sync::broadcast::Receiver<FsChange>,
    accept: impl Fn(&FsChange) -> bool,
    window: std::time::Duration,
) -> Option<ChangeBatch> {
    use tokio::sync::broadcast::error::RecvError;
    let mut batch = ChangeBatch::default();
    let take = |batch: &mut ChangeBatch, received: Result<FsChange, RecvError>| match received {
        Ok(change) => {
            if accept(&change) {
                batch.add(change.path, change.change);
            }
            true
        }
        Err(RecvError::Lagged(_)) => {
            batch.rescan = true;
            true
        }
        Err(RecvError::Closed) => false,
    };
    while batch.is_empty() {
        let received = rx.recv().await;
        if !take(&mut batch, received) {
            return None;
        }
    }
    let deadline = tokio::time::Instant::now() + window;
    loop {
        tokio::select! {
            () = tokio::time::sleep_until(deadline) => break,
            received = rx.recv() => {
                if !take(&mut batch, received) {
                    break;
                }
            }
        }
    }
    Some(batch)
}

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
                root.join(".rein-trash").join("0123").join("main.rs"),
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

    fn change(path: &str, change: FsChangeKind) -> FsChange {
        FsChange {
            workspace: PathBuf::from("/repo"),
            path: path.into(),
            change,
        }
    }

    #[tokio::test]
    async fn changes_are_gathered_into_one_batch_with_each_path_once() {
        let (tx, mut rx) = tokio::sync::broadcast::channel(64);
        tx.send(change("a.txt", FsChangeKind::Created)).unwrap();
        tx.send(change("a.txt", FsChangeKind::Modified)).unwrap();
        tx.send(change("b.txt", FsChangeKind::Modified)).unwrap();
        tx.send(change("b.txt", FsChangeKind::Deleted)).unwrap();
        tx.send(change("skip/me", FsChangeKind::Modified)).unwrap();
        let batch = next_batch(
            &mut rx,
            |change| !change.path.starts_with("skip/"),
            std::time::Duration::from_millis(20),
        )
        .await
        .expect("a batch");
        assert!(!batch.rescan);
        assert_eq!(
            batch.changes,
            vec![
                rein_protocol::FsChange {
                    path: "a.txt".into(),
                    change: FsChangeKind::Created,
                },
                rein_protocol::FsChange {
                    path: "b.txt".into(),
                    change: FsChangeKind::Deleted,
                },
            ]
        );
        drop(tx);
        assert!(
            next_batch(&mut rx, |_| true, std::time::Duration::from_millis(20))
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn a_receiver_that_fell_behind_asks_for_a_rescan() {
        let (tx, mut rx) = tokio::sync::broadcast::channel(4);
        for index in 0..10 {
            tx.send(change(&format!("f{index}"), FsChangeKind::Modified))
                .unwrap();
        }
        let batch = next_batch(&mut rx, |_| true, std::time::Duration::from_millis(20))
            .await
            .expect("a batch");
        assert!(batch.rescan, "lost changes are not silent");
        assert_eq!(batch.changes.len(), 4, "what was kept is still sent");
    }

    #[test]
    fn a_full_batch_asks_for_a_rescan_instead_of_growing() {
        let mut batch = ChangeBatch::default();
        for index in 0..BATCH_MAX_PATHS + 5 {
            batch.add(format!("f{index}"), FsChangeKind::Created);
        }
        assert_eq!(batch.changes.len(), BATCH_MAX_PATHS);
        assert!(batch.rescan);
    }

    #[test]
    fn a_failed_setup_leaves_no_entry_and_its_leases_count_on_nothing_later() {
        let dir = tempfile::tempdir().expect("tempdir");
        let hub = WatcherHub::new().expect("hub");
        let missing = dir.path().join("gone");
        assert!(hub.ensure(&missing).is_err());
        assert_eq!(hub.watched_roots(), 0, "a failed root is not kept");
        // An old lease from another generation never releases a newer root.
        let stale = WatchLease {
            roots: Arc::downgrade(&hub.roots),
            root: dir.path().to_path_buf(),
            generation: u64::MAX,
        };
        let live = hub.ensure(dir.path()).expect("watch");
        drop(stale);
        assert_eq!(hub.watched_roots(), 1, "the stale lease released nothing");
        drop(live);
        assert_eq!(hub.watched_roots(), 0);
    }

    /// What `ensure` leaves while the first lease adds the watches.
    fn placeholder(hub: &WatcherHub, root: &Path) -> Arc<Setup> {
        let setup = Arc::new(Setup::default());
        hub.lock_roots().insert(
            root.to_path_buf(),
            Root {
                _watcher: None,
                leases: 1,
                generation: 7,
                setup: Arc::clone(&setup),
            },
        );
        setup
    }

    #[test]
    fn a_lease_on_a_root_being_set_up_waits_for_it_without_the_lock() {
        let dir = tempfile::tempdir().expect("tempdir");
        let hub = WatcherHub::new().expect("hub");
        let setup = placeholder(&hub, dir.path());
        std::thread::scope(|scope| {
            let joiner = scope.spawn(|| hub.ensure(dir.path()));
            while hub.lock_roots()[dir.path()].leases < 2 {
                std::thread::yield_now();
            }
            // The map is free while the joiner waits.
            assert_eq!(hub.watched_roots(), 1);
            assert!(!joiner.is_finished(), "it waits for the setup");
            setup.finish(Ok(()));
            let joined = joiner.join().unwrap().expect("join the finished setup");
            drop(joined);
        });
        assert_eq!(hub.lock_roots()[dir.path()].leases, 1);
    }

    #[test]
    fn a_lease_on_a_root_whose_setup_fails_fails_too() {
        let dir = tempfile::tempdir().expect("tempdir");
        let hub = WatcherHub::new().expect("hub");
        let setup = placeholder(&hub, dir.path());
        std::thread::scope(|scope| {
            let joiner = scope.spawn(|| hub.ensure(dir.path()));
            while hub.lock_roots()[dir.path()].leases < 2 {
                std::thread::yield_now();
            }
            // What the first lease does when adding the watches fails.
            hub.lock_roots().remove(dir.path());
            setup.finish(Err("watch: gone".to_owned()));
            assert!(
                joiner.join().unwrap().is_err(),
                "no watch is acknowledged that would never hear anything"
            );
        });
        assert_eq!(hub.watched_roots(), 0);
        // The next watch sets the root up again.
        let lease = hub.ensure(dir.path()).expect("watch again");
        assert_eq!(hub.watched_roots(), 1);
        drop(lease);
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

    #[test]
    fn a_panicking_setup_fails_its_joiners_and_frees_the_root() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let hub = WatcherHub::new().expect("hub");
        let leases = || hub.lock_roots().get(root).map_or(0, |entry| entry.leases);
        let (release_tx, release_rx) = mpsc::channel::<()>();
        std::thread::scope(|scope| {
            let hub = &hub;
            let first = scope.spawn(move || {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    hub.ensure_with(root, |_, _| {
                        release_rx.recv().expect("release");
                        panic!("setup blew up");
                    })
                }))
            });
            while leases() != 1 {
                std::thread::yield_now();
            }
            let joiner = scope.spawn(|| hub.ensure(root));
            while leases() != 2 {
                std::thread::yield_now();
            }
            release_tx.send(()).expect("release");
            assert!(
                first.join().expect("first thread").is_err(),
                "setup panicked"
            );
            let joined = joiner.join().expect("joiner thread");
            match joined {
                Err(FsError::Io(message)) => assert!(message.contains("panicked"), "{message}"),
                Err(other) => panic!("unexpected error: {other:?}"),
                Ok(_) => panic!("the joiner must fail with the setup"),
            }
        });
        assert_eq!(hub.watched_roots(), 0, "the placeholder is gone");
        let _lease = hub.ensure(root).expect("a later watch starts over");
        assert_eq!(hub.watched_roots(), 1);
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
    fn linux_does_not_watch_folders_the_repository_ignores() {
        let dir = tempfile::tempdir().expect("tempdir");
        // `.gitignore` applies inside a repository.
        std::fs::create_dir_all(dir.path().join(".git")).expect("git dir");
        std::fs::write(dir.path().join(".gitignore"), "dist/\n.venv/\n").expect("ignore");
        for path in ["src/app", "dist/assets", ".venv/lib", "web/dist"] {
            std::fs::create_dir_all(dir.path().join(path)).expect("mkdir");
        }
        let mut found: Vec<String> = watched_dirs(dir.path())
            .map(|path| {
                path.strip_prefix(dir.path())
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        found.sort();
        assert_eq!(found, vec!["src", "src/app", "web"]);
        assert!(repository_ignores(&dir.path().join("dist")));
        assert!(repository_ignores(&dir.path().join("web").join("dist")));
        assert!(!repository_ignores(&dir.path().join("src")));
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
