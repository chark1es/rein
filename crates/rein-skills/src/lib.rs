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
//!   is on (ADR-076).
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
    SkillInstallState, SkillInventory, SkillManagedAction, SkillManagedChoice, SkillManagedPreview,
    SkillSource, SkillSummary, SkillSyncState, SkillSyncStatus,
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
                    also_reads: layout.also_reads.clone(),
                })
                .collect(),
            sync: Some(self.refresh_session()),
            managed: self.managed().await?,
            managed_labs: self.managed_labs().await?,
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

    /// Removes every managed copy of one skill on this machine. A copy rein
    /// cannot rebuild is set aside instead of deleted.
    async fn uninstall_managed(&self, skill_id: &str) -> Result<(), SkillError> {
        let installs = self.registry.installs(&self.machine_id).await?;
        for row in installs.iter().filter(|row| row.skill_id == skill_id) {
            if let Some(root) = self
                .layout(row.harness)
                .and_then(|layout| layout.user_root.clone())
                && let Err(error) = self.drop_copy(&root, row.harness, skill_id).await
            {
                tracing::warn!(
                    skill = %skill_id,
                    harness = ?row.harness,
                    %error,
                    "could not remove an installed copy"
                );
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
            let copy = self.place_copy(root, harness, &record.id, &bundle).await?;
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
            let outcome = self.drop_copy(root, harness, &record.id).await?;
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
                import::CommitOutcome::Conflict { .. } => continue,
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
        let root = layout.user_root.clone().ok_or_else(|| {
            SkillError::InvalidSource(format!("{harness:?} has no user skill directory"))
        })?;
        let copy = self.place_copy(&root, harness, &record.id, bundle).await?;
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
            let Some(root) = self
                .layout(row.harness)
                .and_then(|layout| layout.user_root.clone())
            else {
                continue;
            };
            match self
                .place_copy(&root, row.harness, &record.id, bundle)
                .await
            {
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

    /// Installs rein's copy for one harness. A managed copy in the way that
    /// holds files rein cannot rebuild (the user added a `.git`, say) is set
    /// aside first, never overwritten.
    async fn place_copy(
        &self,
        root: &Path,
        harness: HarnessKind,
        skill_id: &str,
        bundle: &SkillBundle,
    ) -> Result<install::InstalledCopy, SkillError> {
        let destination = root.join(install::skill_dir_name(&bundle.manifest.name)?);
        let previous = match install::read_marker(&destination) {
            Some(marker) if marker.skill_id == skill_id && marker.version != bundle.version() => {
                self.registry
                    .bundle(&marker.version)
                    .await
                    .ok()
                    .map(|bundle| bundle.manifest)
            }
            _ => None,
        };
        match install::install_bundle(root, harness, skill_id, bundle, previous.as_ref()) {
            Err(SkillError::Retire { path }) => {
                let path = PathBuf::from(path);
                install::remove_marker(&path)?;
                self.stash_path(&path, &self.root_harnesses(root))?;
                install::install_bundle(root, harness, skill_id, bundle, None)
            }
            other => other,
        }
    }

    /// Takes one harness off a managed copy. When no harness owns it any more
    /// it is deleted only if rein can rebuild it; otherwise it is set aside.
    async fn drop_copy(
        &self,
        root: &Path,
        harness: HarnessKind,
        skill_id: &str,
    ) -> Result<install::UninstalledCopy, SkillError> {
        let version = install::scan_root(root, harness)?
            .into_iter()
            .filter_map(|entry| entry.marker)
            .find(|marker| marker.skill_id == skill_id)
            .map(|marker| marker.version);
        let manifest = match version {
            Some(version) => self
                .registry
                .bundle(&version)
                .await
                .ok()
                .map(|bundle| bundle.manifest),
            None => None,
        };
        let outcome = install::uninstall_bundle(root, harness, skill_id, manifest.as_ref())?;
        if let Some(path) = &outcome.retire {
            self.stash_path(path, &self.root_harnesses(root))?;
        }
        Ok(outcome)
    }

    /// The harnesses that read `root`.
    fn root_harnesses(&self, root: &Path) -> Vec<HarnessKind> {
        managed::user_roots(&self.layouts)
            .into_iter()
            .find(|(candidate, _)| candidate == root)
            .map(|(_, harnesses)| harnesses)
            .unwrap_or_default()
    }

    // ------------------------------------------------------------------
    // Managed mode (ADR-076)
    // ------------------------------------------------------------------

    /// Every skill folder in the harness user roots and what managed mode
    /// makes of it. Reads only.
    async fn survey(&self) -> Result<Vec<Surveyed>, SkillError> {
        let records = self.registry.list().await?;
        let installs = self.registry.installs(&self.machine_id).await?;
        let mut surveyed = Vec::new();
        for (root, harnesses) in managed::user_roots(&self.layouts) {
            for entry in managed::scan_entries(&root)? {
                let verdict = verdict(&root, &harnesses, &entry, &records, &installs);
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
            if record.imported_as.is_some() {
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
        let mut adopted = !item.entry.link;
        if adopted {
            for harness in &item.harnesses {
                let outcome = install::adopt_folder(
                    &item.root,
                    &item.entry.path,
                    *harness,
                    &record.id,
                    &record.name,
                    &record.version,
                )?;
                if outcome != install::AdoptOutcome::Adopted {
                    adopted = false;
                    break;
                }
            }
        }
        if adopted {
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
                    for harness in &item.harnesses {
                        self.drop_copy(&item.root, *harness, skill_id).await?;
                    }
                    // A marker naming other harnesses would keep it visible.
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
                    for harness in enabled_for {
                        install::adopt_folder(
                            &item.root,
                            &item.entry.path,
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
            let present = !managed::is_link(&expected)
                && install::read_marker(&expected).is_some_and(|marker| {
                    marker.skill_id == record.id && marker.harnesses.contains(&row.harness)
                });
            if present {
                continue;
            }
            let bundle = self.registry.bundle(&record.version).await?;
            match self
                .place_copy(&root, row.harness, &record.id, &bundle)
                .await
            {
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
    // A link is never treated as rein's, whatever marker sits behind it.
    if !entry.link
        && let Some(marker) = &entry.marker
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
        assert!(install::read_marker(&root.join("bring")).is_some());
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
        assert!(install::read_marker(&root.join("lint")).is_none());

        let managed = service.managed_preview().await.unwrap();
        let lint = entry(&managed, "lint", "claude");
        assert_eq!(lint.kind, SkillForeignKind::InRegistry);
        assert!(lint.in_place);
        let inventory = service
            .set_managed(true, &[choose(lint, SkillManagedAction::Keep)])
            .await
            .unwrap();
        assert!(inventory.disabled.is_empty());
        assert!(install::read_marker(&root.join("lint")).is_some());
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
        assert!(install::read_marker(&root.join("one")).is_some());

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
        assert!(install::read_marker(&root.join("lint")).is_some());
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
