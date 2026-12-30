//! Skills: one registry per user, content-addressed versions, placement in
//! every harness's skill folders and cross-machine sync.
//!
//! The crate is deliberately split into small modules:
//! - [`frontmatter`] reads the flat YAML head of `SKILL.md`;
//! - [`model`] canonicalises a directory into a bundle and a version hash;
//! - [`store`] keeps metadata in SQLite and bytes under `skills/bundles`;
//! - [`install`] owns the harness layouts and the file operations in them;
//! - [`placement`] decides where a skill goes so each harness sees it once;
//! - [`skillssh`] runs the skills.sh CLI (`npx skills add`) and reads its lock;
//! - [`import`] previews and commits skills already on disk;
//! - [`secret`] refuses to upload credentials;
//! - [`sync`] speaks the connect push/pull protocol;
//! - [`managed`] moves folders rein does not manage aside when managed mode
//!   is on (ADR-076);
//! - `watch` notices edits in the skill folders as they happen (ADR-135).
//!
//! [`SkillsService`] is the object the daemon holds. It is the only place that
//! mutates the registry and the harness folders, so every change emits one
//! `skills_changed` notification (ADR-034, ADR-035, ADR-130).

#![deny(missing_docs)]

pub mod error;
pub mod frontmatter;
pub mod import;
pub mod install;
pub mod managed;
pub mod model;
pub mod placement;
mod reconcile;
pub mod secret;
pub mod skillssh;
pub mod source;
pub mod store;
pub mod sync;
mod watch;

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use chrono::Utc;
use rein_protocol::{
    HarnessKind, HostId, SkillConflict, SkillConflictResolution, SkillDetail, SkillDiff,
    SkillDisabledAction, SkillForeignEntry, SkillForeignKind, SkillImportPreview, SkillInventory,
    SkillManagedAction, SkillManagedChoice, SkillManagedPreview, SkillPackageEntry,
    SkillPackageTool, SkillSource, SkillSummary, SkillSyncState, SkillSyncStatus,
};
use tokio::sync::{Notify, broadcast};

pub use error::SkillError;
pub use install::{HarnessAccess, ManagedMarker, SkillLayout, detect_layouts};
pub use model::{SkillBundle, read_bundle};
pub use sync::{LibrarySwitch, SkillSyncApi};

/// Crate name, used by skeleton tests and startup diagnostics.
pub const CRATE_NAME: &str = "rein-skills";

/// How long after a change the daemon waits before syncing, so a burst of
/// changes is pushed once.
pub const SYNC_DEBOUNCE: Duration = Duration::from_secs(2);
/// How often the daemon syncs when nothing changed.
pub const SYNC_PERIOD: Duration = Duration::from_secs(5 * 60);
/// First retry after the relay could not be reached; doubles up to
/// [`SYNC_MAX_BACKOFF`].
pub const SYNC_FIRST_BACKOFF: Duration = Duration::from_secs(30);
/// Longest wait between retries while offline.
pub const SYNC_MAX_BACKOFF: Duration = Duration::from_secs(10 * 60);
/// Every how many maintenance ticks the harness folders are rescanned.
const SCAN_EVERY_TICKS: u64 = 2;

/// A change the daemon should forward to subscribed clients.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SkillNotice {
    /// The registry or one installed copy changed.
    Changed,
    /// A sync finished or was blocked.
    Sync(SkillSyncStatus),
    /// A folder the switch set aside could not go back (another folder sits
    /// where it was); it is listed under Moved aside.
    FolderKept {
        /// The skill's name.
        name: String,
        /// Where it could not go back to.
        path: String,
    },
}

/// Why a sync does not apply what it pulled (ADR-135).
enum PullStop {
    /// The answer was served under another switch revision than the one
    /// the sync read; the switch it names, when it names one.
    ServedElsewhere(Option<sync::LibrarySwitch>),
    /// The pull did not happen or failed, or the switch moved while it was
    /// out ([`SkillError::SyncOff`]).
    Failed(SkillError),
}

/// The account's sync switch as the daemon knows it (ADR-135), shared
/// with MCP sync (ADR-136).
use rein_protocol::library_sync::LibrarySyncView;

/// The skill service held in daemon `AppState`.
pub struct SkillsService {
    registry: store::Registry,
    layouts: Vec<SkillLayout>,
    /// The shared `~/.agents/skills` folder, when any harness reads it.
    shared: Option<PathBuf>,
    /// The skills.sh CLI's lock file.
    skills_sh_lock: Option<PathBuf>,
    /// Whether folder links work on this computer.
    links: bool,
    machine_id: String,
    host: HostId,
    data_dir: PathBuf,
    sync_api: Option<Arc<dyn SkillSyncApi>>,
    notify: broadcast::Sender<SkillNotice>,
    status: RwLock<SkillSyncStatus>,
    stash: managed::Stash,
    /// Serialises every change to the harness directories, so the managed
    /// sweep never sees a copy whose install row is not written yet.
    fs: tokio::sync::Mutex<()>,
    /// Never two syncs at once.
    sync_gate: tokio::sync::Mutex<()>,
    /// Wakes the background sync after a registry change.
    sync_wake: Notify,
    /// Wakes the background sync at once: another machine changed
    /// something (a relay notice, ADR-135).
    pull_wake: Notify,
    /// The Connect session sync belongs to now, the account's "Sync skills
    /// and MCP servers" switch as the daemon last learned it, and the epoch
    /// every switch notice moves (ADR-135).
    library_sync: Mutex<LibrarySyncView>,
    /// `npx` for skills.sh packages; `None` falls back to git.
    npx: Mutex<Option<PathBuf>>,
    /// Content keys by version, for twin detection.
    content_keys: Mutex<HashMap<String, String>>,
    /// Whether this file system keeps the executable bit (not on Windows).
    /// Where it does not, a folder is compared with a version without
    /// looking at the bit, so rein's own copy of an executable file never
    /// reads back as a local edit ([`model::same_files_ignoring_exec`]).
    exec_bits: bool,
    /// How the background sync paces itself.
    timing: SyncTiming,
    /// skills.sh package adds whose CLI is still running.
    packages_running: std::sync::atomic::AtomicUsize,
    /// Test hook: runs once a switch notice passed its session check.
    #[cfg(test)]
    notice_checked: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

/// Counts one running package add for as long as it lives.
struct PackageRun<'a>(&'a std::sync::atomic::AtomicUsize);

impl<'a> PackageRun<'a> {
    fn start(counter: &'a std::sync::atomic::AtomicUsize) -> Self {
        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Self(counter)
    }
}

impl Drop for PackageRun<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// How the background sync paces itself.
#[derive(Clone, Copy, Debug)]
struct SyncTiming {
    debounce: Duration,
    period: Duration,
    first_backoff: Duration,
    max_backoff: Duration,
}

impl Default for SyncTiming {
    fn default() -> Self {
        Self {
            debounce: SYNC_DEBOUNCE,
            period: SYNC_PERIOD,
            first_backoff: SYNC_FIRST_BACKOFF,
            max_backoff: SYNC_MAX_BACKOFF,
        }
    }
}

impl std::fmt::Debug for SkillsService {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SkillsService")
            .field("layouts", &self.layouts.len())
            .field("host", &self.host)
            .finish_non_exhaustive()
    }
}

impl SkillsService {
    /// Opens the registry under `data_dir` and detects the host layouts.
    pub async fn open(
        data_dir: &Path,
        host: HostId,
        sync_api: Option<Arc<dyn SkillSyncApi>>,
    ) -> Result<Self, SkillError> {
        Self::open_managed(data_dir, host, sync_api, &HarnessAccess::default()).await
    }

    /// [`Self::open`] on a managed computer: only the harnesses `access`
    /// allows count as detected, and a pinned one by its pin alone.
    pub async fn open_managed(
        data_dir: &Path,
        host: HostId,
        sync_api: Option<Arc<dyn SkillSyncApi>>,
        access: &HarnessAccess,
    ) -> Result<Self, SkillError> {
        let home = home_dir().ok_or_else(|| {
            SkillError::InvalidSource("could not resolve the user home directory".to_owned())
        })?;
        let mut layouts = detect_layouts(&home, None);
        access.apply(&mut layouts);
        let mut service = Self::with_layouts(data_dir, host, layouts, sync_api).await?;
        service.skills_sh_lock = Some(install::skills_sh_lock(&home));
        *service.npx.get_mut().unwrap_or_else(|p| p.into_inner()) = skillssh::find_npx();
        Ok(service)
    }

    /// Opens the registry over a sandbox home: every harness folder is under
    /// `home`, and the environment overrides (`$CODEX_HOME` and the rest)
    /// are ignored. Daemon tests and any daemon not pointed at the person's
    /// own folders use this, so they never read or move a real skill folder.
    pub async fn open_sandbox(
        data_dir: &Path,
        host: HostId,
        sync_api: Option<Arc<dyn SkillSyncApi>>,
        home: &Path,
    ) -> Result<Self, SkillError> {
        Self::open_sandbox_managed(data_dir, host, sync_api, home, &HarnessAccess::default()).await
    }

    /// [`Self::open_sandbox`] on a managed computer (see
    /// [`Self::open_managed`]). A harness `access` says nothing about counts
    /// as present, as in every sandbox.
    pub async fn open_sandbox_managed(
        data_dir: &Path,
        host: HostId,
        sync_api: Option<Arc<dyn SkillSyncApi>>,
        home: &Path,
        access: &HarnessAccess,
    ) -> Result<Self, SkillError> {
        let mut layouts = install::sandbox_layouts(home);
        access.apply(&mut layouts);
        Self::with_layouts(data_dir, host, layouts, sync_api).await
    }

    /// Opens the registry with explicit layouts (tests and alternate homes).
    /// The shared folder is the one the layouts name; the skills.sh lock file
    /// sits next to it, and `npx` is not used until [`Self::set_npx`].
    pub async fn with_layouts(
        data_dir: &Path,
        host: HostId,
        layouts: Vec<SkillLayout>,
        sync_api: Option<Arc<dyn SkillSyncApi>>,
    ) -> Result<Self, SkillError> {
        let registry = store::Registry::open(data_dir).await?;
        let machine_id = registry.machine_id().await?;
        let (notify, _) = broadcast::channel(64);
        let idle = SkillSyncStatus {
            state: SkillSyncState::Idle,
            last_sync: None,
            pushed: 0,
            pulled: 0,
            conflicts: 0,
            etag: None,
            message: None,
            hint: None,
            blocked: Vec::new(),
        };
        // All sync state belongs to the session signed in now; any other
        // session's is gone before the first sync (ADR-135).
        let session = sync_api.as_ref().and_then(|api| api.session());
        sync_state_for(&registry, session.as_deref()).await?;
        let signed_in = session.is_some();
        let status = if signed_in {
            idle
        } else {
            signed_out_status(&idle)
        };
        let shared = layouts.iter().find_map(|layout| layout.shared_root.clone());
        let skills_sh_lock = shared
            .as_ref()
            .and_then(|shared| shared.parent())
            .map(|agents| agents.join(".skill-lock.json"));
        let links = install::links_work(&data_dir.join("skills").join(".link-probe"));
        Ok(Self {
            registry,
            layouts,
            shared,
            skills_sh_lock,
            links,
            machine_id,
            host,
            data_dir: data_dir.to_path_buf(),
            sync_api,
            notify,
            status: RwLock::new(status),
            stash: managed::Stash::new(data_dir),
            fs: tokio::sync::Mutex::new(()),
            sync_gate: tokio::sync::Mutex::new(()),
            sync_wake: Notify::new(),
            pull_wake: Notify::new(),
            library_sync: Mutex::new(LibrarySyncView::of(session)),
            npx: Mutex::new(None),
            content_keys: Mutex::new(HashMap::new()),
            exec_bits: model::EXEC_BITS,
            timing: SyncTiming::default(),
            packages_running: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            notice_checked: Mutex::new(None),
        })
    }

    /// Uses `program` as `npx` for skills.sh packages (`None`: rein's git
    /// download).
    pub fn set_npx(&self, program: Option<PathBuf>) {
        *self.npx.lock().unwrap_or_else(|p| p.into_inner()) = program;
    }

    /// Subscribes to change notifications.
    pub fn subscribe(&self) -> broadcast::Receiver<SkillNotice> {
        self.notify.subscribe()
    }

    /// The host id carried by `skills_changed`.
    pub fn host(&self) -> &HostId {
        &self.host
    }

    /// The stable machine id used in version vectors.
    pub fn machine_id(&self) -> &str {
        &self.machine_id
    }

