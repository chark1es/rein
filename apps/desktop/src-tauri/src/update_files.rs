//! The downloaded update on disk, and the Windows installer it starts.
//!
//! Pure std, so the tests run without Tauri. A download streams into
//! `<dir>/rein-<version>.part` and becomes `rein-<version>.update` once it is
//! complete and verified; memory holds only its path until the install reads
//! it back (t3code keeps its installer on disk the same way). Files from an
//! earlier run are pruned at startup, and a newer download replaces the older
//! one's file.

use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

/// Chunks are buffered to this size before they reach the disk.
const WRITE_BUFFER: usize = 256 * 1024;

/// The file a finished download of `version` is kept in.
pub fn ready_path(dir: &Path, version: &str) -> PathBuf {
    dir.join(format!("rein-{}.update", file_safe(version)))
}

/// The file a download of `version` streams into.
pub fn part_path(dir: &Path, version: &str) -> PathBuf {
    dir.join(format!("rein-{}.part", file_safe(version)))
}

/// A version as it may appear in a file name: anything but letters, digits,
/// `.`, `-` and `+` becomes `_`.
fn file_safe(version: &str) -> String {
    version
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '+') {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

/// Creates the folder, readable by its owner only.
pub fn prepare_dir(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Removes every file in `dir` but `keep`. A missing folder is fine.
pub fn prune(dir: &Path, keep: Option<&Path>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if Some(path.as_path()) == keep || !path.is_file() {
            continue;
        }
        let _ = std::fs::remove_file(&path);
    }
}

/// A download being written to its `.part` file.
pub struct PartFile {
    part: PathBuf,
    writer: Option<BufWriter<File>>,
}

impl PartFile {
    /// Starts `part` afresh, readable by its owner only.
    pub fn create(part: PathBuf) -> io::Result<Self> {
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let file = options.open(&part)?;
        Ok(Self {
            part,
            writer: Some(BufWriter::with_capacity(WRITE_BUFFER, file)),
        })
    }

    #[cfg(test)]
    pub fn path(&self) -> &Path {
        &self.part
    }

    pub fn write(&mut self, chunk: &[u8]) -> io::Result<()> {
        match self.writer.as_mut() {
            Some(writer) => writer.write_all(chunk),
            None => Err(io::Error::other("the download file is closed")),
        }
    }

    /// Flushes and syncs the file, and closes it. The caller verifies it and
    /// then [`publish`]es it.
    pub fn finish(mut self) -> io::Result<PathBuf> {
        let writer = self
            .writer
            .take()
            .ok_or_else(|| io::Error::other("the download file is closed"))?;
        let file = writer.into_inner().map_err(|error| error.into_error())?;
        file.sync_all()?;
        Ok(std::mem::take(&mut self.part))
    }
}

impl Drop for PartFile {
    /// A download that did not finish leaves nothing behind.
    fn drop(&mut self) {
        if self.writer.take().is_some() {
            let _ = std::fs::remove_file(&self.part);
        }
    }
}

/// Moves a verified `.part` file to `ready`, replacing an older copy.
pub fn publish(part: &Path, ready: &Path) -> io::Result<()> {
    std::fs::rename(part, ready)
}

/// The prefix of the folders the Tauri updater unpacks a Windows installer
/// into (`<app>-<version>-updater-XXXXXX` in the temp folder).
#[cfg(any(windows, test))]
pub fn installer_dir_prefix(app_name: &str, version: &str) -> String {
    format!("{app_name}-{version}-updater-")
}

/// Whether an installer of `version` is running, judged by the installer
/// files the updater left in `temp`: Windows refuses to open a running
/// program's file for writing (a sharing violation). `None` when no such
/// file is there, so nothing can be told.
#[cfg(any(windows, test))]
pub fn installer_running(
    temp: &Path,
    app_name: &str,
    version: &str,
    opens_for_writing: impl Fn(&Path) -> io::Result<()>,
) -> Option<bool> {
    let prefix = installer_dir_prefix(app_name, version);
    let mut found = false;
    for entry in std::fs::read_dir(temp).ok()?.flatten() {
        let named = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(&prefix));
        if !named || !entry.path().is_dir() {
            continue;
        }
        let Ok(files) = std::fs::read_dir(entry.path()) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            let installer = path.extension().is_some_and(|extension| {
                extension.eq_ignore_ascii_case("exe") || extension.eq_ignore_ascii_case("msi")
            });
            if !installer {
                continue;
            }
            found = true;
            if opens_for_writing(&path).is_err_and(|error| is_sharing_violation(&error)) {
                return Some(true);
            }
        }
    }
    found.then_some(false)
}

