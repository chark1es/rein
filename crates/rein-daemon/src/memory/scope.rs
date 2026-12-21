//! Project identity for one use, asked of git each time (ADR-086, ADR-247).
//!
//! Every use (a prompt's block, a fresh session's instructions, a tool call,
//! the check right before a block is sent) runs one hardened
//! `git rev-parse` probe of the workspace, under that use's deadline: the
//! turn's 150 ms for injection, the pre-send check's own 150 ms, two seconds
//! for a tool call. Git's answer is never trusted across uses; nothing here
//! reads git's files. The probe costs about a millisecond.
//!
//! Only the expensive part is cached: the root set (every root commit
//! reachable from `HEAD`) and the repository's remote, keyed by (common dir,
//! `HEAD` commit, shallow). It is computed once, in its own task (so a turn
//! that stops waiting does not cancel it for the next one), and a use waits
//! for it only within its own deadline. A daemon warms a workspace when its
//! harness session starts and every known workspace at startup, so the first
//! prompt usually finds it ready.
//!
//! The root set goes through the registry ([`rein_memory::project::assign`]):
//! a known checkout is answered from a few indexed reads, and the key a
//! project was first given never moves (a merged unrelated history becomes
//! an alias). A remote changed without a new `HEAD` is seen at the next
//! commit or restart.
//!
//! A probe runs with no lock held: the caches' locks are plain `std` mutexes
//! taken and released between awaits, and a future holding one across an
//! await would not be `Send` (every caller's is). A git that is slow or hung
//! is killed when the use's deadline passes, and **a use whose project is
//! not known gets no memory at all**: no block of any scope and no memory
//! tools, so a project's exclusion can never be skipped by not knowing which
//! project it is.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rein_memory::MemoryStore;
use rein_memory::project::{
    self, FsGate, KnownRoots, Probe, ProjectIdentity, RootKey, Unresolved, identify,
};
use rein_memory::store::ProjectRow;
use rein_memory::{Access, ScopeSet};
use rein_protocol::{
    MemoryProject, MemoryProjectAction, MemoryProjectHint, MemoryProjectHintKind,
    MemoryProjectIdentity,
};
use tokio::sync::watch;
use tokio::time::Instant;

/// The longest a tool call (or the Memory page) waits for a workspace's
/// project before it goes without memory.
pub const RESOLVE_WAIT: Duration = Duration::from_secs(2);

/// The longest one root-set walk may run before its git is killed. It runs
/// in its own task, so this bounds a hung git, not a turn.
const ROOT_WAIT: Duration = Duration::from_secs(60);

/// Root sets kept before the finished ones are dropped.
const ROOT_CACHE_LIMIT: usize = 512;

/// What one `HEAD` of a repository reaches: its root set and its remote.
#[derive(Clone, Debug, PartialEq, Eq)]
struct RootInfo {
    roots: Vec<String>,
}

/// A root set: known, or being computed.
enum RootSlot {
    Ready(RootInfo),
    Pending(watch::Receiver<Option<Result<RootInfo, Unresolved>>>),
}

/// The root-set cache.
#[derive(Default)]
struct Roots {
    slots: HashMap<RootKey, RootSlot>,
    /// Per common dir, the last root set computed, so the next `HEAD` walks
    /// only its new commits.
    latest: HashMap<PathBuf, KnownRoots>,
}

/// Workspace path → project identity, asked of git per use.
pub struct ProjectResolver {
    host: String,
    store: MemoryStore,
    /// The git binary. Tests point it at a git that hangs.
    program: Mutex<PathBuf>,
    /// Root sets by (common dir, `HEAD`, shallow).
    roots: Mutex<Roots>,
    /// Workspace path → the key last recorded on the Memory page for it.
    recorded: Mutex<HashMap<String, String>>,
    /// Whether resolving records the project for the Memory page (memory's
    /// resolver does; the instructions' own does not).
    records: bool,
    /// Test hook: while `true`, every probe fails as if git had not
    /// answered.
    hold: AtomicBool,
    /// Test hook: runs before each of a probe's blocking file system steps
    /// (tests make it hang, as a stalled mount would).
    fs_gate: Mutex<Option<FsGate>>,
    /// Probes started while this resolver held one of its own locks. Always
    /// zero; tests assert it.
    probes_under_lock: AtomicU64,
}

impl ProjectResolver {
    /// A resolver for this host that records each project for the Memory
    /// page.
    pub fn new(host: String, store: MemoryStore) -> Self {
        Self::with_records(host, store, true)
    }

