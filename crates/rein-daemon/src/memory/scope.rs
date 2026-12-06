//! Project identity, resolved off the turn path and cached (ADR-084).
//!
//! Resolving runs `git`, which a turn must never wait on beyond its memory
//! deadline. A thread's workspace is warmed when its harness session starts;
//! the first prompt then finds the key cached, or waits for the resolution
//! already in flight inside the same deadline. Every workspace the daemon
//! knows is warmed at startup.
//!
//! A cached identity is used only while its fingerprint holds (a few `stat`
//! calls and ref reads, no git). When `HEAD` moved in the same repository,
//! one `merge-base` decides whether the cached root still names the project;
//! anything else (the checkout replaced, a folder turned into a repository,
//! a first commit, a shallow clone deepened) resolves from scratch. A use
//! waits for that, and **a use whose project is not known gets no memory at
//! all**: no block of any scope and no memory tools, so a project's
//! exclusion can never be skipped by not knowing which project it is.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rein_memory::MemoryStore;
use rein_memory::project::{Check, ProjectIdentity, resolve, revalidate};
use rein_memory::store::ProjectRow;
use tokio::sync::watch;

/// How long a folder's path key is trusted before it is resolved again even
/// though its fingerprint holds: a parent folder can become a repository
/// without anything at the workspace path changing.
const RECHECK: Duration = Duration::from_secs(120);

/// The longest a use waits for a resolution before it goes without memory.
/// A turn's own 150 ms deadline cuts it shorter.
const RESOLVE_WAIT: Duration = Duration::from_secs(2);

/// A resolution's answer: `None` when the path could not be resolved.
type Answer = Option<Arc<ProjectIdentity>>;

enum Slot {
    Ready(Answer, Instant),
    Pending(watch::Receiver<Option<Answer>>),
}

/// What a resolution starts from.
enum Start {
    /// From scratch.
    Fresh,
    /// The same repository with `HEAD` on another commit.
    HeadMoved(Arc<ProjectIdentity>, String),
}

/// Workspace path → project identity, with one resolution per path at a
/// time.
pub struct ProjectResolver {
    host: String,
    store: MemoryStore,
    cache: Mutex<HashMap<String, Slot>>,
    /// Test hook: while `true`, resolutions wait before they start.
    hold: watch::Sender<bool>,
}