    /// Current sync status.
    pub fn sync_status(&self) -> SkillSyncStatus {
        self.status
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// The Connect session signed in right now ([`SkillSyncApi::session`]).
    fn current_session(&self) -> Option<String> {
        self.sync_api.as_ref().and_then(|api| api.session())
    }

    /// Re-reads the connect session and, when sign-in changed since the last
    /// look, publishes the new status. Returns the current status. Another
    /// session than the one sync belongs to (a sign-in, a sign-out, another
    /// account) wakes the sync loop, which starts sync over for it
    /// ([`Self::follow_session`]).
    pub fn refresh_session(&self) -> SkillSyncStatus {
        let session = self.current_session();
        if self.library_sync_view().session != session {
            self.session_moved();
        }
        let signed_in = session.is_some();
        let current = self.sync_status();
        let next = match (signed_in, current.state) {
            // A running sync reports its own outcome.
            (_, SkillSyncState::Syncing) | (false, SkillSyncState::SignedOut) => return current,
            (false, _) => signed_out_status(&current),
            (true, SkillSyncState::SignedOut) => SkillSyncStatus {
                state: SkillSyncState::Idle,
                message: None,
                hint: None,
                ..current
            },
            (true, _) => return current,
        };
        self.set_status(next.clone());
        self.emit_sync(next.clone());
        next
    }

    /// The Connect session may have changed (the daemon's connect client
    /// says so the moment it stores another one). Only wakes the sync
    /// loop, which re-reads the session: callable from anywhere, including
    /// while the client holds its own locks.
    pub fn session_moved(&self) {
        self.pull_wake.notify_one();
    }

    /// Makes all of sync belong to the Connect session signed in now
    /// (ADR-135): when it is another one than sync belongs to (a sign-out,
    /// another account, another sign-in), sync starts over.
    pub async fn follow_session(&self) -> Result<(), SkillError> {
        if self.library_sync_view().session == self.current_session() {
            return Ok(());
        }
        let _gate = self.sync_gate.lock().await;
        self.follow_session_locked().await.map(|_| ())
    }

    /// [`Self::follow_session`] with the sync gate held, so no sync is in
    /// flight: an account change is a hard reset of skill sync. Everything
    /// kept for the last session goes (the pull cursor, what was pushed,
    /// what the relay stores, the switch and its revision), the status
    /// starts fresh, and a new session syncs from its beginning at once.
    /// Returns the session signed in now.
    async fn follow_session_locked(&self) -> Result<Option<String>, SkillError> {
        let session = self.current_session();
        if self.library_sync_view().session == session {
            return Ok(session);
        }
        let conflicts = {
            let _fs = self.fs.lock().await;
            sync_state_for(&self.registry, session.as_deref()).await?;
            self.registry.conflicts().await?.len() as u32
        };
        let fresh = SkillSyncStatus {
            state: SkillSyncState::Idle,
            last_sync: None,
            pushed: 0,
            pulled: 0,
            conflicts,
            etag: None,
            message: None,
            hint: None,
            blocked: Vec::new(),
        };
        let status = if session.is_some() {
            fresh
        } else {
            signed_out_status(&fresh)
        };
        {
            // After the registry: a notice for the new session is taken
            // only once its state is the new session's. The view and the
            // fresh status change under one hold of the view lock, which a
            // notice holds from its session check to its status, so the
            // last session's notice can't land in between.
            let mut view = self.library_sync_view();
            view.reset(session.clone());
            self.set_status(status.clone());
            self.emit_sync(status);
        }
        if session.is_some() {
            self.pull_wake.notify_one();
        }
        Ok(session)
    }

    /// Another machine changed the skills on rein-connect (a relay notice,
    /// ADR-135): pull at once instead of on the next timer. `seq` is the
    /// account's cursor after that change; a registry already there has
    /// nothing to pull. Notices that arrive while a sync runs become one
    /// more sync after it, never a second one alongside. `session` is the
    /// Connect session the notice came over: one from a session sync does
    /// not belong to (a socket still open across a sign-in) is ignored.
    pub async fn remote_changed(&self, session: &str, seq: Option<&str>) {
        if !self.library_sync_view().is_of(session) {
            return;
        }
        if let Some(seq) = seq.and_then(|seq| seq.parse::<i64>().ok()) {
            let have = self
                .registry
                .state("sync_etag")
                .await
                .ok()
                .flatten()
                .and_then(|etag| etag.parse::<i64>().ok());
            if have.is_some_and(|have| have >= seq) {
                return;
            }
        }
        self.pull_wake.notify_one();
    }

    /// Whether managed mode is on for this machine.
    ///
    /// Managed mode is a Labs feature (ADR-076): it is on only while both the
    /// Labs switch and the mode itself are on.
    pub async fn managed(&self) -> Result<bool, SkillError> {
        Ok(self.managed_labs().await?
            && self.registry.state(managed::MODE_KEY).await?.as_deref() == Some("1"))
    }

    /// Whether Settings → Labs → Manage skill folders with rein is on.
    pub async fn managed_labs(&self) -> Result<bool, SkillError> {
        Ok(self.registry.state(managed::LABS_KEY).await?.as_deref() == Some("1"))
    }

    fn labs_refusal() -> SkillError {
        SkillError::Blocked {
            message: "managed skill folders are a Labs feature, and it is off on this machine"
                .to_owned(),
            hint: "Turn on Settings → Labs → Manage skill folders with rein first".to_owned(),
        }
    }

    /// Turns the Labs switch on or off. Off also turns managed mode off and
    /// puts set-aside folders back, as turning the mode off does.
    pub async fn set_managed_labs(&self, enabled: bool) -> Result<SkillInventory, SkillError> {
        let result = {
            let _fs = self.fs.lock().await;
            // Either way the mode ends up off: turning Labs on never re-arms
            // a mode left from before without the review, and turning it off
            // puts set-aside folders back.
            match self.turn_off_locked().await {
                Ok(()) => {
                    self.registry
                        .set_state(managed::LABS_KEY, if enabled { "1" } else { "0" })
                        .await
                }
                Err(error) => Err(error),
            }
        };
        self.emit_changed();
        result?;
        self.list().await
    }

    /// The registry, what each harness sees, duplicates and sync state.
    pub async fn list(&self) -> Result<SkillInventory, SkillError> {
        let records = self.registry.list().await?;
        let installs = self.registry.installs(&self.machine_id).await?;
        let conflicts = self.registry.conflicts().await?;
        let disk = self.disk().await?;
        let skills = records
            .iter()
            .map(|record| self.summary_with(&disk, record, &installs, &conflicts))
            .collect();
        Ok(SkillInventory {
            skills,
            harnesses: self
                .layouts
                .iter()
                .map(|layout| rein_protocol::SkillHarnessAvailability {
                    harness: layout.harness,
                    detected: layout.detected,
                    user_root: layout
                        .user_root
                        .as_ref()
                        .map(|path| path.display().to_string()),
                    project_root: layout
                        .project_root
                        .as_ref()
                        .map(|path| path.display().to_string()),
                    also_reads: self
                        .layouts
                        .iter()
                        .filter(|other| {
                            other.harness != layout.harness
                                && other.user_root.as_ref().is_some_and(|root| {
                                    layout
                                        .reads_other
                                        .iter()
                                        .any(|read| install::same_dir(read, root))
                                })
                        })
                        .map(|other| other.harness)
                        .collect(),
                    reads: layout
                        .reads()
                        .iter()
                        .map(|path| path.display().to_string())
                        .collect(),
                })
                .collect(),
            sync: Some(self.refresh_session()),
            managed: self.managed().await?,
            managed_labs: self.managed_labs().await?,
            disabled: self
                .stash
                .list()
                .iter()
                .filter(|record| record.hidden_for.is_none())
                .map(managed::StashRecord::to_entry)
                .collect(),
            shared_root: self.shared.as_ref().map(|path| path.display().to_string()),
            links: self.links,
            duplicates: self.duplicates(&disk, &records),
            twins: self.twins(&records).await,
        })
    }

    fn summary_with(
        &self,
        disk: &reconcile::Disk,
        record: &store::SkillRecord,
        installs: &[store::InstallRow],
        conflicts: &[store::ConflictRow],
    ) -> SkillSummary {
        let count = conflicts
            .iter()
            .filter(|conflict| conflict.conflict.skill_id == record.id)
            .count() as u32;
        let states = self.install_states(disk, record, installs);
        let mut summary = record.summary(states, count);
        summary.skills_sh = self.skills_sh_source(disk, &record.name);
        summary
    }

    /// Adds a skill and turns it on for the selected harnesses (off for the
    /// other detected ones; none selected adds it to the registry only).
    pub async fn add(
        &self,
        source: &SkillSource,
        harnesses: &[HarnessKind],
        name_override: Option<&str>,
    ) -> Result<SkillSummary, SkillError> {
        let mut loaded = source::load_source_async(source).await?;
        if let Some(name) = name_override.filter(|name| !name.trim().is_empty()) {
            model::rename_bundle(&mut loaded.bundle, name)?;
        }
        let _fs = self.fs.lock().await;
        self.add_loaded(loaded, harnesses).await
    }

    async fn add_loaded(
        &self,
        loaded: source::LoadedSource,
        harnesses: &[HarnessKind],
    ) -> Result<SkillSummary, SkillError> {
        if loaded.bundle.manifest.name.trim().is_empty() {
            return Err(SkillError::InvalidSkill {
                path: "SKILL.md".to_owned(),
                reason: "the skill has no name".to_owned(),
            });
        }
        for harness in harnesses {
            if self.layout(*harness).is_none() {
                return Err(SkillError::InvalidSource(format!(
                    "{harness:?} has no skill directory on this host"
                )));
            }
        }
        let now = Utc::now();
        let version = loaded.bundle.version();
        let record = match self
            .registry
            .find_by_name(&loaded.bundle.manifest.name)
            .await?
        {
            Some(existing) if existing.version == version => existing,
            Some(existing) => {
                self.registry
                    .record_conflict(
                        &existing.id,
                        &existing.name,
                        Some(&existing.version),
                        &loaded.bundle,
                        &loaded.source,
                        "a different version already uses this name",
                        now,
                    )
                    .await?;
                self.emit_changed();
                return Err(SkillError::Conflict(format!(
                    "{} already exists at version {}",
                    existing.name, existing.version
                )));
            }
            None => {
                self.registry
                    .insert(&loaded.bundle, &loaded.source, now)
                    .await?
            }
        };
        for layout in &self.layouts {
            self.registry
                .set_install(
                    &record.id,
                    layout.harness,
                    &self.machine_id,
                    "",
                    harnesses.contains(&layout.harness),
                    now,
                )
                .await?;
        }
        self.reconcile_skill_locked(&record.id).await?;
        self.emit_changed();
        self.summary_now(&record.id).await
    }

    /// Replaces the current version and refreshes rein's copies.
    pub async fn update(
        &self,
        skill_id: &str,
        source: &SkillSource,
    ) -> Result<SkillSummary, SkillError> {
        let existing = self.registry.get(skill_id).await?;
        let loaded = source::load_source_async(source).await?;
        let _fs = self.fs.lock().await;
        if loaded.bundle.version() == existing.version {
            return self.summary_now(&existing.id).await;
        }
        let record = self
            .registry
            // Read before the source was loaded: a change that landed since
            // fails the compare-and-set instead of being overwritten.
            .update(
                skill_id,
                existing.revision,
                &loaded.bundle,
                &loaded.source,
                Utc::now(),
            )
            .await?;
        self.reconcile_skill_locked(&record.id).await?;
        self.emit_changed();
        self.summary_now(&record.id).await
    }

    /// Removes a skill: rein's copies and links are deleted (when rein can
    /// rebuild them), anyone else's folder is set aside and listed under
    /// Moved aside, and the registry row becomes a tombstone that sync
    /// carries to other machines.
    pub async fn remove(&self, skill_id: &str) -> Result<(), SkillError> {
        let _fs = self.fs.lock().await;
        let record = self.registry.get(skill_id).await?;
        let now = Utc::now();
        for layout in &self.layouts {
            self.registry
                .set_install(&record.id, layout.harness, &self.machine_id, "", false, now)
                .await?;
        }
        self.reconcile_skill_locked(&record.id).await?;
        self.drop_placements_locked(&record.id).await?;
        for layout in &self.layouts {
            self.registry
                .clear_install(&record.id, layout.harness, &self.machine_id)
                .await?;
        }
        self.registry.remove(&record.id, now).await?;
        self.emit_changed();
        Ok(())
    }

    /// Turns one skill on (every detected harness sees it exactly once) or
    /// off (none does) on this machine.
    pub async fn set_on(&self, skill_id: &str, on: bool) -> Result<SkillSummary, SkillError> {
        let _fs = self.fs.lock().await;
        let record = self.registry.get(skill_id).await?;
        // One switch: on or off for every harness, here and on every other
        // machine, including harnesses this machine does not have.
        let mut harnesses: BTreeSet<String> = self
            .layouts
            .iter()
            .map(|layout| layout.harness.slug().to_owned())
            .collect();
        if let Some(choice) = self.registry.enablement(&record.id).await? {
            harnesses.extend(choice.harnesses.into_keys());
        }
        self.record_enablement_locked(&record.id, harnesses, on)
            .await?;
        if on {
            self.switch_on_locked(&record.id, true).await?;
        } else {
            let now = Utc::now();
            for layout in &self.layouts {
                self.registry
                    .set_install(&record.id, layout.harness, &self.machine_id, "", false, now)
                    .await?;
            }
        }
        self.reconcile_skill_locked(&record.id).await?;
        self.emit_changed();
        self.summary_now(&record.id).await
    }

    /// Turns a skill on for every detected harness: what its switch set
    /// aside comes back first. Something that cannot go back (another folder
    /// took its place) is listed under Moved aside and, with `notify`, the
    /// person is told. The caller holds the folder lock and places the skill.
    async fn switch_on_locked(&self, skill_id: &str, notify: bool) -> Result<(), SkillError> {
        for (name, path) in self.restore_hidden_locked(skill_id).await? {
            if notify {
                let _ = self.notify.send(SkillNotice::FolderKept { name, path });
            }
        }
        let now = Utc::now();
        for layout in &self.layouts {
            self.registry
                .set_install(
                    skill_id,
                    layout.harness,
                    &self.machine_id,
                    "",
                    layout.detected,
                    now,
                )
                .await?;
        }
        Ok(())
    }

    /// Turns one skill on or off for one harness on this machine (the
    /// per-harness choice in the details dialog).
    pub async fn set_enabled(
        &self,
        skill_id: &str,
        harness: HarnessKind,
        enabled: bool,
    ) -> Result<SkillSummary, SkillError> {
        let _fs = self.fs.lock().await;
        let record = self.registry.get(skill_id).await?;
        if self.layout(harness).is_none() {
            return Err(SkillError::InvalidSource(format!(
                "{harness:?} is not installed"
            )));
        }
        if enabled {
            // What the switch set aside comes back; the placement then sets
            // aside again only what is still off.
            for (name, path) in self.restore_hidden_locked(&record.id).await? {
                let _ = self.notify.send(SkillNotice::FolderKept { name, path });
            }
        }
        self.registry
            .set_install(
                &record.id,
                harness,
                &self.machine_id,
                "",
                enabled,
                Utc::now(),
            )
            .await?;
        self.record_enablement_locked(&record.id, [harness.slug().to_owned()], enabled)
            .await?;
        self.reconcile_skill_locked(&record.id).await?;
        self.emit_changed();
        self.summary_now(&record.id).await
    }

    /// Keeps one folder of a duplicated skill: every other folder with that
    /// name is removed when rein placed it (and can rebuild it) and set aside
    /// otherwise. A kept folder with another version becomes the registry
    /// version.
    pub async fn resolve_duplicate(
        &self,
        name: &str,
        keep_path: &str,
    ) -> Result<SkillInventory, SkillError> {
        {
            let _fs = self.fs.lock().await;
            let disk = self.disk().await?;
            let keep = disk
                .entries
                .iter()
                .find(|entry| entry.name == name && entry.path.display().to_string() == keep_path)
                .cloned()
                .ok_or_else(|| SkillError::NotFound(keep_path.to_owned()))?;
            for entry in disk
                .entries
                .iter()
                .filter(|entry| entry.name == name && entry.identity != keep.identity)
            {
                match disk.placements.get(&entry.path.display().to_string()) {
                    Some(row) => self.remove_placed(&entry.path, row).await?,
                    None => {
                        install::remove_marker(&entry.path).ok();
                        self.stash_path(&entry.path, &entry.readers)?;
                    }
                }
            }
            let now = Utc::now();
            if let Some(record) = self.registry.find_by_name(name).await?
                && keep.version.as_deref() != Some(record.version.as_str())
            {
                let bundle = model::read_bundle(&keep.path)?;
                let source = match disk.lock.get(name) {
                    Some(lock) if keep.shared => SkillSource::SkillsSh {
                        package: lock.source.clone(),
                        skill: name.to_owned(),
                        skill_path: lock.skill_path.clone(),
                    },
                    _ => record.source.clone(),
                };
                self.registry
                    .update(&record.id, record.revision, &bundle, &source, now)
                    .await?;
            }
            if let Some(record) = self.registry.find_by_name(name).await? {
                self.reconcile_skill_locked(&record.id).await?;
            } else {
                self.reconcile_all_locked().await?;
            }
        }
        self.emit_changed();
        self.list().await
    }

    /// The skills a skills.sh package offers.
    pub async fn list_package(&self, package: &str) -> Result<Vec<SkillPackageEntry>, SkillError> {
        let package = skillssh::validate_package(package)?;
        if let Some(cli) = self.cli() {
            match cli.list(&package).await {
                Ok(entries) if !entries.is_empty() => return Ok(entries),
                Ok(_) => {}
                Err(error) => tracing::info!(%error, "skills CLI listing failed; trying git"),
            }
        }
        let checkout = self.clone_package(&package).await?;
        let found = skillssh::find_in_repo(&checkout.dir, &[]);
        let entries = found
            .into_iter()
            .map(|(name, path)| SkillPackageEntry {
                description: model::read_bundle(&path)
                    .map(|bundle| bundle.manifest.description)
                    .unwrap_or_default(),
                name,
            })
            .collect();
        Ok(entries)
    }

    /// Installs skills from a skills.sh package with the real CLI (so the
    /// layout matches `npx skills add` in a terminal), or with rein's git
    /// download when Node.js is missing, and turns them on.
    pub async fn add_package(
        &self,
        package: &str,
        skills: &[String],
    ) -> Result<(Vec<SkillSummary>, SkillPackageTool), SkillError> {
        self.add_package_checked(package, skills, || Ok(())).await
    }

    /// Recheck the caller after a scan or download, before changing the
    /// shared installation. Once the CLI writes, finish reconciling it.
    pub async fn add_package_checked(
        &self,
        package: &str,
        skills: &[String],
        check: impl Fn() -> Result<(), SkillError>,
    ) -> Result<(Vec<SkillSummary>, SkillPackageTool), SkillError> {
        let package = skillssh::validate_package(package)?;
        let skills: Vec<String> = skills
            .iter()
            .map(|skill| skillssh::validate_skill(skill))
            .collect::<Result<_, _>>()?;
        let detected = self.detected_harnesses();
        if let Some(cli) = self.cli() {
            let agents: Vec<&str> = detected
                .iter()
                .filter_map(|harness| skillssh::agent_name(*harness))
                .collect();
            let installed = {
                // While the CLI writes into the shared folder (up to minutes)
                // the periodic scan stays away from half-written folders.
                let _running = PackageRun::start(&self.packages_running);
                // A scan that started before the count went up finishes
                // first: taking the folder lock waits for it.
                drop(self.fs.lock().await);
                check()?;
                cli.add(&package, &skills, &agents).await?
            };
            let _fs = self.fs.lock().await;
            let lock = self
                .skills_sh_lock
                .as_deref()
                .map(skillssh::read_lock)
                .unwrap_or_default();
            let mut summaries = Vec::new();
            for skill in installed {
                let bundle = model::read_bundle(&skill.path)?;
                let entry = lock.get(&skill.name);
                let loaded = source::LoadedSource {
                    bundle,
                    source: SkillSource::SkillsSh {
                        package: entry
                            .map_or_else(|| package.clone(), |entry| entry.source.clone()),
                        skill: skill.name.clone(),
                        skill_path: entry.and_then(|entry| entry.skill_path.clone()),
                    },
                };
                // Adding a package again is "I want this, now": the skill is
                // turned on, and a newer version the CLI just wrote is an
                // update. Only for the same skills.sh package; a skill of
                // that name from anywhere else stays a conflict.
                let existing = self
                    .registry
                    .find_by_name(&loaded.bundle.manifest.name)
                    .await?
                    .filter(|existing| same_package(&existing.source, &loaded.source));
                match existing {
                    Some(existing) => {
                        let record = if existing.version == loaded.bundle.version() {
                            existing
                        } else {
                            self.registry
                                .update(
                                    &existing.id,
                                    existing.revision,
                                    &loaded.bundle,
                                    &loaded.source,
                                    Utc::now(),
                                )
                                .await?
                        };
                        // What the switch set aside is older than what the
                        // CLI just installed; it is listed, not announced.
                        self.switch_on_locked(&record.id, false).await?;
                        self.reconcile_skill_locked(&record.id).await?;
                        self.emit_changed();
                        summaries.push(self.summary_now(&record.id).await?);
                    }
                    None => summaries.push(self.add_loaded(loaded, &detected).await?),
                }
            }
            return Ok((summaries, SkillPackageTool::Npx));
        }
        let checkout = self.clone_package(&package).await?;
        let found = skillssh::find_in_repo(&checkout.dir, &skills);
        if found.is_empty() {
            return Err(SkillError::InvalidSource(format!(
                "{package} has no skill {}",
                if skills.is_empty() {
                    String::new()
                } else {
                    skills.join(", ")
                }
            )));
        }
        if skills.is_empty() && found.len() > 1 {
            return Err(SkillError::InvalidSource(format!(
                "{package} has {} skills; choose which to add",
                found.len()
            )));
        }
        let _fs = self.fs.lock().await;
        let mut summaries = Vec::new();
        for (name, path) in found {
            let subdir = path
                .strip_prefix(&checkout.dir)
                .ok()
                .map(|relative| relative.to_string_lossy().replace('\\', "/"))
                .filter(|relative| !relative.is_empty());
            let loaded = source::LoadedSource {
                bundle: model::read_bundle(&path)?,
                source: SkillSource::Git {
                    url: skillssh::git_url(&package),
                    commit: checkout.commit.clone(),
                    subdir,
                },
            };
            let _ = name;
            check()?;
            summaries.push(self.add_loaded(loaded, &detected).await?);
        }
        Ok((summaries, SkillPackageTool::Git))
    }

    fn cli(&self) -> Option<skillssh::SkillsCli> {
        let program = self.npx.lock().unwrap_or_else(|p| p.into_inner()).clone()?;
        Some(skillssh::SkillsCli {
            program,
            home: self
                .shared
                .as_ref()
                .and_then(|shared| shared.parent())
                .and_then(Path::parent)
                .map(Path::to_path_buf),
            workdir: self.data_dir.join("skills").join("cli"),
            timeout: skillssh::CLI_TIMEOUT,
        })
    }

    async fn clone_package(&self, package: &str) -> Result<Checkout, SkillError> {
        let dir = std::env::temp_dir().join(format!("rein-skill-pkg-{}", uuid::Uuid::now_v7()));
        match source::clone_head(&skillssh::git_url(package), &dir).await {
            Ok(commit) => Ok(Checkout { dir, commit }),
            Err(error) => {
                let _ = std::fs::remove_dir_all(&dir);
                Err(error)
            }
        }
    }

    fn detected_harnesses(&self) -> Vec<HarnessKind> {
        self.layouts
            .iter()
            .filter(|layout| layout.detected)
            .map(|layout| layout.harness)
            .collect()
    }

    /// Scans harness directories for importable skills.
    pub async fn import_preview(&self) -> Result<SkillImportPreview, SkillError> {
        Ok(import::scan(&self.layouts, &self.registry).await?.preview)
    }

    /// Imports the selected candidates. With `manage`, each imported or
    /// already-present plain folder whose files match the registry version
    /// is recorded as rein's copy, so later versions replace it. Returns how
    /// many candidates were imported plus adopted.
    pub async fn import_commit(
        &self,
        candidate_ids: &[String],
        manage: bool,
    ) -> Result<u32, SkillError> {
        let _fs = self.fs.lock().await;
        // In managed mode a folder rein does not own is moved aside by the
        // next sweep, so an import always takes the folder over.
        let manage = manage || self.managed().await?;
        self.import_commit_locked(candidate_ids, manage).await
    }

    async fn import_commit_locked(
        &self,
        candidate_ids: &[String],
        manage: bool,
    ) -> Result<u32, SkillError> {
        let now = Utc::now();
        let outcomes = import::commit(&self.layouts, &self.registry, candidate_ids, now).await?;
        let mut count = 0u32;
        let mut touched = BTreeSet::new();
        for outcome in &outcomes {
            let (skill_id, target, added) = match outcome {
                import::CommitOutcome::Added { skill_id, target } => (skill_id, target, true),
                import::CommitOutcome::Duplicate { skill_id, target } => (skill_id, target, false),
                import::CommitOutcome::Conflict { .. } => continue,
            };
            let adopted = manage && self.adopt(skill_id, target, now).await?;
            if added || adopted {
                count += 1;
            }
            touched.insert(skill_id.clone());
        }
        for skill_id in touched {
            if let Err(error) = self.reconcile_skill_locked(&skill_id).await {
                tracing::warn!(skill = %skill_id, %error, "could not place an imported skill");
            }
        }
        self.emit_changed();
        Ok(count)
    }

    /// Records one imported plain folder as rein's copy; returns whether
    /// rein now manages it. The harnesses reading it are turned on.
    async fn adopt(
        &self,
        skill_id: &str,
        target: &import::ImportTarget,
        now: chrono::DateTime<Utc>,
    ) -> Result<bool, SkillError> {
        let Some(root) = target.path.parent().map(Path::to_path_buf) else {
            return Ok(false);
        };
        // A folder in the shared root belongs to whoever put it there (the
        // skills CLI); rein reuses it without taking it over.
        if self
            .shared
            .as_deref()
            .is_some_and(|shared| install::same_dir(shared, &root))
        {
            return Ok(false);
        }
        let record = self.registry.get(skill_id).await?;
        let outcome = install::adopt_folder(
            &root,
            &target.path,
            &record.id,
            &record.name,
            &record.version,
        )?;
        if outcome != install::AdoptOutcome::Adopted {
            tracing::info!(
                skill = %record.name,
                path = %target.path.display(),
                ?outcome,
                "left a harness skill folder unmanaged"
            );
            return Ok(false);
        }
        self.registry
            .set_placement(
                &self.machine_id,
                &store::PlacementRow {
                    path: target.path.display().to_string(),
                    skill_id: record.id.clone(),
                    kind: store::PlacementKind::Copy,
                    version: record.version.clone(),
                },
                now,
            )
            .await?;
        for harness in self.root_harnesses_of(&target.path) {
            self.registry
                .set_install(&record.id, harness, &self.machine_id, "", true, now)
                .await?;
        }
        Ok(true)
    }

    /// Conflicts the UI can render.
    pub async fn conflicts(&self) -> Result<Vec<SkillConflict>, SkillError> {
        Ok(self
            .registry
            .conflicts()
            .await?
            .into_iter()
            .map(|row| row.conflict)
            .collect())
    }

    /// Applies one conflict resolution.
    pub async fn resolve_conflict(
        &self,
        conflict_id: &str,
        resolution: SkillConflictResolution,
    ) -> Result<(), SkillError> {
        let _fs = self.fs.lock().await;
        let row = self.registry.conflict(conflict_id).await?;
        if row.resolved {
            return Ok(());
        }
        let candidate = self.registry.bundle(&row.candidate_version).await?;
        let now = Utc::now();
        match resolution {
            SkillConflictResolution::KeepLocal => {}
            SkillConflictResolution::KeepRemote => {
                match self.registry.get(&row.conflict.skill_id).await {
                    Ok(existing) => {
                        let record = self
                            .registry
                            .update(
                                &existing.id,
                                existing.revision,
                                &candidate,
                                &row.candidate_source,
                                now,
                            )
                            .await?;
                        self.reconcile_skill_locked(&record.id).await?;
                    }
                    Err(SkillError::NotFound(_)) => {
                        let record = self
                            .registry
                            .insert(&candidate, &row.candidate_source, now)
                            .await?;
                        self.reconcile_skill_locked(&record.id).await?;
                    }
                    Err(error) => return Err(error),
                }
            }
            SkillConflictResolution::KeepBoth => {
                let suffix: String = row.candidate_version.chars().take(6).collect();
                let mut renamed = candidate.clone();
                model::rename_bundle(
                    &mut renamed,
                    &format!("{}-{suffix}", candidate.manifest.name),
                )?;
                let record = self
                    .registry
                    .insert(&renamed, &row.candidate_source, now)
                    .await?;
                self.reconcile_skill_locked(&record.id).await?;
            }
        }
        self.registry.resolve_conflict(conflict_id, now).await?;
        self.emit_changed();
        Ok(())
    }

    /// Diffs two stored versions.
    pub async fn diff(
        &self,
        skill_id: &str,
        from_version: Option<&str>,
        to_version: Option<&str>,
    ) -> Result<SkillDiff, SkillError> {
        let record = self.registry.get(skill_id).await?;
        let to_version = to_version.unwrap_or(&record.version);
        let to = self.registry.bundle(to_version).await?;
        let from = match from_version {
            Some(version) => Some(self.registry.bundle(version).await?),
            None => None,
        };
        Ok(model::diff_manifests(
            skill_id,
            from.as_ref().map(|bundle| &bundle.manifest),
            &to.manifest,
            to_version,
        ))
    }

    /// The full manifest for one skill.
    pub async fn detail(&self, skill_id: &str) -> Result<SkillDetail, SkillError> {
        let record = self.registry.get(skill_id).await?;
        let manifest = self.registry.bundle(&record.version).await?.manifest;
        let summary = self.summary_now(&record.id).await?;
        Ok(SkillDetail { summary, manifest })
    }

    /// Pushes (when the registry changed since the last push) and pulls
    /// through connect. Never two at once; the daemon also runs this on its
    /// own (see [`Self::run_maintenance`]).
    pub async fn sync_now(&self) -> Result<SkillSyncStatus, SkillError> {
        let Some(api) = self.sync_api.clone() else {
            return self.signed_out().await;
        };
        let _gate = self.sync_gate.lock().await;
        // A sync belongs to one session from start to finish: the one
        // signed in now, for which all sync state was started over if it
        // is new.
        let Some(session) = self.follow_session_locked().await? else {
            return self.signed_out().await;
        };
        let before = self.sync_status();
        self.set_status(SkillSyncStatus {
            state: SkillSyncState::Syncing,
            ..before.clone()
        });
        // Whatever goes wrong inside the cycle, the status leaves `Syncing`:
        // an error in a locked step (a bad pulled bundle, a database error)
        // ends as `Offline` with its message, like a network error does.
        let status = match self.sync_cycle(api.as_ref(), &session, &before).await {
            Ok(status) => status,
            Err(error) => {
                let conflicts = self
                    .registry
                    .conflicts()
                    .await
                    .map_or(before.conflicts, |rows| rows.len() as u32);
                failed_status(&before, conflicts, error.into_proto())
            }
        };
        let status = self.publish_sync_outcome(status);
        Ok(status)
    }

    /// Publishes and returns the signed-out status.
    async fn signed_out(&self) -> Result<SkillSyncStatus, SkillError> {
        let status = SkillSyncStatus {
            conflicts: self.registry.conflicts().await?.len() as u32,
            ..signed_out_status(&self.sync_status())
        };
        self.set_status(status.clone());
        self.emit_sync(status.clone());
        Ok(status)
    }

    /// Publishes what a finished sync ended with, unless the switch is off
    /// by now: then Off. Decided under the view lock, which an Off notice
    /// holds while it publishes ([`Self::library_sync_changed`]), so
    /// whichever of the two comes last, an Off that arrived while the sync
    /// ran is what stays on screen, never "Synced".
    fn publish_sync_outcome(&self, status: SkillSyncStatus) -> SkillSyncStatus {
        let view = self.library_sync_view();
        let status = if view.on == Some(false)
            && !matches!(
                status.state,
                SkillSyncState::Off | SkillSyncState::SignedOut
            ) {
            off_status(&status, status.conflicts)
        } else {
            status
        };
        self.set_status(status.clone());
        self.emit_sync(status.clone());
        drop(view);
        status
    }

    /// One push/pull cycle. Returns the status to publish; the caller
    /// publishes it, and turns an error into an `Offline` status.
    ///
    /// The account's sync switch (ADR-135) is rein-connect's to decide, by
    /// one rule: every sync reads it there once, after preparing, and runs
    /// at the revision it read as on. The push carries that revision, so
    /// connect refuses it, and stores nothing from it, once the switch
    /// moved; every pull answer names the revision it was served under,
    /// and is applied only when that is the same one, checked under the
    /// folder lock. Notices only make all of this faster; nothing here
    /// depends on one arriving. The status a sync ends with says Off when
    /// the switch went off while it ran.
    ///
    /// Every request goes out as `session`, the Connect session the sync
    /// started with; the caller holds the sync gate, so the session's state
    /// cannot be started over while this runs ([`Self::follow_session`]).
    /// Once another session is signed in, the next request fails and the
    /// sync ends as it was, waking the loop to start over for that one.
    async fn sync_cycle(
        &self,
        api: &dyn SkillSyncApi,
        session: &str,
        before: &SkillSyncStatus,
    ) -> Result<SkillSyncStatus, SkillError> {
        match self.sync_cycle_as(api, session, before).await {
            Err(SkillError::SessionChanged) => {
                self.session_moved();
                Ok(SkillSyncStatus {
                    conflicts: self.registry.conflicts().await?.len() as u32,
                    ..before.clone()
                })
            }
            outcome => outcome,
        }
    }

    async fn sync_cycle_as(
        &self,
        api: &dyn SkillSyncApi,
        session: &str,
        before: &SkillSyncStatus,
    ) -> Result<SkillSyncStatus, SkillError> {
        let machine_id = self.machine_id.clone();

        // 0. Unless the daemon knows the switch is on, it asks connect
        //    before anything else; off, nothing is built or sent.
        if self.library_sync_view().on != Some(true)
            && self.read_library_sync(api, session).await?.is_none()
        {
            return self.stopped(before).await;
        }

        // 1. Under the folder lock: one consistent snapshot of the registry.
        //    Exactly these entries are pushed.
        let prepared = {
            let _fs = self.fs.lock().await;
            let cursor = self.registry.state("sync_etag").await?;
            let pushed = self.registry.state(SYNC_PUSHED_KEY).await?;
            sync::prepare(
                &self.registry,
                &machine_id,
                cursor,
                sync::Push::IfChangedFrom(pushed),
            )
            .await?
        };

        // 2. Without any lock, only the network: the switch and the dialogs
        //    keep working while a slow relay answers. Connect is asked for
        //    the switch once, after all of the preparing and waiting above:
        //    this sync runs at the revision it answers. The push goes out
        //    with it, with nothing awaited in between, and what is pulled
        //    is applied only if it was served under it too.
        let Some((epoch, revision)) = self.read_library_sync(api, session).await? else {
            return self.stopped(before).await;
        };
        // Checked again right before each request goes out, with no await
        // in between: a switch notice since the read ends the sync there.
        let still_on = || self.library_sync_unchanged(epoch);
        if !still_on() {
            return self.stopped(before).await;
        }
        let exchanged = sync::exchange(api, session, &prepared, revision, &still_on).await;

        // 3. Under the folder lock again: every registry write (rejected
        //    pushes, pulled entries) and placing what was pulled.
        let status = match exchanged {
            Ok(mut exchanged) => {
                let _fs = self.fs.lock().await;
                // The one check of the session after the network: an answer
                // that arrived after a sign-out or a sign-in to another
                // account is not applied. Sync starts over for the session
                // signed in now as soon as this one ends.
                if api.session().as_deref() != Some(session) {
                    return Err(SkillError::SessionChanged);
                }
                // Why what was pulled is not applied, if it is not: the pull
                // stopped after the push (a notice, the relay refusing it as
                // off, the network); the switch moved while the answer was
                // out (a notice, or a newer read); or the answer was served
                // under another revision than the one this sync read, with
                // or without a notice. The cursor then stays, and the sync
                // ends as the switch now says.
                let stop = match exchanged.pull_stopped.take() {
                    Some(stopped) => Some(PullStop::Failed(stopped)),
                    None if !self.library_sync_unchanged(epoch) => {
                        Some(PullStop::Failed(SkillError::SyncOff))
                    }
                    None => exchanged
                        .served_under(revision)
                        .err()
                        .map(PullStop::ServedElsewhere),
                };
                if let Some(stop) = stop {
                    // Whatever stopped the pull, a push the relay accepted
                    // was stored at the revision this sync read: it is
                    // recorded, so the next sync does not send it again.
                    if exchanged.pushed {
                        let report = sync::finish(
                            &self.registry,
                            &machine_id,
                            &prepared,
                            exchanged.push_only(),
                        )
                        .await?;
                        let now = self.registry.sync_stamps().await?;
                        self.record_pushed(&prepared, &now, &report).await?;
                    }
                    drop(_fs);
                    return self.pull_stopped(api, session, epoch, stop, before).await;
                }
                let report =
                    sync::finish(&self.registry, &machine_id, &prepared, exchanged).await?;
                // What the registry holds now that the pull is in, before
                // anything is placed: placing can pick up a hand edit, and
                // that edit was not sent.
                let pulled = self.registry.sync_stamps().await?;
                for skill_id in &report.switched {
                    if let Err(error) = self.follow_enablement_locked(skill_id).await {
                        tracing::warn!(skill = %skill_id, %error, "could not switch a synced skill");
                    }
                }
                for skill_id in report.applied.iter().chain(
                    report
                        .switched
                        .iter()
                        .filter(|id| !report.applied.contains(id)),
                ) {
                    match self.registry.get(skill_id).await {
                        Ok(record) => {
                            if let Err(error) = self.reconcile_skill_locked(&record.id).await {
                                tracing::warn!(skill = %record.name, %error, "could not place a synced skill");
                            }
                        }
                        // The entry was a tombstone: the registry row is gone,
                        // so only rein's copies remain to clean up.
                        Err(SkillError::NotFound(_)) => {
                            let _ = self.drop_placements_locked(skill_id).await;
                        }
                        Err(error) => tracing::warn!(
                            skill = %skill_id,
                            %error,
                            "could not read a synced skill"
                        ),
                    }
                }
                self.record_pushed(&prepared, &pulled, &report).await?;
                if report.resend_choices || self.unsent().await? {
                    // Something here is not on the relay yet: a hand edit
                    // placing picked up, a change made while the network call
                    // was out, or choices that waited for a relay that stores
                    // them. It goes out now, not on the slow timer.
                    self.sync_wake.notify_one();
                }
                if !report.applied.is_empty() || !report.switched.is_empty() {
                    // Not `emit_changed`: what sync applied needs no push.
                    let _ = self.notify.send(SkillNotice::Changed);
                }
                if self.library_sync_cached() == Some(true) {
                    report.status
                } else {
                    // The switch went off while this sync applied its pull.
                    off_status(&report.status, report.status.conflicts)
                }
            }
            // Nothing the relay accepted: the push was refused, or there
            // was none and the pull did not happen.
            Err(error) => {
                return self
                    .pull_stopped(api, session, epoch, PullStop::Failed(error), before)
                    .await;
            }
        };
        Ok(status)
    }

    /// How a sync ends when what it pulled is not applied (anything it
    /// pushed is already recorded).
    async fn pull_stopped(
        &self,
        api: &dyn SkillSyncApi,
        session: &str,
        epoch: u64,
        stop: PullStop,
        before: &SkillSyncStatus,
    ) -> Result<SkillSyncStatus, SkillError> {
        match stop {
            PullStop::ServedElsewhere(served) => self.served_elsewhere(served, before).await,
            // A notice moved the switch while the sync was out: it stopped
            // before its next request, and the notice decides what follows.
            PullStop::Failed(SkillError::SyncOff) if !self.library_sync_unchanged(epoch) => {
                self.stopped(before).await
            }
            // Connect refused: the switch is off, or moved since the read.
            // What it is now is read once more; on again, the push goes out
            // with the next sync.
            PullStop::Failed(SkillError::SyncOff) => {
                self.library_sync_refused();
                match self.read_library_sync(api, session).await {
                    Ok(Some(_)) => {
                        self.sync_wake.notify_one();
                        self.stopped(before).await
                    }
                    Ok(None) => self.stopped(before).await,
                    Err(error) => {
                        let conflicts = self.registry.conflicts().await?.len() as u32;
                        Ok(failed_status(
                            &self.sync_status(),
                            conflicts,
                            error.into_proto(),
                        ))
                    }
                }
            }
            PullStop::Failed(SkillError::SessionChanged) => Err(SkillError::SessionChanged),
            PullStop::Failed(error) => {
                let conflicts = self.registry.conflicts().await?.len() as u32;
                Ok(failed_status(
                    &self.sync_status(),
                    conflicts,
                    error.into_proto(),
                ))
            }
        }
    }

    /// Records what is on the relay after a successful sync. Called under
    /// the folder lock, after the pulled entries were applied; `pulled` is
    /// the registry as it was right after applying them, before placing.
    ///
    /// Content and the on/off choice are tracked apart
    /// ([`sync::pushed_fingerprint`]): what was pulled is not pushed back,
    /// and a change made here while the network call was out (an edit
    /// during an on/off pull, a switch during a content pull) is pushed by
    /// the next sync.
    async fn record_pushed(
        &self,
        prepared: &sync::Prepared,
        pulled: &std::collections::BTreeMap<String, store::SyncStamp>,
        report: &sync::SyncReport,
    ) -> Result<(), SkillError> {
        let fingerprint = sync::pushed_fingerprint(
            prepared,
            pulled,
            &report.applied,
            &report.choices_synced,
            report.choices_on_relay,
        );
        self.registry.set_state(SYNC_PUSHED_KEY, &fingerprint).await
    }

    /// Whether the registry holds something the relay does not have yet:
    /// the next sync would push.
    async fn unsent(&self) -> Result<bool, SkillError> {
        let pushed = self.registry.state(SYNC_PUSHED_KEY).await?;
        let stamps = self.registry.sync_stamps().await?;
        let relay_without_enablement = self
            .registry
            .state(sync::RELAY_WITHOUT_ENABLEMENT_KEY)
            .await?
            .is_some();
        Ok(sync::push_due(
            &stamps,
            pushed.as_deref(),
            relay_without_enablement,
        ))
    }

    /// What the daemon last learned of the account's sync switch: `None`
    /// until it asked or was told (ADR-135).
    pub fn library_sync_cached(&self) -> Option<bool> {
        self.library_sync_view().on
    }

    fn library_sync_view(&self) -> std::sync::MutexGuard<'_, LibrarySyncView> {
        self.library_sync
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Whether the switch is known on and has not moved since `epoch`
    /// (nor has the session: a new one moves the epoch too).
    fn library_sync_unchanged(&self, epoch: u64) -> bool {
        self.library_sync_view().unchanged_since(epoch)
    }

    /// Connect refused a sync as off: what the daemon knew is stale, and
    /// the switch is unknown until it is read again.
    fn library_sync_refused(&self) {
        self.library_sync_view().refused();
    }

    /// Asks connect for the account's sync switch now, as `session`, and
    /// keeps the answer unless a newer revision is already known. Returns,
    /// when the switch is on, the epoch it is on at and the revision a push
    /// carries.
    async fn read_library_sync(
        &self,
        api: &dyn SkillSyncApi,
        session: &str,
    ) -> Result<Option<(u64, Option<i64>)>, SkillError> {
        let switch = api.library_sync(session).await?;
        let mut view = self.library_sync_view();
        // Cheap and never expected to fail: the caller holds the sync gate,
        // and only a start-over, which takes it too, changes the session.
        debug_assert!(view.is_of(session), "a sync outlived its session");
        view.accept(switch);
        Ok((view.on == Some(true)).then_some((view.epoch, view.revision)))
    }

    /// A pull answer was served under another switch revision than the
    /// one this sync read (ADR-135), and was dropped. The switch it names
    /// is the newest the daemon knows, and the sync ends as it says: Off
    /// shows Off; on at a newer revision pulls again at once. An answer
    /// that names no switch from a relay the daemon read one from is an
    /// error, never applied.
    async fn served_elsewhere(
        &self,
        served: Option<sync::LibrarySwitch>,
        before: &SkillSyncStatus,
    ) -> Result<SkillSyncStatus, SkillError> {
        let Some(switch) = served else {
            return Err(SkillError::Sync(
                "rein-connect did not say which sync switch its answer belongs to".to_owned(),
            ));
        };
        // On at a newer revision, this pulls again at once; an answer older
        // than what is known changes nothing and wakes nothing.
        self.switch_moved(switch);
        self.stopped(before).await
    }

    /// The status of a sync the switch stopped before anything went out.
    /// Off, it says so. Back on (an off-and-on while it prepared), it is
    /// the status from before: that notice already asked for a new sync.
    /// Unknown (connect refused, and the read after failed), it is the
    /// status from before too, and the next sync reads it again.
    async fn stopped(&self, before: &SkillSyncStatus) -> Result<SkillSyncStatus, SkillError> {
        let conflicts = self.registry.conflicts().await?.len() as u32;
        match self.library_sync_cached() {
            Some(false) => Ok(off_status(before, conflicts)),
            known => {
                if known.is_none() {
                    self.pull_wake.notify_one();
                }
                Ok(SkillSyncStatus {
                    conflicts,
                    ..before.clone()
                })
            }
        }
    }

    /// The account's sync switch moved (rein-connect's notice, ADR-135),
    /// to `on` at `revision`. A notice older than what the daemon already
    /// knows (notices can overtake each other) changes nothing. On: pull at
    /// once. Off: nothing is built or sent from now on, and the status says
    /// so straight away.
    ///
    /// `session` is the Connect session the notice came over
    /// ([`SkillSyncApi::session`]); one from a session sync does not belong
    /// to (a socket still open across a sign-in) is ignored.
    ///
    /// The session check, taking the revision and publishing Off happen
    /// under one hold of the view lock, which a start-over takes too
    /// ([`Self::follow_session_locked`]): a notice is wholly the session's
    /// it came over, or wholly ignored, never filed under the next one.
    pub fn library_sync_changed(&self, session: &str, on: bool, revision: Option<i64>) {
        let mut view = self.library_sync_view();
        if !view.is_of(session) {
            return;
        }
        #[cfg(test)]
        if let Some(hook) = self.notice_checked.lock().unwrap().clone() {
            hook();
        }
        self.switch_moved_locked(&mut view, sync::LibrarySwitch { on, revision });
    }

    /// Takes a switch rein-connect named for the session sync belongs to.
    fn switch_moved(&self, switch: sync::LibrarySwitch) {
        let mut view = self.library_sync_view();
        self.switch_moved_locked(&mut view, switch);
    }

    /// [`Self::switch_moved`] with the view lock held.
    fn switch_moved_locked(&self, view: &mut LibrarySyncView, switch: sync::LibrarySwitch) {
        if !view.accept(switch) {
            return;
        }
        if switch.on {
            self.pull_wake.notify_one();
            return;
        }
        // Off shows at once, even while a sync runs: that sync stops before
        // its next request, and when it ends it publishes Off too
        // ([`Self::publish_sync_outcome`] reads the switch under the view
        // lock held here). Locks go view, then status, everywhere.
        let mut slot = self
            .status
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if matches!(slot.state, SkillSyncState::SignedOut | SkillSyncState::Off) {
            return;
        }
        let next = off_status(&slot, slot.conflicts);
        *slot = next.clone();
        self.emit_sync(next);
    }

    /// Places a skill as another machine's on/off choice says: every
    /// harness here that the choice names follows it, and what the switch
    /// set aside comes back first when it turns on. The caller holds the
    /// folder lock and places the skill afterwards.
    async fn follow_enablement_locked(&self, skill_id: &str) -> Result<(), SkillError> {
        let Some(enablement) = self.registry.enablement(skill_id).await? else {
            return Ok(());
        };
        let installs = self.registry.installs(&self.machine_id).await?;
        let mut turned_on = false;
        let now = Utc::now();
        for layout in self.layouts.iter().filter(|layout| layout.detected) {
            let Some(on) = enablement.on_for(layout.harness.slug()) else {
                continue;
            };
            let current = installs
                .iter()
                .find(|row| row.skill_id == skill_id && row.harness == layout.harness)
                .map(|row| row.enabled);
            if current == Some(on) {
                continue;
            }
            turned_on |= on;
            self.registry
                .set_install(skill_id, layout.harness, &self.machine_id, "", on, now)
                .await?;
        }
        if turned_on {
            for (name, path) in self.restore_hidden_locked(skill_id).await? {
                let _ = self.notify.send(SkillNotice::FolderKept { name, path });
            }
        }
        Ok(())
    }

    /// Records the person's on/off choice so every machine follows it
    /// (ADR-135): each of `harnesses` is set to `on`, stamped now; the
    /// others keep their own choice and time, so a change another machine
    /// makes to a different harness at the same moment is not undone. With
    /// no choice yet it starts empty: this machine's rows are its own
    /// defaults (a harness it lacks reads as off here), not a choice, so
    /// only what the person switched goes to the other machines.
    async fn record_enablement_locked(
        &self,
        skill_id: &str,
        harnesses: impl IntoIterator<Item = String>,
        on: bool,
    ) -> Result<(), SkillError> {
        let mut choice = self
            .registry
            .enablement(skill_id)
            .await?
            .unwrap_or_default();
        // Text with microseconds, as the relay's JSON keeps it, so every
        // machine ends up with exactly the same choice and time.
        let updated_at = chrono::SubsecRound::trunc_subsecs(Utc::now(), 6);
        for harness in harnesses {
            choice.harnesses.insert(
                harness,
                rein_protocol::SkillHarnessChoice { on, updated_at },
            );
        }
        self.registry.set_enablement(skill_id, &choice).await
    }

    async fn summary_now(&self, skill_id: &str) -> Result<SkillSummary, SkillError> {
        let record = self.registry.get(skill_id).await?;
        let installs = self.registry.installs(&self.machine_id).await?;
        let conflicts = self.registry.conflicts().await?;
        let disk = self.disk().await?;
        Ok(self.summary_with(&disk, &record, &installs, &conflicts))
    }

    /// Brings every skill folder in line with the registry now: picks up
    /// skills and edits that appeared on disk and places every skill. The
    /// daemon also does this periodically.
    pub async fn rescan(&self) -> Result<bool, SkillError> {
        // A package add is writing into the shared folder; it rescans its
        // own result when it is done.
        if self
            .packages_running
            .load(std::sync::atomic::Ordering::SeqCst)
            > 0
        {
            return Ok(false);
        }
        let changed = {
            let _fs = self.fs.lock().await;
            self.reconcile_all_locked().await?
        };
        if changed {
            self.emit_changed();
        }
        Ok(changed)
    }

    // ------------------------------------------------------------------
    // Managed mode (ADR-076)
    // ------------------------------------------------------------------

    /// Every skill folder in the harness user roots and what managed mode
    /// makes of it. Reads only.
    async fn survey(&self) -> Result<Vec<Surveyed>, SkillError> {
        let records = self.registry.list().await?;
        let installs = self.registry.installs(&self.machine_id).await?;
        let placements = self.registry.placements(&self.machine_id).await?;
        let mut surveyed = Vec::new();
        for (root, harnesses) in managed::user_roots(&self.layouts) {
            for entry in managed::scan_entries(&root)? {
                let owned = self.owner_of(&entry, &placements, &records);
                let verdict = verdict(
                    &root,
                    &harnesses,
                    &entry,
                    &records,
                    &installs,
                    owned.as_deref(),
                );
                surveyed.push(Surveyed {
                    root: root.clone(),
                    harnesses: harnesses.clone(),
                    entry,
                    verdict,
                });
            }
        }
        Ok(surveyed)
    }

    /// The folders rein does not manage, without touching any of them.
    pub async fn managed_preview(&self) -> Result<SkillManagedPreview, SkillError> {
        if !self.managed_labs().await? {
            return Err(Self::labs_refusal());
        }
        let mut foreign: Vec<SkillForeignEntry> = self
            .survey()
            .await?
            .iter()
            .filter_map(Surveyed::foreign)
            .collect();
        // Two new folders with one name and different versions: both can be
        // offered, but bringing in both makes a conflict, so say so.
        let versions = |name: &str, foreign: &[SkillForeignEntry]| {
            foreign
                .iter()
                .filter(|other| other.kind == SkillForeignKind::New && other.name == name)
                .map(|other| other.version.clone())
                .collect::<BTreeSet<_>>()
                .len()
        };
        let clashes: Vec<bool> = foreign
            .iter()
            .map(|entry| entry.kind == SkillForeignKind::New && versions(&entry.name, &foreign) > 1)
            .collect();
        for (entry, clash) in foreign.iter_mut().zip(clashes) {
            entry.clash = clash;
        }
        foreign.sort_by(|left, right| {
            left.name
                .cmp(&right.name)
                .then_with(|| left.path.cmp(&right.path))
        });
        Ok(SkillManagedPreview { foreign })
    }

    /// Turns managed mode on or off and returns the new inventory.
    ///
    /// On: every reviewed folder gets its explicit choice; anything without a
    /// valid choice, including a folder that changed since the review (its id
    /// no longer matches), is set aside. The mode is recorded only after every
    /// folder is handled; on an error it stays off and anything already set
    /// aside is listed. Off: set-aside folders go back where they were.
    pub async fn set_managed(
        &self,
        enabled: bool,
        choices: &[SkillManagedChoice],
    ) -> Result<SkillInventory, SkillError> {
        let result = {
            let _fs = self.fs.lock().await;
            // Read under the lock, so a Labs turn-off cannot land between the
            // check and the turn-on.
            if !self.managed_labs().await? {
                return Err(Self::labs_refusal());
            }
            if enabled {
                match self.turn_on_locked(choices).await {
                    Ok(()) => self.registry.set_state(managed::MODE_KEY, "1").await,
                    Err(error) => Err(error),
                }
            } else {
                self.turn_off_locked().await
            }
        };
        self.emit_changed();
        result?;
        self.list().await
    }

    /// Records the mode as off and puts set-aside folders back. Only a mode
    /// that was on restores anything: folders set aside outside managed mode
    /// (a copy with files rein did not install) stay listed for the user.
    async fn turn_off_locked(&self) -> Result<(), SkillError> {
        let was_on = self.registry.state(managed::MODE_KEY).await?.as_deref() == Some("1");
        self.registry.set_state(managed::MODE_KEY, "0").await?;
        if !was_on {
            return Ok(());
        }
        for record in self.stash.list() {
            // The original of a skill brought into rein stays aside: putting
            // it back would show it twice.
            // Folders a skill's switch set aside follow that switch.
            if record.imported_as.is_some() || record.hidden_for.is_some() {
                continue;
            }
            if let Err(error) = self.stash.restore(&record) {
                tracing::info!(name = %record.name, %error, "left a set-aside skill in place");
            }
        }
        Ok(())
    }

    async fn turn_on_locked(&self, choices: &[SkillManagedChoice]) -> Result<(), SkillError> {
        let chosen: std::collections::HashMap<&str, SkillManagedAction> = choices
            .iter()
            .map(|choice| (choice.id.as_str(), choice.action))
            .collect();
        let survey = self.survey().await?;
        let mut imports = Vec::new();
        let mut keeps = Vec::new();
        // Removals and set-asides first, so a later import or keep cannot
        // turn a folder the user set aside into a kept one.
        for item in &survey {
            let Some(foreign) = item.foreign() else {
                continue;
            };
            let action = chosen
                .get(foreign.id.as_str())
                .copied()
                .filter(|action| allowed(foreign.kind, *action))
                .unwrap_or(SkillManagedAction::Disable);
            match action {
                SkillManagedAction::Disable => {
                    self.stash_path(&item.entry.path, &item.harnesses)?;
                }
                SkillManagedAction::Remove => {
                    let outcome = self.stash.quarantine_delete(
                        &item.entry.path,
                        &item.entry.digest,
                        item.harnesses.clone(),
                        item.entry.name.clone(),
                        item.entry.description.clone(),
                    )?;
                    if let managed::Quarantined::Kept(record) = outcome {
                        tracing::info!(name = %record.name, "kept a folder instead of deleting it");
                    }
                }
                SkillManagedAction::Import => imports.push(item),
                SkillManagedAction::Keep => keeps.push(item),
            }
        }

        if !imports.is_empty() {
            let ids: Vec<String> = imports
                .iter()
                .filter_map(|item| {
                    item.entry
                        .version
                        .as_deref()
                        .map(|version| import::candidate_id(&item.entry.path, version))
                })
                .collect();
            let outcomes = import::commit(&self.layouts, &self.registry, &ids, Utc::now()).await?;
            for outcome in outcomes {
                match outcome {
                    import::CommitOutcome::Added { skill_id, target }
                    | import::CommitOutcome::Duplicate { skill_id, target } => {
                        if let Some(item) =
                            imports.iter().find(|item| item.entry.path == target.path)
                        {
                            self.keep_folder(&skill_id, item).await?;
                        }
                    }
                    // A second version under one name: the conflict row is
                    // there to settle, and this folder is kept aside.
                    import::CommitOutcome::Conflict { target, .. } => {
                        if let Some(item) =
                            imports.iter().find(|item| item.entry.path == target.path)
                        {
                            self.stash_path(&item.entry.path, &item.harnesses)?;
                        }
                    }
                }
            }
        }

        for item in keeps {
            if let Verdict::InPlace { skill_id, .. }
            | Verdict::Foreign {
                same_version_of: Some(skill_id),
                ..
            } = &item.verdict
            {
                self.keep_folder(skill_id, item).await?;
            }
        }

        // Anything left (a folder that changed since the review, or appeared
        // after it) is set aside by the ordinary sweep.
        self.enforce_locked().await?;
        Ok(())
    }

    /// Keeps a registry skill visible to the harnesses reading `item`'s
    /// root. A plain folder at the install path is adopted as it is; any
    /// other (another name, or a link) is set aside and rein's copy installed.
    async fn keep_folder(&self, skill_id: &str, item: &Surveyed) -> Result<(), SkillError> {
        let record = self.registry.get(skill_id).await?;
        let now = Utc::now();
        let adopted = !item.entry.link
            && install::adopt_folder(
                &item.root,
                &item.entry.path,
                &record.id,
                &record.name,
                &record.version,
            )? == install::AdoptOutcome::Adopted;
        if adopted {
            self.registry
                .set_placement(
                    &self.machine_id,
                    &store::PlacementRow {
                        path: item.entry.path.display().to_string(),
                        skill_id: record.id.clone(),
                        kind: store::PlacementKind::Copy,
                        version: record.version.clone(),
                    },
                    now,
                )
                .await?;
            for harness in &item.harnesses {
                self.registry
                    .set_install(
                        &record.id,
                        *harness,
                        &self.machine_id,
                        &item.entry.path.display().to_string(),
                        true,
                        now,
                    )
                    .await?;
            }
            return Ok(());
        }
        install::remove_marker(&item.entry.path)?;
        self.stash_path(&item.entry.path, &item.harnesses)?;
        for harness in &item.harnesses {
            self.registry
                .set_install(&record.id, *harness, &self.machine_id, "", true, now)
                .await?;
        }
        Ok(())
    }

    /// Restores, imports or deletes one set-aside folder.
    pub async fn disabled_action(
        &self,
        entry_id: &str,
        action: SkillDisabledAction,
    ) -> Result<SkillInventory, SkillError> {
        {
            let _fs = self.fs.lock().await;
            let record = self.stash.get(entry_id)?;
            match action {
                SkillDisabledAction::Restore => {
                    if self.managed().await? {
                        return Err(SkillError::Blocked {
                            message: format!(
                                "{} cannot go back while rein manages the skill folders",
                                record.name
                            ),
                            hint: "Bring it into rein, or turn off managed skills first".to_owned(),
                        });
                    }
                    self.stash.restore(&record)?;
                }
                SkillDisabledAction::Import => {
                    if record.imported_as.is_some() {
                        return Err(SkillError::Blocked {
                            message: format!("{} is already in rein", record.name),
                            hint: "Delete the set-aside original when you no longer need it"
                                .to_owned(),
                        });
                    }
                    let content = self.stash.content(&record);
                    let bundle = model::read_bundle(&content)?;
                    let name = bundle.manifest.name.clone();
                    let harnesses: Vec<HarnessKind> = record
                        .harnesses
                        .iter()
                        .copied()
                        .filter(|harness| self.layout(*harness).is_some())
                        .collect();
                    let loaded = source::LoadedSource {
                        bundle,
                        source: SkillSource::HarnessDir {
                            harness: harnesses
                                .first()
                                .copied()
                                .unwrap_or(HarnessKind::ClaudeCode),
                            path: record.original_path.display().to_string(),
                        },
                    };
                    self.add_loaded(loaded, &harnesses).await?;
                    // The original keeps everything the bundle leaves out
                    // (`.git`, links), so it stays until the user deletes it.
                    self.stash.mark_imported(&record, &name)?;
                }
                SkillDisabledAction::Delete => self.stash.delete_verified(&record)?,
            }
        }
        self.emit_changed();
        self.list().await
    }

    /// Brings the harness directories back in line with the registry when
    /// managed mode is on. The mode is read under the same lock the sweep
    /// holds, so a turn-off can never land between the check and the moves.
    /// Skips the sweep when another change holds the directories. Returns
    /// whether anything moved.
    pub async fn enforce(&self) -> Result<bool, SkillError> {
        let Ok(_fs) = self.fs.try_lock() else {
            return Ok(false);
        };
        if !self.managed().await? {
            return Ok(false);
        }
        let changed = self.enforce_locked().await?;
        drop(_fs);
        if changed {
            self.emit_changed();
        }
        Ok(changed)
    }

    /// Runs the background work every `period`, forever: re-reads sign-in,
    /// rescans the harness folders (new skills, local edits, placement) every
    /// other tick, runs the managed sweep, and keeps skills synced with
    /// rein-connect on its own ([`Self::run_sync`]).
    pub async fn run_maintenance(self: Arc<Self>, period: Duration) {
        tokio::spawn(Arc::clone(&self).run_sync());
        tokio::spawn(Arc::clone(&self).run_watch(period * SCAN_EVERY_TICKS as u32));
        let mut ticker = tokio::time::interval(period);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut tick = 0u64;
        loop {
            ticker.tick().await;
            self.refresh_session();
            if let Err(error) = self.enforce().await {
                tracing::warn!(%error, "could not apply managed skills");
            }
            // The first scan waits one period: the daemon finishes starting
            // (and its first clients connect) before any folder is read.
            if tick % SCAN_EVERY_TICKS == SCAN_EVERY_TICKS - 1 {
                self.scan_tick().await;
            }
            tick = tick.wrapping_add(1);
        }
    }

    /// One periodic rescan, skipped while another change holds the folders.
    /// Returns false when it was skipped because the folders were busy.
    async fn scan_tick(&self) -> bool {
        // A package add is writing into the shared folder; it rescans its
        // own result when it is done.
        if self
            .packages_running
            .load(std::sync::atomic::Ordering::SeqCst)
            > 0
        {
            return true;
        }
        let Ok(_fs) = self.fs.try_lock() else {
            return false;
        };
        match self.reconcile_all_locked().await {
            Ok(true) => {
                drop(_fs);
                self.emit_changed();
            }
            Ok(false) => {}
            Err(error) => tracing::warn!(%error, "could not rescan the skill folders"),
        }
        true
    }

    /// Rescans soon after something changes in a skill folder (ADR-135), so
    /// a hand edit or `npx skills update` is picked up, and synced, within a
    /// few seconds instead of at the next scan. Roots that appear later are
    /// watched from the next `refollow`.
    pub async fn run_watch(self: Arc<Self>, refollow: Duration) {
        let (mut watch, mut changes) = match watch::FolderWatch::start() {
            Ok(started) => started,
            Err(error) => {
                tracing::warn!(%error, "could not watch the skill folders; the periodic scan still runs");
                return;
            }
        };
        let roots = |service: &Self| -> Vec<PathBuf> {
            service.roots().into_iter().map(|root| root.path).collect()
        };
        watch.follow(roots(&self));
        let mut ticker = tokio::time::interval(refollow);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                change = changes.recv() => {
                    if change.is_none() || !watch::settle(&mut changes).await {
                        return;
                    }
                    // Another change holds the folders (a sync placing what
                    // it pulled, a switch): try again shortly rather than
                    // drop the edit until the next scan.
                    for _ in 0..20 {
                        if self.scan_tick().await {
                            break;
                        }
                        tokio::time::sleep(watch::WATCH_QUIET).await;
                    }
                }
                _ = ticker.tick() => watch.follow(roots(&self)),
            }
        }
    }

    /// Syncs on its own: [`SYNC_DEBOUNCE`] after a registry change (a burst
    /// is one sync), at once when another machine's change is announced
    /// ([`Self::remote_changed`]), every [`SYNC_PERIOD`] as a fallback, and
    /// right after sign-in. Signed out it waits; offline it backs off from
    /// [`SYNC_FIRST_BACKOFF`] to [`SYNC_MAX_BACKOFF`].
    pub async fn run_sync(self: Arc<Self>) {
        let timing = self.timing;
        let mut backoff = timing.first_backoff;
        let mut next = tokio::time::Instant::now() + timing.debounce;
        loop {
            tokio::select! {
                () = self.sync_wake.notified() => {
                    tokio::time::sleep(timing.debounce).await;
                    // Changes during the wait are part of this sync.
                    let _ = tokio::time::timeout(Duration::ZERO, self.sync_wake.notified()).await;
                }
                // Another machine's change: no debounce, the person is
                // waiting to see it here.
                () = self.pull_wake.notified() => {}
                () = tokio::time::sleep_until(next) => {}
            }
            // Another session than sync belongs to (a sign-out, another
            // account) starts sync over first, whatever woke the loop.
            if let Err(error) = self.follow_session().await {
                tracing::warn!(%error, "could not start skill sync over for the new session");
            }
            if self.current_session().is_none() {
                // Sign-in wakes the loop (see `refresh_session`).
                next = tokio::time::Instant::now() + timing.period;
                continue;
            }
            let state = match self.sync_now().await {
                Ok(status) => status.state,
                Err(error) => {
                    tracing::warn!(%error, "skill sync failed");
                    SkillSyncState::Offline
                }
            };
            next = tokio::time::Instant::now()
                + match state {
                    SkillSyncState::Offline => {
                        let wait = backoff;
                        backoff = (backoff * 2).min(timing.max_backoff);
                        wait
                    }
                    _ => {
                        backoff = timing.first_backoff;
                        timing.period
                    }
                };
        }
    }

    /// One sweep. It never deletes a folder rein cannot rebuild: anything
    /// that is not a selected managed copy is set aside.
    async fn enforce_locked(&self) -> Result<bool, SkillError> {
        let now = Utc::now();
        let mut changed = false;
        for item in self.survey().await? {
            // Leftovers of an original that could not be fully removed stay
            // where they are until the user deals with them.
            if self.stash.has_incomplete_original(&item.entry.path) {
                continue;
            }
            match &item.verdict {
                Verdict::Keep => {}
                Verdict::NotSelected { skill_id } => {
                    // The placement pass removes rein's copy (or link) of a
                    // skill no harness here has on.
                    self.reconcile_skill_locked(skill_id).await?;
                    // A legacy copy the registry does not track yet.
                    if managed::exists(&item.entry.path) {
                        install::remove_marker(&item.entry.path)?;
                        self.stash_path(&item.entry.path, &item.harnesses)?;
                    }
                    changed = true;
                }
                Verdict::InPlace {
                    skill_id,
                    enabled_for,
                } if !enabled_for.is_empty() => {
                    let record = self.registry.get(skill_id).await?;
                    self.registry
                        .set_placement(
                            &self.machine_id,
                            &store::PlacementRow {
                                path: item.entry.path.display().to_string(),
                                skill_id: record.id.clone(),
                                kind: store::PlacementKind::Copy,
                                version: record.version.clone(),
                            },
                            now,
                        )
                        .await?;
                    for harness in enabled_for {
                        self.registry
                            .set_install(
                                &record.id,
                                *harness,
                                &self.machine_id,
                                &item.entry.path.display().to_string(),
                                true,
                                now,
                            )
                            .await?;
                    }
                    changed = true;
                }
                Verdict::InPlace { .. } | Verdict::Foreign { .. } => {
                    self.stash_path(&item.entry.path, &item.harnesses)?;
                    changed = true;
                }
            }
        }
        changed |= self.install_missing().await?;
        Ok(changed)
    }

    /// Sets one folder aside, byte for byte (see [`managed`]).
    fn stash_path(&self, path: &Path, harnesses: &[HarnessKind]) -> Result<(), SkillError> {
        let (name, description) = match model::read_bundle(path) {
            Ok(bundle) => (bundle.manifest.name, bundle.manifest.description),
            Err(_) => (
                path.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                String::new(),
            ),
        };
        let record = self
            .stash
            .put(path, harnesses.to_vec(), name, description)?;
        tracing::info!(
            name = %record.name,
            from = %record.original_path.display(),
            incomplete = record.original_incomplete,
            "set aside a skill folder rein does not manage"
        );
        Ok(())
    }

    /// Places every skill that is on but missing somewhere.
    async fn install_missing(&self) -> Result<bool, SkillError> {
        let mut changed = false;
        for record in self.registry.list().await? {
            match self.reconcile_skill_locked(&record.id).await {
                Ok(moved) => changed |= moved,
                Err(error) => tracing::warn!(
                    skill = %record.name,
                    %error,
                    "could not place a selected skill"
                ),
            }
        }
        Ok(changed)
    }

    /// Which registry skill rein placed at a surveyed folder: from the
    /// registry's placements, a legacy marker on a plain folder, or a link
    /// into the shared folder of a registry skill with that name.
    fn owner_of(
        &self,
        entry: &managed::RootEntry,
        placements: &[store::PlacementRow],
        records: &[store::SkillRecord],
    ) -> Option<String> {
        let key = entry.path.display().to_string();
        if let Some(row) = placements.iter().find(|row| row.path == key) {
            return Some(row.skill_id.clone());
        }
        if !entry.link {
            return entry.marker.as_ref().map(|marker| marker.skill_id.clone());
        }
        let shared = self.shared.as_ref()?;
        let record = records.iter().find(|record| record.name == entry.name)?;
        let dir = install::skill_dir_name(&record.name).ok()?;
        let target = std::fs::canonicalize(&entry.path).ok()?;
        (std::fs::canonicalize(shared.join(dir)).ok()? == target).then(|| record.id.clone())
    }

    fn layout(&self, harness: HarnessKind) -> Option<&SkillLayout> {
        self.layouts.iter().find(|layout| layout.harness == harness)
    }

    fn set_status(&self, status: SkillSyncStatus) {
        *self
            .status
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = status;
    }

    /// Tells clients the skills changed and wakes the background sync.
    fn emit_changed(&self) {
        let _ = self.notify.send(SkillNotice::Changed);
        self.sync_wake.notify_one();
    }

    fn emit_sync(&self, status: SkillSyncStatus) {
        let _ = self.notify.send(SkillNotice::Sync(status));
    }
}

