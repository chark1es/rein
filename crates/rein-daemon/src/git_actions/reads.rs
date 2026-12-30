//! Shared limits apply after identical reads have joined, before any
//! subprocess deadline starts. Passive work leaves room for the open dialog.
use super::{GitActionError, blocking};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::{Semaphore, SemaphorePermit};

struct Limits {
    passive: Semaphore,
    total: Semaphore,
}

static LIMITS: Limits = Limits {
    passive: Semaphore::const_new(4),
    total: Semaphore::const_new(8),
};

impl Limits {
    async fn wrap<T: Send + 'static>(
        &'static self,
        passive: bool,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> impl FnOnce() -> T + Send + 'static {
        let permits = self.acquire(passive).await;
        move || {
            let _permits = permits;
            work()
        }
    }
    async fn acquire(&self, passive: bool) -> (Option<SemaphorePermit<'_>>, SemaphorePermit<'_>) {
        let background = if passive {
            Some(self.passive.acquire().await.expect("static semaphore"))
        } else {
            None
        };
        (
            background,
            self.total.acquire().await.expect("static semaphore"),
        )
    }
}

/// Move both permits into the blocking closure. Dropping the caller does
/// not free a slot occupied by a still-running Git command.
pub(crate) async fn admitted<T: Send + 'static>(
    passive: bool,
    work: impl FnOnce() -> T + Send + 'static,
) -> impl FnOnce() -> T + Send + 'static {
    LIMITS.wrap(passive, work).await
}

pub(super) async fn read<T: Send + 'static>(
    passive: bool,
    work: impl FnOnce() -> Result<T, GitActionError> + Send + 'static,
) -> Result<T, GitActionError> {
    blocking(admitted(passive, work).await).await
}

/// A lock can belong to a different checkout than the repository's main
/// index. Resolve it through Git before starting filters on the private copy.
pub(super) fn wait_for_index(workspace: &Path) -> Result<(), GitActionError> {
    let Some(index) = super::git::index_path(workspace, super::STATUS_TIMEOUT) else {
        return Ok(());
    };
    check_lock(&index, true, std::thread::sleep)
}

/// A network preflight already resolved the index alongside the markers.
pub(super) fn wait_for_lock(index: &Path) -> Result<(), GitActionError> {
    check_lock(index, false, std::thread::sleep)
}

// Remember only a lock that stayed unchanged through the whole backoff.
// This can only shorten a passive wait. Every read still stats the path,
// and network writes always wait and refuse a lock that persists.
#[derive(PartialEq)]
struct Lock {
    path: PathBuf,
    modified: std::time::SystemTime,
    created: Option<std::time::SystemTime>,
    size: u64,
    #[cfg(unix)]
    inode: u64,
}

fn check_lock(
    index: &Path,
    passive: bool,
    mut sleep: impl FnMut(Duration),
) -> Result<(), GitActionError> {
    static HELD: Mutex<Vec<Lock>> = Mutex::new(Vec::new());
    let lock = index.with_file_name("index.lock");
    let mut first = None;
    for (attempt, delay) in [25, 50, 100, 200, 400, 800, 0].into_iter().enumerate() {
        match lock.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                HELD.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .retain(|item| item.path != lock);
                return Ok(());
            }
            Err(_) => {
                return Err(GitActionError::Local(
                    "Could not check whether Git is updating its index.".into(),
                ));
            }
            Ok(meta) => {
                if passive && let Ok(modified) = meta.modified() {
                    let stamp = Lock {
                        path: lock.clone(),
                        modified,
                        created: meta.created().ok(),
                        size: meta.len(),
                        #[cfg(unix)]
                        inode: std::os::unix::fs::MetadataExt::ino(&meta),
                    };
                    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
                    if held.contains(&stamp) {
                        break;
                    }
                    held.retain(|item| item.path != lock);
                    if delay == 0 && first.as_ref() == Some(&stamp) {
                        if held.len() == 32 {
                            held.remove(0);
                        }
                        held.push(stamp);
                    } else if attempt == 0 {
                        first = Some(stamp);
                    }
                }
                if delay == 0 {
                    break;
                }
                sleep(Duration::from_millis(delay));
            }
        }
    }
    Err(GitActionError::Locked {
        path: lock.display().to_string(),
        ref_changed: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_persistent_lock_costs_one_passive_wait_until_it_changes() {
        let dir = tempfile::tempdir().unwrap();
        let index = dir.path().join("index");
        let lock = dir.path().join("index.lock");
        let waits = |passive| {
            let mut count = 0;
            assert!(matches!(
                check_lock(&index, passive, |_| count += 1),
                Err(GitActionError::Locked { .. })
            ));
            count
        };
        std::fs::write(&lock, "held").unwrap();
        assert_eq!(waits(true), 6);
        assert_eq!(waits(true), 0);
        assert_eq!(waits(false), 6);
        std::fs::write(&lock, "changed").unwrap();
        assert_eq!(waits(true), 6);
        std::fs::remove_file(&lock).unwrap();
        check_lock(&index, true, |_| panic!("lock gone")).unwrap();
    }

    #[tokio::test]
    async fn passive_reads_leave_capacity_and_a_running_worker_holds_it_after_cancellation() {
        static TEST: Limits = Limits {
            passive: Semaphore::const_new(1),
            total: Semaphore::const_new(2),
        };
        let limits = &TEST;
        let (entered, started) = tokio::sync::oneshot::channel();
        let (release, hold) = std::sync::mpsc::channel();
        let worker = limits
            .wrap(true, move || {
                let _ = entered.send(());
                let _ = hold.recv_timeout(Duration::from_secs(5));
            })
            .await;
        let task = tokio::task::spawn_blocking(worker);
        started.await.unwrap();
        task.abort();
        let interactive = limits.acquire(false).await;
        assert!(limits.total.try_acquire().is_err());
        drop(interactive);
        assert!(limits.passive.try_acquire().is_err());
        release.send(()).unwrap();
        task.await.unwrap();
        assert_eq!(limits.total.available_permits(), 2);
    }
}
