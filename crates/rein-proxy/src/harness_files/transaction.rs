//! Prepare the complete edit before changing anything. The original files
//! stay active until their files have been restored. Retiring is reversible
//! until metadata commits. Only an inert marker can survive failed cleanup.
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

use super::failure;
use crate::ProxyError;
use rein_protocol::HarnessKind;

pub(super) const RETIRED: &str = r#"{"retired":true}"#;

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
    pub(super) notices: Vec<(HarnessKind, &'static str)>,
}

impl Changes {
    pub(super) fn push(
        &mut self,
        kind: HarnessKind,
        path: &Path,
        before: Option<String>,
        after: Option<String>,
        restrict: Restrict,
        adopting: bool,
    ) {
        if before != after || (before.is_some() && !can_skip_unchanged(mode(path), adopting)) {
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
        // Replace the original atomically before committing the toggle. If
        // metadata fails, reverse-order rollback reactivates it first.
        self.push(kind, path, before, Some(RETIRED.into()), restrict, false);
        self.retired.push(Change {
            kind,
            path: path.into(),
            before: Some(RETIRED.into()),
            after: None,
            restrict,
        });
    }

    pub(crate) fn apply(
        self,
        commit: impl FnOnce() -> Result<(), ProxyError>,
    ) -> Result<Vec<(HarnessKind, &'static str)>, ProxyError> {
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
                    "could not clean up the retired backup marker"
                );
            }
        }
        for (kind, note) in &self.notices {
            tracing::warn!(harness = kind.slug(), "{note}");
        }
        Ok(self.notices)
    }
}

// On Windows we have no Unix mode to check. Stage even byte-identical
// files on first adoption so restrict() installs the daemon's private ACL.
fn can_skip_unchanged(mode: Option<u32>, adopting: bool) -> bool {
    mode.map_or(!adopting, |mode| mode & 0o777 == 0o600)
}

#[test]
fn unverified_windows_acl_requires_a_restricted_write_on_adoption() {
    assert!(!can_skip_unchanged(None, true));
    assert!(can_skip_unchanged(None, false));
    assert!(can_skip_unchanged(Some(0o600), true));
    assert!(!can_skip_unchanged(Some(0o644), false));
}

fn mode(path: &Path) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        Some(
            fs::symlink_metadata(path)
                .map(|m| m.permissions().mode())
                .unwrap_or_default(),
        )
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

#[derive(Debug, thiserror::Error)]
#[error("the file is a link")]
pub(super) struct Link;

/// A harness root may be linked. Only the fixed leaf must be a regular file.
pub(super) fn read(path: &Path) -> io::Result<Option<String>> {
    if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    #[cfg(windows)]
    let linked = {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    };
    #[cfg(not(windows))]
    let linked = meta.is_symlink();
    if linked {
        return Err(io::Error::other(Link));
    }
    if !meta.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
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
        let parent = parent.canonicalize()?;
        let resolved = parent.join(path.file_name().ok_or(io::ErrorKind::InvalidInput)?);
        let path = resolved.as_path();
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
