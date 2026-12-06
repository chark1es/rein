//! Project identity, resolved off the turn path and cached (ADR-084).
//!
//! Resolving runs `git`, which a turn must never wait on beyond its memory
//! deadline. A thread's workspace is warmed when its harness session starts;
//! the first prompt then finds the key cached, or waits for the resolution
//! already in flight inside the same deadline. Every workspace the daemon
//! knows is warmed at startup.
//!
//! A cached identity is never trusted forever. Every use (a session start, a
//! tool call, an injection) checks its fingerprint first: a few `stat` calls,
//! no git. When the checkout at that path was replaced, a folder became a
//! repository, or an unborn repository got its first commit, the fingerprint
//! no longer holds: that use gets no project (personal, thread and machine
//! memory still work) and the path is resolved again in the background.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rein_memory::MemoryStore;
use rein_memory::project::{ProjectIdentity, resolve};
use rein_memory::store::ProjectRow;
use tokio::sync::watch;

/// How long a folder's path key is trusted before it is resolved again even
/// though its fingerprint holds: a parent folder can become a repository
/// without anything at the workspace path changing.
const RECHECK: Duration = Duration::from_secs(120);

/// A resolution's answer: `None` when the path could not be resolved, so
/// project memory is withheld. Boxed: an identity is large next to a
/// pending receiver.
type Answer = Option<Box<ProjectIdentity>>;

enum Slot {
    Ready(Answer, Instant),
    Pending(watch::Receiver<Option<Answer>>),
}

/// What a lookup found.
enum Lookup {
    /// A fresh identity whose fingerprint holds.
    Ready(Box<ProjectIdentity>),
    /// Nothing usable now (the fingerprint broke, or resolving failed): no
    /// project for this use.
    Withheld,
    /// A resolution is in flight.
    Pending(watch::Receiver<Option<Answer>>),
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

    /// Starts resolving `path` in the background when nothing fresh is known.
    pub fn warm(self: &Arc<Self>, path: &str) {
        let _ = self.lookup(path);
    }

    /// The identity of `path` for one use. A cached one is used only while
    /// its fingerprint holds; a broken one answers `None` now and resolves
    /// again off this path. A first resolution in flight is waited for.
    pub async fn resolve(self: &Arc<Self>, path: &str) -> Option<ProjectIdentity> {
        match self.lookup(path) {
            Lookup::Ready(identity) => Some(*identity),
            Lookup::Withheld => None,
            Lookup::Pending(mut receiver) => loop {
                if let Some(answer) = receiver.borrow().clone() {
                    return answer
                        .map(|identity| *identity)
                        .filter(ProjectIdentity::still_current);
                }
                if receiver.changed().await.is_err() {
                    return receiver
                        .borrow()
                        .clone()
                        .flatten()
                        .map(|identity| *identity)
                        .filter(ProjectIdentity::still_current);
                }
            },
        }
    }

