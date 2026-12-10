//! Managed mode and the one way rein removes a folder it did not create
//! (ADR-076).
//!
//! The rule every path in this crate follows:
//!
//! 1. **rein deletes only what it can rebuild.** A copy whose files are
//!    exactly a stored registry version (see [`crate::install::is_pristine`])
//!    may be removed. Anything else (a folder the user made, a copy they
//!    adopted that now has a `.git`, a link) is never deleted in place.
//! 2. **Everything else goes to the stash first.** [`Stash::put`] moves the
//!    folder byte for byte into `<data_dir>/skills/disabled/<id>/`, dotfiles,
//!    `.git` and links included. A rename is atomic; across filesystems the
//!    move is copy, then compare the two trees, then remove the source. Once
//!    the copy is verified it and its record are kept even if removing the
//!    source fails part-way; the entry then says the original could not be
//!    fully removed.
//! 3. **The only delete is [`Stash::delete_verified`].** It runs on a stash
//!    entry the user confirmed, and only when the stashed tree still has the
//!    digest it had when it was moved (or, for a turn-on delete, the digest
//!    the user reviewed). A tree that changed is kept.
//! 4. **rein never writes through a symbolic link.** A link is moved as a
//!    link and deleted as a link; its target is never read for removal or
//!    written to.
//!
//! The stash keeps one holder directory and one JSON record per entry:
//!
//! ```text
//! <data_dir>/skills/disabled/<id>.json      where it came from
//! <data_dir>/skills/disabled/<id>/<folder>  the folder (or link) itself
//! ```

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use rein_protocol::{HarnessKind, SkillDisabledEntry};
use serde::{Deserialize, Serialize};

use crate::error::SkillError;
use crate::install::{ManagedMarker, SkillLayout, read_marker, scan_root};

/// Stash directory name under `<data_dir>/skills`.
pub const DISABLED_DIR: &str = "disabled";

/// Registry state key that records the mode.
pub(crate) const MODE_KEY: &str = "managed_mode";

/// Registry state key for Settings → Labs → Manage skill folders with rein.
pub(crate) const LABS_KEY: &str = "managed_labs";

/// One moved-aside folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StashRecord {
    pub id: String,
    pub name: String,
    pub description: String,
    pub harnesses: Vec<HarnessKind>,
    pub original_path: PathBuf,
    /// File name inside the holder directory.
    pub folder: String,
    pub link: bool,
    pub disabled_at: DateTime<Utc>,
    /// [`tree_digest`] of the stashed tree once the move was verified.
    /// `None` while the move is in progress.
    #[serde(default)]
    pub digest: Option<String>,
    /// The copy is verified and kept, but removing the original failed
    /// part-way; what is left of it is still at `original_path`.
    #[serde(default)]
    pub original_incomplete: bool,
    /// The registry name it was brought in as. The original stays here until
    /// the user deletes it.
    #[serde(default)]
    pub imported_as: Option<String>,
    /// Set aside because the skill is turned off (ADR-130): the registry id
    /// whose switch owns it. Turning the skill on puts it back, and it is not
    /// listed under Moved aside meanwhile.
    #[serde(default)]
    pub hidden_for: Option<String>,
}

impl StashRecord {
    pub fn to_entry(&self) -> SkillDisabledEntry {
        SkillDisabledEntry {
            id: self.id.clone(),
            name: self.name.clone(),
            description: self.description.clone(),
            harnesses: self.harnesses.clone(),
            original_path: self.original_path.display().to_string(),
            link: self.link,
            disabled_at: self.disabled_at,
            imported_as: self.imported_as.clone(),
            original_incomplete: self.original_incomplete,
        }
    }
}

/// What [`Stash::quarantine_delete`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Quarantined {
    /// The tree matched what the user reviewed and is gone.
    Deleted,
    /// The tree changed (or the original could not be fully removed), so it
    /// is kept in the stash instead.
    Kept(Box<StashRecord>),
}

