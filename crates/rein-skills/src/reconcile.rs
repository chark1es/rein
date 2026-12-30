//! Keeping the harness folders in line with the registry (ADR-130).
//!
//! One pass, run after every change and periodically:
//!
//! 1. **Migrate.** Copies an older rein marked with `.rein-managed` are
//!    recorded as rein's placements; a marker that an older rein wrote
//!    through a link into the shared folder (someone else's) is removed.
//! 2. **Import.** A skill that appears in any folder a detected harness reads
//!    (`npx skills add` in a terminal, say) joins the registry on its own,
//!    on for the harnesses that already see it.
//! 3. **Pick up edits.** A folder rein tracks that now holds a version the
//!    registry never had (`npx skills update`, a hand edit) becomes the new
//!    registry version, which sync then pushes.
//! 4. **Place.** [`crate::placement::plan`] decides, per skill, what each
//!    folder should hold so every harness it is on for sees it exactly once,
//!    and the pass applies that: copies and links rein made are written or
//!    removed; someone else's folder is only ever set aside, restorably.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use rein_protocol::{
    HarnessKind, SkillDuplicate, SkillInstallState, SkillPlace, SkillPlaceKind, SkillPlaceOwner,
    SkillSource, SkillTwin,
};

use crate::error::SkillError;
use crate::install;
use crate::model::{self, SKILL_FILE, SkillBundle};
use crate::placement::{self, Action, Identity, Placed, RootSlot, Slot};
use crate::skillssh::{self, LockEntry};
use crate::store::{InstallRow, PlacementKind, PlacementRow, SkillRecord};
use crate::{SkillsService, managed};

/// One root rein looks at.
#[derive(Clone, Debug)]
pub(crate) struct Root {
    pub path: PathBuf,
    pub shared: bool,
    /// Detected harnesses that read it.
    pub readers: Vec<HarnessKind>,
}

/// One skill folder (or link to one) directly under a root.
#[derive(Clone, Debug)]
pub(crate) struct DiskEntry {
    pub root: PathBuf,
    pub shared: bool,
    pub path: PathBuf,
    /// Folder name.
    pub dir: String,
    pub link: bool,
    /// The real folder it resolves to.
    pub identity: PathBuf,
    pub name: String,
    pub version: Option<String>,
    pub modified: Option<DateTime<Utc>>,
    pub readers: Vec<HarnessKind>,
}

/// Everything one pass reads from disk and the registry.
#[derive(Clone, Debug, Default)]
pub(crate) struct Disk {
    pub entries: Vec<DiskEntry>,
    pub placements: HashMap<String, PlacementRow>,
    pub lock: BTreeMap<String, LockEntry>,
}

impl Disk {
    fn named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a DiskEntry> + 'a {
        self.entries.iter().filter(move |entry| entry.name == name)
    }
}

/// The `skill_state` key holding the harnesses detected at the last pass,
/// so a harness that comes back is noticed
/// ([`SkillsService::follow_returned_harnesses_locked`]).
const DETECTED_HARNESSES_KEY: &str = "detected_harnesses";

fn path_key(path: &Path) -> String {
    path.display().to_string()
}

fn canonical(path: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(path).ok()
}

impl SkillsService {
    /// Every root any harness reads, the shared folder first.
    pub(crate) fn roots(&self) -> Vec<Root> {
        let mut roots: Vec<Root> = Vec::new();
        let mut push = |path: &Path, shared: bool| {
            if roots.iter().any(|root| install::same_dir(&root.path, path)) {
                return;
            }
            let readers = self
                .layouts
                .iter()
                .filter(|layout| layout.detected && layout.reads_root(path))
                .map(|layout| layout.harness)
                .collect();
            roots.push(Root {
                path: path.to_path_buf(),
                shared,
                readers,
            });
        };
        if let Some(shared) = &self.shared {
            push(shared, true);
        }
        for layout in &self.layouts {
            for root in layout.reads() {
                let shared = self.shared.as_deref() == Some(root.as_path());
                push(&root, shared);
            }
        }
        roots
    }

    fn detected(&self) -> Vec<HarnessKind> {
        self.layouts
            .iter()
            .filter(|layout| layout.detected)
            .map(|layout| layout.harness)
            .collect()
    }

    /// Reads every root, rein's placements and the skills.sh lock file.
    pub(crate) async fn disk(&self) -> Result<Disk, SkillError> {
        let mut entries = Vec::new();
        let placements: HashMap<String, PlacementRow> = self
            .registry
            .placements(&self.machine_id)
            .await?
            .into_iter()
            .map(|row| (row.path.clone(), row))
            .collect();
        // Without the executable bit, what a folder is compared with: the
        // registry's skills and what rein put or saw in each folder.
        let known = if self.exec_bits {
            None
        } else {
            Some((
                self.registry.list().await?,
                self.registry.folders_seen(&self.machine_id).await?,
            ))
        };
        for root in self.roots() {
            let Ok(read) = std::fs::read_dir(&root.path) else {
                continue;
            };
            let mut children: Vec<_> = read.filter_map(Result::ok).collect();
            children.sort_by_key(|entry| entry.file_name());
            for child in children {
                let dir = child.file_name().to_string_lossy().into_owned();
                // Hidden folders (Codex's `.system`, rein's staging) are not
                // skills a person installed.
                if dir.starts_with('.') {
                    continue;
                }
                let path = child.path();
                // Following links: a broken link is skipped.
                if !path.is_dir() || !path.join(SKILL_FILE).is_file() {
                    continue;
                }
                let Some(identity) = canonical(&path) else {
                    continue;
                };
                let (name, version) = match model::read_bundle(&path) {
                    Ok(bundle) => {
                        let mut version = bundle.version();
                        if let Some((records, seen)) = &known {
                            version = self
                                .platform_version(
                                    &bundle,
                                    version,
                                    &path,
                                    records,
                                    seen,
                                    &placements,
                                )
                                .await;
                        }
                        (bundle.manifest.name.clone(), Some(version))
                    }
                    Err(error) => {
                        tracing::debug!(path = %path.display(), %error, "could not read a skill folder");
                        (dir.clone(), None)
                    }
                };
                let modified = std::fs::metadata(path.join(SKILL_FILE))
                    .and_then(|meta| meta.modified())
                    .ok()
                    .map(DateTime::<Utc>::from);
                entries.push(DiskEntry {
                    root: root.path.clone(),
                    shared: root.shared,
                    link: install::is_link(&path),
                    path,
                    dir,
                    identity,
                    name,
                    version,
                    modified,
                    readers: root.readers.clone(),
                });
            }
        }
        let lock = self
            .skills_sh_lock
            .as_deref()
            .map(skillssh::read_lock)
            .unwrap_or_default();
        Ok(Disk {
            entries,
            placements,
            lock,
        })
    }

    /// The version a folder holds on a platform without the executable bit
    /// (Windows): every file reads back non-executable, so a folder holding
    /// a version with an executable file would read as a version nobody
    /// made, and be picked up as a local edit and sent back without the
    /// bit. Instead it is the version it matches with the bit aside, among
    /// the registry's for that name and what rein placed or saw there.
    async fn platform_version(
        &self,
        bundle: &SkillBundle,
        read: String,
        path: &Path,
        records: &[SkillRecord],
        seen: &HashMap<String, (String, String)>,
        placements: &HashMap<String, PlacementRow>,
    ) -> String {
        let key = path_key(path);
        let record = records
            .iter()
            .find(|record| record.name == bundle.manifest.name);
        let mut candidates: Vec<&String> = Vec::new();
        candidates.extend(record.map(|record| &record.version));
        candidates.extend(placements.get(&key).map(|row| &row.version));
        candidates.extend(seen.get(&key).map(|(_, version)| version));
        for candidate in candidates {
            if *candidate == read {
                return read;
            }
            let matches = match record.filter(|record| record.version == *candidate) {
                Some(record) => model::same_files_ignoring_exec(&record.manifest, &bundle.manifest),
                None => self.registry.bundle(candidate).await.is_ok_and(|known| {
                    model::same_files_ignoring_exec(&known.manifest, &bundle.manifest)
                }),
            };
            if matches {
                return candidate.clone();
            }
        }
        read
    }

    /// Whether a folder rein just wrote reads back as `version`, the
    /// executable bit aside where the platform has none.
    fn reads_back_as(&self, path: &Path, version: &SkillBundle) -> bool {
        match model::read_bundle(path) {
            Ok(read) if self.exec_bits => read.version() == version.version(),
            Ok(read) => model::same_files_ignoring_exec(&read.manifest, &version.manifest),
            Err(_) => false,
        }
    }

    /// The canonical path of a skill's folder in the shared root.
    fn shared_identity(&self, dir: &str) -> Option<PathBuf> {
        self.shared
            .as_ref()
            .and_then(|shared| canonical(&shared.join(dir)))
    }

    /// How one folder is shown: kind and owner.
    pub(crate) fn place_of(&self, disk: &Disk, entry: &DiskEntry) -> SkillPlace {
        let placed = disk.placements.get(&path_key(&entry.path));
        let in_shared =
            entry.shared || self.shared_identity(&entry.dir).as_ref() == Some(&entry.identity);
        let kind = match placed.map(|row| row.kind) {
            _ if entry.shared => SkillPlaceKind::Shared,
            Some(PlacementKind::Link) => SkillPlaceKind::Link,
            Some(PlacementKind::Copy) => SkillPlaceKind::Copy,
            None if entry.link && in_shared => SkillPlaceKind::Link,
            None => SkillPlaceKind::Folder,
        };
        let owner = if placed.is_some() {
            SkillPlaceOwner::Rein
        } else if in_shared && disk.lock.contains_key(&entry.name) {
            SkillPlaceOwner::SkillsSh
        } else {
            SkillPlaceOwner::Other
        };
        SkillPlace {
            path: entry.path.display().to_string(),
            kind,
            owner,
            version: entry.version.clone(),
            modified_at: entry.modified,
            harnesses: entry.readers.clone(),
        }
    }

    /// Per-harness state for one skill, from what is on disk.
    pub(crate) fn install_states(
        &self,
        disk: &Disk,
        record: &SkillRecord,
        installs: &[InstallRow],
    ) -> Vec<SkillInstallState> {
        self.layouts
            .iter()
            .map(|layout| {
                let row = installs
                    .iter()
                    .find(|row| row.skill_id == record.id && row.harness == layout.harness);
                // In the harness's own lookup order.
                let mut seen: Vec<&DiskEntry> = Vec::new();
                for root in layout.reads() {
                    for entry in disk.named(&record.name) {
                        if install::same_dir(&entry.root, &root)
                            && !seen.iter().any(|other| other.identity == entry.identity)
                        {
                            seen.push(entry);
                        }
                    }
                }
                let from = seen.first().map(|entry| self.place_of(disk, entry));
                let copy_fallback = !self.links
                    && layout.shared_root.is_none()
                    && from.as_ref().is_some_and(|place| {
                        place.owner == SkillPlaceOwner::Rein && place.kind == SkillPlaceKind::Copy
                    })
                    && disk.named(&record.name).any(|entry| entry.shared);
                SkillInstallState {
                    harness: layout.harness,
                    installed: !seen.is_empty(),
                    managed: from
                        .as_ref()
                        .is_some_and(|place| place.owner == SkillPlaceOwner::Rein),
                    enabled: row.is_some_and(|row| row.enabled),
                    version: from.as_ref().and_then(|place| place.version.clone()),
                    path: from.as_ref().map(|place| place.path.clone()),
                    from,
                    seen: seen.len() as u32,
                    copy_fallback,
                }
            })
            .collect()
    }

    /// The package the skills.sh CLI installed a skill from, when its folder
    /// in the shared root is the CLI's.
    pub(crate) fn skills_sh_source(&self, disk: &Disk, name: &str) -> Option<String> {
        let entry = disk.lock.get(name)?;
        disk.named(name)
            .any(|found| found.shared)
            .then(|| entry.source.clone())
    }

    // ------------------------------------------------------------------
    // The pass
    // ------------------------------------------------------------------

    /// One full pass over every skill. Returns whether anything changed.
    /// The caller holds the folder lock.
    pub(crate) async fn reconcile_all_locked(&self) -> Result<bool, SkillError> {
        let mut changed = false;
        self.follow_returned_harnesses_locked().await?;
        let disk = self.disk().await?;
        changed |= self.migrate_locked(&disk).await?;
        if !self.managed().await? {
            changed |= self.auto_import_locked(&disk).await?;
        }
        for record in self.registry.list().await? {
            match self.reconcile_skill_locked(&record.id).await {
                Ok(moved) => changed |= moved,
                Err(error) => {
                    tracing::warn!(skill = %record.name, %error, "could not place a skill");
                }
            }
        }
        Ok(changed)
    }

    /// A harness that is back (reinstalled since the last pass) takes the
    /// shared on/off choices (ADR-135). While it was gone, choices other
    /// machines made for it were remembered but not applied to its rows, and
    /// an existing row is never re-initialised, so without this it would
    /// come back as it was before it left. The first pass after an upgrade
    /// only records what is here.
    pub(crate) async fn follow_returned_harnesses_locked(&self) -> Result<(), SkillError> {
        let detected: BTreeSet<&'static str> =
            self.detected().into_iter().map(HarnessKind::slug).collect();
        let before: Option<BTreeSet<String>> = self
            .registry
            .state(DETECTED_HARNESSES_KEY)
            .await?
            .and_then(|json| serde_json::from_str(&json).ok());
        let returned: Vec<HarnessKind> = match &before {
            Some(before) => self
                .detected()
                .into_iter()
                .filter(|harness| !before.contains(harness.slug()))
                .collect(),
            None => Vec::new(),
        };
        if !returned.is_empty() {
            let installs = self.registry.installs(&self.machine_id).await?;
            let now = Utc::now();
            for (skill_id, choice) in self.registry.enablements().await? {
                let mut turned_on = false;
                for harness in &returned {
                    let Some(on) = choice.on_for(harness.slug()) else {
                        continue;
                    };
                    let current = installs
                        .iter()
                        .find(|row| row.skill_id == skill_id && row.harness == *harness)
                        .map(|row| row.enabled);
                    // No row yet: the row's first pass starts it as the
                    // choice says.
                    if current.is_none() || current == Some(on) {
                        continue;
                    }
                    turned_on |= on;
                    self.registry
                        .set_install(&skill_id, *harness, &self.machine_id, "", on, now)
                        .await?;
                }
                if turned_on {
                    for (name, path) in self.restore_hidden_locked(&skill_id).await? {
                        let _ = self
                            .notify
                            .send(crate::SkillNotice::FolderKept { name, path });
                    }
                }
            }
        }
        if before.as_ref().is_none_or(|before| {
            before.len() != detected.len() || detected.iter().any(|slug| !before.contains(*slug))
        }) {
            self.registry
                .set_state(DETECTED_HARNESSES_KEY, &serde_json::to_string(&detected)?)
                .await?;
        }
        Ok(())
    }

    /// Records copies an older rein marked, and takes stale markers out of
    /// folders that are not rein's.
    async fn migrate_locked(&self, disk: &Disk) -> Result<bool, SkillError> {
        let records = self.registry.list().await?;
        let mut changed = false;
        for entry in &disk.entries {
            if entry.link {
                continue;
            }
            let Some(marker) = install::read_marker(&entry.path) else {
                continue;
            };
            if entry.shared {
                // An older rein adopted a link into here and wrote its marker
                // through it: this folder is someone else's (the skills CLI's).
                install::remove_marker(&entry.path)?;
                changed = true;
                continue;
            }
            let key = path_key(&entry.path);
            if disk.placements.contains_key(&key)
                || !records.iter().any(|record| record.id == marker.skill_id)
            {
                continue;
            }
            self.registry
                .set_placement(
                    &self.machine_id,
                    &PlacementRow {
                        path: key,
                        skill_id: marker.skill_id.clone(),
                        kind: PlacementKind::Copy,
                        version: marker.version.clone(),
                    },
                    Utc::now(),
                )
                .await?;
            changed = true;
        }
        Ok(changed)
    }

    /// Brings skills that appeared in a harness folder into the registry.
    async fn auto_import_locked(&self, disk: &Disk) -> Result<bool, SkillError> {
        let mut by_name: BTreeMap<&str, Vec<&DiskEntry>> = BTreeMap::new();
        for entry in &disk.entries {
            // Only folders where rein would place the skill, readable, and
            // read by a harness on this machine.
            let at_install_path =
                install::skill_dir_name(&entry.name).is_ok_and(|dir| dir == entry.dir);
            if entry.version.is_none() || entry.readers.is_empty() || !at_install_path {
                continue;
            }
            by_name.entry(entry.name.as_str()).or_default().push(entry);
        }
        let mut changed = false;
        for (name, mut found) in by_name {
            if self.registry.find_by_name(name).await?.is_some() {
                continue;
            }
            // The shared folder first (the skills CLI keeps it current), then
            // the newest.
            found.sort_by(|left, right| {
                right
                    .shared
                    .cmp(&left.shared)
                    .then_with(|| right.modified.cmp(&left.modified))
            });
            let preferred = found[0];
            let bundle = match model::read_bundle(&preferred.path) {
                Ok(bundle) => bundle,
                Err(error) => {
                    tracing::debug!(%error, path = %preferred.path.display(), "not importing an unreadable skill");
                    continue;
                }
            };
            let source = match disk.lock.get(name) {
                Some(lock) if preferred.shared => SkillSource::SkillsSh {
                    package: lock.source.clone(),
                    skill: name.to_owned(),
                    skill_path: lock.skill_path.clone(),
                },
                _ => SkillSource::HarnessDir {
                    harness: preferred.readers[0],
                    path: preferred.path.display().to_string(),
                },
            };
            let now = Utc::now();
            let record = self.registry.insert(&bundle, &source, now).await?;
            // Other versions found now are older copies, not new edits.
            for other in &found[1..] {
                if let (Some(version), Ok(other_bundle)) =
                    (&other.version, model::read_bundle(&other.path))
                {
                    self.registry
                        .record_version(&record.id, version, &other_bundle.manifest, now)
                        .await?;
                }
            }
            let visible: HashSet<HarnessKind> = disk
                .named(name)
                .flat_map(|entry| entry.readers.iter().copied())
                .collect();
            for harness in self.detected() {
                self.registry
                    .set_install(
                        &record.id,
                        harness,
                        &self.machine_id,
                        "",
                        visible.contains(&harness),
                        now,
                    )
                    .await?;
            }
            tracing::info!(skill = %name, path = %preferred.path.display(), "brought a new skill folder into rein");
            changed = true;
        }
        Ok(changed)
    }