/// Which review actions each kind of folder offers.
fn allowed(kind: SkillForeignKind, action: SkillManagedAction) -> bool {
    use SkillManagedAction::{Disable, Import, Keep, Remove};
    match kind {
        SkillForeignKind::New => matches!(action, Import | Disable | Remove),
        SkillForeignKind::InRegistry => matches!(action, Keep | Disable | Remove),
        SkillForeignKind::Conflict => matches!(action, Disable | Remove),
    }
}

/// One folder in a harness user root and what managed mode makes of it.
struct Surveyed {
    root: PathBuf,
    harnesses: Vec<HarnessKind>,
    entry: managed::RootEntry,
    verdict: Verdict,
}

impl Surveyed {
    /// The review row for a folder rein does not manage yet.
    fn foreign(&self) -> Option<SkillForeignEntry> {
        let (kind, in_place) = match &self.verdict {
            Verdict::Keep | Verdict::NotSelected { .. } => return None,
            Verdict::InPlace { .. } => (SkillForeignKind::InRegistry, true),
            Verdict::Foreign { kind, .. } => (*kind, false),
        };
        Some(SkillForeignEntry {
            id: foreign_id(&self.entry),
            name: self.entry.name.clone(),
            description: self.entry.description.clone(),
            version: self.entry.version.clone(),
            path: self.entry.path.display().to_string(),
            harnesses: self.harnesses.clone(),
            link: self.entry.link,
            kind,
            in_place,
            clash: false,
        })
    }
}