/// The moved-aside folders of one daemon.
#[derive(Clone, Debug)]
pub(crate) struct Stash {
    root: PathBuf,
    /// Test seam: take the cross-filesystem path even on one filesystem.
    #[cfg(test)]
    pub force_copy: bool,
}

impl Stash {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            root: data_dir.join("skills").join(DISABLED_DIR),
            #[cfg(test)]
            force_copy: false,
        }
    }

    fn record_path(&self, id: &str) -> PathBuf {
        self.root.join(format!("{id}.json"))
    }

    fn holder(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }

    /// Where the moved folder lives now.
    pub fn content(&self, record: &StashRecord) -> PathBuf {
        self.holder(&record.id).join(&record.folder)
    }

    fn save(&self, record: &StashRecord) -> Result<(), SkillError> {
        let path = self.record_path(&record.id);
        let mut staged = path.clone().into_os_string();
        staged.push(".new");
        let staged = PathBuf::from(staged);
        std::fs::write(&staged, serde_json::to_vec_pretty(record)?)?;
        std::fs::rename(&staged, &path)?;
        Ok(())
    }

    /// Every entry whose content is present, sorted by name.
    pub fn list(&self) -> Vec<StashRecord> {
        let Ok(entries) = std::fs::read_dir(&self.root) else {
            return Vec::new();
        };
        let mut records = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let record = match std::fs::read(&path)
                .map_err(SkillError::from)
                .and_then(|bytes| Ok(serde_json::from_slice::<StashRecord>(&bytes)?))
            {
                Ok(record) => record,
                Err(error) => {
                    tracing::warn!(path = %path.display(), %error, "skipping an unreadable disabled-skill record");
                    continue;
                }
            };
            // A record with no content is a move that never started; the
            // folder is still where it was.
            if !exists(&self.content(&record)) {
                continue;
            }
            records.push(record);
        }
        records.sort_by(|left, right| {
            left.name
                .cmp(&right.name)
                .then_with(|| left.disabled_at.cmp(&right.disabled_at))
        });
        records
    }

    pub fn get(&self, id: &str) -> Result<StashRecord, SkillError> {
        self.list()
            .into_iter()
            .find(|record| record.id == id)
            .ok_or_else(|| SkillError::NotFound(id.to_owned()))
    }

    /// Whether a stash entry still has leftovers of its original at `path`,
    /// so the sweep must not stash that path again.
    pub fn has_incomplete_original(&self, path: &Path) -> bool {
        self.list()
            .iter()
            .any(|record| record.original_incomplete && record.original_path == path)
    }

    /// Moves `path` into the stash, byte for byte.
    ///
    /// The record is written before anything moves. A same-filesystem rename
    /// is atomic. Otherwise the tree is copied, both trees are compared, and
    /// only then is the source removed; from that point the copy and its
    /// record are never discarded, even if removing the source fails.
    pub fn put(
        &self,
        path: &Path,
        harnesses: Vec<HarnessKind>,
        name: String,
        description: String,
    ) -> Result<StashRecord, SkillError> {
        crate::prepare_private_dir(&self.root)?;
        let folder = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .ok_or_else(|| SkillError::InvalidSkill {
                path: path.display().to_string(),
                reason: "the folder has no name".to_owned(),
            })?;
        let id = format!("sd_{}", uuid::Uuid::now_v7().simple());
        let mut record = StashRecord {
            id: id.clone(),
            name,
            description,
            harnesses,
            original_path: path.to_path_buf(),
            folder,
            link: is_link(path),
            disabled_at: Utc::now(),
            digest: None,
            original_incomplete: false,
            imported_as: None,
            hidden_for: None,
        };
        let holder = self.holder(&id);
        std::fs::create_dir_all(&holder)?;
        self.save(&record)?;
        let content = self.content(&record);
        let abandon = |stash: &Self| {
            let _ = std::fs::remove_file(stash.record_path(&id));
            let _ = std::fs::remove_dir_all(stash.holder(&id));
        };
        match self.rename(path, &content) {
            Ok(()) => {
                record.digest = tree_digest(&content).ok();
                self.save(&record)?;
                Ok(record)
            }
            Err(error) if error.kind() == std::io::ErrorKind::CrossesDevices => {
                let before = match tree_digest(path) {
                    Ok(digest) => digest,
                    Err(error) => {
                        abandon(self);
                        return Err(error.into());
                    }
                };
                // Until the copy is verified the source is untouched, so a
                // failure only discards rein's own partial copy.
                let verified = copy_path(path, &content)
                    .and_then(|()| tree_digest(&content))
                    .map(|after| after == before);
                match verified {
                    Ok(true) => {}
                    Ok(false) => {
                        abandon(self);
                        return Err(SkillError::Blocked {
                            message: format!(
                                "{} changed while it was being copied aside",
                                path.display()
                            ),
                            hint: "Nothing was moved; try again".to_owned(),
                        });
                    }
                    Err(error) => {
                        abandon(self);
                        return Err(error.into());
                    }
                }
                record.digest = Some(before);
                self.save(&record)?;
                if let Err(error) = remove_path(path) {
                    tracing::warn!(
                        path = %path.display(),
                        %error,
                        "kept the verified copy; could not fully remove the original"
                    );
                    record.original_incomplete = true;
                    self.save(&record)?;
                }
                Ok(record)
            }
            Err(error) => {
                abandon(self);
                Err(error.into())
            }
        }
    }

    /// Moves `path` into the stash and deletes it only if the stashed tree is
    /// exactly the one the user reviewed (`expected` is its [`tree_digest`]).
    pub fn quarantine_delete(
        &self,
        path: &Path,
        expected: &str,
        harnesses: Vec<HarnessKind>,
        name: String,
        description: String,
    ) -> Result<Quarantined, SkillError> {
        let record = self.put(path, harnesses, name, description)?;
        if record.original_incomplete || record.digest.as_deref() != Some(expected) {
            return Ok(Quarantined::Kept(Box::new(record)));
        }
        match self.delete_verified(&record) {
            Ok(()) => Ok(Quarantined::Deleted),
            Err(SkillError::Blocked { .. }) => Ok(Quarantined::Kept(Box::new(record))),
            Err(error) => Err(error),
        }
    }

    /// Moves an entry back where it was. Refuses when something now occupies
    /// that path.
    pub fn restore(&self, record: &StashRecord) -> Result<(), SkillError> {
        if exists(&record.original_path) {
            return Err(SkillError::Blocked {
                message: format!(
                    "{} already exists, so {} stays set aside",
                    record.original_path.display(),
                    record.name
                ),
                hint: "Move or rename the folder that is there now, then restore again".to_owned(),
            });
        }
        if let Some(parent) = record.original_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let content = self.content(record);
        match self.rename(&content, &record.original_path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::CrossesDevices => {
                let before = tree_digest(&content)?;
                let verified = copy_path(&content, &record.original_path)
                    .and_then(|()| tree_digest(&record.original_path))
                    .map(|after| after == before);
                if !matches!(verified, Ok(true)) {
                    // Only rein's partial copy at the destination is removed;
                    // the stashed tree is untouched.
                    let _ = remove_path(&record.original_path);
                    return Err(match verified {
                        Err(error) => error.into(),
                        _ => SkillError::Blocked {
                            message: format!("{} could not be copied back intact", record.name),
                            hint: "It is still set aside; try again".to_owned(),
                        },
                    });
                }
            }
            Err(error) => return Err(error.into()),
        }
        // The original is back and verified; the stash copy is rein's.
        self.forget(record);
        Ok(())
    }

    /// The one delete: removes a stash entry the user confirmed, only while
    /// its tree still has the digest recorded when it was moved.
    pub fn delete_verified(&self, record: &StashRecord) -> Result<(), SkillError> {
        let content = self.content(record);
        let current = tree_digest(&content)?;
        if record.digest.as_deref() != Some(current.as_str()) {
            return Err(SkillError::Blocked {
                message: format!("{} changed since it was set aside", record.name),
                hint: "It was kept; look at it before deleting".to_owned(),
            });
        }
        remove_path(&content)?;
        self.forget(record);
        Ok(())
    }

    /// Records (or clears) which skill's switch set this entry aside.
    pub fn set_hidden_for(
        &self,
        record: &StashRecord,
        skill_id: Option<&str>,
    ) -> Result<(), SkillError> {
        let mut record = record.clone();
        record.hidden_for = skill_id.map(str::to_owned);
        self.save(&record)
    }

    /// Marks an entry as brought into the registry; the files stay.
    pub fn mark_imported(&self, record: &StashRecord, name: &str) -> Result<(), SkillError> {
        let mut record = record.clone();
        record.imported_as = Some(name.to_owned());
        self.save(&record)
    }

    fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        #[cfg(test)]
        if self.force_copy {
            return Err(std::io::ErrorKind::CrossesDevices.into());
        }
        std::fs::rename(from, to)
    }

    fn forget(&self, record: &StashRecord) {
        let _ = std::fs::remove_dir_all(self.holder(&record.id));
        let _ = std::fs::remove_file(self.record_path(&record.id));
    }
}