    /// Gives every detected harness an on/off row. A harness the person's
    /// shared on/off choice names (made here or on another machine, ADR-135)
    /// starts as it says. Otherwise a skill with no rows on this machine
    /// (pulled from another one) is on everywhere, and a harness that was
    /// detected later starts as it sees the skill today.
    async fn init_rows_locked(&self, record: &SkillRecord, disk: &Disk) -> Result<(), SkillError> {
        let choice = self.registry.enablement(&record.id).await?;
        let rows: Vec<InstallRow> = self
            .registry
            .installs(&self.machine_id)
            .await?
            .into_iter()
            .filter(|row| row.skill_id == record.id)
            .collect();
        let visible: HashSet<HarnessKind> = disk
            .named(&record.name)
            .flat_map(|entry| entry.readers.iter().copied())
            .collect();
        let fresh = rows.is_empty() && visible.is_empty();
        for harness in self.detected() {
            if rows.iter().any(|row| row.harness == harness) {
                continue;
            }
            let on = choice
                .as_ref()
                .and_then(|choice| choice.on_for(harness.slug()))
                .unwrap_or(fresh || visible.contains(&harness));
            self.registry
                .set_install(&record.id, harness, &self.machine_id, "", on, Utc::now())
                .await?;
        }
        Ok(())
    }

    /// Brings folders rein did not place up to the registry version when
    /// nobody changed them here (ADR-135): a folder holding exactly the
    /// version rein last saw in it, while it agreed with the registry, is
    /// rewritten in place. A folder that differs (a hand edit, extra files,
    /// a `.git`), a link, or one rein never saw agree is left alone, so
    /// nothing local is lost; a local edit takes the usual path
    /// ([`Self::pick_up_local_change`]). Returns whether a folder changed.
    async fn refresh_foreign_locked(
        &self,
        record: &SkillRecord,
        disk: &Disk,
        dir: &str,
    ) -> Result<bool, SkillError> {
        let seen = self.registry.folders_seen(&self.machine_id).await?;
        let mut bundle = None;
        let mut changed = false;
        for entry in disk.named(&record.name) {
            if entry.dir != dir
                || entry.link
                || disk.placements.contains_key(&path_key(&entry.path))
            {
                continue;
            }
            let Some(version) = &entry.version else {
                continue;
            };
            let key = path_key(&entry.path);
            let last = seen.get(&key);
            if *version == record.version {
                if last != Some(&(record.id.clone(), record.version.clone())) {
                    self.registry
                        .set_folder_seen(&self.machine_id, &key, &record.id, version)
                        .await?;
                }
                continue;
            }
            // Only a folder that still holds what rein saw there last.
            if last != Some(&(record.id.clone(), version.clone())) {
                continue;
            }
            let Ok(previous) = self.registry.bundle(version).await else {
                continue;
            };
            if bundle.is_none() {
                bundle = Some(self.registry.bundle(&record.version).await?);
            }
            let Some(next) = &bundle else { continue };
            match install::rewrite_copy(&entry.path, next, Some(&previous.manifest)) {
                Ok(()) => {
                    // Recorded only when the folder now really is that
                    // version: a record ahead of the folder would let the
                    // next update write over whatever it holds.
                    if !self.reads_back_as(&entry.path, next) {
                        tracing::warn!(skill = %record.name, path = %entry.path.display(), "a skill folder did not take the synced version");
                        continue;
                    }
                    tracing::info!(skill = %record.name, path = %entry.path.display(), "brought a skill folder up to the synced version");
                    self.registry
                        .set_folder_seen(&self.machine_id, &key, &record.id, &record.version)
                        .await?;
                    changed = true;
                }
                // It holds more than the old version (a `.git`, a new
                // file): someone's work, so it stays as it is.
                Err(SkillError::Retire { .. }) => {
                    tracing::info!(skill = %record.name, path = %entry.path.display(), "left a changed skill folder at its own version");
                }
                Err(error) => return Err(error),
            }
        }
        Ok(changed)
    }