/// A review id covering the path and everything in the folder (links not
/// followed, `.git` and dotfiles included), so a choice made in the review
/// never applies to a folder that changed afterwards.
fn foreign_id(entry: &managed::RootEntry) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(entry.path.to_string_lossy().as_bytes());
    hasher.update(b"\0");
    hasher.update(entry.digest.as_bytes());
    format!("mf_{}", &hasher.finalize().to_hex().to_string()[..24])
}

/// What managed mode does with one folder in a harness user root.
enum Verdict {
    /// A managed copy of a skill selected for a harness reading this root.
    Keep,
    /// rein's own copy of a skill no harness reading this root has selected.
    NotSelected { skill_id: String },
    /// An unmarked plain folder at the install path with the registry's
    /// exact version: rein can take it over without changing a file.
    InPlace {
        skill_id: String,
        enabled_for: Vec<HarnessKind>,
    },
    /// Anything else, including every link.
    Foreign {
        kind: SkillForeignKind,
        /// The registry skill with this exact version, when there is one.
        same_version_of: Option<String>,
    },
}

fn verdict(
    root: &Path,
    harnesses: &[HarnessKind],
    entry: &managed::RootEntry,
    records: &[store::SkillRecord],
    installs: &[store::InstallRow],
    owned: Option<&str>,
) -> Verdict {
    let enabled_for = |skill_id: &str| -> Vec<HarnessKind> {
        harnesses
            .iter()
            .copied()
            .filter(|harness| {
                installs
                    .iter()
                    .any(|row| row.skill_id == skill_id && row.harness == *harness && row.enabled)
            })
            .collect()
    };
    // rein's own copy or link (a marker behind someone else's link does not
    // count: the caller only reports a link it placed, or one into the
    // shared folder of the skill with that name).
    if let Some(skill_id) = owned
        && records.iter().any(|record| record.id == skill_id)
    {
        return if enabled_for(skill_id).is_empty() {
            Verdict::NotSelected {
                skill_id: skill_id.to_owned(),
            }
        } else {
            Verdict::Keep
        };
    }
    let same_version = records.iter().find(|record| {
        record.name == entry.name && entry.version.as_deref() == Some(record.version.as_str())
    });
    if let Some(record) = same_version
        && entry.marker.is_none()
        && !entry.link
        && install::skill_dir_name(&record.name).is_ok_and(|name| root.join(name) == entry.path)
    {
        return Verdict::InPlace {
            skill_id: record.id.clone(),
            enabled_for: enabled_for(&record.id),
        };
    }
    let kind = if same_version.is_some() {
        SkillForeignKind::InRegistry
    } else if records.iter().any(|record| record.name == entry.name) {
        SkillForeignKind::Conflict
    } else {
        SkillForeignKind::New
    };
    Verdict::Foreign {
        kind,
        same_version_of: same_version.map(|record| record.id.clone()),
    }
}