impl ProjectResolver {
    /// A resolver for this host.
    pub fn new(host: String, store: MemoryStore) -> Self {
        Self {
            host,
            store,
            cache: Mutex::new(HashMap::new()),
            hold: watch::Sender::new(false),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Slot>> {
        self.cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Holds every resolution that starts from now on until released (tests
    /// prove that an unknown project gets no memory).
    #[doc(hidden)]
    pub fn hold_for_tests(&self, hold: bool) {
        self.hold.send_replace(hold);
    }

    /// Starts resolving `path` in the background when nothing current is
    /// known.
    pub fn warm(self: &Arc<Self>, path: &str) {
        let _ = self.lookup(path);
    }

    /// The identity of `path` for one use: a cached one whose fingerprint
    /// holds, or the resolution it waits for. `None` (no memory for this
    /// use) when that fails or takes too long.
    pub async fn resolve(self: &Arc<Self>, path: &str) -> Option<Arc<ProjectIdentity>> {
        let mut receiver = match self.lookup(path) {
            Ok(identity) => return Some(identity),
            Err(receiver) => receiver,
        };
        let answer = tokio::time::timeout(RESOLVE_WAIT, async {
            loop {
                if let Some(answer) = receiver.borrow_and_update().clone() {
                    return answer;
                }
                if receiver.changed().await.is_err() {
                    return receiver.borrow().clone().flatten();
                }
            }
        })
        .await
        .ok()
        .flatten()?;
        // The checkout can change again while the answer travels.
        answer.still_current().then_some(answer)
    }

    /// The current identity, or a receiver for the resolution in flight
    /// (started now if needed).
    fn lookup(
        self: &Arc<Self>,
        path: &str,
    ) -> Result<Arc<ProjectIdentity>, watch::Receiver<Option<Answer>>> {
        let mut cache = self.lock();
        let start = match cache.get(path) {
            Some(Slot::Ready(Some(identity), at)) => match identity.check() {
                Check::Holds if identity.in_repository() || at.elapsed() <= RECHECK => {
                    return Ok(Arc::clone(identity));
                }
                Check::HeadMoved(head) => Start::HeadMoved(Arc::clone(identity), head),
                Check::Holds | Check::Broken => Start::Fresh,
            },
            Some(Slot::Pending(receiver)) => return Err(receiver.clone()),
            // Not seen yet, or the last resolution failed: try again.
            Some(Slot::Ready(None, _)) | None => Start::Fresh,
        };
        let (sender, receiver) = watch::channel(None);
        cache.insert(path.to_owned(), Slot::Pending(receiver.clone()));
        drop(cache);
        let this = Arc::clone(self);
        let path = path.to_owned();
        tokio::spawn(async move {
            let _ = this.hold.subscribe().wait_for(|held| !held).await;
            let host = this.host.clone();
            let workspace = path.clone();
            let resolved = tokio::task::spawn_blocking(move || match start {
                Start::Fresh => resolve(std::path::Path::new(&workspace), &host),
                Start::HeadMoved(previous, head) => revalidate(&previous, &head, &host),
            })
            .await;
            let answer = match resolved {
                Ok(identity) => identity.map(Arc::new),
                Err(error) => {
                    tracing::warn!(%error, "memory could not resolve a project");
                    None
                }
            };
            match &answer {
                Some(identity) => {
                    if let Some(why) = identity.fallback {
                        tracing::info!(
                            key = %identity.key,
                            why,
                            "memory keys this repository to this machine only"
                        );
                    }
                    this.record(identity).await;
                }
                None => tracing::info!("memory could not establish a workspace's project"),
            }
            this.lock()
                .insert(path, Slot::Ready(answer.clone(), Instant::now()));
            let _ = sender.send(Some(answer));
        });
        Err(receiver)
    }

    /// Stores the project row (its name and last path) for the Memory page.
    async fn record(&self, identity: &ProjectIdentity) {
        let row = ProjectRow {
            key: identity.key.clone(),
            display_name: identity.display_name.clone(),
            last_path: identity.path.clone(),
            root_commit: identity.root_commit.clone(),
            excluded: false,
        };
        if let Err(error) = self.store.upsert_project(&row, &self.host).await {
            tracing::warn!(%error, "memory could not record a project");
        }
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

    async fn current(resolver: &Arc<ProjectResolver>, path: &str) -> Arc<ProjectIdentity> {
        resolver.resolve(path).await.expect("resolved")
    }

    fn replace(path: &Path, make: impl FnOnce(&Path)) {
        let aside = path.with_extension(format!(
            "old{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::rename(path, aside).unwrap();
        make(path);
    }

    #[tokio::test]
    async fn a_checkout_replaced_at_the_same_path_never_gets_the_old_projects_memory() {
        let (resolver, store) = setup().await;
        let parent = tempfile::tempdir().unwrap();
        let work = parent.path().join("work");
        let path = work.display().to_string();
        let init = |path: &Path, commit: Option<&str>| {
            std::fs::create_dir(path).unwrap();
            run(path, &["init", "-q"]);
            if let Some(file) = commit {
                commit_in(path, file);
            }
        };
        // git → unrelated git, unborn → unborn, folder → folder.
        for (before, after) in [(Some("a"), Some("b")), (None, None)] {
            init(&work, before);
            let first = current(&resolver, &path).await;
            store
                .insert(note(&first.key, "old project note"), &Actor::User, "t")
                .await
                .unwrap();
            replace(&work, |path| init(path, after));
            let second = current(&resolver, &path).await;
            assert_ne!(second.key, first.key, "{before:?} → {after:?}");
            assert!(titles_in(&store, &second.key).await.is_empty());
            replace(&work, |_| {});
        }
        std::fs::create_dir(&work).unwrap();
        let folder = current(&resolver, &path).await;
        store
            .insert(note(&folder.key, "folder note"), &Actor::User, "t")
            .await
            .unwrap();
        replace(&work, |path| std::fs::create_dir(path).unwrap());
        let again = current(&resolver, &path).await;
        assert_ne!(again.key, folder.key);
        assert!(titles_in(&store, &again.key).await.is_empty());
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
        let folder = current(&resolver, &path).await;
        assert!(folder.key.starts_with("path:"));
        store
            .insert(note(&folder.key, "folder note"), &Actor::User, "t")
            .await
            .unwrap();
        replace(&work, |work| {
            run(
                parent.path(),
                &[
                    "clone",
                    "-q",
                    source.path().to_str().unwrap(),
                    work.to_str().unwrap(),
                ],
            );
        });
        let clone = current(&resolver, &path).await;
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
    async fn a_first_commit_is_a_new_git_project_and_earlier_notes_stay_on_the_folder_key() {
        let (resolver, store) = setup().await;
        let work = tempfile::tempdir().unwrap();
        run(work.path(), &["init", "-q"]);
        let path = work.path().display().to_string();
        let unborn = current(&resolver, &path).await;
        assert!(unborn.key.starts_with("path:"));
        store
            .insert(note(&unborn.key, "early note"), &Actor::User, "t")
            .await
            .unwrap();
        commit_in(work.path(), "a");
        let born = current(&resolver, &path).await;
        assert!(born.is_git());
        assert!(titles_in(&store, &born.key).await.is_empty());
        assert_eq!(
            titles_in(&store, &unborn.key).await,
            vec!["early note".to_owned()]
        );
        // Both are on the Memory page, each under its own key.
        let keys: Vec<String> = store
            .projects()
            .await
            .unwrap()
            .into_iter()
            .map(|(row, _)| row.key)
            .collect();
        assert!(keys.contains(&unborn.key) && keys.contains(&born.key));
    }

    #[tokio::test]
    async fn a_branch_with_unrelated_history_is_another_project() {
        let (resolver, _store) = setup().await;
        let work = tempfile::tempdir().unwrap();
        run(work.path(), &["init", "-q"]);
        commit_in(work.path(), "a");
        let path = work.path().display().to_string();
        let first = current(&resolver, &path).await;
        run(work.path(), &["checkout", "-q", "--orphan", "other"]);
        commit_in(work.path(), "z");
        let second = current(&resolver, &path).await;
        assert!(second.is_git());
        assert_ne!(second.key, first.key);
    }

    #[tokio::test]
    async fn an_unchanged_checkout_keeps_its_cached_identity_and_a_commit_keeps_its_key() {
        let (resolver, _store) = setup().await;
        let work = tempfile::tempdir().unwrap();
        run(work.path(), &["init", "-q"]);
        commit_in(work.path(), "a");
        let path = work.path().display().to_string();
        let first = current(&resolver, &path).await;
        assert!(Arc::ptr_eq(&first, &current(&resolver, &path).await));
        commit_in(work.path(), "b");
        let after = current(&resolver, &path).await;
        assert_eq!(after.key, first.key);
        assert!(!Arc::ptr_eq(&first, &after), "revalidated for the new HEAD");
    }

    #[tokio::test]
    async fn a_workspace_that_cannot_be_resolved_has_no_project() {
        let (resolver, _store) = setup().await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gone").display().to_string();
        assert_eq!(resolver.resolve(&path).await, None);
    }
}
