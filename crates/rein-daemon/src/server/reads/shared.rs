//! Join only simultaneous, identical reads. The worker owns its entry
//! until the syscall returns, including after the last waiter goes away.
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rein_protocol::{ProtoError, ProtoErrorCode};
use tokio::sync::watch;

use super::{check_effect, checked_worker};

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Key {
    pub service: usize,
    pub root: PathBuf,
    pub file: Option<(String, bool, Option<u64>, Option<usize>)>,
}

impl Key {
    pub(super) fn folder(service: usize, root: PathBuf) -> Self {
        Self {
            service,
            root,
            file: None,
        }
    }
    // No stat here: finding the mount could itself block. Group paths
    // under /mnt/drive, /Volumes/drive, a Windows volume or UNC share.
    fn group(&self) -> PathBuf {
        group(&self.root)
    }
}

pub(in crate::server) fn group(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let path = crate::service::strip_verbatim_prefix(path.to_owned());
        let count = if path.has_root() && !path.is_absolute() {
            3
        } else {
            2
        };
        PathBuf::from(
            path.components()
                .take(count)
                .collect::<PathBuf>()
                .to_string_lossy()
                .to_lowercase(),
        )
    }
    #[cfg(not(windows))]
    path.components().take(3).collect()
}

type Answer<T> = Option<Result<Arc<T>, ProtoError>>;
type Joined<T> = (watch::Receiver<Answer<T>>, Option<watch::Sender<Answer<T>>>);
struct Pending<T> {
    key: Key,
    group: PathBuf,
    answer: watch::Receiver<Answer<T>>,
}

pub(super) struct Pool<T> {
    limit: usize,
    active: Mutex<Vec<Pending<T>>>,
    available: tokio::sync::Notify,
}

impl<T: Send + Sync + 'static> Pool<T> {
    pub(super) const fn new(limit: usize) -> Self {
        Self {
            limit,
            active: Mutex::new(Vec::new()),
            available: tokio::sync::Notify::const_new(),
        }
    }

    fn try_join(&self, key: &Key) -> Option<Joined<T>> {
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pending) = active.iter().find(|entry| &entry.key == key) {
            return Some((pending.answer.clone(), None));
        }
        let group = key.group();
        if active.len() >= self.limit
            || active.iter().filter(|entry| entry.group == group).count() >= self.limit / 2
        {
            return None;
        }
        let (send, receive) = watch::channel(None);
        active.push(Pending {
            key: key.clone(),
            group,
            answer: receive.clone(),
        });
        Some((receive, Some(send)))
    }

    pub(super) async fn read(
        &'static self,
        key: Key,
        work: impl FnOnce() -> Result<T, ProtoError> + Send + 'static,
    ) -> Result<Arc<T>, ProtoError> {
        let deadline = tokio::time::Instant::now() + super::READ_WAIT;
        let (mut receive, start) = loop {
            check_effect()?;
            let available = self.available.notified();
            if let Some(job) = self.try_join(&key) {
                break job;
            }
            tokio::time::timeout_at(deadline, available)
                .await
                .map_err(|_| {
                    ProtoError::plain(
                        ProtoErrorCode::RateLimited,
                        "Too many reads from this drive. Try again.",
                    )
                })?;
        };
        if let Some(send) = start {
            let guard = Registration(self, key);
            std::thread::Builder::new()
                .name("rein-shared-read".into())
                .spawn(checked_worker(move || {
                    let result = check_effect().and_then(|()| work()).map(Arc::new);
                    drop(guard);
                    let _ = send.send(Some(result));
                }))
                .map_err(|e| ProtoError::plain(ProtoErrorCode::Internal, e.to_string()))?;
        }
        receive.changed().await.map_err(|_| {
            ProtoError::plain(ProtoErrorCode::Internal, "Filesystem reader stopped.")
        })?;
        check_effect()?;
        receive
            .borrow()
            .clone()
            .expect("worker published its answer")
    }
}

struct Registration<T: 'static>(&'static Pool<T>, Key);
impl<T> Drop for Registration<T> {
    fn drop(&mut self) {
        self.0
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|entry| entry.key != self.1);
        self.0.available.notify_waiters();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(start_paused = true)]
    async fn a_fifth_read_under_one_home_can_wait_for_its_turn() {
        static READS: Pool<u32> = Pool::new(8);
        let key = |i| Key::folder(1, PathBuf::from(format!("/home/me/repo{i}")));
        let mut held = Vec::new();
        for i in 0..4 {
            assert!(READS.try_join(&key(i)).is_some());
            held.push(Registration(&READS, key(i)));
        }
        let fifth = READS.read(key(4), || Ok(5));
        tokio::pin!(fifth);
        tokio::select! {biased; _=&mut fifth=>panic!("passed the group limit"), _=tokio::time::sleep(std::time::Duration::from_secs(1))=>{}}
        drop(held);
        assert_eq!(*fifth.await.unwrap(), 5);
    }

    #[tokio::test(start_paused = true)]
    async fn duplicate_reads_share_a_worker_and_a_blocked_drive_cannot_fill_the_pool() {
        static POOL: Pool<u32> = Pool::new(2);
        let key = |path: &str| Key::folder(1, PathBuf::from(path));
        let (release, held) = std::sync::mpsc::channel();
        let (start, ready) = tokio::sync::oneshot::channel();
        let first = tokio::spawn(POOL.read(key("/mnt/a/first"), move || {
            let _ = start.send(());
            let _ = held.recv();
            Ok(1)
        }));
        ready.await.unwrap();
        let duplicate = POOL.read(key("/mnt/a/first"), || panic!("duplicate worker"));
        tokio::pin!(duplicate);
        tokio::select! {biased; _=&mut duplicate=>panic!("did not join"), _=tokio::task::yield_now()=>{}}
        first.abort();
        let _ = first.await;
        assert_eq!(
            POOL.read(key("/mnt/a/other"), || Ok(2))
                .await
                .unwrap_err()
                .code,
            ProtoErrorCode::RateLimited
        );
        assert_eq!(*POOL.read(key("/mnt/b/first"), || Ok(3)).await.unwrap(), 3);
        release.send(()).unwrap();
        assert_eq!(*duplicate.await.unwrap(), 1);
        assert!(POOL.active.lock().unwrap().is_empty());
    }
}