/// Whether two sources are the same skills.sh package (and skill).
fn same_package(left: &SkillSource, right: &SkillSource) -> bool {
    match (left, right) {
        (
            SkillSource::SkillsSh {
                package: a,
                skill: x,
                ..
            },
            SkillSource::SkillsSh {
                package: b,
                skill: y,
                ..
            },
        ) => a.eq_ignore_ascii_case(b) && x == y,
        _ => false,
    }
}

/// Registry state key: the sync fingerprint as of the last successful sync.
const SYNC_PUSHED_KEY: &str = "sync_pushed_fingerprint";

/// The `skill_state` key naming the Connect session
/// ([`SkillSyncApi::session`]) the sync state belongs to.
const SYNC_SESSION_KEY: &str = "sync_session";

/// The `skill_state` keys that belong to one Connect session: what this
/// machine pulled from it, pushed to it and learned of it. Another session
/// starts without them ([`sync_state_for`]).
const SESSION_SYNC_KEYS: [&str; 4] = [
    "sync_etag",
    "sync_last",
    SYNC_PUSHED_KEY,
    sync::RELAY_WITHOUT_ENABLEMENT_KEY,
];

/// Makes the registry's sync state `session`'s (ADR-135): kept when it is
/// already, otherwise all of it goes, so that session syncs from its
/// beginning. Signed out (`None`), nothing is kept. State that names no
/// session (kept by a daemon from before sessions were recorded) is never
/// adopted by whichever session is signed in: it goes too, so every
/// machine syncs from the start once after the update.
async fn sync_state_for(
    registry: &store::Registry,
    session: Option<&str>,
) -> Result<(), SkillError> {
    let kept = registry.state(SYNC_SESSION_KEY).await?;
    if kept.is_some() && kept.as_deref() == session {
        return Ok(());
    }
    for key in SESSION_SYNC_KEYS {
        registry.remove_state(key).await?;
    }
    match session {
        Some(session) => registry.set_state(SYNC_SESSION_KEY, session).await,
        None => registry.remove_state(SYNC_SESSION_KEY).await,
    }
}