/// One skill folder directly under a harness user root.
#[derive(Clone, Debug)]
pub(crate) struct RootEntry {
    pub path: PathBuf,
    pub link: bool,
    pub marker: Option<ManagedMarker>,
    pub name: String,
    pub description: String,
    /// Bundle version, when `SKILL.md` and the bundle could be read.
    pub version: Option<String>,
    /// [`tree_digest`] of everything in the folder, links not followed.
    pub digest: String,
}

/// Lists the skill folders in one root that managed mode considers.
///
/// Hidden folders (Codex keeps its bundled skills in `.system`) and rein's
/// own staging folders are left alone: rein does not move what it does not
/// understand.
pub(crate) fn scan_entries(root: &Path) -> Result<Vec<RootEntry>, SkillError> {
    let mut entries = Vec::new();
    for installed in scan_root(root, HarnessKind::ClaudeCode)? {
        let folder = installed
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        if folder.starts_with('.') {
            continue;
        }
        let (name, description, version) = match crate::model::read_bundle(&installed.path) {
            Ok(bundle) => (
                bundle.manifest.name.clone(),
                bundle.manifest.description.clone(),
                Some(bundle.version()),
            ),
            Err(error) => {
                tracing::debug!(path = %installed.path.display(), %error, "could not read a skill folder");
                (folder.clone(), String::new(), None)
            }
        };
        entries.push(RootEntry {
            link: is_link(&installed.path),
            marker: read_marker(&installed.path),
            digest: tree_digest(&installed.path)?,
            path: installed.path,
            name,
            description,
            version,
        });
    }
    Ok(entries)
}