    /// A resolver that only answers (the instruction layers use one): no
    /// Memory page project row and no link suggestion is written. Keys still
    /// go through the registry (which records roots, bindings and merge
    /// suggestions even while memory is off, so a key never moves), so a
    /// layer and memory always agree on a project.
    pub fn quiet(host: String, store: MemoryStore) -> Self {
        Self::with_records(host, store, false)
    }

    fn with_records(host: String, store: MemoryStore, records: bool) -> Self {
        Self {
            host,
            store,
            records,
            program: Mutex::new(PathBuf::from("git")),
            roots: Mutex::new(Roots::default()),
            recorded: Mutex::new(HashMap::new()),
            hold: AtomicBool::new(false),
            fs_gate: Mutex::new(None),
            probes_under_lock: AtomicU64::new(0),
        }
    }

    fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        mutex
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// While held, every use goes without a project (tests prove that an
    /// unknown project gets no memory).
    #[doc(hidden)]
    pub fn hold_for_tests(&self, hold: bool) {
        self.hold.store(hold, Ordering::SeqCst);
    }

    /// Runs `program` instead of `git` (tests use one that hangs).
    #[doc(hidden)]
    pub fn use_git_for_tests(&self, program: PathBuf) {
        *Self::lock(&self.program) = program;
    }

    /// Runs `gate` before each blocking file system step of every probe
    /// from now on (tests make it hang, as a stalled network mount would).
    #[doc(hidden)]
    pub fn gate_fs_for_tests(&self, gate: Option<FsGate>) {
        *Self::lock(&self.fs_gate) = gate;
    }

    /// How many probes started while one of this resolver's locks was held.
    #[doc(hidden)]
    pub fn probes_under_lock_for_tests(&self) -> u64 {
        self.probes_under_lock.load(Ordering::SeqCst)
    }

    fn program(&self) -> PathBuf {
        Self::lock(&self.program).clone()
    }

    /// Computes `path`'s identity in the background, so its root commit is
    /// ready before the first turn needs it.
    pub fn warm(self: &Arc<Self>, path: &str) {
        let this = Arc::clone(self);
        let path = path.to_owned();
        tokio::spawn(async move {
            if let Err(why) = this.resolve(&path, Instant::now() + ROOT_WAIT).await {
                tracing::info!(%why, "memory could not establish a workspace's project");
            }
        });
    }

    /// The identity of `path` for one use, asked of git now, by `deadline`.
    /// The key is the registry's (ADR-247): it never moves once assigned.
    /// An error means no memory for this use.
    pub async fn resolve(
        self: &Arc<Self>,
        path: &str,
        deadline: Instant,
    ) -> Result<Arc<ProjectIdentity>, Unresolved> {
        let probe = self.probe(path, deadline).await?;
        // The root walk is cached by commit; the remote is not part of that
        // key (an `origin` can change at the same `HEAD`), so it is read
        // fresh for every use (B11).
        let (info, remote) = match probe.root_key() {
            Some(key) => {
                let common_dir = key.common_dir.clone();
                let info = self.root(key, deadline).await?;
                (Some(info), self.remote(&common_dir, deadline).await?)
            }
            None => (None, None),
        };
        let mut identity = identify(
            &self.host,
            path,
            probe,
            info.as_ref().map(|info| info.roots.as_slice()),
        )
        .ok_or(Unresolved::Failed(
            "git could not read the repository's history",
        ))?;
        identity.remote = remote;
        tokio::time::timeout_at(deadline, project::assign(&self.store, &mut identity))
            .await
            .map_err(|_| Unresolved::TimedOut)?
            .map_err(|error| {
                tracing::warn!(%error, "memory could not read its project registry");
                Unresolved::Failed("memory could not read its project registry")
            })?;
        self.record(&identity).await;
        Ok(Arc::new(identity))
    }

    /// What a use in `key`'s project may read: the alias head and the
    /// projects merged into it (ADR-247), plus global memory when `global`.
    pub async fn scope_set(
        &self,
        key: &str,
        global: bool,
    ) -> Result<ScopeSet, rein_memory::MemoryError> {
        let (head, aliases) = self.store.project_alias_set(key).await?;
        Ok(ScopeSet {
            global,
            project: Some(head),
            aliases,
            threads: Vec::new(),
        })
    }

    /// The Memory page's project filter as an access: the project and its
    /// aliases, equal text shown once.
    pub async fn project_access(&self, key: &str) -> Result<Access, rein_memory::MemoryError> {
        Ok(Access::Scoped(self.scope_set(key, false).await?))
    }