/// A temporary clone of a skills.sh package, removed when dropped.
struct Checkout {
    dir: PathBuf,
    commit: String,
}

impl Drop for Checkout {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The status shown while this computer has no rein-connect session.
/// The status after a sync that failed: offline, with the error's words.
fn failed_status(
    before: &SkillSyncStatus,
    conflicts: u32,
    proto: rein_protocol::ProtoError,
) -> SkillSyncStatus {
    SkillSyncStatus {
        state: SkillSyncState::Offline,
        last_sync: before.last_sync,
        pushed: 0,
        pulled: 0,
        conflicts,
        etag: before.etag.clone(),
        message: Some(proto.message),
        hint: proto.hint,
        blocked: Vec::new(),
    }
}

/// The status while the account's sync switch is off (ADR-135).
fn off_status(before: &SkillSyncStatus, conflicts: u32) -> SkillSyncStatus {
    let proto = SkillError::SyncOff.into_proto();
    SkillSyncStatus {
        state: SkillSyncState::Off,
        last_sync: before.last_sync,
        pushed: 0,
        pulled: 0,
        conflicts,
        etag: before.etag.clone(),
        message: Some(proto.message),
        hint: proto.hint,
        blocked: Vec::new(),
    }
}

fn signed_out_status(previous: &SkillSyncStatus) -> SkillSyncStatus {
    SkillSyncStatus {
        state: SkillSyncState::SignedOut,
        last_sync: previous.last_sync,
        pushed: 0,
        pulled: 0,
        conflicts: previous.conflicts,
        etag: previous.etag.clone(),
        message: Some("this computer is not signed in to rein-connect".to_owned()),
        hint: Some(
            "Run `reind login --connect <url>` on this computer; skills still install here without it"
                .to_owned(),
        ),
        blocked: Vec::new(),
    }
}

/// Creates a directory with private permissions on Unix.
pub(crate) fn prepare_private_dir(path: &Path) -> Result<(), SkillError> {
    if path.as_os_str().is_empty() {
        return Ok(());
    }
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut permissions = std::fs::metadata(path)?.permissions();
        permissions.set_mode(0o700);
        std::fs::set_permissions(path, permissions)?;
    }
    Ok(())
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install::SkillLayout;

    fn layout(harness: HarnessKind, root: PathBuf) -> SkillLayout {
        SkillLayout {
            harness,
            user_root: Some(root),
            project_root: None,
            shared_project_root: false,
            detected: true,
            reads_other: Vec::new(),
            shared_root: None,
        }
    }