    /// A folder rein tracks holds a version the registry never had: that is
    /// a local edit (or `npx skills update`), and becomes the new version.
    async fn pick_up_local_change(
        &self,
        record: &SkillRecord,
        disk: &Disk,
        dir: &str,
    ) -> Result<Option<SkillRecord>, SkillError> {
        let mut candidates: Vec<(&DiskEntry, String)> = Vec::new();
        for entry in disk.named(&record.name) {
            if entry.dir != dir || entry.readers.is_empty() {
                continue;
            }
            let Some(version) = &entry.version else {
                continue;
            };
            if *version == record.version {
                continue;
            }
            if let Some(row) = disk.placements.get(&path_key(&entry.path))
                && row.kind == PlacementKind::Copy
                && row.version == *version
            {
                // rein's own copy, merely behind.
                continue;
            }
            if self.registry.knows_version(&record.id, version).await? {
                continue;
            }
            if candidates
                .iter()
                .all(|(other, _)| other.identity != entry.identity)
            {
                candidates.push((entry, version.clone()));
            }
        }
        let versions: BTreeSet<&String> = candidates.iter().map(|(_, version)| version).collect();
        if versions.len() != 1 {
            if versions.len() > 1 {
                tracing::info!(skill = %record.name, "several folders changed differently; leaving them for the person");
            }
            return Ok(None);
        }
        // The shared folder's copy wins as the source when it is one of them.
        candidates.sort_by_key(|(entry, _)| std::cmp::Reverse(entry.shared));
        let entry = candidates[0].0;
        let bundle = model::read_bundle(&entry.path)?;
        if bundle.manifest.name != record.name {
            return Ok(None);
        }
        let in_shared = entry.shared || self.shared_identity(dir).as_ref() == Some(&entry.identity);
        let source = match disk.lock.get(&record.name) {
            Some(lock) if in_shared => SkillSource::SkillsSh {
                package: lock.source.clone(),
                skill: record.name.clone(),
                skill_path: lock.skill_path.clone(),
            },
            _ => record.source.clone(),
        };
        tracing::info!(skill = %record.name, path = %entry.path.display(), "picked up a new version from disk");
        match self
            .registry
            .update(&record.id, record.revision, &bundle, &source, Utc::now())
            .await
        {
            Ok(updated) => Ok(Some(updated)),
            // The row changed after it was read (another version arrived):
            // the edit on disk is kept as a conflict, not written over it.
            Err(SkillError::Stale(_)) => {
                let current = self.registry.get(&record.id).await?;
                self.registry
                    .record_conflict(
                        &current.id,
                        &current.name,
                        Some(&current.version),
                        &bundle,
                        &source,
                        "the skill changed on disk while another version arrived",
                        Utc::now(),
                    )
                    .await?;
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    /// Brings one skill's folders in line. The caller holds the folder lock.
    pub(crate) async fn reconcile_skill_locked(&self, skill_id: &str) -> Result<bool, SkillError> {
        let mut record = self.registry.get(skill_id).await?;
        let dir = install::skill_dir_name(&record.name)?;
        let disk = self.disk().await?;
        self.init_rows_locked(&record, &disk).await?;
        let mut changed = false;
        if let Some(updated) = self.pick_up_local_change(&record, &disk, &dir).await? {
            record = updated;
            changed = true;
        }
        if self.refresh_foreign_locked(&record, &disk, &dir).await? {
            changed = true;
        }
        let rows: Vec<InstallRow> = self
            .registry
            .installs(&self.machine_id)
            .await?
            .into_iter()
            .filter(|row| row.skill_id == record.id)
            .collect();
        let mut wanted = HashSet::new();
        let mut off = HashSet::new();
        for harness in self.detected() {
            if rows.iter().any(|row| row.harness == harness && row.enabled) {
                wanted.insert(harness);
            } else {
                off.insert(harness);
            }
        }

        let roots = self.roots();
        let shared_dir = self.shared.as_ref().map(|shared| shared.join(&dir));
        let shared_identity = shared_dir.as_deref().and_then(canonical);
        let mut slots = Vec::with_capacity(roots.len());
        let mut rows_at: Vec<Option<PlacementRow>> = Vec::with_capacity(roots.len());
        for root in &roots {
            let path = root.path.join(&dir);
            let placed = disk
                .placements
                .get(&path_key(&path))
                .filter(|row| row.skill_id == record.id)
                .cloned();
            let present = std::fs::symlink_metadata(&path).is_ok();
            let link = install::is_link(&path);
            let slot = match (&placed, present) {
                (_, false) => {
                    if placed.is_some() {
                        self.registry
                            .clear_placement(&self.machine_id, &path_key(&path))
                            .await?;
                    }
                    Slot::Empty
                }
                (Some(row), true) if row.kind == PlacementKind::Link && link => Slot::ReinLink,
                (Some(row), true) if row.kind == PlacementKind::Copy && !link && path.is_dir() => {
                    Slot::ReinCopy
                }
                (stale, true) => {
                    if stale.is_some() {
                        // What rein recorded is not what is there now.
                        self.registry
                            .clear_placement(&self.machine_id, &path_key(&path))
                            .await?;
                    }
                    let identity = if root.shared {
                        path.is_dir().then_some(Identity::Shared)
                    } else {
                        canonical(&path).map(|real| {
                            if Some(&real) == shared_identity.as_ref() {
                                Identity::Shared
                            } else {
                                Identity::Path(real)
                            }
                        })
                    };
                    Slot::Foreign { identity, link }
                }
            };
            let keep_row = matches!(slot, Slot::ReinCopy | Slot::ReinLink);
            rows_at.push(placed.filter(|_| keep_row));
            slots.push(RootSlot {
                root: root.path.clone(),
                shared: root.shared,
                slot,
                readers: root.readers.clone(),
            });
        }
        // The skill under another folder name: rein leaves it alone, but the
        // harnesses that read it do see it.
        let fixed: Vec<placement::Sighting> = disk
            .named(&record.name)
            .filter(|entry| entry.dir != dir && !entry.readers.is_empty())
            .map(|entry| placement::Sighting {
                readers: entry.readers.clone(),
                identity: if Some(&entry.identity) == shared_identity.as_ref() {
                    Identity::Shared
                } else {
                    Identity::Path(entry.identity.clone())
                },
            })
            .collect();
        let plan = placement::plan(&slots, &fixed, &wanted, &off, self.links);
        if plan.actions.iter().all(|action| *action == Action::Keep)
            && !slots.iter().zip(&rows_at).any(|(slot, row)| {
                slot.slot == Slot::ReinCopy
                    && row
                        .as_ref()
                        .is_some_and(|row| row.version != record.version)
            })
        {
            return Ok(changed);
        }

        let bundle = self.registry.bundle(&record.version).await?;
        for ((slot, row), action) in slots.iter().zip(&rows_at).zip(&plan.actions) {
            let path = slot.root.join(&dir);
            let result = self
                .apply(
                    &record,
                    &bundle,
                    slot,
                    row.as_ref(),
                    *action,
                    &path,
                    shared_dir.as_deref(),
                )
                .await;
            match result {
                Ok(moved) => changed |= moved,
                Err(error) => tracing::warn!(
                    skill = %record.name,
                    path = %path.display(),
                    ?action,
                    %error,
                    "could not update a skill folder"
                ),
            }
        }
        Ok(changed)
    }

    #[allow(clippy::too_many_arguments)]
    async fn apply(
        &self,
        record: &SkillRecord,
        bundle: &SkillBundle,
        slot: &RootSlot,
        row: Option<&PlacementRow>,
        action: Action,
        path: &Path,
        shared_dir: Option<&Path>,
    ) -> Result<bool, SkillError> {
        match action {
            Action::Keep => {
                if slot.slot == Slot::ReinCopy
                    && let Some(row) = row
                    && row.version != record.version
                {
                    self.refresh_copy(record, bundle, path, row).await?;
                    return Ok(true);
                }
                Ok(false)
            }
            Action::PlaceCopy => {
                self.place(record, bundle, slot, Placed::Copy, path, shared_dir)
                    .await?;
                Ok(true)
            }
            Action::PlaceLink => {
                self.place(record, bundle, slot, Placed::Link, path, shared_dir)
                    .await?;
                Ok(true)
            }
            Action::Remove => {
                if let Some(row) = row {
                    self.remove_placed(path, row).await?;
                }
                Ok(true)
            }
            Action::Replace(kind) => {
                if let Some(row) = row {
                    self.remove_placed(path, row).await?;
                }
                self.place(record, bundle, slot, kind, path, shared_dir)
                    .await?;
                Ok(true)
            }
            Action::SetAside => {
                self.hide(record, path, &slot.readers)?;
                Ok(true)
            }
            Action::SetAsideAndPlace(kind) => {
                self.hide(record, path, &slot.readers)?;
                self.place(record, bundle, slot, kind, path, shared_dir)
                    .await?;
                Ok(true)
            }
        }
    }

    /// Writes a copy, or a link to the shared folder (a copy when links do
    /// not work after all), and records it.
    async fn place(
        &self,
        record: &SkillRecord,
        bundle: &SkillBundle,
        slot: &RootSlot,
        kind: Placed,
        path: &Path,
        shared_dir: Option<&Path>,
    ) -> Result<(), SkillError> {
        let dir = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let linked = match (kind, shared_dir) {
            (Placed::Link, Some(target)) => match install::make_link(target, path) {
                Ok(()) => true,
                Err(error) => {
                    tracing::warn!(%error, path = %path.display(), "could not make a link; placing a copy");
                    false
                }
            },
            _ => false,
        };
        if !linked {
            install::write_copy(&slot.root, &dir, bundle)?;
        }
        self.registry
            .set_placement(
                &self.machine_id,
                &PlacementRow {
                    path: path_key(path),
                    skill_id: record.id.clone(),
                    kind: if linked {
                        PlacementKind::Link
                    } else {
                        PlacementKind::Copy
                    },
                    version: record.version.clone(),
                },
                Utc::now(),
            )
            .await
    }

    /// Brings rein's copy to the registry version; a copy with edits rein
    /// cannot rebuild is set aside (listed) and replaced.
    async fn refresh_copy(
        &self,
        record: &SkillRecord,
        bundle: &SkillBundle,
        path: &Path,
        row: &PlacementRow,
    ) -> Result<(), SkillError> {
        let previous = self
            .registry
            .bundle(&row.version)
            .await
            .ok()
            .map(|bundle| bundle.manifest);
        match install::rewrite_copy(path, bundle, previous.as_ref()) {
            Ok(()) => {}
            Err(SkillError::Retire { .. }) => {
                install::remove_marker(path)?;
                self.stash_path(path, &self.root_harnesses_of(path))?;
                let root = path.parent().unwrap_or(path);
                let dir = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                install::write_copy(root, &dir, bundle)?;
            }
            Err(error) => return Err(error),
        }
        self.registry
            .set_placement(
                &self.machine_id,
                &PlacementRow {
                    version: record.version.clone(),
                    ..row.clone()
                },
                Utc::now(),
            )
            .await
    }

    /// Removes one thing rein placed: a link as a link, a copy only when rein
    /// can rebuild it (otherwise it is set aside and listed).
    pub(crate) async fn remove_placed(
        &self,
        path: &Path,
        row: &PlacementRow,
    ) -> Result<(), SkillError> {
        match row.kind {
            PlacementKind::Link => {
                if install::is_link(path) {
                    install::remove_link(path)?;
                }
            }
            PlacementKind::Copy => {
                let manifest = self
                    .registry
                    .bundle(&row.version)
                    .await
                    .ok()
                    .map(|bundle| bundle.manifest);
                if managed::exists(path) && !install::delete_if_pristine(path, manifest.as_ref())? {
                    install::remove_marker(path)?;
                    self.stash_path(path, &self.root_harnesses_of(path))?;
                }
            }
        }
        self.registry
            .clear_placement(&self.machine_id, &row.path)
            .await
    }

    /// Sets someone else's folder aside because the skill is off for a
    /// harness that reads it; turning the skill on puts it back.
    fn hide(
        &self,
        record: &SkillRecord,
        path: &Path,
        readers: &[HarnessKind],
    ) -> Result<(), SkillError> {
        let (name, description) = (record.name.clone(), record.description.clone());
        let stashed = self.stash.put(path, readers.to_vec(), name, description)?;
        self.stash.set_hidden_for(&stashed, Some(&record.id))?;
        tracing::info!(skill = %record.name, from = %path.display(), "set a skill folder aside while the skill is off");
        Ok(())
    }

    /// Harnesses that read the root `path` sits in.
    pub(crate) fn root_harnesses_of(&self, path: &Path) -> Vec<HarnessKind> {
        let Some(root) = path.parent() else {
            return Vec::new();
        };
        self.layouts
            .iter()
            .filter(|layout| layout.reads_root(root))
            .map(|layout| layout.harness)
            .collect()
    }

    /// Puts back what the skill's switch set aside, so the next placement
    /// starts from the person's own folders again. Something rein placed
    /// meanwhile at the same path is removed first.
    pub(crate) async fn restore_hidden_locked(
        &self,
        skill_id: &str,
    ) -> Result<Vec<(String, String)>, SkillError> {
        let mut kept = Vec::new();
        let placements = self.registry.placements(&self.machine_id).await?;
        for record in self.stash.list() {
            if record.hidden_for.as_deref() != Some(skill_id) {
                continue;
            }
            let at = path_key(&record.original_path);
            if let Some(row) = placements.iter().find(|row| row.path == at) {
                self.remove_placed(&record.original_path, row).await?;
            }
            if let Err(error) = self.stash.restore(&record) {
                // Something else now sits where it was (a new folder with the
                // same name). The switch no longer owns this entry: it is
                // listed under Moved aside, where the person can see it,
                // restore it once the path is free, or delete it.
                tracing::warn!(
                    name = %record.name,
                    %error,
                    "a set-aside skill folder could not go back; listed under Moved aside"
                );
                self.stash.set_hidden_for(&record, None)?;
                kept.push((
                    record.name.clone(),
                    record.original_path.display().to_string(),
                ));
            }
        }
        Ok(kept)
    }

    /// Lists what the switch set aside under Moved aside, for a skill that
    /// is leaving the registry.
    pub(crate) fn unhide(&self, skill_id: &str) -> Result<(), SkillError> {
        for record in self.stash.list() {
            if record.hidden_for.as_deref() == Some(skill_id) {
                self.stash.set_hidden_for(&record, None)?;
            }
        }
        Ok(())
    }

    /// Removes everything rein placed for a skill (a tombstone from sync).
    pub(crate) async fn drop_placements_locked(&self, skill_id: &str) -> Result<(), SkillError> {
        for row in self.registry.placements(&self.machine_id).await? {
            if row.skill_id == skill_id {
                let path = PathBuf::from(&row.path);
                if let Err(error) = self.remove_placed(&path, &row).await {
                    tracing::warn!(path = %row.path, %error, "could not remove a copy of a deleted skill");
                }
            }
        }
        self.unhide(skill_id)
    }

    // ------------------------------------------------------------------
    // Duplicates
    // ------------------------------------------------------------------

    /// Skill names a detected harness loads from more than one folder.
    pub(crate) fn duplicates(&self, disk: &Disk, records: &[SkillRecord]) -> Vec<SkillDuplicate> {
        let mut by_name: BTreeMap<&str, HashSet<HarnessKind>> = BTreeMap::new();
        for layout in self.layouts.iter().filter(|layout| layout.detected) {
            let mut seen: BTreeMap<&str, BTreeSet<&PathBuf>> = BTreeMap::new();
            for entry in &disk.entries {
                if layout.reads_root(&entry.root) {
                    seen.entry(&entry.name).or_default().insert(&entry.identity);
                }
            }
            for (name, identities) in seen {
                if identities.len() > 1 {
                    by_name.entry(name).or_default().insert(layout.harness);
                }
            }
        }
        by_name
            .into_iter()
            .map(|(name, harnesses)| {
                // One place per real folder; the folder itself rather than a
                // link to it.
                let mut places: Vec<&DiskEntry> = Vec::new();
                for entry in disk.named(name) {
                    if !entry
                        .readers
                        .iter()
                        .any(|reader| harnesses.contains(reader))
                    {
                        continue;
                    }
                    match places
                        .iter()
                        .position(|other| other.identity == entry.identity)
                    {
                        Some(index) if places[index].link && !entry.link => places[index] = entry,
                        Some(_) => {}
                        None => places.push(entry),
                    }
                }
                let mut places: Vec<SkillPlace> = places
                    .into_iter()
                    .map(|entry| self.place_of(disk, entry))
                    .collect();
                // Recommended first: the skills CLI's folder (it keeps it
                // updated), then the newest.
                places.sort_by(|left, right| {
                    (right.owner == SkillPlaceOwner::SkillsSh)
                        .cmp(&(left.owner == SkillPlaceOwner::SkillsSh))
                        .then_with(|| right.modified_at.cmp(&left.modified_at))
                });
                let versions: BTreeSet<&Option<String>> =
                    places.iter().map(|place| &place.version).collect();
                SkillDuplicate {
                    name: name.to_owned(),
                    skill_id: records
                        .iter()
                        .find(|record| record.name == name)
                        .map(|record| record.id.clone()),
                    harnesses: {
                        let mut harnesses: Vec<HarnessKind> = harnesses.into_iter().collect();
                        harnesses.sort_by_key(|harness| harness.slug());
                        harnesses
                    },
                    same_version: versions.len() == 1,
                    places,
                }
            })
            .collect()
    }

    /// Registry skills whose files are the same under different names.
    pub(crate) async fn twins(&self, records: &[SkillRecord]) -> Vec<SkillTwin> {
        let mut groups: BTreeMap<String, Vec<&SkillRecord>> = BTreeMap::new();
        for record in records {
            let cached = self
                .content_keys
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(&record.version)
                .cloned();
            let key = match cached {
                Some(key) => key,
                None => {
                    let Ok(bundle) = self.registry.bundle(&record.version).await else {
                        continue;
                    };
                    let key = content_key(&bundle);
                    self.content_keys
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .insert(record.version.clone(), key.clone());
                    key
                }
            };
            groups.entry(key).or_default().push(record);
        }
        groups
            .into_values()
            .filter(|group| group.len() > 1)
            .map(|group| SkillTwin {
                skill_ids: group.iter().map(|record| record.id.clone()).collect(),
                names: group.iter().map(|record| record.name.clone()).collect(),
            })
            .collect()
    }
}

/// A digest of a bundle's files with the `name:` line of `SKILL.md` left out,
/// so the same skill under another name has the same key.
fn content_key(bundle: &SkillBundle) -> String {
    let mut hasher = blake3::Hasher::new();
    for (path, bytes) in &bundle.files {
        hasher.update(path.as_bytes());
        hasher.update(b"\0");
        if path == SKILL_FILE {
            let text = String::from_utf8_lossy(bytes);
            let mut skipped = false;
            for line in text.lines() {
                if !skipped && line.trim_start().starts_with("name:") {
                    skipped = true;
                    continue;
                }
                hasher.update(line.as_bytes());
                hasher.update(b"\n");
            }
        } else {
            hasher.update(bytes);
        }
        hasher.update(b"\0");
    }
    hasher.finalize().to_hex().to_string()
}

#[cfg(all(test, unix))]
mod tests {
    //! The cases from the person's own machine (ADR-130), in temporary homes
    //! with real links.

    use std::os::unix::fs::symlink;
    use std::sync::Arc;

    use rein_protocol::{HostId, SkillPlaceOwner, SkillSyncState, SkillSyncStatus};

    use super::*;
    use crate::install::{ManagedMarker, SkillLayout};
    use crate::store::PlacementKind;

    struct Home {
        _data: tempfile::TempDir,
        home: tempfile::TempDir,
        service: SkillsService,
    }

    impl Home {
        fn path(&self, relative: &str) -> PathBuf {
            self.home.path().join(relative)
        }
        fn shared(&self, name: &str) -> PathBuf {
            self.path(".agents/skills").join(name)
        }
        fn claude(&self, name: &str) -> PathBuf {
            self.path(".claude/skills").join(name)
        }
        fn codex(&self, name: &str) -> PathBuf {
            self.path(".codex/skills").join(name)
        }
        fn opencode(&self, name: &str) -> PathBuf {
            self.path(".config/opencode/skills").join(name)
        }
        fn gemini(&self, name: &str) -> PathBuf {
            self.path(".gemini/config/skills").join(name)
        }
        async fn skill(&self, name: &str) -> rein_protocol::SkillSummary {
            self.service
                .list()
                .await
                .unwrap()
                .skills
                .into_iter()
                .find(|skill| skill.name == name)
                .unwrap_or_else(|| panic!("{name} is not in the registry"))
        }
        async fn rescan(&self) {
            self.service.rescan().await.unwrap();
        }
        fn write_lock(&self, entries: &[(&str, &str)]) {
            let skills: serde_json::Map<String, serde_json::Value> = entries
                .iter()
                .map(|(name, source)| {
                    (
                        (*name).to_owned(),
                        serde_json::json!({
                            "source": source,
                            "sourceType": "github",
                            "skillPath": format!("skills/{name}/SKILL.md"),
                        }),
                    )
                })
                .collect();
            std::fs::write(
                self.path(".agents/.skill-lock.json"),
                serde_json::to_vec(&serde_json::json!({"version": 3, "skills": skills})).unwrap(),
            )
            .unwrap();
        }
        /// What `npx skills add` leaves: the folder in the shared root, a
        /// relative link for Claude Code, and a lock entry.
        fn npx_install(&self, name: &str, note: &str) {
            write_skill(&self.shared(name), name, note);
            std::fs::create_dir_all(self.path(".claude/skills")).unwrap();
            if std::fs::symlink_metadata(self.claude(name)).is_err() {
                symlink(
                    PathBuf::from("../../.agents/skills").join(name),
                    self.claude(name),
                )
                .unwrap();
            }
            self.write_lock(&[(name, "owner/repo")]);
        }
    }

    fn write_skill(dir: &Path, name: &str, note: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join(SKILL_FILE),
            format!("---\nname: {name}\ndescription: About {name}\n---\n\n{note}\n"),
        )
        .unwrap();
    }

    fn layouts(home: &Path) -> Vec<SkillLayout> {
        let shared = home.join(".agents/skills");
        let claude = home.join(".claude/skills");
        let layout =
            |harness, own: &str, reads_other: Vec<PathBuf>, shared: Option<PathBuf>| SkillLayout {
                harness,
                user_root: Some(home.join(own)),
                project_root: None,
                shared_project_root: false,
                detected: true,
                reads_other,
                shared_root: shared,
            };
        vec![
            layout(HarnessKind::ClaudeCode, ".claude/skills", Vec::new(), None),
            layout(
                HarnessKind::Codex,
                ".codex/skills",
                Vec::new(),
                Some(shared.clone()),
            ),
            layout(
                HarnessKind::Opencode,
                ".config/opencode/skills",
                vec![claude],
                Some(shared.clone()),
            ),
            layout(
                HarnessKind::Antigravity,
                ".gemini/config/skills",
                Vec::new(),
                Some(shared),
            ),
        ]
    }

    async fn home() -> Home {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let service = SkillsService::with_layouts(
            data.path(),
            HostId::new("host_test"),
            layouts(home.path()),
            None,
        )
        .await
        .unwrap();
        Home {
            _data: data,
            home,
            service,
        }
    }

    fn is_link(path: &Path) -> bool {
        install::is_link(path)
    }

    fn body(path: &Path) -> String {
        std::fs::read_to_string(path.join(SKILL_FILE)).unwrap()
    }

    /// Every harness on, each sees it exactly once.
    fn seen_once_everywhere(skill: &rein_protocol::SkillSummary) {
        for state in &skill.installs {
            assert!(state.enabled, "{:?} is on", state.harness);
            assert_eq!(state.seen, 1, "{:?} sees it once", state.harness);
        }
    }

    fn seen_nowhere(skill: &rein_protocol::SkillSummary) {
        for state in &skill.installs {
            assert!(!state.enabled, "{:?} is off", state.harness);
            assert_eq!(state.seen, 0, "{:?} does not see it", state.harness);
        }
    }

    async fn round_trip(home: &Home, name: &str) {
        let id = home.skill(name).await.id;
        for _ in 0..2 {
            let off = home.service.set_on(&id, false).await.unwrap();
            seen_nowhere(&off);
            let on = home.service.set_on(&id, true).await.unwrap();
            seen_once_everywhere(&on);
        }
    }

    #[tokio::test]
    async fn a_skill_added_from_a_folder_goes_to_the_shared_folder_with_a_link_for_claude() {
        let home = home().await;
        let source = tempfile::tempdir().unwrap();
        write_skill(&source.path().join("lint"), "lint", "one");
        let all = [
            HarnessKind::ClaudeCode,
            HarnessKind::Codex,
            HarnessKind::Opencode,
            HarnessKind::Antigravity,
        ];
        let summary = home
            .service
            .add(
                &SkillSource::LocalFolder {
                    path: source.path().join("lint").display().to_string(),
                },
                &all,
                None,
            )
            .await
            .unwrap();
        seen_once_everywhere(&summary);
        assert!(home.shared("lint").is_dir() && !is_link(&home.shared("lint")));
        assert!(is_link(&home.claude("lint")));
        assert_eq!(
            std::fs::read_link(home.claude("lint")).unwrap(),
            PathBuf::from("../../.agents/skills/lint")
        );
        for other in [
            home.codex("lint"),
            home.opencode("lint"),
            home.gemini("lint"),
        ] {
            assert!(std::fs::symlink_metadata(other).is_err());
        }
        round_trip(&home, "lint").await;
        // Off removes rein's own copy and link outright: rein can rebuild them.
        let id = home.skill("lint").await.id;
        home.service.set_on(&id, false).await.unwrap();
        assert!(std::fs::symlink_metadata(home.shared("lint")).is_err());
        assert!(std::fs::symlink_metadata(home.claude("lint")).is_err());
        assert!(home.service.list().await.unwrap().disabled.is_empty());
    }

    // `npx skills add` in a terminal: rein brings it in on its own, shows
    // where it came from, and never moves it while it is on.
    #[tokio::test]
    async fn an_npx_install_is_imported_on_its_own_and_round_trips() {
        let home = home().await;
        home.npx_install("unslop", "v1");
        home.rescan().await;
        let skill = home.skill("unslop").await;
        seen_once_everywhere(&skill);
        assert_eq!(skill.skills_sh.as_deref(), Some("owner/repo"));
        assert!(matches!(skill.source, SkillSource::SkillsSh { .. }));
        let claude = &skill.installs[0];
        assert_eq!(
            claude.from.as_ref().unwrap().owner,
            SkillPlaceOwner::SkillsSh
        );
        assert!(home.service.list().await.unwrap().duplicates.is_empty());

        round_trip(&home, "unslop").await;
        // Off set the npx folder and link aside; on put them back exactly.
        assert!(is_link(&home.claude("unslop")));
        assert_eq!(
            body(&home.shared("unslop")),
            "---\nname: unslop\ndescription: About unslop\n---\n\nv1\n"
        );
        assert!(home.service.list().await.unwrap().disabled.is_empty());
    }

    // "Unselecting breaks it": turning Claude Code off for an npx skill left
    // the link (Claude still saw it), and turning it back on failed on the
    // link. Now off hides it from Claude only, and on brings the link back.
    #[tokio::test]
    async fn off_and_on_for_one_harness_works_on_an_npx_link() {
        let home = home().await;
        home.npx_install("unslop", "v1");
        home.rescan().await;
        let id = home.skill("unslop").await.id;
        for _ in 0..2 {
            let off = home
                .service
                .set_enabled(&id, HarnessKind::ClaudeCode, false)
                .await
                .unwrap();
            let claude = &off.installs[0];
            assert!(!claude.enabled && claude.seen == 0);
            assert!(std::fs::symlink_metadata(home.claude("unslop")).is_err());
            assert!(home.shared("unslop").is_dir(), "Codex still reads it");
            for state in &off.installs[1..] {
                assert_eq!(state.seen, 1, "{:?}", state.harness);
            }
            let on = home
                .service
                .set_enabled(&id, HarnessKind::ClaudeCode, true)
                .await
                .unwrap();
            seen_once_everywhere(&on);
            assert!(is_link(&home.claude("unslop")));
        }
    }

    // A plain folder the person made in Claude Code's folder.
    #[tokio::test]
    async fn a_plain_folder_round_trips_without_losing_a_byte() {
        let home = home().await;
        write_skill(&home.claude("notes"), "notes", "mine");
        std::fs::write(home.claude("notes").join("extra.txt"), "byte for byte").unwrap();
        std::fs::create_dir_all(home.claude("notes").join(".git")).unwrap();
        std::fs::write(home.claude("notes").join(".git/HEAD"), "ref").unwrap();
        home.rescan().await;
        let skill = home.skill("notes").await;
        // Imported as it is: Claude Code and OpenCode (which reads Claude's
        // folder) see it; nothing was copied anywhere.
        let enabled: Vec<HarnessKind> = skill
            .installs
            .iter()
            .filter(|state| state.enabled)
            .map(|state| state.harness)
            .collect();
        assert_eq!(
            enabled,
            vec![HarnessKind::ClaudeCode, HarnessKind::Opencode]
        );
        assert!(std::fs::symlink_metadata(home.shared("notes")).is_err());

        let id = skill.id;
        let off = home.service.set_on(&id, false).await.unwrap();
        seen_nowhere(&off);
        // Set aside, not deleted, and not listed under Moved aside: the
        // switch owns it.
        assert!(std::fs::symlink_metadata(home.claude("notes")).is_err());
        assert!(home.service.list().await.unwrap().disabled.is_empty());
        let on = home.service.set_on(&id, true).await.unwrap();
        seen_once_everywhere(&on);
        assert_eq!(
            std::fs::read_to_string(home.claude("notes").join("extra.txt")).unwrap(),
            "byte for byte"
        );
        assert!(home.claude("notes").join(".git/HEAD").is_file());
        // On for everyone: Codex and Antigravity get copies of their own
        // (a shared copy would show OpenCode a second folder).
        assert!(home.codex("notes").is_dir() && home.gemini("notes").is_dir());
        let off = home.service.set_on(&id, false).await.unwrap();
        seen_nowhere(&off);
        assert!(std::fs::symlink_metadata(home.codex("notes")).is_err());
        let on = home.service.set_on(&id, true).await.unwrap();
        seen_once_everywhere(&on);
    }

    // An npx folder only (no Claude link): Codex, OpenCode and Antigravity
    // read it directly.
    #[tokio::test]
    async fn an_npx_folder_without_a_link_round_trips() {
        let home = home().await;
        write_skill(&home.shared("plain"), "plain", "v1");
        home.write_lock(&[("plain", "owner/repo")]);
        home.rescan().await;
        let skill = home.skill("plain").await;
        assert!(!skill.installs[0].enabled, "Claude Code did not see it");
        let id = skill.id;
        let on = home.service.set_on(&id, true).await.unwrap();
        seen_once_everywhere(&on);
        assert!(is_link(&home.claude("plain")));
        round_trip(&home, "plain").await;
        assert!(home.shared("plain").is_dir());
    }

    // The person's machine on 12-05: rein imported an npx skill, wrote its
    // marker through the Claude link into ~/.agents/skills, and copied it
    // into the Codex, OpenCode and Antigravity folders, so Codex loaded it
    // twice. Then `npx skills update` rewrote the shared folder.
    #[tokio::test]
    async fn the_old_layout_is_folded_and_the_npx_update_is_picked_up() {
        let home = home().await;
        home.npx_install("unslop", "v1");
        let old = model::read_bundle(&home.shared("unslop")).unwrap();
        let record = home
            .service
            .registry
            .insert(
                &old,
                &SkillSource::HarnessDir {
                    harness: HarnessKind::ClaudeCode,
                    path: home.claude("unslop").display().to_string(),
                },
                Utc::now(),
            )
            .await
            .unwrap();
        let marker = |harnesses: Vec<HarnessKind>| ManagedMarker {
            managed_by: install::MANAGED_BY.to_owned(),
            skill_id: record.id.clone(),
            skill_name: "unslop".into(),
            version: record.version.clone(),
            harnesses,
            installed_at: Utc::now(),
        };
        // The marker written through the link, and three full copies.
        install::write_marker(
            &home.shared("unslop"),
            &marker(vec![HarnessKind::ClaudeCode]),
        )
        .unwrap();
        for (copy, harness) in [
            (home.codex("unslop"), HarnessKind::Codex),
            (home.opencode("unslop"), HarnessKind::Opencode),
            (home.gemini("unslop"), HarnessKind::Antigravity),
        ] {
            let root = copy.parent().unwrap().to_path_buf();
            install::write_copy(&root, "unslop", &old).unwrap();
            install::write_marker(&copy, &marker(vec![harness])).unwrap();
            home.service
                .registry
                .set_install(
                    &record.id,
                    harness,
                    &home.service.machine_id,
                    "",
                    true,
                    Utc::now(),
                )
                .await
                .unwrap();
        }
        home.service
            .registry
            .set_install(
                &record.id,
                HarnessKind::ClaudeCode,
                &home.service.machine_id,
                "",
                true,
                Utc::now(),
            )
            .await
            .unwrap();
        let before = home.service.list().await.unwrap();
        let codex_twice = before
            .duplicates
            .iter()
            .find(|duplicate| duplicate.name == "unslop")
            .unwrap();
        assert!(codex_twice.harnesses.contains(&HarnessKind::Codex));

        // npx skills update rewrites the shared folder (dropping the marker).
        std::fs::remove_dir_all(home.shared("unslop")).unwrap();
        write_skill(&home.shared("unslop"), "unslop", "v2");

        home.rescan().await;
        let after = home.service.list().await.unwrap();
        let skill = after
            .skills
            .iter()
            .find(|skill| skill.name == "unslop")
            .unwrap();
        let fresh = model::read_bundle(&home.shared("unslop"))
            .unwrap()
            .version();
        assert_eq!(skill.version, fresh, "the npx update is the new version");
        assert!(matches!(skill.source, SkillSource::SkillsSh { .. }));
        seen_once_everywhere(skill);
        assert!(after.duplicates.is_empty());
        for copy in [
            home.codex("unslop"),
            home.opencode("unslop"),
            home.gemini("unslop"),
        ] {
            assert!(
                std::fs::symlink_metadata(copy).is_err(),
                "rein's extra copy is gone"
            );
        }
        assert!(install::read_marker(&home.shared("unslop")).is_none());
        assert!(
            after.disabled.is_empty(),
            "the copies were rebuildable, so nothing was kept aside"
        );
    }

    // impeccable / web-design-guidelines on 12-10: imported through the
    // Claude link with no install rows, so the page said no harness had it.
    #[tokio::test]
    async fn a_link_imported_skill_shows_who_sees_it() {
        let home = home().await;
        home.npx_install("impeccable", "v1");
        let bundle = model::read_bundle(&home.shared("impeccable")).unwrap();
        home.service
            .registry
            .insert(
                &bundle,
                &SkillSource::HarnessDir {
                    harness: HarnessKind::ClaudeCode,
                    path: home.claude("impeccable").display().to_string(),
                },
                Utc::now(),
            )
            .await
            .unwrap();
        home.rescan().await;
        let skill = home.skill("impeccable").await;
        seen_once_everywhere(&skill);
        // Nothing moved.
        assert!(is_link(&home.claude("impeccable")));
        assert!(
            home.service
                .registry
                .placements(&home.service.machine_id)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn a_hand_edit_to_reins_copy_becomes_the_new_version() {
        let home = home().await;
        let source = tempfile::tempdir().unwrap();
        write_skill(&source.path().join("lint"), "lint", "one");
        let summary = home
            .service
            .add(
                &SkillSource::LocalFolder {
                    path: source.path().join("lint").display().to_string(),
                },
                &[
                    HarnessKind::ClaudeCode,
                    HarnessKind::Codex,
                    HarnessKind::Opencode,
                    HarnessKind::Antigravity,
                ],
                None,
            )
            .await
            .unwrap();
        std::fs::write(home.shared("lint").join("tips.md"), "new").unwrap();
        home.rescan().await;
        let skill = home.skill("lint").await;
        assert_ne!(skill.version, summary.version);
        let row = home
            .service
            .registry
            .placements(&home.service.machine_id)
            .await
            .unwrap()
            .into_iter()
            .find(|row| row.path == home.shared("lint").display().to_string())
            .unwrap();
        assert_eq!(row.kind, PlacementKind::Copy);
        assert_eq!(row.version, skill.version);
    }

    #[tokio::test]
    async fn a_different_version_in_codexs_own_folder_is_a_duplicate_to_resolve() {
        let home = home().await;
        home.npx_install("unslop", "v2-from-npx");
        write_skill(&home.codex("unslop"), "unslop", "v1-by-hand");
        home.rescan().await;
        let inventory = home.service.list().await.unwrap();
        let duplicate = &inventory.duplicates[0];
        assert_eq!(duplicate.name, "unslop");
        assert_eq!(duplicate.harnesses, vec![HarnessKind::Codex]);
        assert!(!duplicate.same_version);
        // The skills CLI's folder is recommended.
        assert_eq!(duplicate.places[0].owner, SkillPlaceOwner::SkillsSh);
        assert!(
            home.codex("unslop").is_dir(),
            "the person's folder is not moved on its own"
        );

        let keep = duplicate.places[0].path.clone();
        let inventory = home
            .service
            .resolve_duplicate("unslop", &keep)
            .await
            .unwrap();
        assert!(inventory.duplicates.is_empty());
        assert!(std::fs::symlink_metadata(home.codex("unslop")).is_err());
        // Set aside, listed and restorable, never deleted.
        assert_eq!(inventory.disabled.len(), 1);
        assert!(
            inventory.disabled[0]
                .original_path
                .ends_with(".codex/skills/unslop")
        );
        let skill = inventory
            .skills
            .iter()
            .find(|skill| skill.name == "unslop")
            .unwrap();
        seen_once_everywhere(skill);
    }

    #[tokio::test]
    async fn two_skills_with_the_same_files_under_different_names_are_twins() {
        let home = home().await;
        write_skill(&home.shared("alpha"), "alpha", "same body");
        write_skill(&home.shared("beta"), "beta", "same body");
        // The descriptions differ by name; make them equal.
        for name in ["alpha", "beta"] {
            std::fs::write(
                home.shared(name).join(SKILL_FILE),
                format!("---\nname: {name}\ndescription: Same\n---\n\nsame body\n"),
            )
            .unwrap();
        }
        home.rescan().await;
        let twins = home.service.list().await.unwrap().twins;
        assert_eq!(twins.len(), 1);
        assert_eq!(twins[0].names, vec!["alpha".to_owned(), "beta".to_owned()]);
    }

    #[tokio::test]
    async fn without_links_claude_gets_a_copy_and_the_dialog_can_say_so() {
        let mut home = home().await;
        home.service.links = false;
        let source = tempfile::tempdir().unwrap();
        write_skill(&source.path().join("lint"), "lint", "one");
        let summary = home
            .service
            .add(
                &SkillSource::LocalFolder {
                    path: source.path().join("lint").display().to_string(),
                },
                &[
                    HarnessKind::ClaudeCode,
                    HarnessKind::Codex,
                    HarnessKind::Opencode,
                    HarnessKind::Antigravity,
                ],
                None,
            )
            .await
            .unwrap();
        seen_once_everywhere(&summary);
        assert!(home.claude("lint").is_dir() && !is_link(&home.claude("lint")));
        assert!(std::fs::symlink_metadata(home.shared("lint")).is_err());
    }

    /// A stand-in for `npx` that does what `npx skills add -g` does and
    /// records its arguments.
    fn fake_npx(dir: &Path) -> PathBuf {
        let script = dir.join("npx");
        std::fs::write(
            &script,
            r#"#!/bin/sh
printf '%s\n' "$@" > "$HOME/npx-args"
name=web-design-guidelines
mkdir -p "$HOME/.agents/skills/$name" "$HOME/.claude/skills"
body=$(cat "$HOME/npx-body" 2>/dev/null || echo Body)
rm -rf "$HOME/.agents/skills/$name"
mkdir -p "$HOME/.agents/skills/$name"
printf -- '---\nname: %s\ndescription: Review UI code\n---\n\n%s\n' "$name" "$body" > "$HOME/.agents/skills/$name/SKILL.md"
[ -e "$HOME/.claude/skills/$name" ] || ln -s "../../.agents/skills/$name" "$HOME/.claude/skills/$name"
printf '{"version":3,"skills":{"%s":{"source":"vercel-labs/agent-skills","skillPath":"skills/%s/SKILL.md"}}}' "$name" "$name" > "$HOME/.agents/.skill-lock.json"
echo 'Installation Summary'
printf '[\n {"name": "%s", "status": "installed", "path": "%s"}\n]\n' "$name" "$HOME/.agents/skills/$name"
"#,
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    #[tokio::test]
    async fn adding_a_package_runs_the_skills_cli_without_a_shell() {
        let home = home().await;
        let bin = tempfile::tempdir().unwrap();
        home.service.set_npx(Some(fake_npx(bin.path())));
        let refused = home
            .service
            .add_package_checked("vercel-labs/agent-skills", &[], || {
                Err(crate::SkillError::InvalidSource("revoked".into()))
            })
            .await;
        assert!(
            matches!(refused, Err(crate::SkillError::InvalidSource(message)) if message == "revoked")
        );
        assert!(!home.path("npx-args").exists());
        let (skills, tool) = home
            .service
            .add_package(
                "vercel-labs/agent-skills",
                &["web-design-guidelines".to_owned()],
            )
            .await
            .unwrap();
        assert_eq!(tool, rein_protocol::SkillPackageTool::Npx);
        assert_eq!(skills.len(), 1);
        seen_once_everywhere(&skills[0]);
        assert_eq!(
            skills[0].source,
            SkillSource::SkillsSh {
                package: "vercel-labs/agent-skills".into(),
                skill: "web-design-guidelines".into(),
                skill_path: Some("skills/web-design-guidelines/SKILL.md".into()),
            }
        );
        let args = std::fs::read_to_string(home.path("npx-args")).unwrap();
        let args: Vec<&str> = args.lines().collect();
        assert_eq!(
            args,
            vec![
                "--yes",
                "skills@1",
                "add",
                "vercel-labs/agent-skills",
                "--global",
                "--yes",
                "--json",
                "--skill",
                "web-design-guidelines",
                "--agent",
                "claude-code",
                "codex",
                "opencode",
                "antigravity",
            ]
        );
        // rein left the CLI's layout exactly as it made it.
        assert!(is_link(&home.claude("web-design-guidelines")));
        assert!(
            home.service
                .registry
                .placements(&home.service.machine_id)
                .await
                .unwrap()
                .is_empty()
        );

        assert!(
            home.service
                .add_package("owner/repo; rm -rf ~", &[])
                .await
                .is_err()
        );
        assert!(
            home.service
                .add_package("owner/repo", &["--all".to_owned()])
                .await
                .is_err()
        );
    }

    /// Counts pushes and pulls.
    #[derive(Default)]
    struct CountingApi {
        pushes: std::sync::atomic::AtomicUsize,
        pulls: std::sync::atomic::AtomicUsize,
        /// The (skill, version) pairs of the last push.
        last_push: std::sync::Mutex<Vec<(String, String)>>,
        /// What the next pull returns.
        to_pull: std::sync::Mutex<Vec<rein_protocol::SkillSyncEntry>>,
    }

    #[async_trait::async_trait]
    impl crate::SkillSyncApi for CountingApi {
        async fn push(
            &self,
            _session: &str,
            request: rein_protocol::SkillSyncPush,
            _revision: Option<i64>,
        ) -> Result<rein_protocol::SkillSyncPushResponse, SkillError> {
            self.pushes
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            *self.last_push.lock().unwrap() = request
                .entries
                .iter()
                .map(|entry| (entry.skill_id.clone(), entry.version.clone()))
                .collect();
            Ok(rein_protocol::SkillSyncPushResponse {
                enablement: true,
                accepted: request
                    .entries
                    .iter()
                    .map(|entry| rein_protocol::SkillSyncAck {
                        skill_id: entry.skill_id.clone(),
                        version: entry.version.clone(),
                        etag: None,
                        accepted: true,
                        reason: None,
                    })
                    .collect(),
                rejected: Vec::new(),
                conflicts: Vec::new(),
                etag: Some("e1".into()),
                server_time: Utc::now(),
            })
        }
        async fn pull(
            &self,
            _session: &str,
            _request: rein_protocol::SkillSyncPull,
        ) -> Result<rein_protocol::SkillSyncPullResponse, SkillError> {
            self.pulls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(rein_protocol::SkillSyncPullResponse {
                enablement: true,
                entries: std::mem::take(&mut *self.to_pull.lock().unwrap()),
                conflicts: Vec::new(),
                etag: Some("e1".into()),
                server_time: Utc::now(),
                library_sync: None,
            })
        }
    }

    // No button: a burst of changes is pushed once, a little later; a sync
    // with nothing new only pulls.
    #[tokio::test]
    async fn changes_sync_on_their_own_once_per_burst() {
        let data = tempfile::tempdir().unwrap();
        let home_dir = tempfile::tempdir().unwrap();
        let api = Arc::new(CountingApi::default());
        let mut service = SkillsService::with_layouts(
            data.path(),
            HostId::new("host_test"),
            layouts(home_dir.path()),
            Some(Arc::clone(&api) as Arc<dyn crate::SkillSyncApi>),
        )
        .await
        .unwrap();
        let debounce = std::time::Duration::from_millis(500);
        let period = std::time::Duration::from_millis(3000);
        service.timing = crate::SyncTiming {
            debounce,
            period,
            ..crate::SyncTiming::default()
        };
        let service = Arc::new(service);
        let task = tokio::spawn(Arc::clone(&service).run_sync());
        // The first sync after start.
        tokio::time::sleep(debounce * 3).await;
        let pushes = || api.pushes.load(std::sync::atomic::Ordering::SeqCst);
        let pulls = || api.pulls.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!((pushes(), pulls()), (1, 1));

        let source = tempfile::tempdir().unwrap();
        for name in ["a", "b", "c"] {
            write_skill(&source.path().join(name), name, "x");
            service
                .add(
                    &SkillSource::LocalFolder {
                        path: source.path().join(name).display().to_string(),
                    },
                    &[],
                    None,
                )
                .await
                .unwrap();
        }
        tokio::time::sleep(debounce * 4).await;
        assert_eq!(pushes(), 2, "three adds, one push");
        assert_eq!(service.sync_status().state, SkillSyncState::Synced);

        // The periodic sync with nothing new pulls only.
        tokio::time::sleep(period + debounce * 2).await;
        assert_eq!(pushes(), 2);
        assert_eq!(pulls(), 3);
        task.abort();
    }

    // R1 P1-2: a folder the switch set aside, whose path is taken by the
    // time the skill is turned on, must not vanish into the stash.
    #[tokio::test]
    async fn a_hidden_folder_whose_place_is_taken_is_listed_not_lost() {
        let home = home().await;
        write_skill(&home.claude("notes"), "notes", "mine");
        std::fs::write(home.claude("notes").join("extra.txt"), "keep me").unwrap();
        home.rescan().await;
        let id = home.skill("notes").await.id;
        home.service.set_on(&id, false).await.unwrap();
        assert!(home.service.list().await.unwrap().disabled.is_empty());
        // Meanwhile a new folder with the same name appears.
        write_skill(&home.claude("notes"), "notes", "a newer one");
        let mut notices = home.service.subscribe();
        let on = home.service.set_on(&id, true).await.unwrap();
        // R2 P2-C: the person is told, not only the log.
        let mut kept = Vec::new();
        while let Ok(notice) = notices.try_recv() {
            if let crate::SkillNotice::FolderKept { name, path } = notice {
                kept.push((name, path));
            }
        }
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].0, "notes");
        assert!(kept[0].1.ends_with(".claude/skills/notes"));
        assert!(on.installs[0].enabled);
        let disabled = home.service.list().await.unwrap().disabled;
        assert_eq!(
            disabled.len(),
            1,
            "the original is listed under Moved aside"
        );
        assert!(disabled[0].original_path.ends_with(".claude/skills/notes"));
        let record = home.service.stash.get(&disabled[0].id).unwrap();
        assert_eq!(
            std::fs::read_to_string(home.service.stash.content(&record).join("extra.txt")).unwrap(),
            "keep me"
        );
        // The new folder is left as it is.
        assert!(body(&home.claude("notes")).contains("a newer one"));
    }

    // R1 P1-1: the scan's only write to a folder rein did not create is
    // taking out the marker an older rein wrote into it through a link.
    #[tokio::test]
    async fn the_migration_only_removes_reins_own_marker_from_the_shared_folder() {
        let home = home().await;
        home.npx_install("unslop", "v1");
        std::fs::write(home.shared("unslop").join("notes.md"), "theirs").unwrap();
        install::write_marker(
            &home.shared("unslop"),
            &ManagedMarker {
                managed_by: install::MANAGED_BY.to_owned(),
                skill_id: "sk_old".into(),
                skill_name: "unslop".into(),
                version: "old".into(),
                harnesses: vec![HarnessKind::ClaudeCode],
                installed_at: Utc::now(),
            },
        )
        .unwrap();
        home.rescan().await;
        assert!(install::read_marker(&home.shared("unslop")).is_none());
        // Putting the marker back gives the tree it had: nothing else changed.
        install::write_marker(
            &home.shared("unslop"),
            &ManagedMarker {
                managed_by: install::MANAGED_BY.to_owned(),
                skill_id: "sk_old".into(),
                skill_name: "unslop".into(),
                version: "old".into(),
                harnesses: vec![HarnessKind::ClaudeCode],
                installed_at: Utc::now(),
            },
        )
        .unwrap();
        let mut names: Vec<String> = std::fs::read_dir(home.shared("unslop"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, vec![".rein-managed", "SKILL.md", "notes.md"]);
        assert_eq!(
            std::fs::read_to_string(home.shared("unslop").join("notes.md")).unwrap(),
            "theirs"
        );
        assert!(is_link(&home.claude("unslop")), "the link is untouched");
    }

    // R1 P2-4: adding a package again after it moved on is an update; the
    // CLI already rewrote its folder.
    #[tokio::test]
    async fn re_adding_a_newer_package_updates_instead_of_conflicting() {
        let home = home().await;
        let bin = tempfile::tempdir().unwrap();
        home.service.set_npx(Some(fake_npx(bin.path())));
        let skills = ["web-design-guidelines".to_owned()];
        let (first, _) = home
            .service
            .add_package("vercel-labs/agent-skills", &skills)
            .await
            .unwrap();
        std::fs::write(home.path("npx-body"), "Body v2").unwrap();
        let (second, _) = home
            .service
            .add_package("vercel-labs/agent-skills", &skills)
            .await
            .unwrap();
        assert_eq!(second[0].id, first[0].id);
        assert_ne!(second[0].version, first[0].version);
        assert!(home.service.conflicts().await.unwrap().is_empty());
        seen_once_everywhere(&second[0]);
    }

    // R1 P2-5: the periodic scan stays out of the shared folder while the
    // skills CLI is still writing into it.
    #[tokio::test]
    async fn the_scan_waits_while_a_package_add_runs() {
        let home = home().await;
        let running = crate::PackageRun::start(&home.service.packages_running);
        write_skill(&home.shared("half"), "half", "being written");
        home.service.scan_tick().await;
        assert!(
            home.service
                .registry
                .find_by_name("half")
                .await
                .unwrap()
                .is_none()
        );
        drop(running);
        home.service.scan_tick().await;
        assert!(
            home.service
                .registry
                .find_by_name("half")
                .await
                .unwrap()
                .is_some()
        );
    }

    /// A relay whose push waits until the test lets it answer.
    struct GatedApi {
        inner: CountingApi,
        entered: tokio::sync::Notify,
        release: tokio::sync::Notify,
        gate: std::sync::atomic::AtomicBool,
        gate_pull: std::sync::atomic::AtomicBool,
    }

    impl GatedApi {
        fn new(gate_push: bool, gate_pull: bool) -> Self {
            Self {
                inner: CountingApi::default(),
                entered: tokio::sync::Notify::new(),
                release: tokio::sync::Notify::new(),
                gate: std::sync::atomic::AtomicBool::new(gate_push),
                gate_pull: std::sync::atomic::AtomicBool::new(gate_pull),
            }
        }
    }

    #[async_trait::async_trait]
    impl crate::SkillSyncApi for GatedApi {
        async fn push(
            &self,
            _session: &str,
            request: rein_protocol::SkillSyncPush,
            _revision: Option<i64>,
        ) -> Result<rein_protocol::SkillSyncPushResponse, SkillError> {
            if self.gate.swap(false, std::sync::atomic::Ordering::SeqCst) {
                self.entered.notify_one();
                self.release.notified().await;
            }
            self.inner.push(_session, request, _revision).await
        }
        async fn pull(
            &self,
            _session: &str,
            request: rein_protocol::SkillSyncPull,
        ) -> Result<rein_protocol::SkillSyncPullResponse, SkillError> {
            if self
                .gate_pull
                .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                self.entered.notify_one();
                self.release.notified().await;
            }
            self.inner.pull(_session, request).await
        }
    }

    // R1 P2-6: a change made while a sync is out (the folders are free
    // meanwhile) is still pushed by the next sync.
    #[tokio::test]
    async fn a_change_during_a_sync_is_pushed_by_the_next_one() {
        let data = tempfile::tempdir().unwrap();
        let home_dir = tempfile::tempdir().unwrap();
        let api = Arc::new(GatedApi::new(true, false));
        let service = Arc::new(
            SkillsService::with_layouts(
                data.path(),
                HostId::new("host_test"),
                layouts(home_dir.path()),
                Some(Arc::clone(&api) as Arc<dyn crate::SkillSyncApi>),
            )
            .await
            .unwrap(),
        );
        let syncing = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.sync_now().await }
        });
        api.entered.notified().await;
        // The push is out; adding a skill does not wait for it.
        let source = tempfile::tempdir().unwrap();
        write_skill(&source.path().join("x"), "x", "x");
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            service.add(
                &SkillSource::LocalFolder {
                    path: source.path().join("x").display().to_string(),
                },
                &[],
                None,
            ),
        )
        .await
        .expect("the add did not wait for the relay")
        .unwrap();
        api.release.notify_one();
        syncing.await.unwrap().unwrap();
        let pushes = || api.inner.pushes.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(pushes(), 1);
        service.sync_now().await.unwrap();
        assert_eq!(
            pushes(),
            2,
            "the change made during the first sync is pushed"
        );
        service.sync_now().await.unwrap();
        assert_eq!(pushes(), 2, "and then nothing is left to push");
    }

