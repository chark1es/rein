//! Skills: one registry per user, content-addressed versions, per-harness
//! installers and cross-machine sync.
//!
//! The crate is deliberately split into small modules:
//! - [`frontmatter`] reads the flat YAML head of `SKILL.md`;
//! - [`model`] canonicalises a directory into a bundle and a version hash;
//! - [`store`] keeps metadata in SQLite and bytes under `skills/bundles`;
//! - [`install`] owns the four harness layouts and the `.rein-managed` marker;
//! - [`import`] previews and commits skills already on disk;
//! - [`secret`] refuses to upload credentials;
//! - [`sync`] speaks the connect push/pull protocol;
//! - [`managed`] moves folders rein does not manage aside when managed mode
//!   is on (ADR-073).
//!
//! [`SkillsService`] is the object the daemon holds. It is the only place that
//! mutates the registry and installed copies, so every change emits exactly one
//! `skills_changed` notification (ADR-034, ADR-035).

#![deny(missing_docs)]

pub mod error;
pub mod frontmatter;
pub mod import;
pub mod install;
pub mod managed;
pub mod model;
pub mod secret;
pub mod source;
pub mod store;
pub mod sync;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use chrono::Utc;
use rein_protocol::{
    HarnessKind, HostId, SkillConflict, SkillConflictResolution, SkillDetail, SkillDiff,
    SkillDisabledAction, SkillForeignEntry, SkillForeignKind, SkillImportPreview,
    SkillInstallState, SkillInventory, SkillManagedPreview, SkillSource, SkillSummary,
    SkillSyncState, SkillSyncStatus,
};
use tokio::sync::broadcast;

pub use error::SkillError;
pub use install::{ManagedMarker, SkillLayout, detect_layouts};
pub use model::{SkillBundle, read_bundle};
pub use sync::SkillSyncApi;

/// Crate name, used by skeleton tests and startup diagnostics.
pub const CRATE_NAME: &str = "rein-skills";

/// A change the daemon should forward to subscribed clients.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SkillNotice {
    /// The registry or one installed copy changed.
    Changed,
    /// A sync finished or was blocked.
    Sync(SkillSyncStatus),
}