    /// Whether `identity` still describes its workspace: git is asked again
    /// by `deadline` and must give the same answer (top level, git and
    /// common dir, anchor, `HEAD` commit, shallow, or the same folder).
    pub async fn still_current(
        &self,
        identity: &ProjectIdentity,
        deadline: Instant,
    ) -> Result<bool, Unresolved> {
        let now = self.probe(&identity.path, deadline).await?;
        if !identity.matches(&now) {
            return Ok(false);
        }
        // The same `HEAD` with another `origin` can name another project
        // (a fork kept apart, ADR-247): the remote is asked again too.
        match now.root_key() {
            Some(key) => Ok(self.remote(&key.common_dir, deadline).await? == identity.remote),
            None => Ok(true),
        }
    }

    /// The normalised `origin` remote of a repository now, by `deadline`.
    /// `Ok(None)` is a repository with no remote; a git that cannot answer
    /// is an error, never "no remote" (that could pick another project).
    async fn remote(
        &self,
        common_dir: &Path,
        deadline: Instant,
    ) -> Result<Option<String>, Unresolved> {
        let program = self.program();
        tokio::time::timeout_at(deadline, project::remote_url(&program, common_dir))
            .await
            .unwrap_or(Err(Unresolved::TimedOut))
            .map(|url| url.and_then(|url| crate::projects::repo::remote_key(&url)))
    }

    /// One hardened probe of `path`, killed at `deadline`.
    async fn probe(&self, path: &str, deadline: Instant) -> Result<Probe, Unresolved> {
        if self.hold.load(Ordering::SeqCst) {
            return Err(Unresolved::Failed("the project is being resolved"));
        }
        // `try_lock` fails for a lock this thread holds: a probe must never
        // start under one.
        if self.roots.try_lock().is_err() || self.recorded.try_lock().is_err() {
            self.probes_under_lock.fetch_add(1, Ordering::SeqCst);
        }
        let program = self.program();
        let gate = Self::lock(&self.fs_gate).clone();
        // The probe's file system steps run on blocking threads, so a
        // stalled mount cannot hold a worker past this deadline.
        tokio::time::timeout_at(
            deadline,
            project::probe_gated(&program, Path::new(path), gate),
        )
        .await
        .unwrap_or(Err(Unresolved::TimedOut))
    }

    /// The root set and remote for `key`: cached, being computed, or
    /// started now. A use waits for it only until its own deadline; the
    /// computation goes on for the next use.
    async fn root(
        self: &Arc<Self>,
        key: RootKey,
        deadline: Instant,
    ) -> Result<RootInfo, Unresolved> {
        let mut receiver = {
            let mut roots = Self::lock(&self.roots);
            match roots.slots.get(&key) {
                Some(RootSlot::Ready(info)) => return Ok(info.clone()),
                Some(RootSlot::Pending(receiver)) => receiver.clone(),
                None => {
                    if roots.slots.len() >= ROOT_CACHE_LIMIT {
                        roots
                            .slots
                            .retain(|_, slot| matches!(slot, RootSlot::Pending(_)));
                    }
                    let since = roots.latest.get(&key.common_dir).cloned();
                    let (sender, receiver) = watch::channel(None);
                    roots
                        .slots
                        .insert(key.clone(), RootSlot::Pending(receiver.clone()));
                    let this = Arc::clone(self);
                    let program = self.program();
                    tokio::spawn(async move {
                        let walk = async {
                            let roots = project::root_set(&program, &key, since.as_ref()).await?;
                            Ok(RootInfo { roots })
                        };
                        let answer = tokio::time::timeout(ROOT_WAIT, walk)
                            .await
                            .unwrap_or(Err(Unresolved::TimedOut));
                        {
                            let mut roots = Self::lock(&this.roots);
                            match &answer {
                                Ok(info) => {
                                    roots.latest.insert(
                                        key.common_dir.clone(),
                                        KnownRoots {
                                            head: key.head.clone(),
                                            roots: info.roots.clone(),
                                        },
                                    );
                                    roots.slots.insert(key, RootSlot::Ready(info.clone()));
                                }
                                // The next use tries again.
                                Err(_) => {
                                    roots.slots.remove(&key);
                                }
                            }
                        }
                        let _ = sender.send(Some(answer));
                    });
                    receiver
                }
            }
        };
        tokio::time::timeout_at(deadline, async {
            loop {
                if let Some(answer) = receiver.borrow_and_update().clone() {
                    return answer;
                }
                if receiver.changed().await.is_err() {
                    return receiver.borrow().clone().unwrap_or(Err(Unresolved::Failed(
                        "git could not read the repository's history",
                    )));
                }
            }
        })
        .await
        .unwrap_or(Err(Unresolved::TimedOut))
    }