    async fn service() -> (tempfile::TempDir, SkillsService) {
        let dir = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let layouts = vec![
            layout(
                HarnessKind::ClaudeCode,
                home.path().join("claude").join("skills"),
            ),
            layout(HarnessKind::Codex, home.path().join("codex").join("skills")),
        ];
        // The temp dirs must outlive the service; leak them in the test process.
        std::mem::forget(home);
        let service =
            SkillsService::with_layouts(dir.path(), HostId::new("host_test"), layouts, None)
                .await
                .unwrap();
        (dir, service)
    }

    fn make_skill(root: &Path, name: &str, note: &str) -> PathBuf {
        let dir = root.join(format!("{name}-{note}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: Demo {note}\n---\n\n{note}\n"),
        )
        .unwrap();
        dir
    }

    /// Rows, readers and folders follow the policy: Claude Code is denied and
    /// Codex's pinned program is missing, so a skill goes to neither.
    #[tokio::test]
    async fn a_managed_service_places_skills_only_for_harnesses_that_run() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let access = HarnessAccess {
            allowed: Some(vec![HarnessKind::Codex, HarnessKind::Antigravity]),
            programs: HashMap::from([(HarnessKind::Codex, home.path().join("gone"))]),
        };
        let service = SkillsService::open_sandbox_managed(
            data.path(),
            HostId::new("host_test"),
            None,
            home.path(),
            &access,
        )
        .await
        .unwrap();
        assert_eq!(service.detected_harnesses(), vec![HarnessKind::Antigravity]);
        for root in service.roots() {
            assert!(
                root.readers
                    .iter()
                    .all(|reader| *reader == HarnessKind::Antigravity),
                "{root:?}"
            );
        }