/// The distinct user roots and the harnesses that read each one.
pub(crate) fn user_roots(layouts: &[SkillLayout]) -> Vec<(PathBuf, Vec<HarnessKind>)> {
    let mut roots: Vec<(PathBuf, PathBuf, Vec<HarnessKind>)> = Vec::new();
    for layout in layouts {
        let Some(root) = &layout.user_root else {
            continue;
        };
        let canonical = std::fs::canonicalize(root).unwrap_or_else(|_| root.clone());
        match roots.iter_mut().find(|(_, key, _)| *key == canonical) {
            Some((_, _, harnesses)) => harnesses.push(layout.harness),
            None => roots.push((root.clone(), canonical, vec![layout.harness])),
        }
    }
    roots
        .into_iter()
        .map(|(root, _, harnesses)| (root, harnesses))
        .collect()
}

/// A digest of everything under `path`, links not followed: every relative
/// path, its kind, each file's bytes and executable bit, and each link's
/// target. Unlike a bundle version it covers `.git`, dotfiles and links, so
/// it identifies exactly what a delete would remove.
pub fn tree_digest(path: &Path) -> std::io::Result<String> {
    let mut hasher = blake3::Hasher::new();
    digest_into(&mut hasher, path, Path::new(""))?;
    Ok(hasher.finalize().to_hex().to_string())
}