/// Windows' `ERROR_SHARING_VIOLATION`: another process has the file open in
/// a way that excludes writers, as a running program's own file is.
#[cfg(any(windows, test))]
pub fn is_sharing_violation(error: &io::Error) -> bool {
    error.raw_os_error() == Some(32)
}

/// Opens `path` for writing without changing it.
#[cfg(windows)]
pub fn open_for_writing(path: &Path) -> io::Result<()> {
    OpenOptions::new().write(true).open(path).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_download_streams_to_a_part_file_and_is_published_whole() {
        let dir = tempfile::tempdir().unwrap();
        let update = dir.path().join("update");
        prepare_dir(&update).unwrap();
        let mut part = PartFile::create(part_path(&update, "1.3.0")).unwrap();
        for _ in 0..4 {
            part.write(&[7; 100_000]).unwrap();
        }
        let written = part.finish().unwrap();
        let ready = ready_path(&update, "1.3.0");
        publish(&written, &ready).unwrap();
        assert_eq!(std::fs::metadata(&ready).unwrap().len(), 400_000);
        assert!(!written.exists());
    }

    #[test]
    fn a_download_that_does_not_finish_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let mut part = PartFile::create(part_path(dir.path(), "1.3.0")).unwrap();
        part.write(b"half").unwrap();
        let path = part.path().to_path_buf();
        drop(part);
        assert!(!path.exists());
    }

    #[test]
    fn prune_keeps_only_the_current_download() {
        let dir = tempfile::tempdir().unwrap();
        let old = ready_path(dir.path(), "1.3.0");
        let new = ready_path(dir.path(), "1.4.0");
        let stray = part_path(dir.path(), "1.4.0");
        for path in [&old, &new, &stray] {
            std::fs::write(path, b"x").unwrap();
        }
        prune(dir.path(), Some(&new));
        assert!(new.exists());
        assert!(!old.exists());
        assert!(!stray.exists());
        prune(dir.path(), None);
        assert!(!new.exists(), "startup clears everything");
        prune(&dir.path().join("missing"), None);
    }

    #[test]
    fn a_version_never_leaves_the_folder() {
        let dir = Path::new("/cache/update");
        let path = ready_path(dir, "../../1.3.0/x");
        assert_eq!(path.parent(), Some(dir));
        assert_eq!(
            path.file_name().unwrap().to_str(),
            Some("rein-.._.._1.3.0_x.update")
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_download_is_readable_by_its_owner_only() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let update = dir.path().join("update");
        prepare_dir(&update).unwrap();
        let part = PartFile::create(part_path(&update, "1.3.0")).unwrap();
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&update), 0o700);
        assert_eq!(mode(part.path()), 0o600);
    }

    fn sharing_violation() -> io::Error {
        io::Error::from_raw_os_error(32)
    }

    #[test]
    fn a_locked_installer_file_means_the_installer_runs() {
        let temp = tempfile::tempdir().unwrap();
        assert_eq!(
            installer_running(temp.path(), "rein", "1.3.0", |_| Ok(())),
            None,
            "no installer files: cannot tell"
        );
        let unpacked = temp.path().join("rein-1.3.0-updater-AbC123");
        std::fs::create_dir(&unpacked).unwrap();
        std::fs::write(unpacked.join("rein-1.3.0-installer.exe"), b"MZ").unwrap();
        // Another version's installer is not this install.
        let other = temp.path().join("rein-1.2.0-updater-xyz");
        std::fs::create_dir(&other).unwrap();
        std::fs::write(other.join("rein-1.2.0-installer.exe"), b"MZ").unwrap();

        assert_eq!(
            installer_running(temp.path(), "rein", "1.3.0", |_| Err(sharing_violation())),
            Some(true)
        );
        assert_eq!(
            installer_running(temp.path(), "rein", "1.3.0", |_| Ok(())),
            Some(false),
            "it finished or never started"
        );
        assert_eq!(
            installer_running(temp.path(), "rein", "1.3.0", |_| Err(io::Error::from(
                io::ErrorKind::PermissionDenied
            ))),
            Some(false),
            "only a sharing violation means it runs"
        );
        assert_eq!(
            installer_running(temp.path(), "rein", "1.4.0", |_| Err(sharing_violation())),
            None
        );
    }
}
