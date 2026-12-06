//! Project identity, resolved off the turn path and cached (ADR-084).
//!
//! Resolving runs `git`, which a turn must never wait on beyond its memory
//! deadline. A thread's workspace is warmed when its harness session starts;
//! the first prompt then finds the key cached, or waits for the resolution
//! already in flight inside the same deadline. Every workspace the daemon
//! knows is warmed at startup.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rein_memory::MemoryStore;
use rein_memory::project::{ProjectIdentity, resolve};
use rein_memory::store::ProjectRow;
use tokio::sync::watch;

/// How long a provisional key (a repository with no commit yet) or a path
/// key (a folder that may become a repository) is trusted before it is
/// resolved again.
const RECHECK: Duration = Duration::from_secs(120);

enum Slot {
    Ready(ProjectIdentity, Instant),
    Pending(watch::Receiver<Option<ProjectIdentity>>),
}

/// Workspace path → project identity, with one resolution per path at a
/// time.
pub struct ProjectResolver {
    host: String,
    store: MemoryStore,
    cache: Mutex<HashMap<String, Slot>>,
}

impl ProjectResolver {
    /// A resolver for this host.
    pub fn new(host: String, store: MemoryStore) -> Self {
        Self {
            host,
            store,
            cache: Mutex::new(HashMap::new()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Slot>> {
        self.cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The cached identity, if a fresh one is known.
    pub fn cached(&self, path: &str) -> Option<ProjectIdentity> {
        match self.lock().get(path) {
            Some(Slot::Ready(identity, _)) => Some(identity.clone()),
            _ => None,
        }
    }

    /// Starts resolving `path` in the background when nothing fresh is known.
    pub fn warm(self: &Arc<Self>, path: &str) {
        let _ = self.pending_or_start(path);
    }

    /// Resolves `path`, waiting for a resolution in flight.
    pub async fn resolve(self: &Arc<Self>, path: &str) -> Option<ProjectIdentity> {
        match self.pending_or_start(path) {
            Ok(identity) => Some(identity),
            Err(mut receiver) => loop {
                if let Some(identity) = receiver.borrow().clone() {
                    return Some(identity);
                }
                if receiver.changed().await.is_err() {
                    return receiver.borrow().clone();
                }
            },
        }
    }

    /// The fresh identity, or a receiver for the resolution in flight
    /// (started now if needed).
    fn pending_or_start(
        self: &Arc<Self>,
        path: &str,
    ) -> Result<ProjectIdentity, watch::Receiver<Option<ProjectIdentity>>> {
        let mut cache = self.lock();
        match cache.get(path) {
            Some(Slot::Ready(identity, at)) => {
                let stale = (identity.provisional || !identity.is_git()) && at.elapsed() > RECHECK;
                if !stale {
                    return Ok(identity.clone());
                }
            }
            Some(Slot::Pending(receiver)) => return Err(receiver.clone()),
            None => {}
        }
        let previous = match cache.get(path) {
            Some(Slot::Ready(identity, _)) => Some(identity.clone()),
            _ => None,
        };
        let (sender, receiver) = watch::channel(None);
        cache.insert(path.to_owned(), Slot::Pending(receiver.clone()));
        drop(cache);
        let this = Arc::clone(self);
        let path = path.to_owned();
        tokio::spawn(async move {
            let host = this.host.clone();
            let workspace = path.clone();
            let resolved = tokio::task::spawn_blocking(move || {
                resolve(std::path::Path::new(&workspace), &host)
            })
            .await;
            let identity = match resolved {
                Ok(identity) => identity,
                Err(error) => {
                    tracing::warn!(%error, "memory could not resolve a project");
                    match previous {
                        Some(identity) => identity,
                        None => ProjectIdentity {
                            key: rein_memory::project::path_key(
                                &this.host,
                                std::path::Path::new(&path),
                            ),
                            display_name: path.clone(),
                            path: path.clone(),
                            root_commit: None,
                            provisional: false,
                            fallback: Some("resolving the project failed"),
                        },
                    }
                }
            };
            if let Some(why) = identity.fallback {
                tracing::info!(
                    key = %identity.key,
                    why,
                    "memory keys this repository to this machine only"
                );
            }
            this.record(&identity).await;
            this.lock()
                .insert(path, Slot::Ready(identity.clone(), Instant::now()));
            let _ = sender.send(Some(identity));
        });
        Err(receiver)
    }

    /// Stores the project row, re-keying a provisional key the first commit
    /// replaced.
    async fn record(&self, identity: &ProjectIdentity) {
        if identity.is_git()
            && let Ok(Some(old)) = self.store.project_key_for_path(&identity.path).await
            && old.starts_with("path:")
            && old != identity.key
        {
            // A path key that was provisional for this repository: move its
            // memories to the repository key, once.
            let was_provisional = self
                .store
                .project(&old)
                .await
                .ok()
                .flatten()
                .is_some_and(|row| row.root_commit.is_none());
            if was_provisional {
                if let Err(error) = self.store.upsert_project(&row(identity), &self.host).await {
                    tracing::warn!(%error, "memory could not record a project");
                }
                match self.store.rekey_project(&old, &identity.key).await {
                    Ok(moved) => {
                        tracing::info!(moved, "memory re-keyed a project after its first commit")
                    }
                    Err(error) => tracing::warn!(%error, "memory could not re-key a project"),
                }
                return;
            }
        }
        if let Err(error) = self.store.upsert_project(&row(identity), &self.host).await {
            tracing::warn!(%error, "memory could not record a project");
        }
    }
}

fn row(identity: &ProjectIdentity) -> ProjectRow {
    ProjectRow {
        key: identity.key.clone(),
        display_name: identity.display_name.clone(),
        last_path: identity.path.clone(),
        root_commit: identity.root_commit.clone(),
        excluded: false,
    }
}