fn digest_into(hasher: &mut blake3::Hasher, path: &Path, relative: &Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    let name = relative.to_string_lossy();
    let kind = meta.file_type();
    if kind.is_symlink() {
        hasher.update(b"L\0");
        hasher.update(name.as_bytes());
        hasher.update(b"\0");
        hasher.update(std::fs::read_link(path)?.to_string_lossy().as_bytes());
        hasher.update(b"\0");
    } else if kind.is_dir() {
        hasher.update(b"D\0");
        hasher.update(name.as_bytes());
        hasher.update(b"\0");
        let mut children: Vec<_> = std::fs::read_dir(path)?.collect::<Result<_, _>>()?;
        children.sort_by_key(|entry| entry.file_name());
        for child in children {
            digest_into(hasher, &child.path(), &relative.join(child.file_name()))?;
        }
    } else if kind.is_file() {
        hasher.update(b"F\0");
        hasher.update(name.as_bytes());
        hasher.update(b"\0");
        hasher.update(&meta.len().to_le_bytes());
        hasher.update(&[u8::from(is_executable(&meta))]);
        let mut file = std::fs::File::open(path)?;
        hasher.update_reader(&mut file)?;
    } else {
        // A socket or device: identified by name only, and never copied.
        hasher.update(b"O\0");
        hasher.update(name.as_bytes());
        hasher.update(b"\0");
    }
    Ok(())
}

#[cfg(unix)]
fn is_executable(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_meta: &std::fs::Metadata) -> bool {
    false
}

/// Whether anything (a folder, a file or a link, even a broken one) is at
/// `path`.
pub(crate) fn exists(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

pub(crate) fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}

/// Removes a folder, or only the link when `path` is a symbolic link.
/// Private to the stash: every caller is [`Stash`] or rein's own scratch.
fn remove_path(path: &Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        // A directory link on Windows is removed with `remove_dir`.
        std::fs::remove_file(path).or_else(|_| std::fs::remove_dir(path))
    } else if meta.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

/// Copies a tree without following links: links are recreated as links,
/// files keep their permissions. Any other file type stops the copy.
fn copy_path(from: &Path, to: &Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(from)?;
    let kind = meta.file_type();
    if kind.is_symlink() {
        let target = std::fs::read_link(from)?;
        return make_link(&target, to);
    }
    if kind.is_dir() {
        std::fs::create_dir(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            copy_path(&entry.path(), &to.join(entry.file_name()))?;
        }
        return Ok(());
    }
    if kind.is_file() {
        return std::fs::copy(from, to).map(|_| ());
    }
    Err(std::io::Error::other(format!(
        "{} is not a file, folder or link",
        from.display()
    )))
}

#[cfg(unix)]
fn make_link(target: &Path, at: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, at)
}

