//! Managed mode: the pieces that touch folders rein did not install
//! (ADR-073).
//!
//! With managed mode on, each harness's user skill directory holds exactly
//! the skills selected in rein. A folder rein does not manage is never
//! deleted on rein's own initiative: it is moved into a stash under the
//! daemon's data directory, where it can be restored, imported or deleted on
//! an explicit request. Only a delete the user confirmed removes files.
//!
//! The stash keeps one holder directory and one JSON record per entry:
//!
//! ```text
//! <data_dir>/skills/disabled/<id>.json      where it came from
//! <data_dir>/skills/disabled/<id>/<folder>  the folder (or link) itself
//! ```
//!
//! A symbolic link is moved as a link, so a skill that a tool such as
//! `npx skills` links in from a shared folder keeps its target untouched.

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
        }
    }
}

/// The moved-aside folders of one daemon.
#[derive(Clone, Debug)]
pub(crate) struct Stash {
    root: PathBuf,
}

impl Stash {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            root: data_dir.join("skills").join(DISABLED_DIR),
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

    /// Every entry whose content is still present, sorted by name.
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
            if !exists(&self.content(&record)) {
                // The move never finished (or the files were removed by
                // hand); the record alone describes nothing.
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

    /// Moves `path` into the stash. The record is written first, so a crash
    /// mid-move leaves either the folder in place or a record that points at
    /// it.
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
        let record = StashRecord {
            id: id.clone(),
            name,
            description,
            harnesses,
            original_path: path.to_path_buf(),
            folder,
            link: is_link(path),
            disabled_at: Utc::now(),
        };
        let holder = self.holder(&id);
        std::fs::create_dir_all(&holder)?;
        std::fs::write(self.record_path(&id), serde_json::to_vec_pretty(&record)?)?;
        if let Err(error) = move_path(path, &self.content(&record)) {
            let _ = std::fs::remove_file(self.record_path(&id));
            let _ = std::fs::remove_dir_all(&holder);
            return Err(error.into());
        }
        Ok(record)
    }

    /// Moves an entry back where it was. Refuses when something now
    /// occupies that path.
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
        move_path(&self.content(record), &record.original_path)?;
        self.forget(record);
        Ok(())
    }

    /// Deletes an entry's files for good.
    pub fn delete(&self, record: &StashRecord) -> Result<(), SkillError> {
        remove_path(&self.content(record))?;
        self.forget(record);
        Ok(())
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
    pub version: Option<String>,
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

/// Whether anything (a folder, a file or a link, even a broken one) is at
/// `path`.
pub(crate) fn exists(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}

/// Removes a folder, or only the link when `path` is a symbolic link.
pub(crate) fn remove_path(path: &Path) -> std::io::Result<()> {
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

/// Renames `from` to `to`, copying across filesystems when a rename cannot.
fn move_path(from: &Path, to: &Path) -> std::io::Result<()> {
    match std::fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::CrossesDevices => {
            if let Err(error) = copy_path(from, to) {
                let _ = remove_path(to);
                return Err(error);
            }
            remove_path(from)
        }
        Err(error) => Err(error),
    }
}

fn copy_path(from: &Path, to: &Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(from)?;
    if meta.file_type().is_symlink() {
        let target = std::fs::read_link(from)?;
        return make_link(&target, to);
    }
    if meta.is_dir() {
        std::fs::create_dir_all(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            copy_path(&entry.path(), &to.join(entry.file_name()))?;
        }
        return Ok(());
    }
    std::fs::copy(from, to).map(|_| ())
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
    fn a_stashed_folder_restores_byte_for_byte() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join("skills").join("lint");
        skill(&folder, "lint");
        std::fs::write(folder.join("notes.txt"), "keep me").unwrap();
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
        assert_eq!(stash.list().len(), 1);

        stash.restore(&record).unwrap();
        assert_eq!(
            std::fs::read_to_string(folder.join("notes.txt")).unwrap(),
            "keep me"
        );
        assert!(stash.list().is_empty());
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
        stash.delete(&record).unwrap();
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
            })
            .collect::<Vec<_>>();
        let roots = user_roots(&layouts);
        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].1, vec![HarnessKind::Codex, HarnessKind::Opencode]);
    }
}
