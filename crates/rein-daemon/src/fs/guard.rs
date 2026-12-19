//! Keep the hashed file open until the mutation finishes. A pathname is
//! insufficient: an editor can atomically save a different file over it.

use std::fs;
use std::io::Read;
use std::path::Path;
use std::time::SystemTime;

use same_file::Handle;

use super::{FsError, first_symlink};

/// Whether `meta` (from `symlink_metadata`) names another path.
///
/// On Windows only name-surrogate reparse points count: symbolic links,
/// junctions and volume mount points. OneDrive and other Cloud Files
/// placeholders, deduplicated files and container (WCI) files are reparse
/// points too, but they are the file itself, so refusing them would block
/// Revert in every synced folder. std reads the reparse tag together with the
/// metadata and fails the whole call when it cannot, so an unreadable tag never
/// reaches here (callers treat that error as a refusal); its `is_symlink` is
/// `IsReparseTagNameSurrogate` on that tag.
pub(super) fn linked(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 && meta.file_type().is_symlink()
    }
    #[cfg(not(windows))]
    meta.file_type().is_symlink()
}

pub(super) fn direct(root: &Path, rel: &str) -> Result<(), FsError> {
    if let Some(link) = first_symlink(root, rel)? {
        return Err(FsError::Conflict(format!(
            "{link:?} is a link. Check its target and revert it manually."
        )));
    }
    Ok(())
}

pub(super) struct FileVersion {
    handle: Handle,
    modified: SystemTime,
    size: u64,
}

impl FileVersion {
    fn open(path: &Path) -> Option<Self> {
        let meta = fs::symlink_metadata(path).ok()?;
        if !meta.is_file() || linked(&meta) {
            return None;
        }
        let handle = Handle::from_file(fs::File::open(path).ok()?).ok()?;
        let meta = handle.as_file().metadata().ok()?;
        Some(Self {
            handle,
            modified: meta.modified().ok()?,
            size: meta.len(),
        })
    }

    pub(super) fn hash(path: &Path, expected: &str, after_chunk: impl FnOnce()) -> Option<Self> {
        let mut version = Self::open(path)?;
        let mut hasher = blake3::Hasher::new();
        let file = version.handle.as_file_mut();
        let mut buf = [0; 8192];
        let n = file.read(&mut buf).ok()?;
        hasher.update(&buf[..n]);
        after_chunk();
        hasher.update_reader(file).ok()?;
        (hasher.finalize().to_hex().as_str() == expected).then_some(version)
    }

    pub(super) fn matches(&self, path: &Path) -> bool {
        Self::open(path).is_some_and(|now| {
            self.handle == now.handle && self.modified == now.modified && self.size == now.size
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::{text, trash::TrashStore};

    #[test]
    fn replacement_during_hash_is_not_trashed_even_with_identical_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let path = root.join("reviewed");
        let bytes = vec![42; 16384];
        fs::write(&path, &bytes).unwrap();
        let replacement = root.join("save");
        fs::write(&replacement, &bytes).unwrap();
        let version = FileVersion::hash(&path, &text::etag(&bytes), || {
            fs::rename(&replacement, &path).unwrap();
        })
        .unwrap();
        let trash = TrashStore::new(&root).unwrap();
        assert!(matches!(
            trash.move_checked(&root, &path, Some(&version)),
            Err(FsError::Conflict(_))
        ));
        assert_eq!(fs::read(&path).unwrap(), bytes);
        // A refused delete leaves no trash entry behind.
        assert_eq!(fs::read_dir(root.join("trash")).unwrap().count(), 0);
    }
}