#[cfg(windows)]
fn make_link(target: &Path, at: &Path) -> std::io::Result<()> {
    let resolved = at
        .parent()
        .map_or_else(|| target.to_path_buf(), |dir| dir.join(target));
    if resolved.is_dir() {
        std::os::windows::fs::symlink_dir(target, at)
    } else {
        std::os::windows::fs::symlink_file(target, at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skill(dir: &Path, name: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: About {name}\n---\n\nBody\n"),
        )
        .unwrap();
    }

    #[test]
    fn a_stashed_folder_restores_byte_for_byte_with_git_and_dotfiles() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join("skills").join("lint");
        skill(&folder, "lint");
        std::fs::write(folder.join("notes.txt"), "keep me").unwrap();
        std::fs::create_dir_all(folder.join(".git").join("objects")).unwrap();
        std::fs::write(folder.join(".git").join("HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(folder.join(".env.example"), "A=1\n").unwrap();
        let before = tree_digest(&folder).unwrap();
        let stash = Stash::new(data.path());

        let record = stash
            .put(
                &folder,
                vec![HarnessKind::ClaudeCode],
                "lint".into(),
                String::new(),
            )
            .unwrap();
        assert!(!exists(&folder));
        assert_eq!(record.digest.as_deref(), Some(before.as_str()));
        assert_eq!(stash.list().len(), 1);

        stash.restore(&record).unwrap();
        assert_eq!(tree_digest(&folder).unwrap(), before);
        assert!(stash.list().is_empty());
    }

    #[test]
    fn the_digest_sees_git_links_and_dotfiles() {
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join("lint");
        skill(&folder, "lint");
        let base = tree_digest(&folder).unwrap();
        std::fs::create_dir_all(folder.join(".git")).unwrap();
        let with_git = tree_digest(&folder).unwrap();
        assert_ne!(base, with_git);
        std::fs::write(folder.join(".hidden"), "x").unwrap();
        assert_ne!(with_git, tree_digest(&folder).unwrap());
        #[cfg(unix)]
        {
            let before = tree_digest(&folder).unwrap();
            std::os::unix::fs::symlink("/elsewhere", folder.join("link")).unwrap();
            assert_ne!(before, tree_digest(&folder).unwrap());
        }
    }

    #[test]
    fn restore_refuses_an_occupied_path() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join("lint");
        skill(&folder, "lint");
        let stash = Stash::new(data.path());
        let record = stash
            .put(
                &folder,
                vec![HarnessKind::Codex],
                "lint".into(),
                String::new(),
            )
            .unwrap();
        skill(&folder, "lint");
        assert!(matches!(
            stash.restore(&record),
            Err(SkillError::Blocked { .. })
        ));
        // The stashed copy is still there.
        assert_eq!(stash.list().len(), 1);
    }

    // P0: a delete removes only the tree the user reviewed.
    #[cfg(unix)]
    #[test]
    fn a_turn_on_delete_keeps_a_tree_that_changed_after_review() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join("lint");
        skill(&folder, "lint");
        let reviewed = tree_digest(&folder).unwrap();
        // Added after the review: invisible to the bundle version.
        std::os::unix::fs::symlink("/somewhere", folder.join("added-later")).unwrap();
        std::fs::create_dir_all(folder.join(".git")).unwrap();
        let stash = Stash::new(data.path());

        let outcome = stash
            .quarantine_delete(
                &folder,
                &reviewed,
                vec![HarnessKind::Codex],
                "lint".into(),
                String::new(),
            )
            .unwrap();
        let Quarantined::Kept(record) = outcome else {
            panic!("a changed tree must be kept");
        };
        assert!(stash.content(&record).join(".git").is_dir());
        assert!(is_link(&stash.content(&record).join("added-later")));

        // The unchanged case deletes.
        let other = home.path().join("gone");
        skill(&other, "gone");
        let digest = tree_digest(&other).unwrap();
        assert_eq!(
            stash
                .quarantine_delete(
                    &other,
                    &digest,
                    vec![HarnessKind::Codex],
                    "gone".into(),
                    String::new()
                )
                .unwrap(),
            Quarantined::Deleted
        );
        assert!(!exists(&other));
    }

    #[test]
    fn a_delete_refuses_a_stash_entry_that_changed() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join("lint");
        skill(&folder, "lint");
        let stash = Stash::new(data.path());
        let record = stash
            .put(
                &folder,
                vec![HarnessKind::Codex],
                "lint".into(),
                String::new(),
            )
            .unwrap();
        std::fs::write(stash.content(&record).join("new.txt"), "x").unwrap();
        assert!(matches!(
            stash.delete_verified(&record),
            Err(SkillError::Blocked { .. })
        ));
        assert!(stash.content(&record).join("new.txt").is_file());
    }

    // P0: once the copy is verified, a failed source removal keeps the copy
    // and its record, and says the original was not fully removed.
    #[cfg(unix)]
    #[test]
    fn a_verified_copy_survives_a_failed_source_removal() {
        use std::os::unix::fs::PermissionsExt as _;
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join("lint");
        skill(&folder, "lint");
        let locked = folder.join("locked");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::write(locked.join("inner.txt"), "x").unwrap();
        let before = tree_digest(&folder).unwrap();
        // A read-only subfolder: its file cannot be unlinked.
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
        let mut stash = Stash::new(data.path());
        stash.force_copy = true;

        let record = stash
            .put(
                &folder,
                vec![HarnessKind::Codex],
                "lint".into(),
                String::new(),
            )
            .unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();

        assert!(record.original_incomplete);
        assert_eq!(record.digest.as_deref(), Some(before.as_str()));
        let listed = stash.list();
        assert_eq!(listed.len(), 1);
        assert_eq!(tree_digest(&stash.content(&listed[0])).unwrap(), before);
        assert!(stash.has_incomplete_original(&folder));
        // A delete of an entry whose original is incomplete never runs the
        // quarantine delete path.
        let other = home.path().join("other");
        skill(&other, "other");
        std::fs::create_dir_all(other.join("locked")).unwrap();
        std::fs::write(other.join("locked").join("f"), "y").unwrap();
        let digest = tree_digest(&other).unwrap();
        std::fs::set_permissions(other.join("locked"), std::fs::Permissions::from_mode(0o500))
            .unwrap();
        let outcome = stash
            .quarantine_delete(&other, &digest, vec![], "other".into(), String::new())
            .unwrap();
        std::fs::set_permissions(other.join("locked"), std::fs::Permissions::from_mode(0o700))
            .unwrap();
        assert!(matches!(outcome, Quarantined::Kept(_)));
    }

    #[test]
    fn a_cross_filesystem_move_is_byte_for_byte() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join("lint");
        skill(&folder, "lint");
        std::fs::create_dir_all(folder.join(".git")).unwrap();
        std::fs::write(folder.join(".git").join("HEAD"), "x").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("../elsewhere", folder.join("link")).unwrap();
        let before = tree_digest(&folder).unwrap();
        let mut stash = Stash::new(data.path());
        stash.force_copy = true;
        let record = stash
            .put(
                &folder,
                vec![HarnessKind::Codex],
                "lint".into(),
                String::new(),
            )
            .unwrap();
        assert!(!record.original_incomplete);
        assert!(!exists(&folder));
        stash.restore(&record).unwrap();
        assert_eq!(tree_digest(&folder).unwrap(), before);
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_skill_moves_as_a_link_and_delete_keeps_the_target() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let target = home.path().join("shared").join("lint");
        skill(&target, "lint");
        let root = home.path().join("skills");
        std::fs::create_dir_all(&root).unwrap();
        let link = root.join("lint");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let entries = scan_entries(&root).unwrap();
        assert_eq!(entries.len(), 1);
        assert!(entries[0].link);

        let stash = Stash::new(data.path());
        let record = stash
            .put(
                &link,
                vec![HarnessKind::ClaudeCode],
                "lint".into(),
                String::new(),
            )
            .unwrap();
        assert!(record.link);
        assert!(!exists(&link));
        stash.delete_verified(&record).unwrap();
        assert!(
            target.join("SKILL.md").is_file(),
            "the link target is untouched"
        );
    }

    #[test]
    fn hidden_folders_are_not_considered() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("skills");
        skill(&root.join(".system"), "system");
        skill(&root.join("lint"), "lint");
        let names: Vec<String> = scan_entries(&root)
            .unwrap()
            .into_iter()
            .map(|entry| entry.name)
            .collect();
        assert_eq!(names, vec!["lint".to_owned()]);
    }

    #[test]
    fn shared_roots_are_grouped() {
        let home = tempfile::tempdir().unwrap();
        let shared = home.path().join("skills");
        let layouts = [HarnessKind::Codex, HarnessKind::Opencode]
            .into_iter()
            .map(|harness| SkillLayout {
                harness,
                user_root: Some(shared.clone()),
                project_root: None,
                shared_project_root: false,
                detected: true,
                reads_other: Vec::new(),
                shared_root: None,
            })
            .collect::<Vec<_>>();
        let roots = user_roots(&layouts);
        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].1, vec![HarnessKind::Codex, HarnessKind::Opencode]);
    }
}
