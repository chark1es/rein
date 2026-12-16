//! Prepare the complete edit before changing anything. The original files
//! outlive the metadata commit, including a crash halfway through a restore.
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

use super::failure;
use crate::ProxyError;
use rein_protocol::HarnessKind;

type Restrict = fn(&Path) -> io::Result<()>;

struct Change {
    kind: HarnessKind,
    path: PathBuf,
    before: Option<String>,
    after: Option<String>,
    restrict: Restrict,
}

#[derive(Default)]
pub(crate) struct Changes {
    edits: Vec<Change>,
    retired: Vec<Change>,
}

impl Changes {
    pub(super) fn push(
        &mut self,
        kind: HarnessKind,
        path: &Path,
        before: Option<String>,
        after: Option<String>,
        restrict: Restrict,
    ) {
        if before != after || !private(path) {
            self.edits.push(Change {
                kind,
                path: path.into(),
                before,
                after,
                restrict,
            });
        }
    }

    pub(super) fn retire(
        &mut self,
        kind: HarnessKind,
        path: &Path,
        before: Option<String>,
        restrict: Restrict,
    ) {
        self.retired.push(Change {
            kind,
            path: path.into(),
            before,
            after: None,
            restrict,
        });
    }

    pub(crate) fn apply(
        self,
        commit: impl FnOnce() -> Result<(), ProxyError>,
    ) -> Result<(), ProxyError> {
        let mut applied = Vec::new();
        let result = (|| {
            for edit in &self.edits {
                edit.replace(&edit.before, &edit.after)
                    .map_err(|_| failure(edit.kind, "cannot update a sign-in or settings file"))?;
                applied.push(edit);
            }
            commit()
        })();
        if let Err(error) = result {
            for edit in applied.into_iter().rev() {
                if edit.replace(&edit.after, &edit.before).is_err() {
                    // Stop before undoing the original backup or pointing a
                    // restored personal sign-in at a still-routed endpoint.
                    return Err(failure(edit.kind, "cannot roll back the file changes")
                        .with_hint("The original sign-in backup is still on this computer. Check permissions and restart rein."));
                }
            }
            return Err(error);
        }
        for backup in self.retired {
            if backup.replace(&backup.before, &None).is_err() {
                tracing::warn!(
                    harness = backup.kind.slug(),
                    "could not retire the sign-in backup"
                );
            }
        }
        Ok(())
    }
}

fn private(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::symlink_metadata(path).is_ok_and(|m| m.permissions().mode() & 0o777 == 0o600)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        true
    }
}

/// Reject links, junctions and non-files before reading any contents. A
/// missing component is fine: only fixed descendants will be created.
pub(super) fn read(path: &Path) -> io::Result<Option<String>> {
    if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    for entry in path.ancestors() {
        let meta = match fs::symlink_metadata(entry) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
        }
        if (entry == path && !meta.is_file()) || (entry != path && !meta.is_dir()) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
    }
    match fs::read_to_string(path) {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

impl Change {
    fn replace(&self, expected: &Option<String>, value: &Option<String>) -> io::Result<()> {
        let path = &self.path;
        if &read(path)? != expected {
            return Err(io::ErrorKind::ResourceBusy.into());
        }
        let Some(value) = value else {
            return if expected.is_some() {
                fs::remove_file(path)
            } else {
                Ok(())
            };
        };
        let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let mut dirs = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            dirs.mode(0o700);
        }
        dirs.recursive(true).create(parent)?;
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        (self.restrict)(temp.path())?;
        temp.write_all(value.as_bytes())?;
        temp.as_file().sync_all()?;
        if &read(path)? != expected {
            return Err(io::ErrorKind::ResourceBusy.into());
        }
        temp.persist(path)?;
        Ok(())
    }
}