    /// Stores the project row (its name and last path) for the Memory page,
    /// once per workspace and key.
    async fn record(&self, identity: &ProjectIdentity) {
        if !self.records || Self::lock(&self.recorded).get(&identity.path) == Some(&identity.key) {
            return;
        }
        // A shallow clone or a repository without commits keeps a local key;
        // when its remote is an existing project's, suggest linking it. Read
        // off the turn's path: it only feeds a suggestion.
        if let Probe::Repo(repo) = &identity.probe
            && identity.key == identity.anchor_key
        {
            let store = self.store.clone();
            let program = self.program();
            let common = repo.common_dir.clone();
            let anchor = identity.anchor_key.clone();
            tokio::spawn(async move {
                let remote =
                    tokio::time::timeout(ROOT_WAIT, project::remote_url(&program, &common))
                        .await
                        .ok()
                        .and_then(Result::ok)
                        .flatten()
                        .and_then(|url| crate::projects::repo::remote_key(&url));
                if let Some(remote) = remote
                    && let Err(error) = store.suggest_local_link(&anchor, &remote).await
                {
                    tracing::debug!(%error, "memory could not record a link suggestion");
                }
            });
        }
        if let Some(why) = identity.fallback {
            tracing::info!(
                key = %identity.key,
                why,
                "memory keys this repository to this machine only"
            );
        }
        let row = ProjectRow {
            key: identity.key.clone(),
            display_name: identity.display_name.clone(),
            last_path: identity.path.clone(),
            root_commit: identity.root_commit.clone(),
            excluded: false,
        };
        match self.store.upsert_project(&row, &self.host).await {
            Ok(()) => {
                Self::lock(&self.recorded).insert(identity.path.clone(), identity.key.clone());
            }
            Err(error) => tracing::warn!(%error, "memory could not record a project"),
        }
    }
}

/// The Memory page's projects with their identity (ADR-247), and the
/// suggestions still worth showing.
pub async fn project_views(
    store: &MemoryStore,
    rows: Vec<(ProjectRow, u32)>,
) -> Result<(Vec<MemoryProject>, Vec<MemoryProjectHint>), rein_memory::MemoryError> {
    let registry = store.registry_projects().await?;
    let heads = project::alias_heads(&registry);
    let links: HashMap<String, String> = store.project_links().await?.into_iter().collect();
    let identity = |key: &str| -> Option<MemoryProjectIdentity> {
        if let Some(project) = registry.iter().find(|project| project.project_id == key) {
            let head = heads.get(key).cloned().unwrap_or_else(|| key.to_owned());
            let mut aliases: Vec<String> = heads
                .iter()
                .filter(|(id, alias_head)| id.as_str() != key && alias_head.as_str() == key)
                .map(|(id, _)| id.clone())
                .collect();
            aliases.sort();
            return Some(MemoryProjectIdentity {
                remotes: project.remotes.clone(),
                merged_into: (head != key).then_some(head),
                aliases,
                split_by_remote: project.split_by_remote,
                linked_to: None,
            });
        }
        links.get(key).map(|project| MemoryProjectIdentity {
            linked_to: Some(project.clone()),
            ..MemoryProjectIdentity::default()
        })
    };
    let mut projects: Vec<MemoryProject> = rows
        .into_iter()
        .map(|(row, count)| MemoryProject {
            identity: identity(&row.key),
            key: row.key,
            display_name: row.display_name,
            last_path: row.last_path,
            excluded: row.excluded,
            memory_count: count,
        })
        .collect();
    // A project a suggestion names that this computer has no row for (a
    // record from another computer, a layer's project) still needs a name.
    let hints = store.project_hints().await?;
    for hint in &hints {
        let mut named = vec![hint.subject.as_str()];
        if hint.kind != MemoryProjectHintKind::Split {
            named.push(hint.target.as_str());
        }
        for key in named {
            if projects.iter().any(|project| project.key == key) {
                continue;
            }
            if let Some(project) = registry.iter().find(|project| project.project_id == key) {
                projects.push(MemoryProject {
                    key: key.to_owned(),
                    display_name: project.display_name.clone(),
                    last_path: String::new(),
                    excluded: false,
                    memory_count: 0,
                    identity: identity(key),
                });
            }
        }
    }
    Ok((projects, hints))
}