    /// The fresh identity, nothing (with a new resolution started), or a
    /// receiver for the resolution in flight (started now if needed).
    fn lookup(self: &Arc<Self>, path: &str) -> Lookup {
        let mut cache = self.lock();
        let withheld = match cache.get(path) {
            Some(Slot::Ready(Some(identity), at)) => {
                if !identity.still_current() {
                    // The checkout changed under the cached key: never hand
                    // it out again; this use goes without a project.
                    true
                } else if identity.kind == rein_memory::project::IdentityKind::Folder
                    && at.elapsed() > RECHECK
                {
                    false
                } else {
                    return Lookup::Ready(identity.clone());
                }
            }
            // A failed resolution is retried on the next use, which goes
            // without a project meanwhile.
            Some(Slot::Ready(None, _)) => true,
            Some(Slot::Pending(receiver)) => return Lookup::Pending(receiver.clone()),
            None => false,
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
            let answer = match resolved {
                Ok(identity) => Some(Box::new(identity)),
                Err(error) => {
                    tracing::warn!(%error, "memory could not resolve a project");
                    None
                }
            };
            if let Some(identity) = &answer {
                if let Some(why) = identity.fallback {
                    tracing::info!(
                        key = %identity.key,
                        why,
                        "memory keys this repository to this machine only"
                    );
                }
                this.record(identity).await;
            }
            this.lock()
                .insert(path, Slot::Ready(answer.clone(), Instant::now()));
            let _ = sender.send(Some(answer));
        });
        if withheld {
            Lookup::Withheld
        } else {
            Lookup::Pending(receiver)
        }
    }

    /// Stores the project row; the store moves a provisional key's memories
    /// to the repository key only when its own rules allow it.
    async fn record(&self, identity: &ProjectIdentity) {
        match self.store.record_project(&row(identity), &self.host).await {
            Ok(0) => {}
            Ok(moved) => tracing::info!(moved, "memory re-keyed a project after its first commit"),
            Err(error) => tracing::warn!(%error, "memory could not record a project"),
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
        kind: Some(identity.kind),
        anchor: identity.anchor.clone(),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::process::Command;

    use rein_memory::store::{Actor, NewMemory};
    use rein_memory::{Access, MemoryStore};
    use rein_protocol::{
        MemoryCategory, MemoryFilter, MemoryOrigin, MemoryScopeKind, MemoryStatus,
        MemoryVerification,
    };

    use super::*;

    fn run(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@rein.invalid")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@rein.invalid")
            .status()
            .expect("git");
        assert!(status.success(), "git {args:?}");
    }

    fn commit_in(dir: &Path, file: &str) {
        std::fs::write(dir.join(file), file).unwrap();
        run(dir, &["add", file]);
        run(dir, &["commit", "-q", "-m", file]);
    }

    fn note(key: &str, title: &str) -> NewMemory {
        NewMemory {
            category: MemoryCategory::Project,
            scope_kind: MemoryScopeKind::Project,
            scope_id: key.to_owned(),
            title: title.to_owned(),
            body: "body".to_owned(),
            details: None,
            tags: Vec::new(),
            origin: MemoryOrigin::UserAuthored,
            status: MemoryStatus::Active,
            verification: MemoryVerification::UserStated,
            importance: 3,
            priority: 0,
            pinned: false,
            proposal: None,
            source_harness: None,
            source_thread_id: None,
            source_turn_id: None,
            expires_at: None,
        }
    }

    async fn titles_in(store: &MemoryStore, key: &str) -> Vec<String> {
        let filter = MemoryFilter {
            project_key: Some(key.to_owned()),
            ..MemoryFilter::default()
        };
        let (memories, _) = store
            .list(&Access::Everything, &filter, None, 50)
            .await
            .unwrap();
        memories.into_iter().map(|memory| memory.title).collect()
    }

    async fn setup() -> (Arc<ProjectResolver>, MemoryStore) {
        let store = MemoryStore::in_memory().await.unwrap();
        (
            Arc::new(ProjectResolver::new("host".into(), store.clone())),
            store,
        )
    }

    /// The use right after the change gets nothing; the next one waits for
    /// the new resolution.
    async fn after_change(resolver: &Arc<ProjectResolver>, path: &str) -> ProjectIdentity {
        assert_eq!(
            resolver.resolve(path).await,
            None,
            "the stale key is withheld while the path resolves again"
        );
        resolver.resolve(path).await.expect("resolved again")
    }

    #[tokio::test]
    async fn a_checkout_replaced_by_an_unrelated_repository_never_gets_the_old_projects_memory() {
        let (resolver, store) = setup().await;
        let parent = tempfile::tempdir().unwrap();
        let work = parent.path().join("work");
        std::fs::create_dir(&work).unwrap();
        run(&work, &["init", "-q"]);
        commit_in(&work, "a");
        let path = work.display().to_string();
        let first = resolver.resolve(&path).await.unwrap();
        store
            .insert(note(&first.key, "old project note"), &Actor::User, "t")
            .await
            .unwrap();
        // The same path, another repository.
        std::fs::rename(&work, parent.path().join("old")).unwrap();
        std::fs::create_dir(&work).unwrap();
        run(&work, &["init", "-q"]);
        commit_in(&work, "b");
        let second = after_change(&resolver, &path).await;
        assert_ne!(second.key, first.key);
        assert!(titles_in(&store, &second.key).await.is_empty());
        assert_eq!(
            titles_in(&store, &first.key).await,
            vec!["old project note".to_owned()]
        );
    }

    #[tokio::test]
    async fn a_plain_folder_replaced_by_a_clone_keeps_its_notes_on_the_folder_key() {
        let (resolver, store) = setup().await;
        let source = tempfile::tempdir().unwrap();
        run(source.path(), &["init", "-q"]);
        commit_in(source.path(), "a");
        let parent = tempfile::tempdir().unwrap();
        let work = parent.path().join("work");
        std::fs::create_dir(&work).unwrap();
        let path = work.display().to_string();
        let folder = resolver.resolve(&path).await.unwrap();
        assert!(folder.key.starts_with("path:"));
        store
            .insert(note(&folder.key, "folder note"), &Actor::User, "t")
            .await
            .unwrap();
        std::fs::rename(&work, parent.path().join("old")).unwrap();
        run(
            parent.path(),
            &[
                "clone",
                "-q",
                source.path().to_str().unwrap(),
                work.to_str().unwrap(),
            ],
        );
        let clone = after_change(&resolver, &path).await;
        assert!(clone.is_git());
        assert!(
            titles_in(&store, &clone.key).await.is_empty(),
            "nothing moved"
        );
        assert_eq!(
            titles_in(&store, &folder.key).await,
            vec!["folder note".to_owned()]
        );
    }

    #[tokio::test]
    async fn a_folder_turned_into_a_repository_in_place_never_moves_its_notes() {
        let (resolver, store) = setup().await;
        let work = tempfile::tempdir().unwrap();
        let path = work.path().display().to_string();
        let folder = resolver.resolve(&path).await.unwrap();
        store
            .insert(note(&folder.key, "folder note"), &Actor::User, "t")
            .await
            .unwrap();
        run(work.path(), &["init", "-q"]);
        commit_in(work.path(), "a");
        let repository = after_change(&resolver, &path).await;
        assert!(repository.is_git());
        assert!(titles_in(&store, &repository.key).await.is_empty());
    }

    #[tokio::test]
    async fn an_unborn_repository_moves_its_notes_with_its_first_commit() {
        let (resolver, store) = setup().await;
        let work = tempfile::tempdir().unwrap();
        run(work.path(), &["init", "-q"]);
        let path = work.path().display().to_string();
        let unborn = resolver.resolve(&path).await.unwrap();
        assert!(unborn.provisional());
        store
            .insert(note(&unborn.key, "early note"), &Actor::User, "t")
            .await
            .unwrap();
        commit_in(work.path(), "a");
        let born = after_change(&resolver, &path).await;
        assert!(born.is_git());
        assert_eq!(
            titles_in(&store, &born.key).await,
            vec!["early note".to_owned()]
        );
        assert!(store.project(&unborn.key).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn an_unborn_repository_replaced_by_another_does_not_move_its_notes() {
        let (resolver, store) = setup().await;
        let parent = tempfile::tempdir().unwrap();
        let work = parent.path().join("work");
        std::fs::create_dir(&work).unwrap();
        run(&work, &["init", "-q"]);
        let path = work.display().to_string();
        let unborn = resolver.resolve(&path).await.unwrap();
        store
            .insert(note(&unborn.key, "early note"), &Actor::User, "t")
            .await
            .unwrap();
        std::fs::rename(&work, parent.path().join("old")).unwrap();
        std::fs::create_dir(&work).unwrap();
        run(&work, &["init", "-q"]);
        commit_in(&work, "other");
        let other = after_change(&resolver, &path).await;
        assert!(other.is_git());
        assert!(titles_in(&store, &other.key).await.is_empty());
        assert_eq!(
            titles_in(&store, &unborn.key).await,
            vec!["early note".to_owned()]
        );
    }

    #[tokio::test]
    async fn an_unchanged_checkout_keeps_its_cached_key() {
        let (resolver, _store) = setup().await;
        let work = tempfile::tempdir().unwrap();
        run(work.path(), &["init", "-q"]);
        commit_in(work.path(), "a");
        let path = work.path().display().to_string();
        let first = resolver.resolve(&path).await.unwrap();
        commit_in(work.path(), "b");
        assert_eq!(resolver.resolve(&path).await, Some(first));
    }
}
