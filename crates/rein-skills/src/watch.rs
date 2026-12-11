//! Noticing changes in the skill folders as they happen (ADR-135).
//!
//! A hand edit or `npx skills update` used to wait for the 30-second folder
//! scan. The service now watches every folder a detected harness reads and
//! rescans shortly after something in one changes; the scan stays as the
//! fallback for anything a watch misses (a folder created later, a network
//! drive, a platform without events).
//!
//! Events are hints. Reads raise "access" events on some platforms (inotify
//! reports opens), and rein reads every folder during a scan, so those are
//! dropped: otherwise each scan would schedule the next. Links are not
//! followed, so a skill folder linked from somewhere large (a repository
//! with `node_modules`) costs nothing; its edits reach rein through the scan.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Duration;

use notify::{Config, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::mpsc;

/// How long the folders must be quiet before the rescan: a `git pull` or an
/// `npx skills update` writes many files, and they are one change.
pub const WATCH_QUIET: Duration = Duration::from_millis(750);
/// The longest a stream of changes delays the rescan.
pub const WATCH_MAX_WAIT: Duration = Duration::from_secs(5);

/// Watches the skill roots and reports "something changed".
pub(crate) struct FolderWatch {
    watcher: RecommendedWatcher,
    watched: BTreeSet<PathBuf>,
}

impl FolderWatch {
    /// Starts a watcher with nothing watched yet; [`Self::follow`] adds the
    /// roots. Each change that is not a read sends one `()`.
    pub(crate) fn start() -> notify::Result<(Self, mpsc::UnboundedReceiver<()>)> {
        let (tx, rx) = mpsc::unbounded_channel();
        let watcher = RecommendedWatcher::new(
            move |event: notify::Result<Event>| {
                if let Ok(event) = event
                    && is_change(&event.kind)
                {
                    let _ = tx.send(());
                }
            },
            Config::default().with_follow_symlinks(false),
        )?;
        Ok((
            Self {
                watcher,
                watched: BTreeSet::new(),
            },
            rx,
        ))
    }

    /// Watches every root in `roots` that exists and is not watched yet. A
    /// root that cannot be watched is left to the periodic scan.
    pub(crate) fn follow(&mut self, roots: impl IntoIterator<Item = PathBuf>) {
        for root in roots {
            if self.watched.contains(&root) || !root.is_dir() {
                continue;
            }
            match self.watcher.watch(&root, RecursiveMode::Recursive) {
                Ok(()) => {
                    self.watched.insert(root);
                }
                Err(error) => {
                    tracing::debug!(%error, root = %root.display(), "a skill folder could not be watched; the scan covers it");
                }
            }
        }
        // A root that went away is dropped, so it is watched again when it
        // comes back.
        self.watched.retain(|root| root.is_dir());
    }

    /// How many roots are watched.
    #[cfg(test)]
    pub(crate) fn watched(&self) -> usize {
        self.watched.len()
    }
}

/// Whether an event can mean a skill changed. Reads (and `Any`/`Other`,
/// which some backends send for reads too) do not.
fn is_change(kind: &EventKind) -> bool {
    matches!(
        kind,
        EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
    )
}

/// Waits until the folders have been quiet for [`WATCH_QUIET`] (at most
/// [`WATCH_MAX_WAIT`]) after a first change. Returns false when the watcher
/// is gone.
pub(crate) async fn settle(changes: &mut mpsc::UnboundedReceiver<()>) -> bool {
    let deadline = tokio::time::Instant::now() + WATCH_MAX_WAIT;
    loop {
        let quiet = (tokio::time::Instant::now() + WATCH_QUIET).min(deadline);
        match tokio::time::timeout_at(quiet, changes.recv()).await {
            Ok(Some(())) if tokio::time::Instant::now() < deadline => {}
            Ok(None) => return false,
            _ => return true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_are_not_changes() {
        use notify::event::{AccessKind, CreateKind, ModifyKind};
        assert!(!is_change(&EventKind::Access(AccessKind::Any)));
        assert!(!is_change(&EventKind::Any));
        assert!(is_change(&EventKind::Create(CreateKind::File)));
        assert!(is_change(&EventKind::Modify(ModifyKind::Any)));
    }

    #[tokio::test]
    async fn a_write_in_a_watched_root_is_reported_and_a_missing_root_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("skills");
        std::fs::create_dir_all(root.join("demo")).unwrap();
        let (mut watch, mut changes) = FolderWatch::start().unwrap();
        watch.follow([root.clone(), dir.path().join("missing")]);
        assert_eq!(watch.watched(), 1);
        std::fs::write(root.join("demo").join("SKILL.md"), "edited").unwrap();
        let seen = tokio::time::timeout(Duration::from_secs(10), changes.recv()).await;
        assert!(matches!(seen, Ok(Some(()))), "the write was not reported");
        assert!(settle(&mut changes).await);
    }
}