/// The skill service held in daemon `AppState`.
pub struct SkillsService {
    registry: store::Registry,
    layouts: Vec<SkillLayout>,
    machine_id: String,
    host: HostId,
    sync_api: Option<Arc<dyn SkillSyncApi>>,
    notify: broadcast::Sender<SkillNotice>,
    status: RwLock<SkillSyncStatus>,
    stash: managed::Stash,
    /// Serialises every change to the harness directories, so the managed
    /// sweep never sees a copy whose install row is not written yet.
    fs: tokio::sync::Mutex<()>,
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
        let home = home_dir().ok_or_else(|| {
            SkillError::InvalidSource("could not resolve the user home directory".to_owned())
        })?;
        Self::with_layouts(data_dir, host, detect_layouts(&home, None), sync_api).await
    }

    /// Opens the registry with explicit layouts (tests and alternate homes).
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
        };
        let signed_in = sync_api.as_ref().is_some_and(|api| api.signed_in());
        let status = if signed_in {
            idle
        } else {
            signed_out_status(&idle)
        };
        Ok(Self {
            registry,
            layouts,
            machine_id,
            host,
            sync_api,
            notify,
            status: RwLock::new(status),
            stash: managed::Stash::new(data_dir),
            fs: tokio::sync::Mutex::new(()),
        })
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

    /// Whether this daemon can reach a rein-connect session right now.
    fn signed_in(&self) -> bool {
        self.sync_api.as_ref().is_some_and(|api| api.signed_in())
    }

    /// Re-reads the connect session and, when sign-in changed since the last
    /// look, publishes the new status. Returns the current status.
    pub fn refresh_session(&self) -> SkillSyncStatus {
        let signed_in = self.signed_in();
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

    /// Whether managed mode is on for this machine.
    pub async fn managed(&self) -> Result<bool, SkillError> {
        Ok(self.registry.state(managed::MODE_KEY).await?.as_deref() == Some("1"))
    }

    /// The registry and the install matrix.
    pub async fn list(&self) -> Result<SkillInventory, SkillError> {
        let records = self.registry.list().await?;
        let installs = self.registry.installs(&self.machine_id).await?;
        let conflicts = self.registry.conflicts().await?;
        let mut skills = Vec::with_capacity(records.len());
        for record in &records {
            let skill_conflicts = conflicts
                .iter()
                .filter(|conflict| conflict.conflict.skill_id == record.id)
                .count() as u32;
            let mut states = Vec::with_capacity(self.layouts.len());
            for layout in &self.layouts {
                states.push(self.install_state(layout, record, &installs));
            }
            skills.push(record.summary(states, skill_conflicts));
        }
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
                })
                .collect(),
            sync: Some(self.refresh_session()),
            managed: self.managed().await?,
            disabled: self
                .stash
                .list()
                .iter()
                .map(managed::StashRecord::to_entry)
                .collect(),
        })
    }

    fn install_state(
        &self,
        layout: &SkillLayout,
        record: &store::SkillRecord,
        installs: &[store::InstallRow],
    ) -> SkillInstallState {
        let row = installs
            .iter()
            .find(|row| row.skill_id == record.id && row.harness == layout.harness);
        let candidate = row
            .filter(|row| !row.path.is_empty())
            .map(|row| PathBuf::from(&row.path))
            .or_else(|| {
                let name = install::skill_dir_name(&record.name).ok()?;
                layout.user_root.as_ref().map(|root| root.join(name))
            });
        let marker = candidate.as_deref().and_then(install::read_marker);
        let managed = marker
            .as_ref()
            .is_some_and(|marker| marker.skill_id == record.id);
        let installed = candidate.as_deref().is_some_and(|path| path.is_dir())
            && (managed
                || layout.user_root.as_ref().is_some_and(|root| {
                    candidate
                        .as_deref()
                        .is_some_and(|path| path.starts_with(root))
                }));
        SkillInstallState {
            harness: layout.harness,
            installed,
            managed,
            enabled: row.is_some_and(|row| row.enabled),
            version: marker.as_ref().map(|marker| marker.version.clone()),
            path: installed.then(|| {
                candidate
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_default()
            }),
        }
    }

    /// Adds a skill and installs it into the selected harnesses.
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

        for harness in harnesses {
            self.install_into(*harness, &record, &loaded.bundle).await?;
        }
        self.emit_changed();
        let installs = self.registry.installs(&self.machine_id).await?;
        let conflicts = self.registry.conflicts().await?;
        self.summary(&record, &installs, &conflicts)
    }

    /// Replaces the current version and refreshes managed copies.
    pub async fn update(
        &self,
        skill_id: &str,
        source: &SkillSource,
    ) -> Result<SkillSummary, SkillError> {
        let existing = self.registry.get(skill_id).await?;
        let loaded = source::load_source_async(source).await?;
        let _fs = self.fs.lock().await;
        if loaded.bundle.version() == existing.version {
            return self.summary_now(&existing).await;
        }
        let record = self
            .registry
            .update(skill_id, &loaded.bundle, &loaded.source, Utc::now())
            .await?;
        self.reinstall_enabled(&record, &loaded.bundle).await?;
        self.emit_changed();
        self.summary_now(&record).await
    }

    /// Removes a skill and only its managed copies.
    pub async fn remove(&self, skill_id: &str) -> Result<(), SkillError> {
        let _fs = self.fs.lock().await;
        let record = self.registry.get(skill_id).await?;
        self.uninstall_managed(&record.id).await?;
        self.registry.remove(&record.id, Utc::now()).await?;
        self.emit_changed();
        Ok(())
    }

    /// Removes every managed copy of one skill on this machine.
    async fn uninstall_managed(&self, skill_id: &str) -> Result<(), SkillError> {
        let installs = self.registry.installs(&self.machine_id).await?;
        for row in installs.iter().filter(|row| row.skill_id == skill_id) {
            if let Some(layout) = self.layout(row.harness)
                && let Some(root) = &layout.user_root
            {
                match install::uninstall_bundle(root, row.harness, skill_id) {
                    Ok(_) => {}
                    Err(error) => tracing::warn!(
                        skill = %skill_id,
                        harness = ?row.harness,
                        %error,
                        "could not remove an installed copy"
                    ),
                }
            }
            self.registry
                .clear_install(skill_id, row.harness, &self.machine_id)
                .await?;
        }
        Ok(())
    }

    /// Enables or disables one harness for one skill.
    pub async fn set_enabled(
        &self,
        skill_id: &str,
        harness: HarnessKind,
        enabled: bool,
    ) -> Result<SkillSummary, SkillError> {
        let _fs = self.fs.lock().await;
        let record = self.registry.get(skill_id).await?;
        let layout = self
            .layout(harness)
            .cloned()
            .ok_or_else(|| SkillError::InvalidSource(format!("{harness:?} is not installed")))?;
        let root = layout.user_root.as_ref().ok_or_else(|| {
            SkillError::InvalidSource(format!("{harness:?} has no user skill directory"))
        })?;
        let now = Utc::now();
        if enabled {
            let bundle = self.registry.bundle(&record.version).await?;
            let copy = install::install_bundle(root, harness, &record.id, &bundle)?;
            self.registry
                .set_install(
                    &record.id,
                    harness,
                    &self.machine_id,
                    &copy.path.display().to_string(),
                    true,
                    now,
                )
                .await?;
        } else {
            let outcome = install::uninstall_bundle(root, harness, &record.id)?;
            let path = outcome
                .path
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_default();
            self.registry
                .set_install(&record.id, harness, &self.machine_id, &path, false, now)
                .await?;
        }
        self.emit_changed();
        self.summary_now(&record).await
    }

    /// Scans harness directories for importable skills.
    pub async fn import_preview(&self) -> Result<SkillImportPreview, SkillError> {
        Ok(import::scan(&self.layouts, &self.registry).await?.preview)
    }

    /// Imports the selected candidates. With `manage`, each imported or
    /// already-present folder whose files match the registry version is
    /// adopted: rein writes its marker there and records the install, so sync
    /// keeps the copy current. Returns how many candidates were imported plus
    /// adopted.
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
        for outcome in &outcomes {
            let (skill_id, target, added) = match outcome {
                import::CommitOutcome::Added { skill_id, target } => (skill_id, target, true),
                import::CommitOutcome::Duplicate { skill_id, target } => (skill_id, target, false),
                import::CommitOutcome::Conflict(_) => continue,
            };
            let adopted = manage && self.adopt(skill_id, target, now).await?;
            if added || adopted {
                count += 1;
            }
        }
        self.emit_changed();
        Ok(count)
    }

    /// Adopts one imported folder; returns whether rein now manages it.
    async fn adopt(
        &self,
        skill_id: &str,
        target: &import::ImportTarget,
        now: chrono::DateTime<Utc>,
    ) -> Result<bool, SkillError> {
        let Some(root) = self
            .layout(target.harness)
            .and_then(|layout| layout.user_root.clone())
        else {
            return Ok(false);
        };
        let record = self.registry.get(skill_id).await?;
        let outcome = install::adopt_folder(
            &root,
            &target.path,
            target.harness,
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
        // Every harness that reads this root shares the copy (Codex and
        // OpenCode can point at the same folder), so record each of them.
        for layout in &self.layouts {
            if layout.user_root.as_deref() != Some(root.as_path()) {
                continue;
            }
            if layout.harness != target.harness {
                install::adopt_folder(
                    &root,
                    &target.path,
                    layout.harness,
                    &record.id,
                    &record.name,
                    &record.version,
                )?;
            }
            self.registry
                .set_install(
                    &record.id,
                    layout.harness,
                    &self.machine_id,
                    &target.path.display().to_string(),
                    true,
                    now,
                )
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
                            .update(&existing.id, &candidate, &row.candidate_source, now)
                            .await?;
                        self.reinstall_enabled(&record, &candidate).await?;
                    }
                    Err(SkillError::NotFound(_)) => {
                        self.registry
                            .insert(&candidate, &row.candidate_source, now)
                            .await?;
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
                self.registry
                    .insert(&renamed, &row.candidate_source, now)
                    .await?;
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
        let summary = self.summary_now(&record).await?;
        Ok(SkillDetail { summary, manifest })
    }

    /// Pushes and pulls through connect.
    pub async fn sync_now(&self) -> Result<SkillSyncStatus, SkillError> {
        let api = match self.sync_api.clone() {
            Some(api) if api.signed_in() => api,
            _ => {
                let status = SkillSyncStatus {
                    conflicts: self.registry.conflicts().await?.len() as u32,
                    ..signed_out_status(&self.sync_status())
                };
                self.set_status(status.clone());
                self.emit_sync(status.clone());
                return Ok(status);
            }
        };
        let _fs = self.fs.lock().await;

        self.set_status(SkillSyncStatus {
            state: SkillSyncState::Syncing,
            ..self.sync_status()
        });
        let cursor = self.registry.state("sync_etag").await?;
        let machine_id = self.machine_id.clone();
        let report = sync::sync_now(&self.registry, api.as_ref(), &machine_id, cursor).await;
        let status = match report {
            Ok(report) => {
                for skill_id in &report.applied {
                    match self.registry.get(skill_id).await {
                        Ok(record) => {
                            if let Ok(bundle) = self.registry.bundle(&record.version).await {
                                let _ = self.reinstall_enabled(&record, &bundle).await;
                            }
                        }
                        // The entry was a tombstone: the registry row is gone,
                        // so only the managed copies remain to clean up.
                        Err(SkillError::NotFound(_)) => {
                            let _ = self.uninstall_managed(skill_id).await;
                        }
                        Err(error) => tracing::warn!(
                            skill = %skill_id,
                            %error,
                            "could not read a synced skill"
                        ),
                    }
                }
                report.status
            }
            Err(error) => {
                let proto = error.into_proto();
                SkillSyncStatus {
                    state: SkillSyncState::Offline,
                    last_sync: self.sync_status().last_sync,
                    pushed: 0,
                    pulled: 0,
                    conflicts: self.registry.conflicts().await?.len() as u32,
                    etag: self.sync_status().etag,
                    message: Some(proto.message),
                    hint: proto.hint,
                }
            }
        };
        self.set_status(status.clone());
        self.emit_sync(status.clone());
        Ok(status)
    }

    async fn summary_now(&self, record: &store::SkillRecord) -> Result<SkillSummary, SkillError> {
        let installs = self.registry.installs(&self.machine_id).await?;
        let conflicts = self.registry.conflicts().await?;
        self.summary(record, &installs, &conflicts)
    }

    fn summary(
        &self,
        record: &store::SkillRecord,
        installs: &[store::InstallRow],
        conflicts: &[store::ConflictRow],
    ) -> Result<SkillSummary, SkillError> {
        let count = conflicts
            .iter()
            .filter(|conflict| conflict.conflict.skill_id == record.id)
            .count() as u32;
        let states = self
            .layouts
            .iter()
            .map(|layout| self.install_state(layout, record, installs))
            .collect();
        Ok(record.summary(states, count))
    }

    async fn install_into(
        &self,
        harness: HarnessKind,
        record: &store::SkillRecord,
        bundle: &SkillBundle,
    ) -> Result<bool, SkillError> {
        let layout = self.layout(harness).ok_or_else(|| {
            SkillError::InvalidSource(format!("{harness:?} has no skill directory"))
        })?;
        let root = layout.user_root.as_ref().ok_or_else(|| {
            SkillError::InvalidSource(format!("{harness:?} has no user skill directory"))
        })?;
        let copy = install::install_bundle(root, harness, &record.id, bundle)?;
        self.registry
            .set_install(
                &record.id,
                harness,
                &self.machine_id,
                &copy.path.display().to_string(),
                true,
                Utc::now(),
            )
            .await?;
        Ok(true)
    }

    async fn reinstall_enabled(
        &self,
        record: &store::SkillRecord,
        bundle: &SkillBundle,
    ) -> Result<(), SkillError> {
        let installs = self.registry.installs(&self.machine_id).await?;
        for row in installs
            .iter()
            .filter(|row| row.skill_id == record.id && row.enabled)
        {
            let Some(layout) = self.layout(row.harness) else {
                continue;
            };
            let Some(root) = &layout.user_root else {
                continue;
            };
            match install::install_bundle(root, row.harness, &record.id, bundle) {
                Ok(copy) => {
                    self.registry
                        .set_install(
                            &record.id,
                            row.harness,
                            &self.machine_id,
                            &copy.path.display().to_string(),
                            true,
                            Utc::now(),
                        )
                        .await?;
                }
                Err(SkillError::UserOwned { path }) => {
                    tracing::warn!(%path, "refusing to replace a user-owned skill copy");
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // Managed mode (ADR-073)
    // ------------------------------------------------------------------

    /// The folders rein does not manage, without touching any of them.
    pub async fn managed_preview(&self) -> Result<SkillManagedPreview, SkillError> {
        let records = self.registry.list().await?;
        let installs = self.registry.installs(&self.machine_id).await?;
        let mut foreign = Vec::new();
        for (root, harnesses) in managed::user_roots(&self.layouts) {
            for entry in managed::scan_entries(&root)? {
                match verdict(&root, &harnesses, &entry, &records, &installs) {
                    Verdict::Foreign(found) => foreign.push(found.entry),
                    // Unmarked but identical to the registry: listed so the
                    // review shows rein will keep it.
                    Verdict::InPlace { id, .. } => foreign.push(foreign_entry(
                        &entry,
                        &harnesses,
                        id,
                        SkillForeignKind::InRegistry,
                    )),
                    Verdict::Keep | Verdict::NotSelected { .. } => {}
                }
            }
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
    /// On: `import` ids (only [`SkillForeignKind::New`] ones) are brought in
    /// and taken over, `remove` ids are deleted, and every other folder rein
    /// does not manage is moved aside. Skills the registry already has at the
    /// same version stay visible to the harness that had them. Off: every
    /// moved-aside folder goes back where it was, unless that path is taken.
    pub async fn set_managed(
        &self,
        enabled: bool,
        import: &[String],
        remove: &[String],
    ) -> Result<SkillInventory, SkillError> {
        {
            let _fs = self.fs.lock().await;
            if enabled {
                let preview = self.managed_preview().await?;
                let importable: Vec<String> = preview
                    .foreign
                    .iter()
                    .filter(|entry| {
                        entry.kind == SkillForeignKind::New && import.contains(&entry.id)
                    })
                    .map(|entry| entry.id.clone())
                    .collect();
                if !importable.is_empty() {
                    self.import_commit_locked(&importable, true).await?;
                }
                self.registry.set_state(managed::MODE_KEY, "1").await?;
                let remove: BTreeSet<String> = remove.iter().cloned().collect();
                self.enforce_locked(Some(&remove)).await?;
            } else {
                self.registry.set_state(managed::MODE_KEY, "0").await?;
                for record in self.stash.list() {
                    if let Err(error) = self.stash.restore(&record) {
                        tracing::info!(name = %record.name, %error, "left a disabled skill in place");
                    }
                }
            }
        }
        self.emit_changed();
        self.list().await
    }

    /// Restores, imports or deletes one moved-aside folder.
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
                    let content = self.stash.content(&record);
                    let bundle = model::read_bundle(&content)?;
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
                    self.stash.delete(&record)?;
                }
                SkillDisabledAction::Delete => self.stash.delete(&record)?,
            }
        }
        self.emit_changed();
        self.list().await
    }

    /// Brings the harness directories back in line with the registry when
    /// managed mode is on. Skips the sweep when another change holds the
    /// directories. Returns whether anything moved.
    pub async fn enforce(&self) -> Result<bool, SkillError> {
        if !self.managed().await? {
            return Ok(false);
        }
        let Ok(_fs) = self.fs.try_lock() else {
            return Ok(false);
        };
        let changed = self.enforce_locked(None).await?;
        drop(_fs);
        if changed {
            self.emit_changed();
        }
        Ok(changed)
    }

    /// Re-reads sign-in and runs the managed sweep every `period`, forever.
    pub async fn run_maintenance(self: Arc<Self>, period: std::time::Duration) {
        let mut ticker = tokio::time::interval(period);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            self.refresh_session();
            if let Err(error) = self.enforce().await {
                tracing::warn!(%error, "could not apply managed skills");
            }
        }
    }

    /// One sweep. `turn_on` carries the ids the user chose to delete; it is
    /// `None` for the steady-state sweep, which never deletes a folder it
    /// did not install.
    async fn enforce_locked(&self, turn_on: Option<&BTreeSet<String>>) -> Result<bool, SkillError> {
        let now = Utc::now();
        let records = self.registry.list().await?;
        let mut changed = false;
        for (root, harnesses) in managed::user_roots(&self.layouts) {
            let installs = self.registry.installs(&self.machine_id).await?;
            for entry in managed::scan_entries(&root)? {
                match verdict(&root, &harnesses, &entry, &records, &installs) {
                    Verdict::Keep => {}
                    Verdict::NotSelected { skill_id } => {
                        for harness in &harnesses {
                            install::uninstall_bundle(&root, *harness, &skill_id)?;
                        }
                        if managed::exists(&entry.path) {
                            self.stash_entry(&entry, &harnesses)?;
                        }
                        changed = true;
                    }
                    Verdict::InPlace {
                        skill_id,
                        enabled_for,
                        id,
                    } => {
                        let adopt_for = match turn_on {
                            Some(remove) if remove.contains(&id) => {
                                managed::remove_path(&entry.path)?;
                                changed = true;
                                continue;
                            }
                            // Turning the mode on keeps what the harness
                            // already had.
                            Some(_) => harnesses.clone(),
                            None => enabled_for,
                        };
                        if adopt_for.is_empty() {
                            self.stash_entry(&entry, &harnesses)?;
                            changed = true;
                            continue;
                        }
                        let record = self.registry.get(&skill_id).await?;
                        for harness in &adopt_for {
                            install::adopt_folder(
                                &root,
                                &entry.path,
                                *harness,
                                &record.id,
                                &record.name,
                                &record.version,
                            )?;
                            self.registry
                                .set_install(
                                    &record.id,
                                    *harness,
                                    &self.machine_id,
                                    &entry.path.display().to_string(),
                                    true,
                                    now,
                                )
                                .await?;
                        }
                        changed = true;
                    }
                    Verdict::Foreign(found) => {
                        if let Some(remove) = turn_on {
                            if remove.contains(&found.entry.id) {
                                managed::remove_path(&entry.path)?;
                                changed = true;
                                continue;
                            }
                            // The registry has this exact skill: keep the
                            // harness seeing it, from rein's own copy.
                            if let Some(skill_id) = &found.same_version_of {
                                for harness in &harnesses {
                                    self.registry
                                        .set_install(
                                            skill_id,
                                            *harness,
                                            &self.machine_id,
                                            "",
                                            true,
                                            now,
                                        )
                                        .await?;
                                }
                            }
                        }
                        self.stash_entry(&entry, &harnesses)?;
                        changed = true;
                    }
                }
            }
        }
        changed |= self.install_missing().await?;
        Ok(changed)
    }

    fn stash_entry(
        &self,
        entry: &managed::RootEntry,
        harnesses: &[HarnessKind],
    ) -> Result<(), SkillError> {
        let record = self.stash.put(
            &entry.path,
            harnesses.to_vec(),
            entry.name.clone(),
            entry.description.clone(),
        )?;
        tracing::info!(
            name = %record.name,
            from = %record.original_path.display(),
            "moved a skill rein does not manage aside"
        );
        Ok(())
    }

    /// Installs every enabled skill whose managed copy is missing.
    async fn install_missing(&self) -> Result<bool, SkillError> {
        let installs = self.registry.installs(&self.machine_id).await?;
        let mut changed = false;
        for row in installs.iter().filter(|row| row.enabled) {
            let Some(root) = self
                .layout(row.harness)
                .and_then(|layout| layout.user_root.clone())
            else {
                continue;
            };
            let record = match self.registry.get(&row.skill_id).await {
                Ok(record) => record,
                Err(SkillError::NotFound(_)) => continue,
                Err(error) => return Err(error),
            };
            let expected = root.join(install::skill_dir_name(&record.name)?);
            let present = install::read_marker(&expected).is_some_and(|marker| {
                marker.skill_id == record.id && marker.harnesses.contains(&row.harness)
            });
            if present {
                continue;
            }
            let bundle = self.registry.bundle(&record.version).await?;
            match install::install_bundle(&root, row.harness, &record.id, &bundle) {
                Ok(copy) => {
                    self.registry
                        .set_install(
                            &record.id,
                            row.harness,
                            &self.machine_id,
                            &copy.path.display().to_string(),
                            true,
                            Utc::now(),
                        )
                        .await?;
                    changed = true;
                }
                Err(error) => tracing::warn!(
                    skill = %record.name,
                    harness = ?row.harness,
                    %error,
                    "could not install a selected skill"
                ),
            }
        }
        Ok(changed)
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

    fn emit_changed(&self) {
        let _ = self.notify.send(SkillNotice::Changed);
    }

    fn emit_sync(&self, status: SkillSyncStatus) {
        let _ = self.notify.send(SkillNotice::Sync(status));
    }
}

/// What managed mode does with one folder in a harness user root.
enum Verdict {
    /// A managed copy of a skill selected for a harness reading this root.
    Keep,
    /// rein's own copy of a skill no harness reading this root has selected.
    NotSelected { skill_id: String },
    /// An unmarked folder at the install path with the registry's exact
    /// version: rein can take it over without changing a file.
    InPlace {
        skill_id: String,
        enabled_for: Vec<HarnessKind>,
        /// Its foreign id, so a turn-on can still delete it on request.
        id: String,
    },
    /// Anything else: moved aside (or deleted when the user asked).
    Foreign(Found),
}

struct Found {
    entry: SkillForeignEntry,
    /// The registry skill with this exact version, when there is one.
    same_version_of: Option<String>,
}

fn verdict(
    root: &Path,
    harnesses: &[HarnessKind],
    entry: &managed::RootEntry,
    records: &[store::SkillRecord],
    installs: &[store::InstallRow],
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
    if let Some(marker) = &entry.marker
        && records.iter().any(|record| record.id == marker.skill_id)
    {
        return if enabled_for(&marker.skill_id).is_empty() {
            Verdict::NotSelected {
                skill_id: marker.skill_id.clone(),
            }
        } else {
            Verdict::Keep
        };
    }
    let id = import::candidate_id(&entry.path, entry.version.as_deref().unwrap_or_default());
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
            id,
        };
    }
    let kind = if same_version.is_some() {
        SkillForeignKind::InRegistry
    } else if records.iter().any(|record| record.name == entry.name) {
        SkillForeignKind::Conflict
    } else {
        SkillForeignKind::New
    };
    Verdict::Foreign(Found {
        entry: foreign_entry(entry, harnesses, id, kind),
        same_version_of: same_version.map(|record| record.id.clone()),
    })
}

fn foreign_entry(
    entry: &managed::RootEntry,
    harnesses: &[HarnessKind],
    id: String,
    kind: SkillForeignKind,
) -> SkillForeignEntry {
    SkillForeignEntry {
        id,
        name: entry.name.clone(),
        description: entry.description.clone(),
        version: entry.version.clone(),
        path: entry.path.display().to_string(),
        harnesses: harnesses.to_vec(),
        link: entry.link,
        kind,
    }
}

/// The status shown while this computer has no rein-connect session.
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

        let marker = install::read_marker(&folder).expect("adopted folder carries the marker");
        let inventory = service.list().await.unwrap();
        let skill = &inventory.skills[0];
        assert_eq!(marker.skill_id, skill.id);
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
        assert!(install::read_marker(&folder).is_none());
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
        assert!(install::read_marker(&root.join("lint")).is_some());
        assert!(install::read_marker(&root.join("my-review")).is_none());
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
            _request: rein_protocol::SkillSyncPush,
        ) -> Result<rein_protocol::SkillSyncPushResponse, SkillError> {
            Ok(rein_protocol::SkillSyncPushResponse {
                accepted: Vec::new(),
                rejected: Vec::new(),
                conflicts: Vec::new(),
                etag: Some("etag-1".into()),
                server_time: Utc::now(),
            })
        }

        async fn pull(
            &self,
            _request: rein_protocol::SkillSyncPull,
        ) -> Result<rein_protocol::SkillSyncPullResponse, SkillError> {
            Ok(rein_protocol::SkillSyncPullResponse {
                entries: Vec::new(),
                conflicts: Vec::new(),
                etag: Some("etag-1".into()),
                server_time: Utc::now(),
            })
        }

        fn signed_in(&self) -> bool {
            self.signed_in.load(std::sync::atomic::Ordering::SeqCst)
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

    #[tokio::test]
    async fn without_a_connect_client_the_status_is_signed_out() {
        let (_dir, service) = service().await;
        assert_eq!(service.sync_status().state, SkillSyncState::SignedOut);
    }

    fn foreign_id(preview: &SkillManagedPreview, name: &str) -> String {
        preview
            .foreign
            .iter()
            .find(|entry| entry.name == name)
            .unwrap_or_else(|| panic!("{name} is not in the preview"))
            .id
            .clone()
    }

    #[tokio::test]
    async fn managed_mode_leaves_exactly_the_selected_skills_and_undoes_cleanly() {
        let (_dir, service) = service().await;
        let root = claude_root(&service);
        // Already in rein and selected for Claude Code.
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
        // Three of the user's own skills.
        write_skill(&root.join("mine"), "mine", "keep the files");
        std::fs::write(root.join("mine").join("extra.txt"), "byte for byte").unwrap();
        write_skill(&root.join("bring"), "bring", "import me");
        write_skill(&root.join("gone"), "gone", "delete me");

        let preview = service.managed_preview().await.unwrap();
        let names: Vec<&str> = preview.foreign.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["bring", "gone", "mine"]);
        assert!(
            preview
                .foreign
                .iter()
                .all(|e| e.kind == SkillForeignKind::New)
        );

        let inventory = service
            .set_managed(
                true,
                &[foreign_id(&preview, "bring")],
                &[foreign_id(&preview, "gone")],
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
        assert!(install::read_marker(&root.join("bring")).is_some());
        assert_eq!(inventory.disabled.len(), 1);
        assert_eq!(inventory.disabled[0].name, "mine");
        assert!(service.managed_preview().await.unwrap().foreign.is_empty());

        // A skill that shows up later is moved aside by the sweep.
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

        // Restoring is refused while managed; turning the mode off restores.
        let mine = service.list().await.unwrap().disabled;
        let mine = mine.iter().find(|entry| entry.name == "mine").unwrap();
        assert!(
            service
                .disabled_action(&mine.id, SkillDisabledAction::Restore)
                .await
                .is_err()
        );
        let inventory = service.set_managed(false, &[], &[]).await.unwrap();
        assert!(!inventory.managed);
        assert!(inventory.disabled.is_empty());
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
    }

    #[tokio::test]
    async fn turning_managed_on_keeps_a_skill_the_registry_already_has() {
        let (_dir, service) = service().await;
        let root = claude_root(&service);
        write_skill(&root.join("lint"), "lint", "one");
        // Imported earlier without letting rein manage the folder.
        let preview = service.import_preview().await.unwrap();
        service
            .import_commit(std::slice::from_ref(&preview.candidates[0].id), false)
            .await
            .unwrap();
        assert!(install::read_marker(&root.join("lint")).is_none());

        let managed = service.managed_preview().await.unwrap();
        assert_eq!(managed.foreign[0].kind, SkillForeignKind::InRegistry);
        let inventory = service.set_managed(true, &[], &[]).await.unwrap();
        assert!(inventory.disabled.is_empty());
        assert!(install::read_marker(&root.join("lint")).is_some());
        let lint = &inventory.skills[0];
        let claude = lint
            .installs
            .iter()
            .find(|state| state.harness == HarnessKind::ClaudeCode)
            .unwrap();
        assert!(claude.enabled && claude.managed);
    }

    #[tokio::test]
    async fn a_disabled_skill_can_be_imported_or_deleted() {
        let (_dir, service) = service().await;
        let root = claude_root(&service);
        write_skill(&root.join("one"), "one", "first");
        write_skill(&root.join("two"), "two", "second");
        let inventory = service.set_managed(true, &[], &[]).await.unwrap();
        assert_eq!(inventory.disabled.len(), 2);
        let id = |name: &str| {
            inventory
                .disabled
                .iter()
                .find(|entry| entry.name == name)
                .unwrap()
                .id
                .clone()
        };

        let after = service
            .disabled_action(&id("one"), SkillDisabledAction::Import)
            .await
            .unwrap();
        assert_eq!(after.disabled.len(), 1);
        assert!(install::read_marker(&root.join("one")).is_some());
        let after = service
            .disabled_action(&id("two"), SkillDisabledAction::Delete)
            .await
            .unwrap();
        assert!(after.disabled.is_empty());
        assert!(!root.join("two").exists());
        // Nothing is left to restore when the mode goes off.
        service.set_managed(false, &[], &[]).await.unwrap();
        assert!(!root.join("two").exists());
    }

    #[tokio::test]
    async fn a_folder_changed_after_the_preview_is_moved_aside_not_deleted() {
        let (_dir, service) = service().await;
        let root = claude_root(&service);
        write_skill(&root.join("draft"), "draft", "before");
        let preview = service.managed_preview().await.unwrap();
        let stale = foreign_id(&preview, "draft");
        write_skill(&root.join("draft"), "draft", "edited after the preview");

        let inventory = service.set_managed(true, &[], &[stale]).await.unwrap();
        assert_eq!(inventory.disabled.len(), 1);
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