    // R1 P2-7: without links (Windows without Developer Mode) a plain
    // folder skill still turns off and on again intact, each harness seeing
    // it once.
    #[tokio::test]
    async fn without_links_a_folder_skill_round_trips() {
        let mut home = home().await;
        home.service.links = false;
        write_skill(&home.claude("notes"), "notes", "mine");
        std::fs::write(home.claude("notes").join("extra.txt"), "byte for byte").unwrap();
        home.rescan().await;
        round_trip(&home, "notes").await;
        assert_eq!(
            std::fs::read_to_string(home.claude("notes").join("extra.txt")).unwrap(),
            "byte for byte"
        );
        assert!(!is_link(&home.claude("notes")));
        assert!(home.service.list().await.unwrap().disabled.is_empty());
    }

    // R1 P2-7: without links, an npx install (its own link included) turns
    // off and on again and comes back exactly as the CLI made it.
    #[tokio::test]
    async fn without_links_an_npx_skill_round_trips() {
        let mut home = home().await;
        home.service.links = false;
        home.npx_install("unslop", "v1");
        home.rescan().await;
        round_trip(&home, "unslop").await;
        assert!(
            is_link(&home.claude("unslop")),
            "the CLI's own link is back"
        );
        assert!(home.shared("unslop").is_dir());
        assert!(home.service.list().await.unwrap().disabled.is_empty());
    }