        let folder = make_skill(source.path(), "demo", "one");
        let added = service
            .add(
                &SkillSource::LocalFolder {
                    path: folder.display().to_string(),
                },
                &[HarnessKind::Antigravity],
                None,
            )
            .await
            .unwrap();
        let summary = service.set_on(&added.id, true).await.unwrap();
        for state in &summary.installs {
            assert_eq!(
                state.enabled,
                state.harness == HarnessKind::Antigravity,
                "{:?}",
                state.harness
            );
        }
        assert!(!home.path().join(".claude/skills/demo").exists());
        assert!(!home.path().join(".codex/skills/demo").exists());
    }

    /// What rein recorded as placed at `path`, if anything.
    async fn placed(service: &SkillsService, path: &Path) -> Option<store::PlacementRow> {
        let key = path.display().to_string();
        service
            .registry
            .placements(&service.machine_id)
            .await
            .unwrap()
            .into_iter()
            .find(|row| row.path == key)
    }

    fn claude_root(service: &SkillsService) -> PathBuf {
        service
            .layout(HarnessKind::ClaudeCode)
            .and_then(|layout| layout.user_root.clone())
            .unwrap()
    }

    fn write_skill(dir: &Path, name: &str, note: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: Demo {note}\n---\n\n{note}\n"),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn import_with_manage_adopts_the_harness_folder() {
        let (_dir, service) = service().await;
        let root = claude_root(&service);
        let folder = root.join("lint");
        write_skill(&folder, "lint", "one");

        let preview = service.import_preview().await.unwrap();
        let candidate = &preview.candidates[0];
        assert!(!candidate.managed);
        let count = service
            .import_commit(std::slice::from_ref(&candidate.id), true)
            .await
            .unwrap();
        assert_eq!(count, 1);

        let row = placed(&service, &folder)
            .await
            .expect("the adopted folder is rein's");
        let inventory = service.list().await.unwrap();
        let skill = &inventory.skills[0];
        assert_eq!(row.skill_id, skill.id);
        assert!(
            install::read_marker(&folder).is_none(),
            "no marker is written"
        );
        let claude = skill
            .installs
            .iter()
            .find(|state| state.harness == HarnessKind::ClaudeCode)
            .unwrap();
        assert!(claude.managed && claude.enabled && claude.installed);
        // The skill's own files are untouched.
        assert_eq!(
            std::fs::read_to_string(folder.join("SKILL.md")).unwrap(),
            "---\nname: lint\ndescription: Demo one\n---\n\none\n"
        );
        // A rescan reports it as managed.
        let rescan = service.import_preview().await.unwrap();
        assert!(rescan.candidates[0].managed && rescan.candidates[0].duplicate);
    }

    #[tokio::test]
    async fn import_without_manage_leaves_the_folder_user_owned() {
        let (_dir, service) = service().await;
        let folder = claude_root(&service).join("lint");
        write_skill(&folder, "lint", "one");
        let preview = service.import_preview().await.unwrap();
        service
            .import_commit(std::slice::from_ref(&preview.candidates[0].id), false)
            .await
            .unwrap();
        assert!(placed(&service, &folder).await.is_none());
    }

    #[tokio::test]
    async fn a_duplicate_can_be_adopted_later_but_a_renamed_folder_cannot() {
        let (_dir, service) = service().await;
        let root = claude_root(&service);
        write_skill(&root.join("lint"), "lint", "one");
        write_skill(&root.join("my-review"), "review", "two");
        let preview = service.import_preview().await.unwrap();
        let ids: Vec<String> = preview.candidates.iter().map(|c| c.id.clone()).collect();
        service.import_commit(&ids, false).await.unwrap();

        let again = service.import_preview().await.unwrap();
        assert!(again.candidates.iter().all(|c| c.duplicate && !c.managed));
        let ids: Vec<String> = again.candidates.iter().map(|c| c.id.clone()).collect();
        let adopted = service.import_commit(&ids, true).await.unwrap();
        // "lint" sits where rein installs it; "my-review" does not match its
        // skill name, so a later install would not replace it.
        assert_eq!(adopted, 1);
        assert!(placed(&service, &root.join("lint")).await.is_some());
        assert!(placed(&service, &root.join("my-review")).await.is_none());
    }

    #[tokio::test]
    async fn adds_lists_toggles_and_removes_a_skill() {
        let (_dir, service) = service().await;
        let source = tempfile::tempdir().unwrap();
        let root = make_skill(source.path(), "demo", "one");
        let summary = service
            .add(
                &SkillSource::LocalFolder {
                    path: root.display().to_string(),
                },
                &[HarnessKind::ClaudeCode],
                None,
            )
            .await
            .unwrap();
        assert_eq!(summary.name, "demo");
        assert!(summary.installs[0].installed);
        assert!(summary.installs[0].managed);
        assert!(summary.installs[0].enabled);
        assert!(!summary.installs[1].installed);

        let inventory = service.list().await.unwrap();
        assert_eq!(inventory.skills.len(), 1);
        assert_eq!(inventory.harnesses.len(), 2);

        let disabled = service
            .set_enabled(&summary.id, HarnessKind::ClaudeCode, false)
            .await
            .unwrap();
        assert!(!disabled.installs[0].installed);
        assert!(!disabled.installs[0].enabled);

        service.remove(&summary.id).await.unwrap();
        assert!(service.list().await.unwrap().skills.is_empty());
    }

    #[tokio::test]
    async fn updates_reinstall_managed_copies() {
        let (_dir, service) = service().await;
        let source = tempfile::tempdir().unwrap();
        let root = make_skill(source.path(), "demo", "one");
        let summary = service
            .add(
                &SkillSource::LocalFolder {
                    path: root.display().to_string(),
                },
                &[HarnessKind::Codex],
                None,
            )
            .await
            .unwrap();
        let new_root = make_skill(source.path(), "demo", "two");
        let updated = service
            .update(
                &summary.id,
                &SkillSource::LocalFolder {
                    path: new_root.display().to_string(),
                },
            )
            .await
            .unwrap();
        assert_ne!(updated.version, summary.version);
        assert!(updated.installs[1].installed);
    }

    /// A connect session that can sign in and out while the service runs,
    /// like `reind login` in another process.
    struct SwitchableApi {
        signed_in: std::sync::atomic::AtomicBool,
    }

    #[async_trait::async_trait]
    impl SkillSyncApi for SwitchableApi {
        async fn push(
            &self,
            _session: &str,
            _request: rein_protocol::SkillSyncPush,
            _revision: Option<i64>,
        ) -> Result<rein_protocol::SkillSyncPushResponse, SkillError> {
            Ok(rein_protocol::SkillSyncPushResponse {
                enablement: true,
                accepted: Vec::new(),
                rejected: Vec::new(),
                conflicts: Vec::new(),
                etag: Some("etag-1".into()),
                server_time: Utc::now(),
            })
        }

        async fn pull(
            &self,
            _session: &str,
            _request: rein_protocol::SkillSyncPull,
        ) -> Result<rein_protocol::SkillSyncPullResponse, SkillError> {
            Ok(rein_protocol::SkillSyncPullResponse {
                enablement: true,
                entries: Vec::new(),
                conflicts: Vec::new(),
                etag: Some("etag-1".into()),
                server_time: Utc::now(),
                library_sync: None,
            })
        }

        fn session(&self) -> Option<String> {
            self.signed_in
                .load(std::sync::atomic::Ordering::SeqCst)
                .then(String::new)
        }
    }

    // Regression: the daemon used to decide once, at startup, whether skill
    // sync had a session. Signing in afterwards (what the hint asks for)
    // still reported "not signed in" until a restart.
    #[tokio::test]
    async fn sign_in_after_start_is_seen_without_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let api = Arc::new(SwitchableApi {
            signed_in: std::sync::atomic::AtomicBool::new(false),
        });
        let service = SkillsService::with_layouts(
            dir.path(),
            HostId::new("host_test"),
            Vec::new(),
            Some(Arc::clone(&api) as Arc<dyn SkillSyncApi>),
        )
        .await
        .unwrap();
        let mut notices = service.subscribe();

        let inventory = service.list().await.unwrap();
        assert_eq!(inventory.sync.unwrap().state, SkillSyncState::SignedOut);
        assert_eq!(
            service.sync_now().await.unwrap().state,
            SkillSyncState::SignedOut
        );
        while notices.try_recv().is_ok() {}

        api.signed_in
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(service.refresh_session().state, SkillSyncState::Idle);
        assert!(matches!(
            notices.try_recv(),
            Ok(SkillNotice::Sync(SkillSyncStatus {
                state: SkillSyncState::Idle,
                ..
            }))
        ));
        assert_eq!(
            service.sync_now().await.unwrap().state,
            SkillSyncState::Synced
        );

        // Signing out is followed too.
        api.signed_in
            .store(false, std::sync::atomic::Ordering::SeqCst);
        let inventory = service.list().await.unwrap();
        assert_eq!(inventory.sync.unwrap().state, SkillSyncState::SignedOut);
    }

    /// A relay that hands back an entry whose files do not hash to its version.
    struct BadPullApi {
        entry: rein_protocol::SkillSyncEntry,
    }

    #[async_trait::async_trait]
    impl SkillSyncApi for BadPullApi {
        async fn push(
            &self,
            _session: &str,
            _request: rein_protocol::SkillSyncPush,
            _revision: Option<i64>,
        ) -> Result<rein_protocol::SkillSyncPushResponse, SkillError> {
            Ok(rein_protocol::SkillSyncPushResponse {
                enablement: true,
                accepted: Vec::new(),
                rejected: Vec::new(),
                conflicts: Vec::new(),
                etag: None,
                server_time: Utc::now(),
            })
        }

        async fn pull(
            &self,
            _session: &str,
            _request: rein_protocol::SkillSyncPull,
        ) -> Result<rein_protocol::SkillSyncPullResponse, SkillError> {
            Ok(rein_protocol::SkillSyncPullResponse {
                enablement: true,
                entries: vec![self.entry.clone()],
                conflicts: Vec::new(),
                etag: Some("etag-bad".into()),
                server_time: Utc::now(),
                library_sync: None,
            })
        }
    }

    // Regression (review round 3): an error in a locked step of the sync left
    // the status on "Syncing" for good. It now ends as Offline with the reason.
    #[tokio::test]
    async fn a_failed_sync_step_does_not_leave_the_status_syncing() {
        let dir = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let root = make_skill(source.path(), "demo", "remote");
        let bundle = model::read_bundle(&root).unwrap();
        let mut vector = rein_protocol::SkillVersionVector::default();
        vector.clocks.insert("machine-b".into(), 1);
        let entry = rein_protocol::SkillSyncEntry {
            skill_id: "sk_remote".into(),
            name: "demo".into(),
            description: "Demo".into(),
            // Not the hash of these files.
            version: "0".repeat(64),
            manifest: bundle.manifest.clone(),
            files: bundle.wire_files(),
            vector,
            updated_at: Utc::now(),
            deleted: false,
            expected_etag: None,
            enabled: None,
        };
        let service = SkillsService::with_layouts(
            dir.path(),
            HostId::new("host_test"),
            Vec::new(),
            Some(Arc::new(BadPullApi { entry }) as Arc<dyn SkillSyncApi>),
        )
        .await
        .unwrap();
        let status = service.sync_now().await.unwrap();
        assert_eq!(status.state, SkillSyncState::Offline);
        assert!(status.message.is_some());
        assert_eq!(service.sync_status().state, SkillSyncState::Offline);
    }

    #[tokio::test]
    async fn without_a_connect_client_the_status_is_signed_out() {
        let (_dir, service) = service().await;
        assert_eq!(service.sync_status().state, SkillSyncState::SignedOut);
    }

    fn entry<'a>(
        preview: &'a SkillManagedPreview,
        name: &str,
        path_part: &str,
    ) -> &'a SkillForeignEntry {
        preview
            .foreign
            .iter()
            .find(|entry| entry.name == name && entry.path.contains(path_part))
            .unwrap_or_else(|| panic!("{name} in {path_part} is not in the preview"))
    }

    fn choose(entry: &SkillForeignEntry, action: SkillManagedAction) -> SkillManagedChoice {
        SkillManagedChoice {
            id: entry.id.clone(),
            action,
        }
    }

    fn codex_root(service: &SkillsService) -> PathBuf {
        service
            .layout(HarnessKind::Codex)
            .and_then(|layout| layout.user_root.clone())
            .unwrap()
    }

    #[tokio::test]
    async fn managed_mode_leaves_exactly_the_selected_skills_and_undoes_cleanly() {
        let (_dir, service) = service().await;
        service.set_managed_labs(true).await.unwrap();
        let root = claude_root(&service);
        let source = tempfile::tempdir().unwrap();
        let demo = make_skill(source.path(), "demo", "one");
        service
            .add(
                &SkillSource::LocalFolder {
                    path: demo.display().to_string(),
                },
                &[HarnessKind::ClaudeCode],
                None,
            )
            .await
            .unwrap();
        write_skill(&root.join("mine"), "mine", "keep the files");
        std::fs::write(root.join("mine").join("extra.txt"), "byte for byte").unwrap();
        write_skill(&root.join("bring"), "bring", "import me");
        write_skill(&root.join("gone"), "gone", "delete me");

        let preview = service.managed_preview().await.unwrap();
        let names: Vec<&str> = preview.foreign.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["bring", "gone", "mine"]);

        let inventory = service
            .set_managed(
                true,
                &[
                    choose(
                        entry(&preview, "bring", "claude"),
                        SkillManagedAction::Import,
                    ),
                    choose(
                        entry(&preview, "gone", "claude"),
                        SkillManagedAction::Remove,
                    ),
                    choose(
                        entry(&preview, "mine", "claude"),
                        SkillManagedAction::Disable,
                    ),
                ],
            )
            .await
            .unwrap();
        assert!(inventory.managed);
        let mut present: Vec<String> = std::fs::read_dir(&root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        present.sort();
        assert_eq!(present, vec!["bring", "demo"]);
        assert!(placed(&service, &root.join("bring")).await.is_some());
        assert_eq!(inventory.disabled.len(), 1);
        assert_eq!(inventory.disabled[0].name, "mine");
        assert!(service.managed_preview().await.unwrap().foreign.is_empty());

        // A skill that shows up later is set aside by the sweep.
        write_skill(&root.join("late"), "late", "appeared later");
        assert!(service.enforce().await.unwrap());
        assert!(!root.join("late").exists());
        // Deselecting a skill takes it away; the sweep does not bring it back.
        let bring = inventory.skills.iter().find(|s| s.name == "bring").unwrap();
        service
            .set_enabled(&bring.id, HarnessKind::ClaudeCode, false)
            .await
            .unwrap();
        service.enforce().await.unwrap();
        assert!(!root.join("bring").exists());

        let mine = service.list().await.unwrap().disabled;
        let mine = mine.iter().find(|entry| entry.name == "mine").unwrap();
        assert!(
            service
                .disabled_action(&mine.id, SkillDisabledAction::Restore)
                .await
                .is_err()
        );
        let inventory = service.set_managed(false, &[]).await.unwrap();
        assert!(!inventory.managed);
        assert_eq!(
            std::fs::read_to_string(root.join("mine").join("extra.txt")).unwrap(),
            "byte for byte"
        );
        assert!(root.join("late").join("SKILL.md").is_file());
        assert!(
            !root.join("gone").exists(),
            "a confirmed delete stays deleted"
        );
        assert!(root.join("demo").join("SKILL.md").is_file());
        // P1 (#6): the sweep reads the mode under its lock, so after the
        // turn-off it leaves the restored folders alone.
        assert!(!service.enforce().await.unwrap());
        assert!(root.join("mine").join("extra.txt").is_file());
    }

    #[tokio::test]
    async fn turning_managed_on_keeps_a_skill_the_registry_already_has() {
        let (_dir, service) = service().await;
        service.set_managed_labs(true).await.unwrap();
        let root = claude_root(&service);
        write_skill(&root.join("lint"), "lint", "one");
        let preview = service.import_preview().await.unwrap();
        service
            .import_commit(std::slice::from_ref(&preview.candidates[0].id), false)
            .await
            .unwrap();
        assert!(placed(&service, &root.join("lint")).await.is_none());

        let managed = service.managed_preview().await.unwrap();
        let lint = entry(&managed, "lint", "claude");
        assert_eq!(lint.kind, SkillForeignKind::InRegistry);
        assert!(lint.in_place);
        let inventory = service
            .set_managed(true, &[choose(lint, SkillManagedAction::Keep)])
            .await
            .unwrap();
        assert!(inventory.disabled.is_empty());
        assert!(placed(&service, &root.join("lint")).await.is_some());
        let claude = inventory.skills[0]
            .installs
            .iter()
            .find(|state| state.harness == HarnessKind::ClaudeCode)
            .unwrap();
        assert!(claude.enabled && claude.managed);
    }

    // P0 (#2): bringing a set-aside skill in keeps the original, .git and
    // all, until the user deletes it.
    #[tokio::test]
    async fn bring_in_keeps_the_set_aside_original() {
        let (_dir, service) = service().await;
        service.set_managed_labs(true).await.unwrap();
        let root = claude_root(&service);
        write_skill(&root.join("one"), "one", "first");
        std::fs::create_dir_all(root.join("one").join(".git")).unwrap();
        std::fs::write(root.join("one").join(".git").join("HEAD"), "ref").unwrap();
        write_skill(&root.join("two"), "two", "second");
        let inventory = service.set_managed(true, &[]).await.unwrap();
        assert_eq!(inventory.disabled.len(), 2);
        let id = |inventory: &SkillInventory, name: &str| {
            inventory
                .disabled
                .iter()
                .find(|entry| entry.name == name)
                .unwrap()
                .id
                .clone()
        };

        let after = service
            .disabled_action(&id(&inventory, "one"), SkillDisabledAction::Import)
            .await
            .unwrap();
        let original = after.disabled.iter().find(|e| e.name == "one").unwrap();
        assert_eq!(original.imported_as.as_deref(), Some("one"));
        let record = service.stash.get(&original.id).unwrap();
        assert!(
            service
                .stash
                .content(&record)
                .join(".git")
                .join("HEAD")
                .is_file()
        );
        assert!(placed(&service, &root.join("one")).await.is_some());

        let after = service
            .disabled_action(&id(&after, "two"), SkillDisabledAction::Delete)
            .await
            .unwrap();
        assert_eq!(after.disabled.len(), 1);
        assert!(!root.join("two").exists());
        service.set_managed(false, &[]).await.unwrap();
        assert!(!root.join("two").exists());
    }

    // P0 (#1): a delete chosen in the review never removes a folder that
    // changed afterwards, even in ways the bundle version cannot see.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_folder_changed_after_the_review_is_kept_not_deleted() {
        let (_dir, service) = service().await;
        service.set_managed_labs(true).await.unwrap();
        let root = claude_root(&service);
        write_skill(&root.join("draft"), "draft", "before");
        let preview = service.managed_preview().await.unwrap();
        let reviewed = choose(
            entry(&preview, "draft", "claude"),
            SkillManagedAction::Remove,
        );
        std::os::unix::fs::symlink("/elsewhere", root.join("draft").join("added-later")).unwrap();
        std::fs::create_dir_all(root.join("draft").join(".git")).unwrap();

        let inventory = service.set_managed(true, &[reviewed]).await.unwrap();
        assert_eq!(inventory.disabled.len(), 1);
        let record = service.stash.get(&inventory.disabled[0].id).unwrap();
        assert!(service.stash.content(&record).join(".git").is_dir());
    }

    // P1 (#4): an explicit Move aside wins over a registry match created by
    // another folder's import in the same turn-on.
    #[tokio::test]
    async fn move_aside_is_honoured_for_a_copy_another_import_matches() {
        let (_dir, service) = service().await;
        service.set_managed_labs(true).await.unwrap();
        write_skill(&claude_root(&service).join("lint"), "lint", "same");
        write_skill(&codex_root(&service).join("lint"), "lint", "same");
        let preview = service.managed_preview().await.unwrap();
        let inventory = service
            .set_managed(
                true,
                &[
                    choose(
                        entry(&preview, "lint", "claude"),
                        SkillManagedAction::Import,
                    ),
                    choose(
                        entry(&preview, "lint", "codex"),
                        SkillManagedAction::Disable,
                    ),
                ],
            )
            .await
            .unwrap();
        assert!(!codex_root(&service).join("lint").exists());
        assert_eq!(inventory.disabled.len(), 1);
        let lint = &inventory.skills[0];
        let enabled: Vec<HarnessKind> = lint
            .installs
            .iter()
            .filter(|state| state.enabled)
            .map(|state| state.harness)
            .collect();
        assert_eq!(enabled, vec![HarnessKind::ClaudeCode]);
    }

    // P1 (#5): the same new skill in two harness folders turns the mode on,
    // and two versions under one name become a conflict, not a DB error.
    #[tokio::test]
    async fn the_same_skill_in_two_folders_turns_managed_on() {
        let (_dir, service) = service().await;
        service.set_managed_labs(true).await.unwrap();
        write_skill(&claude_root(&service).join("lint"), "lint", "same");
        write_skill(&codex_root(&service).join("lint"), "lint", "same");
        let preview = service.managed_preview().await.unwrap();
        let choices: Vec<_> = preview
            .foreign
            .iter()
            .map(|entry| choose(entry, SkillManagedAction::Import))
            .collect();
        let inventory = service.set_managed(true, &choices).await.unwrap();
        assert!(inventory.managed);
        assert_eq!(inventory.skills.len(), 1);
        assert!(
            inventory.skills[0]
                .installs
                .iter()
                .all(|state| state.enabled)
        );
        assert!(inventory.disabled.is_empty());
    }

    #[tokio::test]
    async fn two_versions_under_one_name_are_flagged_and_end_as_a_conflict() {
        let (_dir, service) = service().await;
        service.set_managed_labs(true).await.unwrap();
        write_skill(&claude_root(&service).join("lint"), "lint", "one");
        write_skill(&codex_root(&service).join("lint"), "lint", "two");
        let preview = service.managed_preview().await.unwrap();
        assert!(preview.foreign.iter().all(|entry| entry.clash));
        let choices: Vec<_> = preview
            .foreign
            .iter()
            .map(|entry| choose(entry, SkillManagedAction::Import))
            .collect();
        let inventory = service.set_managed(true, &choices).await.unwrap();
        assert!(inventory.managed);
        assert_eq!(inventory.skills.len(), 1);
        assert_eq!(service.conflicts().await.unwrap().len(), 1);
        // The losing folder is kept aside, not deleted.
        assert_eq!(inventory.disabled.len(), 1);
    }

    // P2 (#12): a turn-on that fails part-way leaves the mode off and lists
    // what was already set aside.
    #[tokio::test]
    async fn a_failed_turn_on_leaves_the_mode_off() {
        let (dir, service) = service().await;
        service.set_managed_labs(true).await.unwrap();
        let root = claude_root(&service);
        write_skill(&root.join("mine"), "mine", "x");
        // The stash folder cannot be created: a file sits where it goes.
        std::fs::write(dir.path().join("skills").join(managed::DISABLED_DIR), "").unwrap();
        assert!(service.set_managed(true, &[]).await.is_err());
        assert!(!service.managed().await.unwrap());
        assert!(root.join("mine").join("SKILL.md").is_file());
    }

    // P2 (#9, #10): a same-version copy under another name, or behind a link,
    // offers Keep as "use rein's copy": the original is set aside intact and
    // nothing is written through the link.
    #[cfg(unix)]
    #[tokio::test]
    async fn keep_for_a_linked_copy_sets_the_link_aside_and_installs_reins_copy() {
        let (_dir, service) = service().await;
        service.set_managed_labs(true).await.unwrap();
        let root = claude_root(&service);
        let home = tempfile::tempdir().unwrap();
        let shared = home.path().join("shared").join("lint");
        write_skill(&shared, "lint", "one");
        write_skill(&root.join("lint"), "lint", "one");
        let preview = service.import_preview().await.unwrap();
        service
            .import_commit(std::slice::from_ref(&preview.candidates[0].id), false)
            .await
            .unwrap();
        std::fs::remove_dir_all(root.join("lint")).unwrap();
        std::os::unix::fs::symlink(&shared, root.join("lint")).unwrap();

        let managed = service.managed_preview().await.unwrap();
        let linked = entry(&managed, "lint", "claude");
        assert_eq!(linked.kind, SkillForeignKind::InRegistry);
        assert!(!linked.in_place && linked.link);
        let inventory = service
            .set_managed(true, &[choose(linked, SkillManagedAction::Keep)])
            .await
            .unwrap();
        assert!(
            install::read_marker(&shared).is_none(),
            "nothing written through the link"
        );
        assert!(shared.join("SKILL.md").is_file());
        assert!(!managed::is_link(&root.join("lint")));
        assert!(placed(&service, &root.join("lint")).await.is_some());
        assert_eq!(inventory.disabled.len(), 1);
        assert!(inventory.disabled[0].link);
    }

    // The rule: deselecting an adopted folder that gained files rein did not
    // install sets it aside instead of deleting it.
    #[tokio::test]
    async fn deselecting_an_adopted_folder_with_extra_files_sets_it_aside() {
        let (_dir, service) = service().await;
        let root = claude_root(&service);
        write_skill(&root.join("lint"), "lint", "one");
        let preview = service.import_preview().await.unwrap();
        service
            .import_commit(std::slice::from_ref(&preview.candidates[0].id), true)
            .await
            .unwrap();
        std::fs::create_dir_all(root.join("lint").join(".git")).unwrap();
        std::fs::write(root.join("lint").join(".git").join("HEAD"), "ref").unwrap();
        let skill = service.list().await.unwrap().skills[0].id.clone();

        service
            .set_enabled(&skill, HarnessKind::ClaudeCode, false)
            .await
            .unwrap();
        let disabled = service.list().await.unwrap().disabled;
        assert_eq!(disabled.len(), 1);
        let record = service.stash.get(&disabled[0].id).unwrap();
        assert!(
            service
                .stash
                .content(&record)
                .join(".git")
                .join("HEAD")
                .is_file()
        );
    }

    // Managed mode is Labs-only: with the switch off (the default) there is
    // no review, no turn-on and no sweep.
    #[tokio::test]
    async fn with_labs_off_managed_mode_is_refused_and_nothing_moves() {
        let (_dir, service) = service().await;
        let root = claude_root(&service);
        write_skill(&root.join("mine"), "mine", "x");
        let inventory = service.list().await.unwrap();
        assert!(!inventory.managed_labs && !inventory.managed);
        assert!(matches!(
            service.managed_preview().await,
            Err(SkillError::Blocked { .. })
        ));
        assert!(matches!(
            service.set_managed(true, &[]).await,
            Err(SkillError::Blocked { .. })
        ));
        // Even a mode left on from before stays inert while Labs is off.
        service
            .registry
            .set_state(managed::MODE_KEY, "1")
            .await
            .unwrap();
        assert!(!service.managed().await.unwrap());
        assert!(!service.enforce().await.unwrap());
        assert!(root.join("mine").join("SKILL.md").is_file());
    }

    // Re-enabling Labs never re-arms a mode left on from before: the review
    // is the only way in.
    #[tokio::test]
    async fn turning_labs_on_never_re_arms_a_leftover_mode() {
        let (_dir, service) = service().await;
        service
            .registry
            .set_state(managed::MODE_KEY, "1")
            .await
            .unwrap();
        let inventory = service.set_managed_labs(true).await.unwrap();
        assert!(inventory.managed_labs && !inventory.managed);
        assert_eq!(
            service
                .registry
                .state(managed::MODE_KEY)
                .await
                .unwrap()
                .as_deref(),
            Some("0")
        );

        // And off then on after a real turn-on leaves it off too.
        service.set_managed(true, &[]).await.unwrap();
        assert!(service.managed().await.unwrap());
        service.set_managed_labs(false).await.unwrap();
        let inventory = service.set_managed_labs(true).await.unwrap();
        assert!(!inventory.managed);
    }

    #[tokio::test]
    async fn turning_labs_off_turns_managed_mode_off_and_restores() {
        let (_dir, service) = service().await;
        service.set_managed_labs(true).await.unwrap();
        let root = claude_root(&service);
        write_skill(&root.join("mine"), "mine", "x");
        let inventory = service.set_managed(true, &[]).await.unwrap();
        assert!(inventory.managed);
        assert!(!root.join("mine").exists());

        let inventory = service.set_managed_labs(false).await.unwrap();
        assert!(!inventory.managed_labs && !inventory.managed);
        assert!(root.join("mine").join("SKILL.md").is_file());
        assert!(inventory.disabled.is_empty());
    }

    #[tokio::test]
    async fn a_conflicting_add_is_surfaced() {
        let (_dir, service) = service().await;
        let source = tempfile::tempdir().unwrap();
        let first = make_skill(source.path(), "demo", "one");
        let second = make_skill(source.path(), "demo", "two");
        service
            .add(
                &SkillSource::LocalFolder {
                    path: first.display().to_string(),
                },
                &[],
                None,
            )
            .await
            .unwrap();
        let error = service
            .add(
                &SkillSource::LocalFolder {
                    path: second.display().to_string(),
                },
                &[],
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(error, SkillError::Conflict(_)));
        assert_eq!(service.conflicts().await.unwrap().len(), 1);
    }
}