/// Whether memory is off for a checkout of `key` (ADR-247): off for the
/// project, for any project merged into it, or for the checkout's own
/// machine-local key (`anchor`), it stays off. Fails closed on a store error.
pub async fn checkout_excluded(
    store: &MemoryStore,
    key: &str,
    anchor: Option<&str>,
) -> Result<bool, rein_memory::MemoryError> {
    let (head, aliases) = store.project_alias_set(key).await?;
    let mut keys = vec![key.to_owned(), head];
    keys.extend(aliases);
    keys.extend(anchor.map(str::to_owned));
    store.any_excluded(&keys).await
}

/// Applies one identity action. Returns what a move did, and whether the
/// action changed which notes a project reads.
pub async fn apply_project_action(
    store: &MemoryStore,
    action: MemoryProjectAction,
) -> Result<(project::MoveOutcome, bool), rein_memory::MemoryError> {
    let mut outcome = project::MoveOutcome::default();
    match action {
        MemoryProjectAction::Link { anchor, project_id } => {
            store.link_project(&anchor, &project_id).await?;
        }
        MemoryProjectAction::Merge { from, into } => {
            store.merge_projects(&from, &into).await?;
        }
        MemoryProjectAction::SplitFork { project_id, remote } => {
            store.split_fork(&project_id, &remote).await?;
        }
        MemoryProjectAction::MoveNotes { from, to, ids } => {
            outcome = store
                .move_notes(&from, &to, ids.as_deref(), &rein_memory::Actor::User)
                .await?;
        }
        MemoryProjectAction::DismissHint { hint } => {
            store.dismiss_project_hint(&hint).await?;
            return Ok((outcome, false));
        }
    }
    Ok((outcome, true))
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::process::Command;

    use rein_memory::store::{Actor, NewMemory};
    use rein_memory::{Access, MemoryStore};
    use rein_protocol::{MemoryFilter, MemoryKind, MemoryOrigin, MemoryScopeKind, MemoryStatus};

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
            kind: Some(MemoryKind::Fact),
            scope_kind: MemoryScopeKind::Project,
            scope_id: key.to_owned(),
            title: title.to_owned(),
            body: "body".to_owned(),
            details: None,
            tags: Vec::new(),
            origin: MemoryOrigin::UserAuthored,
            status: MemoryStatus::Active,
            pinned: false,
            accepted: true,
            local_only: false,
            external_ctx: false,
            origin_model: None,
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
        resolver
            .resolve(path, Instant::now() + RESOLVE_WAIT)
            .await
            .expect("resolved")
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

    /// A `git` that never answers.
    #[cfg(unix)]
    fn hung_git(dir: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let program = dir.join("git");
        std::fs::write(&program, "#!/bin/sh\nexec sleep 30\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        program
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
            let deadline = Instant::now() + RESOLVE_WAIT;
            assert_eq!(resolver.still_current(&first, deadline).await, Ok(false));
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

    /// The root walk is cached by commit, the remote is not: an `origin`
    /// changed at the same `HEAD` fails the pre-send check and the next
    /// use resolves with the new remote, in both directions (B11).
    #[tokio::test]
    async fn an_origin_changed_at_the_same_head_is_seen_at_once() {
        let (resolver, _store) = setup().await;
        let work = tempfile::tempdir().unwrap();
        run(work.path(), &["init", "-q"]);
        commit_in(work.path(), "a");
        let upstream = "https://github.com/acme/widgets.git";
        let fork = "https://github.com/someone/widgets.git";
        run(work.path(), &["remote", "add", "origin", upstream]);
        let path = work.path().display().to_string();
        let key = |url: &str| crate::projects::repo::remote_key(url);
        let first = current(&resolver, &path).await;
        assert_eq!(first.remote, key(upstream));
        assert_ne!(key(fork), key(upstream));
        for url in [fork, upstream] {
            let before = current(&resolver, &path).await;
            run(work.path(), &["remote", "set-url", "origin", url]);
            assert_eq!(
                resolver
                    .still_current(&before, Instant::now() + RESOLVE_WAIT)
                    .await,
                Ok(false),
                "{url}"
            );
            let after = current(&resolver, &path).await;
            assert_eq!(after.remote, key(url));
            assert_eq!(
                resolver
                    .still_current(&after, Instant::now() + RESOLVE_WAIT)
                    .await,
                Ok(true)
            );
        }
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
    async fn a_commit_keeps_the_key_and_a_worktree_shares_it() {
        let (resolver, _store) = setup().await;
        let work = tempfile::tempdir().unwrap();
        run(work.path(), &["init", "-q"]);
        commit_in(work.path(), "a");
        let path = work.path().display().to_string();
        let first = current(&resolver, &path).await;
        let deadline = Instant::now() + RESOLVE_WAIT;
        assert_eq!(resolver.still_current(&first, deadline).await, Ok(true));
        commit_in(work.path(), "b");
        // HEAD moved: the identity a block was read with no longer holds,
        // but the project is the same.
        let deadline = Instant::now() + RESOLVE_WAIT;
        assert_eq!(resolver.still_current(&first, deadline).await, Ok(false));
        assert_eq!(current(&resolver, &path).await.key, first.key);
        let worktree = work.path().join("wt");
        run(
            work.path(),
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "side",
                worktree.to_str().unwrap(),
            ],
        );
        assert_eq!(
            current(&resolver, &worktree.display().to_string())
                .await
                .key,
            first.key
        );
        assert_eq!(resolver.probes_under_lock_for_tests(), 0);
    }

    #[tokio::test]
    async fn a_workspace_that_cannot_be_resolved_has_no_project() {
        let (resolver, _store) = setup().await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gone").display().to_string();
        assert!(
            resolver
                .resolve(&path, Instant::now() + RESOLVE_WAIT)
                .await
                .is_err()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_hung_git_is_killed_at_the_deadline_and_the_use_gets_no_project() {
        let (resolver, _store) = setup().await;
        let work = tempfile::tempdir().unwrap();
        run(work.path(), &["init", "-q"]);
        commit_in(work.path(), "a");
        let path = work.path().display().to_string();
        let known = current(&resolver, &path).await;
        let bin = tempfile::tempdir().unwrap();
        resolver.use_git_for_tests(hung_git(bin.path()));
        let budget = Duration::from_millis(150);
        // A use: no project, and it returns at its deadline.
        let started = std::time::Instant::now();
        let answer = resolver.resolve(&path, Instant::now() + budget).await;
        let took = started.elapsed();
        assert_eq!(answer.err(), Some(Unresolved::TimedOut));
        assert!(took < budget + Duration::from_millis(100), "{took:?}");
        // The pre-send check: not current, at its deadline.
        let started = std::time::Instant::now();
        let check = resolver
            .still_current(&known, Instant::now() + budget)
            .await;
        let took = started.elapsed();
        assert_eq!(check, Err(Unresolved::TimedOut));
        assert!(took < budget + Duration::from_millis(100), "{took:?}");
        assert_eq!(resolver.probes_under_lock_for_tests(), 0);
    }

    /// A probe's file system step that hangs (a stalled network mount)
    /// runs on a blocking thread: the use and the pre-send check still end
    /// at their deadline, as a timeout, even on a single-threaded runtime.
    #[tokio::test(flavor = "current_thread")]
    async fn a_hung_file_system_step_times_out_at_the_deadline() {
        let (resolver, _store) = setup().await;
        let work = tempfile::tempdir().unwrap();
        run(work.path(), &["init", "-q"]);
        commit_in(work.path(), "a");
        let path = work.path().display().to_string();
        let known = current(&resolver, &path).await;
        let (release, held) = std::sync::mpsc::channel::<()>();
        let held = Mutex::new(held);
        resolver.gate_fs_for_tests(Some(Arc::new(move || {
            let _ = ProjectResolver::lock(&held).recv_timeout(Duration::from_secs(10));
        })));
        let budget = Duration::from_millis(150);
        let started = std::time::Instant::now();
        let answer = resolver.resolve(&path, Instant::now() + budget).await;
        let check = resolver
            .still_current(&known, Instant::now() + budget)
            .await;
        let took = started.elapsed();
        resolver.gate_fs_for_tests(None);
        drop(release);
        assert_eq!(answer.err(), Some(Unresolved::TimedOut));
        assert_eq!(check, Err(Unresolved::TimedOut));
        assert!(took < Duration::from_secs(5), "{took:?}");
    }

    #[tokio::test]
    async fn a_held_resolver_answers_no_project_at_once() {
        let (resolver, _store) = setup().await;
        let work = tempfile::tempdir().unwrap();
        let path = work.path().display().to_string();
        resolver.hold_for_tests(true);
        assert!(
            resolver
                .resolve(&path, Instant::now() + RESOLVE_WAIT)
                .await
                .is_err()
        );
        resolver.hold_for_tests(false);
        assert!(current(&resolver, &path).await.key.starts_with("path:"));
    }

    #[tokio::test]
    async fn the_root_commit_is_cached_by_repository_and_head() {
        let (resolver, _store) = setup().await;
        let work = tempfile::tempdir().unwrap();
        run(work.path(), &["init", "-q"]);
        commit_in(work.path(), "a");
        let path = work.path().display().to_string();
        let first = current(&resolver, &path).await;
        let key = first.probe.root_key().expect("a root");
        assert!(matches!(
            ProjectResolver::lock(&resolver.roots).slots.get(&key),
            Some(RootSlot::Ready(info)) if info.roots.first() == first.root_commit.as_ref()
        ));
        // The next use with the same HEAD reuses it.
        current(&resolver, &path).await;
        assert_eq!(ProjectResolver::lock(&resolver.roots).slots.len(), 1);
        commit_in(work.path(), "b");
        let second = current(&resolver, &path).await;
        assert_eq!(second.key, first.key);
        let roots = ProjectResolver::lock(&resolver.roots);
        assert_eq!(roots.slots.len(), 2, "a new HEAD is a new entry");
        assert_eq!(
            roots
                .latest
                .get(&key.common_dir)
                .map(|known| known.head.as_str()),
            second.probe.root_key().map(|key| key.head).as_deref(),
            "the next HEAD walks from this one"
        );
    }

    fn out(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    /// F-ID1 through the daemon's resolver: two worktrees of one repository
    /// on different branches agree, the branch merges an unrelated history
    /// whose root sorts lower, and every checkout still resolves to the
    /// first key, with the lower root recorded as an alias. The incremental
    /// root walk and the cache are on the path.
    #[tokio::test]
    async fn worktrees_agree_and_a_merged_unrelated_history_keeps_the_key() {
        let (resolver, store) = setup().await;
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("main");
        std::fs::create_dir(&main).unwrap();
        run(&main, &["init", "-q", "-b", "main"]);
        commit_in(&main, "a");
        let root = out(&main, &["rev-parse", "HEAD"]);
        let mut other = None;
        for attempt in 0..64 {
            let branch = format!("other{attempt}");
            run(&main, &["checkout", "-q", "--orphan", &branch]);
            run(&main, &["rm", "-q", "-r", "-f", "--cached", "."]);
            commit_in(&main, &format!("{branch}.txt"));
            if out(&main, &["rev-parse", "HEAD"]) < root {
                other = Some(branch);
                break;
            }
        }
        let other = other.expect("a lower root");
        run(&main, &["checkout", "-q", "-f", "main"]);
        let feature = dir.path().join("feature");
        run(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature",
                feature.to_str().unwrap(),
            ],
        );
        let main_path = main.display().to_string();
        let feature_path = feature.display().to_string();
        let first = current(&resolver, &main_path).await;
        assert_eq!(first.key, format!("git:{root}"));
        assert_eq!(current(&resolver, &feature_path).await.key, first.key);
        commit_in(&feature, "f");
        run(
            &feature,
            &[
                "merge",
                "-q",
                "--allow-unrelated-histories",
                "-m",
                "m",
                &other,
            ],
        );
        let merged = current(&resolver, &feature_path).await;
        assert_eq!(merged.roots.len(), 2);
        assert_ne!(merged.roots[0], root, "the merged root sorts lower");
        assert_eq!(merged.key, first.key, "the key never moves");
        assert_eq!(current(&resolver, &main_path).await.key, first.key);
        let registry = store.registry_projects().await.unwrap();
        assert_eq!(registry.len(), 1);
        assert_eq!(registry[0].roots, merged.roots, "the new root is an alias");
        assert_eq!(resolver.probes_under_lock_for_tests(), 0);
    }

    /// A `git` that answers the probe and the remote at once but takes two
    /// seconds for the root walk: the first use of a `HEAD` misses the turn's
    /// budget (and gets no memory), a warmed one answers well inside it. The
    /// remote is read fresh on every use (B11), so only the walk is slow, and
    /// the walk is four times the budget so the cold miss never depends on
    /// how loaded the machine is.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_cached_root_set_keeps_a_turn_inside_its_budget() {
        use std::os::unix::fs::PermissionsExt;
        let (resolver, _store) = setup().await;
        let work = tempfile::tempdir().unwrap();
        run(work.path(), &["init", "-q"]);
        commit_in(work.path(), "a");
        let path = work.path().display().to_string();
        let real = String::from_utf8_lossy(
            &Command::new("sh")
                .args(["-c", "command -v git"])
                .output()
                .unwrap()
                .stdout,
        )
        .trim()
        .to_owned();
        let bin = tempfile::tempdir().unwrap();
        let slow = bin.path().join("git");
        std::fs::write(
            &slow,
            format!(
                "#!/bin/sh\ncase \"$*\" in *rev-list*|*merge-base*) sleep 2;; esac\nexec {real} \"$@\"\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&slow, std::fs::Permissions::from_mode(0o755)).unwrap();
        resolver.use_git_for_tests(slow);
        let budget = Duration::from_millis(500);
        let cold = resolver.resolve(&path, Instant::now() + budget).await;
        assert_eq!(cold.err(), Some(Unresolved::TimedOut), "fails closed");
        // The walk went on in its own task; the next uses find it.
        let warm = resolver
            .resolve(&path, Instant::now() + ROOT_WAIT)
            .await
            .expect("the walk finishes");
        for _ in 0..5 {
            let started = std::time::Instant::now();
            let again = resolver
                .resolve(&path, Instant::now() + budget)
                .await
                .expect("inside the budget");
            assert_eq!(again.key, warm.key);
            assert!(started.elapsed() < budget, "{:?}", started.elapsed());
        }
    }

    #[tokio::test]
    async fn a_merged_projects_scope_set_reads_its_aliases() {
        let (resolver, store) = setup().await;
        let fill = |c: char| -> String { std::iter::repeat_n(c, 40).collect() };
        let a = [fill('a')];
        let b = [fill('b')];
        let sight = |anchor, roots| rein_memory::project::Sighting {
            anchor,
            roots,
            remote: None,
            display_name: "app",
        };
        let first = store
            .assign_project(&sight("path:1", &a[..]))
            .await
            .unwrap();
        let second = store
            .assign_project(&sight("path:2", &b[..]))
            .await
            .unwrap();
        store.merge_projects(&second, &first).await.unwrap();
        let set = resolver.scope_set(&second, true).await.unwrap();
        assert_eq!(set.project.as_deref(), Some(first.as_str()));
        assert_eq!(set.aliases, vec![second.clone()]);
        assert!(set.contains(MemoryScopeKind::Project, &second));
        let plain = resolver.scope_set("path:solo", false).await.unwrap();
        assert_eq!(plain.project.as_deref(), Some("path:solo"));
        assert!(plain.aliases.is_empty());
    }

    /// P1-2: a project the person turned memory off for stays off after it
    /// is merged into another (or loses the winner rule), and a linked
    /// folder that was off stays off: a merge or a link never re-enables a
    /// privacy switch.
    #[tokio::test]
    async fn an_excluded_project_stays_off_after_a_merge_or_a_link() {
        let (_resolver, store) = setup().await;
        let fill = |c: char| -> String { std::iter::repeat_n(c, 40).collect() };
        let (a, b) = ([fill('a')], [fill('b')]);
        let sight = |anchor, roots| rein_memory::project::Sighting {
            anchor,
            roots,
            remote: None,
            display_name: "app",
        };
        let head = store
            .assign_project(&sight("path:1", &a[..]))
            .await
            .unwrap();
        let off = store
            .assign_project(&sight("path:2", &b[..]))
            .await
            .unwrap();
        for key in [&head, &off, &"path:folder".to_owned()] {
            store
                .upsert_project(
                    &ProjectRow {
                        key: key.clone(),
                        display_name: "app".into(),
                        last_path: "/w".into(),
                        root_commit: None,
                        excluded: false,
                    },
                    "host",
                )
                .await
                .unwrap();
        }
        store.set_project_excluded(&off, true).await.unwrap();
        assert!(!checkout_excluded(&store, &head, None).await.unwrap());
        store.merge_projects(&off, &head).await.unwrap();
        // A checkout of either now resolves to the head: memory stays off,
        // and the switch was carried onto the head.
        assert!(checkout_excluded(&store, &head, None).await.unwrap());
        assert!(store.project(&head).await.unwrap().unwrap().excluded);
        // A folder switched off and linked to a project that is on.
        let (other, folder) = ([fill('c')], "path:folder");
        let on = store
            .assign_project(&sight("path:3", &other[..]))
            .await
            .unwrap();
        store.set_project_excluded(folder, true).await.unwrap();
        store.link_project(folder, &on).await.unwrap();
        assert!(!checkout_excluded(&store, &on, None).await.unwrap());
        assert!(checkout_excluded(&store, &on, Some(folder)).await.unwrap());
    }

    /// The structural half of "a probe never runs under the resolver's
    /// locks": the caches use `std` mutexes, whose guards are not `Send`, so
    /// a future that held one across the probe's await would not be `Send`
    /// and could not be spawned or used from the daemon's async paths. This
    /// fails to compile if that ever changes.
    #[allow(dead_code)]
    fn uses_are_send(resolver: Arc<ProjectResolver>, identity: Arc<ProjectIdentity>) {
        fn send<T: Send>(_: T) {}
        let deadline = Instant::now();
        send(async move {
            let _ = resolver.resolve("/tmp", deadline).await;
            let _ = resolver.still_current(&identity, deadline).await;
        });
    }
}