    async fn synced_service(
        api: Arc<dyn crate::SkillSyncApi>,
    ) -> (tempfile::TempDir, tempfile::TempDir, Arc<SkillsService>) {
        let data = tempfile::tempdir().unwrap();
        let home_dir = tempfile::tempdir().unwrap();
        let service = SkillsService::with_layouts(
            data.path(),
            HostId::new("host_test"),
            layouts(home_dir.path()),
            Some(api),
        )
        .await
        .unwrap();
        (data, home_dir, Arc::new(service))
    }

    async fn add_folder(service: &SkillsService, name: &str, body: &str) -> SkillRecord {
        let source = tempfile::tempdir().unwrap();
        write_skill(&source.path().join(name), name, body);
        let summary = service
            .add(
                &SkillSource::LocalFolder {
                    path: source.path().join(name).display().to_string(),
                },
                &[],
                None,
            )
            .await
            .unwrap();
        service.registry.get(&summary.id).await.unwrap()
    }

    fn bundle_with(name: &str, body: &str) -> SkillBundle {
        let dir = tempfile::tempdir().unwrap();
        write_skill(&dir.path().join(name), name, body);
        model::read_bundle(&dir.path().join(name)).unwrap()
    }

    // R2 P1-A (1): a scan that wrote a new version and still holds the
    // folders (its `emit_changed` has not run) while a sync starts. The sync
    // snapshots only once the scan is done, so it pushes the new version, and
    // what it records as pushed is exactly what it sent.
    #[tokio::test]
    async fn a_sync_during_a_scan_pushes_what_the_scan_wrote() {
        let api = Arc::new(CountingApi::default());
        let (_data, _home, service) =
            synced_service(Arc::clone(&api) as Arc<dyn crate::SkillSyncApi>).await;
        let record = add_folder(&service, "lint", "v1").await;
        service.sync_now().await.unwrap();

        // The scan: holds the folders, writes V2, has not emitted yet.
        let scan = service.fs.lock().await;
        let v2 = bundle_with("lint", "v2 from disk");
        service
            .registry
            .update(&record.id, record.revision, &v2, &record.source, Utc::now())
            .await
            .unwrap();
        let syncing = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.sync_now().await }
        });
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        assert!(!syncing.is_finished(), "the snapshot waits for the scan");
        drop(scan);
        syncing.await.unwrap().unwrap();

        let pushed = api.last_push.lock().unwrap().clone();
        assert!(
            pushed.contains(&(record.id.clone(), v2.version())),
            "{pushed:?}"
        );
        let pushes = api.pushes.load(std::sync::atomic::Ordering::SeqCst);
        // Nothing is left to push, and nothing was recorded as pushed that
        // was not sent.
        service.sync_now().await.unwrap();
        assert_eq!(api.pushes.load(std::sync::atomic::Ordering::SeqCst), pushes);
    }

    // R2 P1-A (2): a pulled V2 arrives for a skill this computer changed to
    // V1′ while the network call was out. Neither is lost: V1′ stays and V2
    // is a conflict to settle.
    #[tokio::test]
    async fn a_pulled_version_meeting_a_local_change_becomes_a_conflict() {
        let api = Arc::new(GatedApi::new(false, true));
        let (_data, _home, service) =
            synced_service(Arc::clone(&api) as Arc<dyn crate::SkillSyncApi>).await;
        let record = add_folder(&service, "lint", "v1").await;
        // Another computer's V2, newer by the clock.
        let remote = bundle_with("lint", "v2 from another computer");
        let mut vector = rein_protocol::SkillVersionVector::default();
        vector.clocks.insert("machine-other".into(), 7);
        api.inner
            .to_pull
            .lock()
            .unwrap()
            .push(rein_protocol::SkillSyncEntry {
                skill_id: record.id.clone(),
                name: "lint".into(),
                description: remote.manifest.description.clone(),
                version: remote.version(),
                manifest: remote.manifest.clone(),
                files: remote.wire_files(),
                vector,
                updated_at: Utc::now() + chrono::Duration::hours(1),
                deleted: false,
                expected_etag: None,
                enabled: None,
            });
        let syncing = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.sync_now().await }
        });
        api.entered.notified().await;
        // While the pull is out, the scan picks up an edit (V1′).
        let local = bundle_with("lint", "v1 edited here");
        {
            let _scan = service.fs.lock().await;
            let current = service.registry.get(&record.id).await.unwrap();
            service
                .registry
                .update(
                    &record.id,
                    current.revision,
                    &local,
                    &current.source,
                    Utc::now(),
                )
                .await
                .unwrap();
        }
        api.release.notify_one();
        syncing.await.unwrap().unwrap();

        let after = service.registry.get(&record.id).await.unwrap();
        assert_eq!(after.version, local.version(), "the local change is kept");
        let conflicts = service.conflicts().await.unwrap();
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].remote_version, remote.version());
        assert!(
            service.registry.bundle(&remote.version()).await.is_ok(),
            "V2 is kept too"
        );
    }

    // R2 P1-A (c): an update against a revision that moved on is refused,
    // never written over.
    #[tokio::test]
    async fn an_update_against_a_stale_revision_is_refused() {
        let (_data, _home, service) =
            synced_service(Arc::new(CountingApi::default()) as Arc<dyn crate::SkillSyncApi>).await;
        let record = add_folder(&service, "lint", "v1").await;
        let first = bundle_with("lint", "first");
        service
            .registry
            .update(
                &record.id,
                record.revision,
                &first,
                &record.source,
                Utc::now(),
            )
            .await
            .unwrap();
        let second = bundle_with("lint", "second");
        let stale = service
            .registry
            .update(
                &record.id,
                record.revision,
                &second,
                &record.source,
                Utc::now(),
            )
            .await;
        assert!(matches!(stale, Err(SkillError::Stale(_))));
        assert_eq!(
            service.registry.get(&record.id).await.unwrap().version,
            first.version()
        );
    }

    // R2 P2-A: a skill of the same name that did not come from this
    // skills.sh package is not replaced by adding the package; it is a
    // conflict, as for any other source.
    #[tokio::test]
    async fn adding_a_package_never_replaces_a_skill_from_elsewhere() {
        let home = home().await;
        let source = tempfile::tempdir().unwrap();
        write_skill(
            &source.path().join("web-design-guidelines"),
            "web-design-guidelines",
            "mine",
        );
        home.service
            .add(
                &SkillSource::LocalFolder {
                    path: source
                        .path()
                        .join("web-design-guidelines")
                        .display()
                        .to_string(),
                },
                &[],
                None,
            )
            .await
            .unwrap();
        let mine = home.skill("web-design-guidelines").await;
        let bin = tempfile::tempdir().unwrap();
        home.service.set_npx(Some(fake_npx(bin.path())));
        let added = home
            .service
            .add_package(
                "vercel-labs/agent-skills",
                &["web-design-guidelines".to_owned()],
            )
            .await;
        assert!(matches!(added, Err(SkillError::Conflict(_))), "{added:?}");
        assert_eq!(
            home.skill("web-design-guidelines").await.version,
            mine.version
        );
        assert_eq!(home.service.conflicts().await.unwrap().len(), 1);
    }

    // R2 P2-A: adding a package again after its skill was switched off turns
    // it back on; the folder the CLI just wrote is not set aside.
    #[tokio::test]
    async fn re_adding_a_switched_off_package_turns_it_on() {
        let home = home().await;
        let bin = tempfile::tempdir().unwrap();
        home.service.set_npx(Some(fake_npx(bin.path())));
        let skills = ["web-design-guidelines".to_owned()];
        let (first, _) = home
            .service
            .add_package("vercel-labs/agent-skills", &skills)
            .await
            .unwrap();
        home.service.set_on(&first[0].id, false).await.unwrap();
        for newer in [false, true] {
            if newer {
                home.service.set_on(&first[0].id, false).await.unwrap();
                std::fs::write(home.path("npx-body"), "Body v2").unwrap();
            }
            let (again, _) = home
                .service
                .add_package("vercel-labs/agent-skills", &skills)
                .await
                .unwrap();
            seen_once_everywhere(&again[0]);
            assert!(home.shared("web-design-guidelines").is_dir());
            assert!(is_link(&home.claude("web-design-guidelines")));
        }
        assert!(home.service.conflicts().await.unwrap().is_empty());
    }

    // R2 P2-B: a scan that is running when a package add starts finishes
    // before the CLI writes anything, and a rescan never runs while it does.
    #[tokio::test]
    async fn a_package_add_waits_for_a_running_scan_and_rescans_wait_for_it() {
        let home = Arc::new(home().await);
        let bin = tempfile::tempdir().unwrap();
        home.service.set_npx(Some(fake_npx(bin.path())));
        let scan = home.service.fs.lock().await;
        let adding = tokio::spawn({
            let home = Arc::clone(&home);
            async move {
                home.service
                    .add_package(
                        "vercel-labs/agent-skills",
                        &["web-design-guidelines".to_owned()],
                    )
                    .await
            }
        });
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        assert_eq!(
            home.service
                .packages_running
                .load(std::sync::atomic::Ordering::SeqCst),
            1
        );
        assert!(
            !home.path("npx-args").exists(),
            "the CLI waits for the scan that was running"
        );
        drop(scan);
        adding.await.unwrap().unwrap();

        let running = crate::PackageRun::start(&home.service.packages_running);
        write_skill(&home.shared("half"), "half", "being written");
        assert!(!home.service.rescan().await.unwrap());
        assert!(
            home.service
                .registry
                .find_by_name("half")
                .await
                .unwrap()
                .is_none()
        );
        drop(running);
        home.service.rescan().await.unwrap();
        assert!(
            home.service
                .registry
                .find_by_name("half")
                .await
                .unwrap()
                .is_some()
        );
    }

    // ------------------------------------------------------------------
    // ADR-135: on/off follows the person to every machine, synced updates
    // reach folders nobody changed, a relay notice pulls at once.
    // ------------------------------------------------------------------

    /// A relay that keeps entries the way rein-connect does for these
    /// tests: content by version vector (a dominated or equal push is a
    /// no-op), the on/off choice separately (the latest wins, and an entry
    /// without one leaves it as it is), and a sequence for the pull cursor.
    #[derive(Default)]
    struct MemoryRelay {
        rows: std::sync::Mutex<BTreeMap<String, (rein_protocol::SkillSyncEntry, i64)>>,
        seq: std::sync::atomic::AtomicI64,
        /// The account's sync switch is off; push and pull are refused.
        off: std::sync::atomic::AtomicBool,
        /// The switch's revision: every write of it moves it on, and a push
        /// carrying another one is refused, as rein-connect does.
        revision: std::sync::atomic::AtomicI64,
        /// Turn the switch off right after answering the next read of it:
        /// the off lands between a daemon's read and its push.
        off_after_read: std::sync::atomic::AtomicBool,
        /// A relay from before on/off sync: it drops every choice.
        legacy: std::sync::atomic::AtomicBool,
        pushes: std::sync::atomic::AtomicUsize,
        pulls: std::sync::atomic::AtomicUsize,
        /// How often a daemon asked for the switch.
        checks: std::sync::atomic::AtomicUsize,
        /// Hold the next pull until `release`; `entered` says it is out.
        pause_pull: std::sync::atomic::AtomicBool,
        entered: tokio::sync::Notify,
        release: tokio::sync::Notify,
        /// Runs once, right after the next push was accepted.
        #[allow(clippy::type_complexity)]
        after_push: std::sync::Mutex<Option<Box<dyn FnOnce(&MemoryRelay) + Send>>>,
    }

    impl MemoryRelay {
        fn count(counter: &std::sync::atomic::AtomicUsize) -> usize {
            counter.load(std::sync::atomic::Ordering::SeqCst)
        }
        /// Writes the switch, as `PUT /v1/me/library-sync` does: returns
        /// the new revision, which a notice would carry.
        fn set_off(&self, off: bool) -> Option<i64> {
            self.off.store(off, std::sync::atomic::Ordering::SeqCst);
            Some(
                self.revision
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                    + 1,
            )
        }
        fn current_revision(&self) -> i64 {
            self.revision.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn set_legacy(&self, legacy: bool) {
            self.legacy
                .store(legacy, std::sync::atomic::Ordering::SeqCst);
        }
        fn is_legacy(&self) -> bool {
            self.legacy.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn refuse_if_off(&self) -> Result<(), SkillError> {
            if self.off.load(std::sync::atomic::Ordering::SeqCst) {
                Err(SkillError::SyncOff)
            } else {
                Ok(())
            }
        }
    }

    #[async_trait::async_trait]
    impl crate::SkillSyncApi for MemoryRelay {
        async fn push(
            &self,
            _session: &str,
            request: rein_protocol::SkillSyncPush,
            revision: Option<i64>,
        ) -> Result<rein_protocol::SkillSyncPushResponse, SkillError> {
            self.pushes
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.refuse_if_off()?;
            if revision.is_some_and(|revision| revision != self.current_revision()) {
                return Err(SkillError::SyncOff);
            }
            let legacy = self.is_legacy();
            let mut rows = self.rows.lock().unwrap();
            let mut accepted = Vec::new();
            for mut entry in request.entries {
                if legacy {
                    entry.enabled = None;
                }
                let next = || self.seq.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                let Some((stored, seq)) = rows.get_mut(&entry.skill_id) else {
                    let seq = next();
                    rows.insert(entry.skill_id.clone(), (entry.clone(), seq));
                    continue;
                };
                if entry.vector.dominates(&stored.vector)
                    && (entry.version != stored.version || entry.deleted != stored.deleted)
                {
                    let enabled = stored.enabled.clone();
                    *stored = entry.clone();
                    stored.enabled = enabled;
                    *seq = next();
                }
                // Harness by harness, as rein-connect merges them.
                if let Some(choice) = &entry.enabled {
                    let mut merged = stored.enabled.clone().unwrap_or_default();
                    if merged.merge(choice) {
                        stored.enabled = Some(merged);
                        *seq = next();
                    }
                }
                accepted.push(rein_protocol::SkillSyncAck {
                    skill_id: entry.skill_id.clone(),
                    version: entry.version.clone(),
                    etag: None,
                    accepted: true,
                    reason: None,
                });
            }
            drop(rows);
            if let Some(after) = self.after_push.lock().unwrap().take() {
                after(self);
            }
            Ok(rein_protocol::SkillSyncPushResponse {
                enablement: !legacy,
                accepted,
                rejected: Vec::new(),
                conflicts: Vec::new(),
                etag: None,
                server_time: Utc::now(),
            })
        }

        async fn pull(
            &self,
            _session: &str,
            request: rein_protocol::SkillSyncPull,
        ) -> Result<rein_protocol::SkillSyncPullResponse, SkillError> {
            self.pulls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            // Admitted under the switch as the request found it, as
            // rein-connect checks the signed-in user row first...
            self.refuse_if_off()?;
            if self
                .pause_pull
                .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                self.entered.notify_one();
                self.release.notified().await;
            }
            // ...and served under the switch read with the entries, which
            // the answer names (ADR-135).
            self.refuse_if_off()?;
            let served = rein_protocol::LibrarySyncResponse {
                library_sync: true,
                revision: self.current_revision(),
            };
            let since = request
                .since
                .and_then(|since| since.parse::<i64>().ok())
                .unwrap_or(0);
            let legacy = self.is_legacy();
            let rows = self.rows.lock().unwrap();
            Ok(rein_protocol::SkillSyncPullResponse {
                enablement: !legacy,
                entries: rows
                    .values()
                    .filter(|(_, seq)| *seq > since)
                    .map(|(entry, _)| rein_protocol::SkillSyncEntry {
                        enabled: if legacy { None } else { entry.enabled.clone() },
                        ..entry.clone()
                    })
                    .collect(),
                conflicts: Vec::new(),
                etag: Some(
                    self.seq
                        .load(std::sync::atomic::Ordering::SeqCst)
                        .to_string(),
                ),
                server_time: Utc::now(),
                library_sync: Some(served),
            })
        }

        async fn library_sync(&self, _session: &str) -> Result<crate::LibrarySwitch, SkillError> {
            self.checks
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let switch = crate::LibrarySwitch {
                on: !self.off.load(std::sync::atomic::Ordering::SeqCst),
                revision: Some(self.current_revision()),
            };
            if self
                .off_after_read
                .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                self.set_off(true);
            }
            Ok(switch)
        }
    }

    async fn rows_of(service: &SkillsService, skill_id: &str) -> HashMap<HarnessKind, bool> {
        service
            .registry
            .installs(&service.machine_id)
            .await
            .unwrap()
            .into_iter()
            .filter(|row| row.skill_id == skill_id)
            .map(|row| (row.harness, row.enabled))
            .collect()
    }

    #[tokio::test]
    async fn on_and_off_reach_the_other_machine_both_ways() {
        let relay = Arc::new(MemoryRelay::default());
        let (_da, home_a, a) =
            synced_service(Arc::clone(&relay) as Arc<dyn crate::SkillSyncApi>).await;
        let (_db, home_b, b) =
            synced_service(Arc::clone(&relay) as Arc<dyn crate::SkillSyncApi>).await;
        let record = add_folder(&a, "lint", "v1").await;
        a.sync_now().await.unwrap();
        b.sync_now().await.unwrap();
        assert!(rows_of(&b, &record.id).await.values().all(|on| *on));
        let on_b = home_b.path().join(".agents/skills/lint");
        assert!(on_b.is_dir(), "placed on B");

        // Off on A: off on B, and B's folders go.
        a.set_on(&record.id, false).await.unwrap();
        a.sync_now().await.unwrap();
        let status = b.sync_now().await.unwrap();
        assert_eq!(status.state, SkillSyncState::Synced);
        assert!(
            rows_of(&b, &record.id).await.values().all(|on| !*on),
            "{:?}",
            rows_of(&b, &record.id).await
        );
        assert!(!on_b.exists(), "B no longer places it");

        // One harness back on at B: A follows, for that harness only.
        b.set_enabled(&record.id, HarnessKind::ClaudeCode, true)
            .await
            .unwrap();
        b.sync_now().await.unwrap();
        a.sync_now().await.unwrap();
        let rows = rows_of(&a, &record.id).await;
        assert_eq!(rows.get(&HarnessKind::ClaudeCode), Some(&true));
        assert_eq!(rows.get(&HarnessKind::Codex), Some(&false));
        assert!(
            std::fs::symlink_metadata(home_a.path().join(".claude/skills/lint")).is_ok(),
            "Claude Code sees it on A"
        );

        // Nothing new: neither side pushes the other's choice back.
        let seq = relay.seq.load(std::sync::atomic::Ordering::SeqCst);
        a.sync_now().await.unwrap();
        b.sync_now().await.unwrap();
        assert_eq!(relay.seq.load(std::sync::atomic::Ordering::SeqCst), seq);
    }

    #[tokio::test]
    async fn a_skill_new_here_starts_as_the_shared_choice_says() {
        let relay = Arc::new(MemoryRelay::default());
        let (_da, _ha, a) =
            synced_service(Arc::clone(&relay) as Arc<dyn crate::SkillSyncApi>).await;
        let (_db, home_b, b) =
            synced_service(Arc::clone(&relay) as Arc<dyn crate::SkillSyncApi>).await;
        let record = add_folder(&a, "lint", "v1").await;
        a.set_on(&record.id, false).await.unwrap();
        a.sync_now().await.unwrap();
        b.sync_now().await.unwrap();
        assert!(b.registry.get(&record.id).await.is_ok());
        assert!(rows_of(&b, &record.id).await.values().all(|on| !*on));
        assert!(!home_b.path().join(".agents/skills/lint").exists());
        assert!(!home_b.path().join(".claude/skills/lint").exists());
    }

    async fn home_with(api: Arc<dyn crate::SkillSyncApi>) -> Home {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let service = SkillsService::with_layouts(
            data.path(),
            HostId::new("host_test"),
            layouts(home.path()),
            Some(api),
        )
        .await
        .unwrap();
        Home {
            _data: data,
            home,
            service,
        }
    }

    /// Another computer's newer version of `record`, ready to be pulled.
    fn newer(record: &rein_protocol::SkillSummary, body: &str) -> rein_protocol::SkillSyncEntry {
        let bundle = bundle_with(&record.name, body);
        let mut vector = rein_protocol::SkillVersionVector::default();
        vector.clocks.insert("machine-other".into(), 9);
        rein_protocol::SkillSyncEntry {
            skill_id: record.id.clone(),
            name: record.name.clone(),
            description: bundle.manifest.description.clone(),
            version: bundle.version(),
            manifest: bundle.manifest.clone(),
            files: bundle.wire_files(),
            vector,
            updated_at: Utc::now() + chrono::Duration::hours(1),
            deleted: false,
            expected_etag: None,
            enabled: None,
        }
    }

    // The skills CLI's folder is not rein's, but nobody changed it here:
    // the synced version is what the person expects to find in it.
    #[tokio::test]
    async fn a_synced_update_reaches_an_unchanged_skills_cli_folder() {
        let api = Arc::new(CountingApi::default());
        let home = home_with(Arc::clone(&api) as Arc<dyn crate::SkillSyncApi>).await;
        home.npx_install("unslop", "v1");
        home.rescan().await;
        let record = home.skill("unslop").await;
        api.to_pull
            .lock()
            .unwrap()
            .push(newer(&record, "v2 from the laptop"));
        home.service.sync_now().await.unwrap();
        assert!(body(&home.shared("unslop")).contains("v2 from the laptop"));
        assert!(
            is_link(&home.claude("unslop")),
            "the CLI's link stays a link"
        );
        assert!(home.service.list().await.unwrap().duplicates.is_empty());
    }

    // Changed here (a hand edit): the folder keeps the person's version.
    #[tokio::test]
    async fn a_synced_update_leaves_a_folder_changed_here_alone() {
        let api = Arc::new(CountingApi::default());
        let home = home_with(Arc::clone(&api) as Arc<dyn crate::SkillSyncApi>).await;
        home.npx_install("unslop", "v1");
        home.rescan().await;
        let record = home.skill("unslop").await;
        write_skill(&home.shared("unslop"), "unslop", "my own edit");
        api.to_pull
            .lock()
            .unwrap()
            .push(newer(&record, "v2 from the laptop"));
        home.service.sync_now().await.unwrap();
        assert!(body(&home.shared("unslop")).contains("my own edit"));
    }

    // Same files plus a `.git`: someone's checkout, not a copy rein can
    // rebuild, so it is not rewritten.
    #[tokio::test]
    async fn a_synced_update_leaves_a_checkout_alone() {
        let api = Arc::new(CountingApi::default());
        let home = home_with(Arc::clone(&api) as Arc<dyn crate::SkillSyncApi>).await;
        home.npx_install("unslop", "v1");
        std::fs::create_dir_all(home.shared("unslop").join(".git")).unwrap();
        std::fs::write(home.shared("unslop").join(".git/HEAD"), "ref: main").unwrap();
        home.rescan().await;
        let record = home.skill("unslop").await;
        api.to_pull
            .lock()
            .unwrap()
            .push(newer(&record, "v2 from the laptop"));
        home.service.sync_now().await.unwrap();
        assert!(body(&home.shared("unslop")).contains("v1"));
        assert!(home.shared("unslop").join(".git/HEAD").is_file());
    }

    // A relay notice pulls at once (no debounce, no timer), a notice for a
    // change this machine already has pulls nothing, and a burst of notices
    // while a pull is out is one more pull, never two at once.
    #[tokio::test]
    async fn a_relay_notice_pulls_once_and_at_once() {
        let api = Arc::new(GatedApi::new(false, false));
        let data = tempfile::tempdir().unwrap();
        let home_dir = tempfile::tempdir().unwrap();
        let mut service = SkillsService::with_layouts(
            data.path(),
            HostId::new("host_test"),
            layouts(home_dir.path()),
            Some(Arc::clone(&api) as Arc<dyn crate::SkillSyncApi>),
        )
        .await
        .unwrap();
        service.timing = crate::SyncTiming {
            debounce: std::time::Duration::from_secs(60),
            period: std::time::Duration::from_secs(600),
            ..crate::SyncTiming::default()
        };
        let service = Arc::new(service);
        let task = tokio::spawn(Arc::clone(&service).run_sync());
        let pulls = || api.inner.pulls.load(std::sync::atomic::Ordering::SeqCst);
        let wait_for = |want: usize| async move {
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                while pulls() < want {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("the pull did not come");
        };

        service.remote_changed("", None).await;
        wait_for(1).await;

        // Already there: the cursor is past the announced change.
        service.registry.set_state("sync_etag", "42").await.unwrap();
        service.remote_changed("", Some("40")).await;
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert_eq!(pulls(), 1);

        // A burst while a pull is out.
        api.gate_pull
            .store(true, std::sync::atomic::Ordering::SeqCst);
        service.remote_changed("", Some("43")).await;
        api.entered.notified().await;
        for seq in 44..50 {
            service.remote_changed("", Some(&seq.to_string())).await;
        }
        api.release.notify_one();
        wait_for(3).await;
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert_eq!(pulls(), 3, "the burst is one more pull");
        task.abort();
    }

    // ------------------------------------------------------------------
    // ADR-135 round 1: the switch keeps everything here, content and on/off
    // are sent on their own, an upgrade reads the choices it skipped, and
    // the executable bit counts.
    // ------------------------------------------------------------------

    // Off means nothing leaves the machine: no push (no bundle is even
    // read), no pull, and the status says sync is off.
    #[tokio::test]
    async fn with_sync_off_nothing_is_built_or_sent() {
        let relay = Arc::new(MemoryRelay::default());
        relay.set_off(true);
        let (_data, _home, service) =
            synced_service(Arc::clone(&relay) as Arc<dyn crate::SkillSyncApi>).await;
        add_folder(&service, "lint", "v1").await;
        let status = service.sync_now().await.unwrap();
        assert_eq!(status.state, SkillSyncState::Off);
        assert_eq!(MemoryRelay::count(&relay.pushes), 0, "nothing pushed");
        assert_eq!(MemoryRelay::count(&relay.pulls), 0, "nothing pulled");
        assert_eq!(service.library_sync_cached(), Some(false));
        // Every later sync too, until the switch is on again.
        service.sync_now().await.unwrap();
        assert_eq!(MemoryRelay::count(&relay.pushes), 0);
        let revision = relay.set_off(false);
        service.library_sync_changed("", true, revision);
        assert_eq!(
            service.sync_now().await.unwrap().state,
            SkillSyncState::Synced
        );
        assert_eq!(MemoryRelay::count(&relay.pushes), 1);
    }

    // The daemon knew the switch on, then missed the notice that turned it
    // off (offline): it confirms the switch before sending any bundle.
    #[tokio::test]
    async fn a_switch_turned_off_unseen_stops_the_next_push() {
        let relay = Arc::new(MemoryRelay::default());
        let (_data, _home, service) =
            synced_service(Arc::clone(&relay) as Arc<dyn crate::SkillSyncApi>).await;
        add_folder(&service, "lint", "v1").await;
        service.sync_now().await.unwrap();
        assert_eq!(service.library_sync_cached(), Some(true));
        let pushes = MemoryRelay::count(&relay.pushes);
        // Every sync asks once, one that only pulls too (round 4): what it
        // pulls is applied only if served at the revision it read.
        let checks = MemoryRelay::count(&relay.checks);
        service.sync_now().await.unwrap();
        assert_eq!(MemoryRelay::count(&relay.checks), checks + 1);

        relay.set_off(true);
        add_folder(&service, "fmt", "v1").await;
        let status = service.sync_now().await.unwrap();
        assert_eq!(status.state, SkillSyncState::Off);
        assert_eq!(MemoryRelay::count(&relay.pushes), pushes, "no bundle sent");
    }

    // The notice that turns sync off says so at once and stops the next
    // sync from sending anything.
    #[tokio::test]
    async fn the_off_notice_stops_sync_at_once() {
        let relay = Arc::new(MemoryRelay::default());
        let (_data, _home, service) =
            synced_service(Arc::clone(&relay) as Arc<dyn crate::SkillSyncApi>).await;
        service.sync_now().await.unwrap();
        let pushes = MemoryRelay::count(&relay.pushes);
        let revision = relay.set_off(true);
        service.library_sync_changed("", false, revision);
        assert_eq!(service.sync_status().state, SkillSyncState::Off);
        add_folder(&service, "lint", "v1").await;
        service.sync_now().await.unwrap();
        assert_eq!(MemoryRelay::count(&relay.pushes), pushes);
    }

    /// Two machines on one relay, with `lint` on both.
    async fn two_machines() -> (
        Arc<MemoryRelay>,
        [(tempfile::TempDir, tempfile::TempDir, Arc<SkillsService>); 2],
        SkillRecord,
    ) {
        let relay = Arc::new(MemoryRelay::default());
        let a = synced_service(Arc::clone(&relay) as Arc<dyn crate::SkillSyncApi>).await;
        let b = synced_service(Arc::clone(&relay) as Arc<dyn crate::SkillSyncApi>).await;
        let record = add_folder(&a.2, "lint", "v1").await;
        a.2.sync_now().await.unwrap();
        b.2.sync_now().await.unwrap();
        (relay, [a, b], record)
    }

    /// Runs one sync on `service` whose pull is held while `during` runs.
    async fn sync_with_paused_pull<F: std::future::Future<Output = ()>>(
        relay: &MemoryRelay,
        service: &Arc<SkillsService>,
        during: F,
    ) {
        relay
            .pause_pull
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let syncing = tokio::spawn({
            let service = Arc::clone(service);
            async move { service.sync_now().await }
        });
        relay.entered.notified().await;
        during.await;
        relay.release.notify_one();
        let status = syncing.await.unwrap().unwrap();
        assert_eq!(status.state, SkillSyncState::Synced, "{status:?}");
    }

    // Content arrives while the person switches the skill off here: the
    // switch is not marked as sent with the pulled content, so the next
    // sync takes it to the other machine.
    #[tokio::test]
    async fn a_switch_during_a_content_pull_is_still_pushed() {
        let (relay, [(_da, _ha, a), (_db, _hb, b)], record) = two_machines().await;
        let v2 = bundle_with("lint", "v2 from A");
        let current = a.registry.get(&record.id).await.unwrap();
        a.registry
            .update(
                &record.id,
                current.revision,
                &v2,
                &current.source,
                Utc::now(),
            )
            .await
            .unwrap();
        a.sync_now().await.unwrap();

        sync_with_paused_pull(&relay, &b, async {
            b.set_on(&record.id, false).await.unwrap();
        })
        .await;
        assert_eq!(
            b.registry.get(&record.id).await.unwrap().version,
            v2.version()
        );

        b.sync_now().await.unwrap();
        a.sync_now().await.unwrap();
        let choice = a.registry.enablement(&record.id).await.unwrap();
        assert!(
            choice.is_some_and(|choice| choice.harnesses.values().all(|choice| !choice.on)),
            "A follows B's switch"
        );
        let rows = rows_of(&a, &record.id).await;
        assert!(!rows.is_empty() && rows.values().all(|on| !*on), "{rows:?}");
    }

    // An on/off choice arrives while the person edits the skill here: the
    // edit is not marked as sent with the pulled choice (and is no
    // conflict), so the next sync takes it to the other machine.
    #[tokio::test]
    async fn an_edit_during_an_on_off_pull_is_still_pushed() {
        let (relay, [(_da, _ha, a), (_db, _hb, b)], record) = two_machines().await;
        b.set_on(&record.id, false).await.unwrap();
        b.sync_now().await.unwrap();

        let v2 = bundle_with("lint", "v2 from A");
        sync_with_paused_pull(&relay, &a, async {
            let current = a.registry.get(&record.id).await.unwrap();
            a.registry
                .update(
                    &record.id,
                    current.revision,
                    &v2,
                    &current.source,
                    Utc::now(),
                )
                .await
                .unwrap();
        })
        .await;
        assert!(rows_of(&a, &record.id).await.values().all(|on| !*on));
        assert!(a.registry.conflicts().await.unwrap().is_empty());

        a.sync_now().await.unwrap();
        b.sync_now().await.unwrap();
        assert_eq!(
            b.registry.get(&record.id).await.unwrap().version,
            v2.version()
        );
    }

    // GPT round 5 P1 (ADR-135 rule 3): a daemon from before sync state
    // named its session kept a cursor (50 here) from account A. After the
    // update, account B is signed in before it ever syncs. That cursor is
    // not B's: it is dropped, and B's first sync pulls everything B has,
    // entries 1-50 included, content and on/off choices alike. (It used to
    // be adopted by whichever account synced first, and B's first 50
    // entries were never applied.)
    #[tokio::test]
    async fn an_update_drops_sync_state_that_names_no_session() {
        let b = Arc::new(MemoryRelay::default());
        let (_do, _ho, other) =
            synced_service(Arc::clone(&b) as Arc<dyn crate::SkillSyncApi>).await;
        let fmt = add_folder(&other, "fmt", "v1").await;
        other.set_on(&fmt.id, false).await.unwrap();
        other.sync_now().await.unwrap();
        b.seq.store(50, std::sync::atomic::Ordering::SeqCst);

        // What the daemon before the update left: a cursor at 50, what it
        // pushed, and no session.
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        {
            let legacy = crate::store::Registry::open(data.path()).await.unwrap();
            legacy.set_state("sync_etag", "50").await.unwrap();
            legacy
                .set_state(crate::SYNC_PUSHED_KEY, "pushed-to-a")
                .await
                .unwrap();
            assert_eq!(legacy.state(crate::SYNC_SESSION_KEY).await.unwrap(), None);
        }
        let updated = SkillsService::with_layouts(
            data.path(),
            HostId::new("host_test"),
            layouts(home.path()),
            Some(Arc::clone(&b) as Arc<dyn crate::SkillSyncApi>),
        )
        .await
        .unwrap();
        assert_eq!(updated.registry.state("sync_etag").await.unwrap(), None);

        assert_eq!(
            updated.sync_now().await.unwrap().state,
            SkillSyncState::Synced
        );
        let pulled = updated
            .registry
            .find_by_name("fmt")
            .await
            .unwrap()
            .expect("B's entries before the old cursor are applied");
        assert!(rows_of(&updated, &pulled.id).await.values().all(|on| !*on));
    }

    // A synced update that only makes a script executable reaches a
    // folder nobody changed, and the folder is recorded at the new version
    // only once it really is.
    #[tokio::test]
    async fn a_mode_only_update_reaches_an_unchanged_folder() {
        use std::os::unix::fs::PermissionsExt as _;
        let api = Arc::new(CountingApi::default());
        let home = home_with(Arc::clone(&api) as Arc<dyn crate::SkillSyncApi>).await;
        home.npx_install("unslop", "v1");
        std::fs::write(home.shared("unslop").join("run.sh"), "echo hi\n").unwrap();
        home.rescan().await;
        let record = home.skill("unslop").await;

        let source = tempfile::tempdir().unwrap();
        let dir = source.path().join("unslop");
        write_skill(&dir, "unslop", "v1");
        std::fs::write(dir.join("run.sh"), "echo hi\n").unwrap();
        std::fs::set_permissions(dir.join("run.sh"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        let executable = model::read_bundle(&dir).unwrap();
        assert_ne!(executable.version(), record.version);
        let mut entry = newer(&record, "unused");
        entry.version = executable.version();
        entry.manifest = executable.manifest.clone();
        entry.files = executable.wire_files();
        api.to_pull.lock().unwrap().push(entry);
        home.service.sync_now().await.unwrap();

        let mode = std::fs::metadata(home.shared("unslop").join("run.sh"))
            .unwrap()
            .permissions()
            .mode();
        assert_ne!(mode & 0o111, 0, "the script is executable now");
        let seen = home
            .service
            .registry
            .folders_seen(&home.service.machine_id)
            .await
            .unwrap();
        let key = path_key(&home.shared("unslop"));
        assert_eq!(
            seen.get(&key).map(|(_, version)| version.as_str()),
            Some(executable.version().as_str())
        );
    }

    // ------------------------------------------------------------------
    // ADR-135 round 2: no request once the switch moved, choices wait for a
    // relay that stores them, only what the person switched is shared, a
    // returning harness follows the shared choice, and a platform without
    // the executable bit reads rein's copies as their version.
    // ------------------------------------------------------------------

    /// Waits (yielding to the sync task) until `ready` holds.
    async fn until(ready: impl Fn() -> bool) {
        for _ in 0..5000 {
            if ready() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        panic!("timed out");
    }

    /// A machine on `relay` without the harnesses in `missing`.
    async fn machine_without(
        relay: &Arc<MemoryRelay>,
        data: &Path,
        home: &Path,
        missing: &[HarnessKind],
    ) -> Arc<SkillsService> {
        let mut layouts = layouts(home);
        for layout in &mut layouts {
            if missing.contains(&layout.harness) {
                layout.detected = false;
            }
        }
        Arc::new(
            SkillsService::with_layouts(
                data,
                HostId::new("host_test"),
                layouts,
                Some(Arc::clone(relay) as Arc<dyn crate::SkillSyncApi>),
            )
            .await
            .unwrap(),
        )
    }

    // The first sync asked connect (on), then waited for the folders; the
    // off notice landed meanwhile. Nothing goes out.
    #[tokio::test]
    async fn an_off_notice_while_the_first_sync_prepares_sends_nothing() {
        let relay = Arc::new(MemoryRelay::default());
        let (_data, _home, service) =
            synced_service(Arc::clone(&relay) as Arc<dyn crate::SkillSyncApi>).await;
        add_folder(&service, "lint", "v1").await;
        assert_eq!(service.library_sync_cached(), None);
        let folders = service.fs.lock().await;
        let syncing = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.sync_now().await }
        });
        until(|| MemoryRelay::count(&relay.checks) == 1).await;
        // The notice of an off connect does not answer yet (its reads
        // still say on, at the older revision).
        service.library_sync_changed("", false, Some(relay.current_revision() + 1));
        drop(folders);
        let status = syncing.await.unwrap().unwrap();
        assert_eq!(status.state, SkillSyncState::Off);
        assert_eq!(MemoryRelay::count(&relay.pushes), 0, "nothing pushed");
        assert_eq!(MemoryRelay::count(&relay.pulls), 0, "nothing pulled");
        assert_eq!(service.library_sync_cached(), Some(false));
    }

    // Known on, a push waiting for the folders, and the off notice lands
    // while connect, asked once more, still answers on: the notice wins.
    #[tokio::test]
    async fn an_off_notice_while_a_push_prepares_sends_nothing() {
        let relay = Arc::new(MemoryRelay::default());
        let (_data, _home, service) =
            synced_service(Arc::clone(&relay) as Arc<dyn crate::SkillSyncApi>).await;
        add_folder(&service, "lint", "v1").await;
        service.sync_now().await.unwrap();
        assert_eq!(service.library_sync_cached(), Some(true));
        add_folder(&service, "fmt", "v1").await;
        let (pushes, pulls) = (
            MemoryRelay::count(&relay.pushes),
            MemoryRelay::count(&relay.pulls),
        );
        let folders = service.fs.lock().await;
        let syncing = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.sync_now().await }
        });
        until(|| service.sync_status().state == SkillSyncState::Syncing).await;
        service.library_sync_changed("", false, Some(relay.current_revision() + 1));
        drop(folders);
        let status = syncing.await.unwrap().unwrap();
        assert_eq!(status.state, SkillSyncState::Off);
        assert_eq!(MemoryRelay::count(&relay.pushes), pushes, "no bundle sent");
        assert_eq!(MemoryRelay::count(&relay.pulls), pulls, "nothing pulled");
        assert_eq!(
            service.library_sync_cached(),
            Some(false),
            "connect's older answer does not undo the notice"
        );
    }

    // ------------------------------------------------------------------
    // ADR-135 round 3: connect decides the switch (read before every push,
    // the push carries its revision), notices carry revisions, a pull is
    // applied only while the switch has not moved, choices merge harness by
    // harness, and an edit picked up while placing a pull goes out at once.
    // ------------------------------------------------------------------

    // GPT round 3 P0: the first sync read the switch on, then waited for
    // the folders; the switch went off meanwhile and the notice never came
    // (the relay socket was down). The read right before the push sees it.
    #[tokio::test]
    async fn an_off_missed_during_the_folder_wait_stops_the_first_push() {
        let relay = Arc::new(MemoryRelay::default());
        let (_data, _home, service) =
            synced_service(Arc::clone(&relay) as Arc<dyn crate::SkillSyncApi>).await;
        add_folder(&service, "lint", "v1").await;
        assert_eq!(service.library_sync_cached(), None);
        let folders = service.fs.lock().await;
        let syncing = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.sync_now().await }
        });
        until(|| MemoryRelay::count(&relay.checks) == 1).await;
        // Off on rein-connect, and no notice.
        relay.set_off(true);
        drop(folders);
        let status = syncing.await.unwrap().unwrap();
        assert_eq!(status.state, SkillSyncState::Off);
        assert_eq!(MemoryRelay::count(&relay.pushes), 0, "no bundle sent");
        assert_eq!(MemoryRelay::count(&relay.checks), 2, "asked again");
    }

    // The off lands after the daemon's read said on and before its push:
    // the push carries the revision it read, so connect stores nothing.
    #[tokio::test]
    async fn an_off_between_the_read_and_the_push_stores_nothing() {
        let relay = Arc::new(MemoryRelay::default());
        let (_data, _home, service) =
            synced_service(Arc::clone(&relay) as Arc<dyn crate::SkillSyncApi>).await;
        add_folder(&service, "lint", "v1").await;
        service.sync_now().await.unwrap();
        add_folder(&service, "fmt", "v1").await;
        relay
            .off_after_read
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let status = service.sync_now().await.unwrap();
        assert_eq!(status.state, SkillSyncState::Off);
        let stored_fmt = relay
            .rows
            .lock()
            .unwrap()
            .values()
            .any(|(entry, _)| entry.name == "fmt");
        assert!(!stored_fmt, "the refused push stored nothing");
        assert_eq!(service.library_sync_cached(), Some(false));
    }

    // GPT round 3 P1: switch notices can overtake each other. An older
    // revision than the daemon knows changes nothing.
    #[tokio::test]
    async fn an_older_switch_notice_is_ignored() {
        let relay = Arc::new(MemoryRelay::default());
        let (_data, _home, service) =
            synced_service(Arc::clone(&relay) as Arc<dyn crate::SkillSyncApi>).await;
        service.library_sync_changed("", true, Some(3));
        service.library_sync_changed("", false, Some(2));
        assert_eq!(service.library_sync_cached(), Some(true));
        assert_ne!(service.sync_status().state, SkillSyncState::Off);
        service.library_sync_changed("", false, Some(4));
        assert_eq!(service.library_sync_cached(), Some(false));
        assert_eq!(service.sync_status().state, SkillSyncState::Off);
        // A read connect answered before that write does not undo it.
        service.library_sync_view().accept(crate::LibrarySwitch {
            on: true,
            revision: Some(3),
        });
        assert_eq!(service.library_sync_cached(), Some(false));
    }

    // GPT round 3 P1 / DeepSeek round 3 P2: the switch goes off while a
    // pull is out. Its answer is not applied, the cursor stays, and the
    // sync ends saying Off, not Synced.
    #[tokio::test]
    async fn a_pull_out_when_the_switch_goes_off_is_not_applied() {
        let (relay, [(_da, _ha, a), (_db, _hb, b)], record) = two_machines().await;
        a.set_on(&record.id, false).await.unwrap();
        a.sync_now().await.unwrap();
        let cursor = b.registry.state("sync_etag").await.unwrap();
        relay
            .pause_pull
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let syncing = tokio::spawn({
            let b = Arc::clone(&b);
            async move { b.sync_now().await }
        });
        relay.entered.notified().await;
        // Stored and announced while the pull's answer is on its way.
        let revision = relay.set_off(true);
        b.library_sync_changed("", false, revision);
        relay.set_off(false);
        relay.off.store(false, std::sync::atomic::Ordering::SeqCst);
        relay.release.notify_one();
        let status = syncing.await.unwrap().unwrap();
        assert_eq!(status.state, SkillSyncState::Off);
        assert_eq!(b.sync_status().state, SkillSyncState::Off);
        assert!(
            rows_of(&b, &record.id).await.values().all(|on| *on),
            "A's switch was not applied"
        );
        assert_eq!(b.registry.state("sync_etag").await.unwrap(), cursor);
    }

    // GPT + DeepSeek round 4 P1: as above, but no notice ever arrives (the
    // relay socket is down). The pull is served under the switch as it is
    // when the entries are read, so it is refused; nothing is applied, the
    // cursor stays, and the sync ends Off.
    #[tokio::test]
    async fn a_pull_out_when_the_switch_goes_off_unannounced_is_not_applied() {
        let (relay, [(_da, _ha, a), (_db, _hb, b)], record) = two_machines().await;
        a.set_on(&record.id, false).await.unwrap();
        a.sync_now().await.unwrap();
        let cursor = b.registry.state("sync_etag").await.unwrap();
        relay
            .pause_pull
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let syncing = tokio::spawn({
            let b = Arc::clone(&b);
            async move { b.sync_now().await }
        });
        relay.entered.notified().await;
        relay.set_off(true);
        relay.release.notify_one();
        let status = syncing.await.unwrap().unwrap();
        assert_eq!(status.state, SkillSyncState::Off);
        assert_eq!(b.sync_status().state, SkillSyncState::Off);
        assert!(
            rows_of(&b, &record.id).await.values().all(|on| *on),
            "A's switch was not applied"
        );
        assert_eq!(b.registry.state("sync_etag").await.unwrap(), cursor);
    }

    // GPT + DeepSeek round 4 P1: the switch goes off and on again while a
    // pull is out, and no notice arrives. The answer is served under a
    // newer revision than the one this sync read, so it is dropped (the
    // cursor stays) and the next sync, at the new revision, applies it.
    //
    // DeepSeek round 5 P2: B pushed in that same sync. The push was stored
    // at the revision B read, so it is recorded although the pull was
    // dropped, and the next sync does not send it again.
    #[tokio::test]
    async fn a_pull_served_under_another_switch_revision_is_not_applied() {
        let (relay, [(_da, _ha, a), (_db, _hb, b)], record) = two_machines().await;
        a.set_on(&record.id, false).await.unwrap();
        a.sync_now().await.unwrap();
        let cursor = b.registry.state("sync_etag").await.unwrap();
        let deploy = add_folder(&b, "deploy", "v1").await;
        relay
            .pause_pull
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let syncing = tokio::spawn({
            let b = Arc::clone(&b);
            async move { b.sync_now().await }
        });
        relay.entered.notified().await;
        relay.set_off(true);
        let now = relay.set_off(false);
        relay.release.notify_one();
        let status = syncing.await.unwrap().unwrap();
        assert_ne!(status.state, SkillSyncState::Off, "the switch is on");
        assert!(
            rows_of(&b, &record.id).await.values().all(|on| *on),
            "an answer from another revision is not applied"
        );
        assert_eq!(b.registry.state("sync_etag").await.unwrap(), cursor);
        assert_eq!(b.library_sync_view().revision, now, "ends as it now is");
        assert!(relay.rows.lock().unwrap().contains_key(&deploy.id));
        let pushes = MemoryRelay::count(&relay.pushes);
        // The next sync runs at the new revision and applies it, and has
        // nothing to push.
        let status = b.sync_now().await.unwrap();
        assert_eq!(status.state, SkillSyncState::Synced);
        assert!(rows_of(&b, &record.id).await.values().all(|on| !*on));
        assert_eq!(MemoryRelay::count(&relay.pushes), pushes, "sent once");
    }

    /// How the switch moves after the relay accepted a sync's push.
    #[derive(Clone, Copy, Debug)]
    enum AfterPush {
        /// An Off notice lands before the pull goes out.
        NoticeBeforePull,
        /// An Off notice lands while the pull is out, which connect refuses.
        NoticeDuringPull,
        /// Off with no notice: connect refuses the pull.
        RefusedWithoutNotice,
        /// Off and on again, both announced, while the pull is out.
        OffAndOnDuringPull,
    }

    // GPT round 6 P2 (sync.rs:511) / DeepSeek round 6 P2 (lib.rs:1456,
    // :1546): only a pull served under another revision recorded the push
    // that went out before it. Every other way the pull stopped (a notice
    // before or during it, connect refusing it as off) left the accepted
    // push unrecorded, so turning sync back on sent it all again. Now any
    // stopped pull records the push, and the cursor stays.
    #[tokio::test]
    async fn a_push_the_relay_accepted_is_recorded_however_the_pull_stops() {
        for case in [
            AfterPush::NoticeBeforePull,
            AfterPush::NoticeDuringPull,
            AfterPush::RefusedWithoutNotice,
            AfterPush::OffAndOnDuringPull,
        ] {
            let relay = Arc::new(MemoryRelay::default());
            let (_data, _home, service) =
                synced_service(Arc::clone(&relay) as Arc<dyn crate::SkillSyncApi>).await;
            let deploy = add_folder(&service, "deploy", "v1").await;
            let cursor = service.registry.state("sync_etag").await.unwrap();
            match case {
                AfterPush::NoticeBeforePull => {
                    let weak = Arc::downgrade(&service);
                    *relay.after_push.lock().unwrap() = Some(Box::new(move |relay| {
                        let revision = relay.set_off(true);
                        if let Some(service) = weak.upgrade() {
                            service.library_sync_changed("", false, revision);
                        }
                    }));
                }
                _ => relay
                    .pause_pull
                    .store(true, std::sync::atomic::Ordering::SeqCst),
            }
            let syncing = tokio::spawn({
                let service = Arc::clone(&service);
                async move { service.sync_now().await }
            });
            if !matches!(case, AfterPush::NoticeBeforePull) {
                relay.entered.notified().await;
                let off = relay.set_off(true);
                match case {
                    AfterPush::NoticeDuringPull => service.library_sync_changed("", false, off),
                    AfterPush::OffAndOnDuringPull => {
                        service.library_sync_changed("", false, off);
                        let on = relay.set_off(false);
                        service.library_sync_changed("", true, on);
                    }
                    _ => {}
                }
                relay.release.notify_one();
            }
            let status = syncing.await.unwrap().unwrap();
            assert_ne!(status.state, SkillSyncState::Synced, "{case:?}");
            assert!(
                relay.rows.lock().unwrap().contains_key(&deploy.id),
                "{case:?}: the relay accepted the push"
            );
            assert_eq!(
                service.registry.state("sync_etag").await.unwrap(),
                cursor,
                "{case:?}: the cursor stays"
            );
            assert_eq!(MemoryRelay::count(&relay.pushes), 1, "{case:?}");

            if relay.off.load(std::sync::atomic::Ordering::SeqCst) {
                let on = relay.set_off(false);
                service.library_sync_changed("", true, on);
            }
            let status = service.sync_now().await.unwrap();
            assert_eq!(status.state, SkillSyncState::Synced, "{case:?}");
            assert_eq!(
                MemoryRelay::count(&relay.pushes),
                1,
                "{case:?}: sent once, not again after sync came back on"
            );
        }
    }

    /// One machine's Connect session that signs out of one account and into
    /// another while the service runs (`reind logout`, `reind login`). Each
    /// account has its own relay.
    struct TwoAccounts {
        a: Arc<MemoryRelay>,
        b: Arc<MemoryRelay>,
        on_b: std::sync::atomic::AtomicBool,
        signed_out: std::sync::atomic::AtomicBool,
    }

    impl TwoAccounts {
        fn new(a: &Arc<MemoryRelay>, b: &Arc<MemoryRelay>) -> Arc<Self> {
            Arc::new(Self {
                a: Arc::clone(a),
                b: Arc::clone(b),
                on_b: std::sync::atomic::AtomicBool::new(false),
                signed_out: std::sync::atomic::AtomicBool::new(false),
            })
        }
        fn sign_in_to_b(&self) {
            self.on_b.store(true, std::sync::atomic::Ordering::SeqCst);
            self.signed_out
                .store(false, std::sync::atomic::Ordering::SeqCst);
        }
        fn sign_out(&self) {
            self.signed_out
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
        /// The relay of `session`, as the daemon's connect client sends:
        /// only while that session is the one signed in.
        fn relay_of(&self, session: &str) -> Result<&MemoryRelay, SkillError> {
            use crate::SkillSyncApi as _;
            if self.session().as_deref() != Some(session) {
                return Err(SkillError::SessionChanged);
            }
            Ok(if session == "user-b" {
                &self.b
            } else {
                &self.a
            })
        }
    }

    #[async_trait::async_trait]
    impl crate::SkillSyncApi for TwoAccounts {
        async fn push(
            &self,
            session: &str,
            request: rein_protocol::SkillSyncPush,
            revision: Option<i64>,
        ) -> Result<rein_protocol::SkillSyncPushResponse, SkillError> {
            self.relay_of(session)?
                .push(session, request, revision)
                .await
        }
        async fn pull(
            &self,
            session: &str,
            request: rein_protocol::SkillSyncPull,
        ) -> Result<rein_protocol::SkillSyncPullResponse, SkillError> {
            self.relay_of(session)?.pull(session, request).await
        }
        async fn library_sync(&self, session: &str) -> Result<crate::LibrarySwitch, SkillError> {
            self.relay_of(session)?.library_sync(session).await
        }
        fn session(&self) -> Option<String> {
            if self.signed_out.load(std::sync::atomic::Ordering::SeqCst) {
                return None;
            }
            Some(if self.on_b.load(std::sync::atomic::Ordering::SeqCst) {
                "user-b".to_owned()
            } else {
                "user-a".to_owned()
            })
        }
    }

    // GPT + DeepSeek round 4 P1 (and DeepSeek's PRE-EXISTING cursor note):
    // account A is off at revision 7; the machine signs out and into
    // account B, on at revision 0. B's answers are not hidden behind A's
    // revision, and B is synced from its own beginning: everything here is
    // pushed to it, and everything it has is pulled, whatever A's cursor
    // was.
    #[tokio::test]
    async fn another_account_syncs_from_its_own_beginning() {
        use crate::SkillSyncApi as _;
        let a = Arc::new(MemoryRelay::default());
        let b = Arc::new(MemoryRelay::default());
        // B already holds a skill from another machine of that account.
        let (_do, _ho, other) =
            synced_service(Arc::clone(&b) as Arc<dyn crate::SkillSyncApi>).await;
        add_folder(&other, "fmt", "v1").await;
        other.sync_now().await.unwrap();

        let api = TwoAccounts::new(&a, &b);
        let (_data, _home, service) =
            synced_service(Arc::clone(&api) as Arc<dyn crate::SkillSyncApi>).await;
        let lint = add_folder(&service, "lint", "v1").await;
        add_folder(&service, "deploy", "v1").await;
        assert_eq!(
            service.sync_now().await.unwrap().state,
            SkillSyncState::Synced
        );
        assert!(
            service
                .registry
                .state("sync_etag")
                .await
                .unwrap()
                .is_some_and(|cursor| cursor.parse::<i64>().unwrap() > 1),
            "A's cursor is past B's only entry"
        );
        for _ in 0..6 {
            a.set_off(false);
        }
        let revision = a.set_off(true);
        assert_eq!(revision, Some(7));
        service.library_sync_changed("user-a", false, revision);
        assert_eq!(service.sync_status().state, SkillSyncState::Off);

        api.sign_in_to_b();
        assert_eq!(b.library_sync("").await.unwrap().revision, Some(0));
        let status = service.sync_now().await.unwrap();
        assert_eq!(status.state, SkillSyncState::Synced);
        assert_eq!(service.library_sync_cached(), Some(true));
        assert!(
            b.rows.lock().unwrap().contains_key(&lint.id),
            "this machine's skills went out to B"
        );
        assert!(
            service
                .registry
                .find_by_name("fmt")
                .await
                .unwrap()
                .is_some(),
            "B was pulled from its beginning"
        );
    }

    // GPT + DeepSeek round 4 P1: a pull from account A is out when the
    // machine signs in to account B. A's answer is not applied, the cursor
    // stays, and the status does not say Off (B's switch is not known yet).
    #[tokio::test]
    async fn an_answer_for_an_account_signed_out_of_is_not_applied() {
        let a = Arc::new(MemoryRelay::default());
        let b = Arc::new(MemoryRelay::default());
        let api = TwoAccounts::new(&a, &b);
        let (_data, _home, service) =
            synced_service(Arc::clone(&api) as Arc<dyn crate::SkillSyncApi>).await;
        service.sync_now().await.unwrap();
        let cursor = service.registry.state("sync_etag").await.unwrap();
        let (_do, _ho, other) =
            synced_service(Arc::clone(&a) as Arc<dyn crate::SkillSyncApi>).await;
        add_folder(&other, "fmt", "v1").await;
        other.sync_now().await.unwrap();

        a.pause_pull
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let syncing = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.sync_now().await }
        });
        a.entered.notified().await;
        api.sign_in_to_b();
        a.release.notify_one();
        let status = syncing.await.unwrap().unwrap();
        assert_ne!(status.state, SkillSyncState::Off);
        assert!(
            service
                .registry
                .find_by_name("fmt")
                .await
                .unwrap()
                .is_none(),
            "A's answer is not applied once B is signed in"
        );
        assert_eq!(service.registry.state("sync_etag").await.unwrap(), cursor);
        // The sync loop then starts sync over for B.
        service.follow_session().await.unwrap();
        assert_eq!(service.registry.state("sync_etag").await.unwrap(), None);
    }

    // ADR-135 rule 2: an account change is a hard reset of skill sync.
    // Signing out clears everything kept for the session (the cursor, what
    // was pushed, what the relay stores, the switch and its revision), so
    // nothing of it can be mixed up with the next account's: B's switch
    // notice, at revision 0 after A's 3, counts at once, before B's first
    // sync, and one still coming over A's old socket does not.
    #[tokio::test]
    async fn a_sign_out_starts_skill_sync_over() {
        let a = Arc::new(MemoryRelay::default());
        let b = Arc::new(MemoryRelay::default());
        let api = TwoAccounts::new(&a, &b);
        let (_data, _home, service) =
            synced_service(Arc::clone(&api) as Arc<dyn crate::SkillSyncApi>).await;
        add_folder(&service, "lint", "v1").await;
        assert_eq!(
            service.sync_now().await.unwrap().state,
            SkillSyncState::Synced
        );
        a.set_off(false);
        a.set_off(false);
        let revision = a.set_off(false);
        service.library_sync_changed("user-a", true, revision);
        assert_eq!(service.library_sync_view().revision, Some(3));
        for key in ["sync_etag", "sync_last", crate::SYNC_PUSHED_KEY] {
            assert!(
                service.registry.state(key).await.unwrap().is_some(),
                "{key}"
            );
        }

        api.sign_out();
        service.follow_session().await.unwrap();
        for key in crate::SESSION_SYNC_KEYS
            .iter()
            .chain(std::iter::once(&crate::SYNC_SESSION_KEY))
        {
            assert_eq!(service.registry.state(key).await.unwrap(), None, "{key}");
        }
        assert_eq!(service.library_sync_cached(), None);
        assert_eq!(service.library_sync_view().revision, None);
        assert_eq!(service.sync_status().state, SkillSyncState::SignedOut);
        assert_eq!(service.sync_status().last_sync, None);

        api.sign_in_to_b();
        service.follow_session().await.unwrap();
        assert_eq!(service.sync_status().state, SkillSyncState::Idle);
        service.library_sync_changed("user-b", false, Some(0));
        assert_eq!(
            service.library_sync_cached(),
            Some(false),
            "B's notice counts"
        );
        service.library_sync_changed("user-a", true, Some(9));
        assert_eq!(service.library_sync_cached(), Some(false), "A's does not");
    }

    // GPT round 6 P1: a switch notice checked its session and took the
    // revision under two holds of the view lock. A's Off notice at revision
    // 7 passed its check, the loop started over for B, and then the notice
    // filed A's revision 7 as B's: B's own revision 0 was older, so B's
    // sync stayed Off. The check, the revision and the Off status are now
    // one hold of the lock the start-over takes too.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_notice_from_the_last_session_never_lands_in_the_next() {
        let a = Arc::new(MemoryRelay::default());
        let b = Arc::new(MemoryRelay::default());
        let api = TwoAccounts::new(&a, &b);
        let (_data, _home, service) =
            synced_service(Arc::clone(&api) as Arc<dyn crate::SkillSyncApi>).await;
        assert_eq!(
            service.sync_now().await.unwrap().state,
            SkillSyncState::Synced
        );
        for _ in 0..6 {
            a.set_off(false);
        }
        let revision = a.set_off(true);
        assert_eq!(revision, Some(7));

        // A's Off notice stops right after its session check until the
        // start-over below is done, or for 300 ms if it can't get done.
        let (checked_tx, checked_rx) = std::sync::mpsc::channel::<()>();
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        let go_rx = std::sync::Mutex::new(go_rx);
        *service.notice_checked.lock().unwrap() = Some(Arc::new(move || {
            let _ = checked_tx.send(());
            let _ = go_rx
                .lock()
                .unwrap()
                .recv_timeout(std::time::Duration::from_millis(300));
        }));
        let notice = {
            let service = Arc::clone(&service);
            tokio::task::spawn_blocking(move || {
                service.library_sync_changed("user-a", false, revision);
            })
        };
        tokio::task::spawn_blocking(move || checked_rx.recv().unwrap())
            .await
            .unwrap();
        api.sign_in_to_b();
        service.follow_session().await.unwrap();
        let _ = go_tx.send(());
        notice.await.unwrap();
        *service.notice_checked.lock().unwrap() = None;

        {
            let view = service.library_sync_view();
            assert_eq!(view.session.as_deref(), Some("user-b"));
            assert_eq!((view.on, view.revision), (None, None), "B's view is B's");
        }
        assert_eq!(service.sync_status().state, SkillSyncState::Idle);
        assert_eq!(
            service.sync_now().await.unwrap().state,
            SkillSyncState::Synced,
            "B syncs"
        );
        assert_eq!(service.library_sync_cached(), Some(true));
    }

    // DeepSeek round 3 P2: the Off notice lands after the sync's last look
    // at the switch, while it still says Syncing. Off shows at once, and
    // the "Synced" the sync then publishes does not replace it.
    #[tokio::test]
    async fn an_off_after_the_last_check_still_ends_off() {
        let relay = Arc::new(MemoryRelay::default());
        let (_data, _home, service) =
            synced_service(Arc::clone(&relay) as Arc<dyn crate::SkillSyncApi>).await;
        let synced = service.sync_now().await.unwrap();
        assert_eq!(synced.state, SkillSyncState::Synced);
        // As `sync_now` leaves it while a cycle runs.
        service.set_status(SkillSyncStatus {
            state: SkillSyncState::Syncing,
            ..synced.clone()
        });
        let revision = relay.set_off(true);
        service.library_sync_changed("", false, revision);
        assert_eq!(service.sync_status().state, SkillSyncState::Off);
        // The cycle ended Synced before the notice: what it publishes now.
        let published = service.publish_sync_outcome(synced);
        assert_eq!(published.state, SkillSyncState::Off);
        assert_eq!(service.sync_status().state, SkillSyncState::Off);
    }

    // GPT round 3 P1: two machines switch different harnesses of one skill
    // at once. Both changes survive, on the relay and on a third machine.
    #[tokio::test]
    async fn switches_of_different_harnesses_from_two_machines_both_survive() {
        let (relay, [(_da, _ha, a), (_db, _hb, b)], record) = two_machines().await;
        let (_dc, _hc, c) =
            synced_service(Arc::clone(&relay) as Arc<dyn crate::SkillSyncApi>).await;
        c.sync_now().await.unwrap();
        // Neither has seen the other's change when it pushes.
        a.set_enabled(&record.id, HarnessKind::Codex, false)
            .await
            .unwrap();
        b.set_enabled(&record.id, HarnessKind::ClaudeCode, false)
            .await
            .unwrap();
        a.sync_now().await.unwrap();
        b.sync_now().await.unwrap();
        a.sync_now().await.unwrap();
        c.sync_now().await.unwrap();
        for (machine, service) in [("A", &a), ("B", &b), ("C", &c)] {
            let rows = rows_of(service, &record.id).await;
            assert_eq!(
                rows.get(&HarnessKind::Codex),
                Some(&false),
                "{machine}: {rows:?}"
            );
            assert_eq!(
                rows.get(&HarnessKind::ClaudeCode),
                Some(&false),
                "{machine}: {rows:?}"
            );
        }
        // The relay holds both choices, each with its own time.
        let choice = relay.rows.lock().unwrap()[&record.id]
            .0
            .enabled
            .clone()
            .unwrap();
        assert_eq!(choice.on_for("codex"), Some(false));
        assert_eq!(choice.on_for("claude-code"), Some(false));
        // And it settles: nothing more goes back and forth.
        let seq = relay.seq.load(std::sync::atomic::Ordering::SeqCst);
        for service in [&a, &b, &c] {
            service.sync_now().await.unwrap();
        }
        assert_eq!(relay.seq.load(std::sync::atomic::Ordering::SeqCst), seq);
    }

    // GPT round 3 P1: placing a pulled on/off choice picks up a hand edit
    // of that skill. The edit was not sent, so a sync is woken for it at
    // once rather than on the five-minute timer, and the next sync sends it.
    #[tokio::test]
    async fn an_edit_picked_up_while_placing_a_pull_wakes_a_sync() {
        let (relay, [(_da, _ha, a), (_db, home_b, b)], record) = two_machines().await;
        a.set_enabled(&record.id, HarnessKind::ClaudeCode, false)
            .await
            .unwrap();
        a.sync_now().await.unwrap();
        // Edited by hand on B; no scan has run since.
        write_skill(
            &home_b.path().join(".agents/skills/lint"),
            "lint",
            "edited on B",
        );
        // Drop any wake from before this sync.
        let _ = tokio::time::timeout(std::time::Duration::from_millis(10), b.sync_wake.notified())
            .await;
        b.sync_now().await.unwrap();
        assert_ne!(
            b.registry.get(&record.id).await.unwrap().version,
            record.version,
            "placing the pull picked up the edit"
        );
        tokio::time::timeout(
            std::time::Duration::from_millis(100),
            b.sync_wake.notified(),
        )
        .await
        .expect("no sync was woken for the edit");
        assert!(b.unsent().await.unwrap());
        let pushes = MemoryRelay::count(&relay.pushes);
        b.sync_now().await.unwrap();
        assert_eq!(MemoryRelay::count(&relay.pushes), pushes + 1, "sent");
        assert!(!b.unsent().await.unwrap());
    }

    // A relay from before on/off sync drops the choices: they are not
    // marked sent (and not sent again and again), and they reach the other
    // machine once the relay stores them.
    #[tokio::test]
    async fn choices_a_relay_dropped_go_out_once_it_stores_them() {
        let (relay, [(_da, _ha, a), (_db, _hb, b)], record) = two_machines().await;
        relay.set_legacy(true);
        a.set_on(&record.id, false).await.unwrap();
        a.sync_now().await.unwrap();
        let pushes = MemoryRelay::count(&relay.pushes);
        a.sync_now().await.unwrap();
        assert_eq!(
            MemoryRelay::count(&relay.pushes),
            pushes,
            "a relay that drops choices is not sent them again"
        );
        b.sync_now().await.unwrap();
        assert!(rows_of(&b, &record.id).await.values().all(|on| *on));

        // The relay is updated: the choice goes out and B follows it.
        relay.set_legacy(false);
        let first = a.sync_now().await.unwrap();
        assert_eq!(first.state, SkillSyncState::Synced);
        a.sync_now().await.unwrap();
        assert!(MemoryRelay::count(&relay.pushes) > pushes, "sent at last");
        b.sync_now().await.unwrap();
        let rows = rows_of(&b, &record.id).await;
        assert!(rows.values().all(|on| !*on), "{rows:?}");
    }

    // A has no Codex. Its first per-harness switch shares that harness
    // only: Codex on B, which A's rows call off, stays on.
    #[tokio::test]
    async fn a_first_harness_switch_shares_only_that_harness() {
        let relay = Arc::new(MemoryRelay::default());
        let (data_a, home_a) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let a = machine_without(&relay, data_a.path(), home_a.path(), &[HarnessKind::Codex]).await;
        let (_db, _hb, b) =
            synced_service(Arc::clone(&relay) as Arc<dyn crate::SkillSyncApi>).await;
        let record = add_folder(&a, "lint", "v1").await;
        a.sync_now().await.unwrap();
        b.sync_now().await.unwrap();
        assert_eq!(
            rows_of(&b, &record.id).await.get(&HarnessKind::Codex),
            Some(&true)
        );

        a.set_enabled(&record.id, HarnessKind::ClaudeCode, false)
            .await
            .unwrap();
        let shared = a.registry.enablement(&record.id).await.unwrap().unwrap();
        assert_eq!(
            shared.harnesses.keys().collect::<Vec<_>>(),
            vec!["claude-code"],
            "only the harness the person switched"
        );
        a.sync_now().await.unwrap();
        b.sync_now().await.unwrap();
        let rows = rows_of(&b, &record.id).await;
        assert_eq!(rows.get(&HarnessKind::ClaudeCode), Some(&false));
        assert_eq!(rows.get(&HarnessKind::Codex), Some(&true), "{rows:?}");
    }

    // Codex was uninstalled on B while A switched it off, then came back:
    // it follows the shared choice instead of its old row.
    #[tokio::test]
    async fn a_reinstalled_harness_follows_the_shared_choice() {
        let relay = Arc::new(MemoryRelay::default());
        let (_da, _ha, a) =
            synced_service(Arc::clone(&relay) as Arc<dyn crate::SkillSyncApi>).await;
        let (data_b, home_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let record = add_folder(&a, "lint", "v1").await;
        a.sync_now().await.unwrap();
        {
            let b = machine_without(&relay, data_b.path(), home_b.path(), &[]).await;
            b.sync_now().await.unwrap();
            b.rescan().await.unwrap();
            assert_eq!(
                rows_of(&b, &record.id).await.get(&HarnessKind::Codex),
                Some(&true)
            );
        }
        {
            // Codex is gone; A switches it off meanwhile.
            let b =
                machine_without(&relay, data_b.path(), home_b.path(), &[HarnessKind::Codex]).await;
            b.rescan().await.unwrap();
            a.set_enabled(&record.id, HarnessKind::Codex, false)
                .await
                .unwrap();
            a.sync_now().await.unwrap();
            b.sync_now().await.unwrap();
            b.rescan().await.unwrap();
        }
        // Codex is back.
        let b = machine_without(&relay, data_b.path(), home_b.path(), &[]).await;
        b.rescan().await.unwrap();
        let rows = rows_of(&b, &record.id).await;
        assert_eq!(rows.get(&HarnessKind::Codex), Some(&false), "{rows:?}");
        assert_eq!(rows.get(&HarnessKind::ClaudeCode), Some(&true));
    }

    // Without the executable bit, a folder rein brought up to a version
    // with a script reads back without it. That is still the version: not
    // a local edit to import and send back without the bit.
    #[tokio::test]
    async fn without_the_executable_bit_a_rewrite_is_not_a_local_edit() {
        use std::os::unix::fs::PermissionsExt as _;
        let api = Arc::new(CountingApi::default());
        let mut home = home_with(Arc::clone(&api) as Arc<dyn crate::SkillSyncApi>).await;
        home.service.exec_bits = false;
        home.npx_install("unslop", "v1");
        home.rescan().await;
        let record = home.skill("unslop").await;

        let source = tempfile::tempdir().unwrap();
        let dir = source.path().join("unslop");
        write_skill(&dir, "unslop", "v2");
        std::fs::write(dir.join("run.sh"), "echo hi\n").unwrap();
        std::fs::set_permissions(dir.join("run.sh"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        let v2 = model::read_bundle(&dir).unwrap();
        let mut entry = newer(&record, "unused");
        entry.version = v2.version();
        entry.manifest = v2.manifest.clone();
        entry.files = v2.wire_files();
        api.to_pull.lock().unwrap().push(entry);
        home.service.sync_now().await.unwrap();
        assert_eq!(home.skill("unslop").await.version, v2.version());

        // As Windows keeps it: the script has no executable bit.
        let script = home.shared("unslop").join("run.sh");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o644)).unwrap();
        home.rescan().await;
        home.service.sync_now().await.unwrap();
        assert_eq!(
            home.skill("unslop").await.version,
            v2.version(),
            "the folder is still the synced version"
        );
        let pushed = api.last_push.lock().unwrap().clone();
        assert!(
            pushed
                .iter()
                .all(|(_, version)| *version == v2.version() || *version == record.version),
            "no version without the bit is sent: {pushed:?}"
        );
        assert!(home.service.registry.conflicts().await.unwrap().is_empty());
    }

    // The read-back after a rewrite: the bit counts only where the platform
    // keeps it.
    #[test]
    fn a_read_back_ignores_the_executable_bit_only_without_it() {
        use std::os::unix::fs::PermissionsExt as _;
        let source = tempfile::tempdir().unwrap();
        let dir = source.path().join("tool");
        write_skill(&dir, "tool", "v1");
        std::fs::write(dir.join("run.sh"), "echo hi\n").unwrap();
        std::fs::set_permissions(dir.join("run.sh"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        let executable = model::read_bundle(&dir).unwrap();
        std::fs::set_permissions(dir.join("run.sh"), std::fs::Permissions::from_mode(0o644))
            .unwrap();
        let read = model::read_bundle(&dir).unwrap();
        assert_ne!(read.version(), executable.version());
        assert!(model::same_files_ignoring_exec(
            &read.manifest,
            &executable.manifest
        ));
        std::fs::write(dir.join("run.sh"), "echo bye\n").unwrap();
        let changed = model::read_bundle(&dir).unwrap();
        assert!(!model::same_files_ignoring_exec(
            &changed.manifest,
            &executable.manifest
        ));
    }
}
