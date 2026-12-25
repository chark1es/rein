//! The downloaded update on disk, and the Windows installer it starts.
//!
//! Pure std, so the tests run without Tauri. A download streams into
//! `<dir>/rein-<version>.part` and becomes `rein-<version>.update` once it is
//! complete and verified; memory holds only its path until the install reads
//! it back (t3code keeps its installer on disk the same way). A verified file
//! outlives the app, so a relaunch without installing does not download it
//! again (it is verified again first); anything else from an earlier run is
//! removed at startup, and a finished download removes every other one, also
//! those an earlier run left.

use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Seek, Write};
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

/// The version a finished download at `path` is of; `None` for any other
/// file.
fn ready_version(path: &Path) -> Option<&str> {
    path.file_name()?
        .to_str()?
        .strip_prefix("rein-")?
        .strip_suffix(".update")
}

/// Removes every file in `dir` but the finished downloads whose version is
/// still `wanted`. A missing folder is fine.
pub fn prune(dir: &Path, wanted: impl Fn(&str) -> bool) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if ready_version(&path).is_some_and(&wanted) || !path.is_file() {
            continue;
        }
        let _ = std::fs::remove_file(&path);
    }
}

/// Removes the finished downloads in `dir` that are not in `keep`, and no
/// other file. A missing folder is fine.
pub fn prune_finished(dir: &Path, keep: &[PathBuf]) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if ready_version(&path).is_some() && path.is_file() && !keep.contains(&path) {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// The file-system steps that finish a download; tests make them fail.
#[derive(Clone, Copy)]
struct Ops {
    flush: fn(&mut BufWriter<File>) -> io::Result<()>,
    sync: fn(&File) -> io::Result<()>,
    rename: fn(&Path, &Path) -> io::Result<()>,
}

impl Ops {
    const STD: Self = Self {
        flush: |writer| writer.flush(),
        sync: |file| file.sync_all(),
        rename: |from, to| std::fs::rename(from, to),
    };
}

/// A download being written to its `.part` file. Until [`FinishedPart::publish`]
/// has moved it into place, every way out removes it: a write, flush, sync
/// or rename that fails, a stall, or a drop.
pub struct PartFile {
    part: PathBuf,
    writer: Option<BufWriter<File>>,
    ops: Ops,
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
            ops: Ops::STD,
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

    /// Drops everything written so far, to write the file from its start.
    pub fn restart(&mut self) -> io::Result<()> {
        let writer = self
            .writer
            .as_mut()
            .ok_or_else(|| io::Error::other("the download file is closed"))?;
        // Writes out what is buffered first, then goes.
        writer.rewind()?;
        writer.get_mut().set_len(0)
    }

    /// Flushes, syncs and closes the file. The caller verifies it and then
    /// [`FinishedPart::publish`]es it; until then it is still removed on
    /// drop.
    pub fn finish(mut self) -> io::Result<FinishedPart> {
        let mut writer = self
            .writer
            .take()
            .ok_or_else(|| io::Error::other("the download file is closed"))?;
        (self.ops.flush)(&mut writer)?;
        let file = writer.into_inner().map_err(|error| error.into_error())?;
        (self.ops.sync)(&file)?;
        // Closed before the handover, so a removal works on Windows too.
        drop(file);
        Ok(FinishedPart {
            part: std::mem::take(&mut self.part),
            ops: self.ops,
            published: false,
        })
    }
}

impl Drop for PartFile {
    /// A download that did not finish leaves nothing behind. Runs after
    /// `finish`'s own handles have closed, and does nothing once `finish`
    /// handed the file on.
    fn drop(&mut self) {
        // Closes the file first: Windows can't remove an open one.
        self.writer = None;
        if !self.part.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.part);
        }
    }
}

/// A complete download waiting to be verified and moved into place. It is
/// removed on drop unless [`FinishedPart::publish`] moved it, so a failed
/// check or rename leaves nothing behind, and the file it would have
/// replaced stays as it was.
pub struct FinishedPart {
    part: PathBuf,
    ops: Ops,
    published: bool,
}

impl FinishedPart {
    pub fn path(&self) -> &Path {
        &self.part
    }

    /// Moves the verified file to `ready`, replacing an older copy.
    pub fn publish(mut self, ready: &Path) -> io::Result<()> {
        (self.ops.rename)(&self.part, ready)?;
        self.published = true;
        Ok(())
    }
}

impl Drop for FinishedPart {
    fn drop(&mut self) {
        if !self.published {
            let _ = std::fs::remove_file(&self.part);
        }
    }
}

/// The prefix of the folders the Tauri updater unpacks a Windows installer
/// into (`<app>-<version>-updater-XXXXXX` in the temp folder).
#[cfg(any(windows, test))]
pub fn installer_dir_prefix(app_name: &str, version: &str) -> String {
    format!("{app_name}-{version}-updater-")
}

/// Installer files written this long before the install record's start
/// time still count as this install's (coarse file-system clocks).
#[cfg(any(windows, test))]
const INSTALLER_CLOCK_SLACK_MS: u64 = 2_000;

/// Whether the installer of `version`, started at `started_at_ms`, is still
/// running, judged by the files the updater unpacked into `temp`: Windows
/// refuses to open a running program's file for writing (a sharing
/// violation).
///
/// Only files written since the install started count, so a locked file
/// left by an earlier attempt can't hold a launch back. An unlocked `.exe`
/// means the installer ended. Anything else tells nothing
/// ([`InstallerProbe::Unknown`]): the folder is missing or unreadable, access
/// is refused, no file of this install is there, or the file is an `.msi`
/// (msiexec runs it without holding it open), so the launch keeps waiting.
#[cfg(any(windows, test))]
pub fn probe_installer(
    temp: &Path,
    app_name: &str,
    version: &str,
    started_at_ms: u64,
    opens_for_writing: impl Fn(&Path) -> io::Result<()>,
) -> crate::update_machine::InstallerProbe {
    use crate::update_machine::InstallerProbe;
    use std::time::{Duration, UNIX_EPOCH};

    let Ok(entries) = std::fs::read_dir(temp) else {
        return InstallerProbe::Unknown;
    };
    let prefix = installer_dir_prefix(app_name, version);
    let not_before =
        UNIX_EPOCH + Duration::from_millis(started_at_ms.saturating_sub(INSTALLER_CLOCK_SLACK_MS));
    let mut finished = false;
    for entry in entries.flatten() {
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
            let has_extension = |wanted: &str| {
                path.extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case(wanted))
            };
            let exe = has_extension("exe");
            if !exe && !has_extension("msi") {
                continue;
            }
            let this_install = file
                .metadata()
                .and_then(|metadata| metadata.modified())
                .is_ok_and(|modified| modified >= not_before);
            if !this_install {
                continue;
            }
            match opens_for_writing(&path) {
                Err(error) if is_sharing_violation(&error) => return InstallerProbe::Running,
                Ok(()) if exe => finished = true,
                _ => {}
            }
        }
    }
    if finished {
        InstallerProbe::Finished
    } else {
        InstallerProbe::Unknown
    }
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
    use crate::update_machine::{
        InstallRecordState, InstallerProbe, LaunchDecision, launch_decision,
    };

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
        let staged = written.path().to_path_buf();
        let ready = ready_path(&update, "1.3.0");
        written.publish(&ready).unwrap();
        assert_eq!(std::fs::metadata(&ready).unwrap().len(), 400_000);
        assert!(!staged.exists());
    }

    fn fails<T>() -> io::Result<T> {
        Err(io::Error::other("disk full"))
    }

    /// A folder holding the verified download of 1.2.0, and a download of
    /// 1.3.0 under way with `ops`.
    fn download_beside_a_verified_one(dir: &Path, ops: Ops) -> (PathBuf, PathBuf, PartFile) {
        let previous = ready_path(dir, "1.2.0");
        std::fs::write(&previous, b"verified").unwrap();
        let part_path = part_path(dir, "1.3.0");
        let mut part = PartFile::create(part_path.clone()).unwrap();
        part.ops = ops;
        part.write(&[7; 1_000]).unwrap();
        (previous, part_path, part)
    }

    fn only_the_previous_download_is_left(dir: &Path, previous: &Path) {
        let names: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(names, [previous.to_path_buf()], "no .part is left behind");
        assert_eq!(std::fs::read(previous).unwrap(), b"verified");
    }

    #[test]
    fn a_flush_or_sync_that_fails_leaves_no_part_file() {
        for ops in [
            Ops {
                flush: |_| fails(),
                ..Ops::STD
            },
            Ops {
                sync: |_| fails(),
                ..Ops::STD
            },
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (previous, _, part) = download_beside_a_verified_one(dir.path(), ops);
            assert!(part.finish().is_err());
            only_the_previous_download_is_left(dir.path(), &previous);
        }
    }

    #[test]
    fn a_rename_that_fails_leaves_no_part_file() {
        let dir = tempfile::tempdir().unwrap();
        let ops = Ops {
            rename: |_, _| fails(),
            ..Ops::STD
        };
        let (previous, part_path, part) = download_beside_a_verified_one(dir.path(), ops);
        let finished = part.finish().unwrap();
        assert!(part_path.exists(), "kept while it is verified");
        assert!(finished.publish(&ready_path(dir.path(), "1.3.0")).is_err());
        only_the_previous_download_is_left(dir.path(), &previous);
    }

    #[test]
    fn a_download_that_fails_its_check_leaves_no_part_file() {
        let dir = tempfile::tempdir().unwrap();
        let (previous, _, part) = download_beside_a_verified_one(dir.path(), Ops::STD);
        let finished = part.finish().unwrap();
        // The signature check failed: the caller drops it unpublished.
        drop(finished);
        only_the_previous_download_is_left(dir.path(), &previous);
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
    fn a_download_that_starts_over_keeps_nothing_of_the_first_try() {
        let dir = tempfile::tempdir().unwrap();
        let mut part = PartFile::create(part_path(dir.path(), "1.3.0")).unwrap();
        // More than the buffer holds, so some of it is on disk already.
        part.write(&vec![1; WRITE_BUFFER + 10]).unwrap();
        part.write(b"tail").unwrap();
        part.restart().unwrap();
        part.write(b"whole").unwrap();
        let ready = ready_path(dir.path(), "1.3.0");
        part.finish().unwrap().publish(&ready).unwrap();
        assert_eq!(std::fs::read(&ready).unwrap(), b"whole");
    }

    #[test]
    fn a_launch_keeps_only_downloads_it_could_still_install() {
        let dir = tempfile::tempdir().unwrap();
        let older = ready_path(dir.path(), "1.3.0");
        let running = ready_path(dir.path(), "1.4.0");
        let newer = ready_path(dir.path(), "1.5.0");
        let part = part_path(dir.path(), "1.5.0");
        let stray = dir.path().join("notes.txt");
        for path in [&older, &running, &newer, &part, &stray] {
            std::fs::write(path, b"x").unwrap();
        }
        prune(dir.path(), |version| {
            crate::update_machine::is_newer(version, "1.4.0")
        });
        assert!(newer.exists());
        for gone in [&older, &running, &part, &stray] {
            assert!(!gone.exists(), "{}", gone.display());
        }
        prune(dir.path(), |_| false);
        assert!(!newer.exists());
        prune(&dir.path().join("missing"), |_| true);
    }

    #[test]
    fn a_finished_download_leaves_no_other_one_behind() {
        let dir = tempfile::tempdir().unwrap();
        // 1.4.0 runs; 1.5.0 was downloaded and never installed.
        let skipped = ready_path(dir.path(), "1.5.0");
        let ready = ready_path(dir.path(), "1.6.0");
        let offered = ready_path(dir.path(), "1.7.0");
        let part = part_path(dir.path(), "1.7.0");
        let stray = dir.path().join("notes.update");
        for path in [&skipped, &ready, &offered, &part, &stray] {
            std::fs::write(path, b"x").unwrap();
        }
        let folder = ready_path(dir.path(), "1.3.0");
        std::fs::create_dir(&folder).unwrap();
        // Both are newer than what runs, so a launch keeps them.
        prune_finished(dir.path(), &[ready.clone(), offered.clone()]);
        assert!(!skipped.exists());
        for kept in [&ready, &offered, &part, &stray, &folder] {
            assert!(kept.exists(), "{}", kept.display());
        }
        prune_finished(&dir.path().join("missing"), &[]);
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

    /// A temp folder with this install's unpacked installer, written now.
    fn unpacked(temp: &Path, version: &str, file: &str) -> PathBuf {
        let dir = temp.join(format!("rein-{version}-updater-AbC123"));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(file);
        std::fs::write(&path, b"MZ").unwrap();
        path
    }

    fn now_ms() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
    }

    /// The launch decision lib.rs acts on, for an install of 1.3.0 started
    /// at `started` that may still run, probing `temp` with `opener`.
    fn decide(
        temp: &Path,
        started: u64,
        opener: impl Fn(&Path) -> io::Result<()>,
    ) -> LaunchDecision {
        launch_decision(
            InstallRecordState::MayBeInstalling {
                target: "1.3.0".to_owned(),
                started_at_ms: started,
                remaining_ms: 60_000,
            },
            |version, started_at_ms| probe_installer(temp, "rein", version, started_at_ms, &opener),
        )
    }

    fn waits() -> LaunchDecision {
        LaunchDecision::Wait {
            target: "1.3.0".to_owned(),
            remaining_ms: 60_000,
        }
    }

    #[test]
    fn a_locked_installer_of_this_install_leaves_the_launch_to_it() {
        let temp = tempfile::tempdir().unwrap();
        let started = now_ms();
        unpacked(temp.path(), "1.3.0", "rein-1.3.0-installer.exe");
        // Another version's installer is not this install.
        unpacked(temp.path(), "1.2.0", "rein-1.2.0-installer.exe");
        assert_eq!(
            decide(temp.path(), started, |_| Err(sharing_violation())),
            LaunchDecision::LeaveToInstaller
        );
        assert_eq!(
            decide(temp.path(), started, |_| Ok(())),
            LaunchDecision::StartNotApplied("1.3.0".to_owned()),
            "an installer that ended: it did not apply"
        );
        assert_eq!(
            probe_installer(temp.path(), "rein", "1.4.0", started, |_| Err(
                sharing_violation()
            )),
            InstallerProbe::Unknown
        );
    }

    #[test]
    fn a_missing_or_unreadable_temp_folder_keeps_the_grace() {
        let temp = tempfile::tempdir().unwrap();
        let started = now_ms();
        let missing = temp.path().join("missing");
        assert_eq!(decide(&missing, started, |_| Ok(())), waits());
        // A path that is not a folder can't be listed either.
        let file = temp.path().join("file");
        std::fs::write(&file, b"x").unwrap();
        assert_eq!(decide(&file, started, |_| Ok(())), waits());
        // An empty folder: no file of this install yet.
        assert_eq!(decide(temp.path(), started, |_| Ok(())), waits());
    }

    #[test]
    fn an_inaccessible_installer_keeps_the_grace() {
        let temp = tempfile::tempdir().unwrap();
        let started = now_ms();
        unpacked(temp.path(), "1.3.0", "rein-1.3.0-installer.exe");
        assert_eq!(
            decide(temp.path(), started, |_| Err(io::Error::from(
                io::ErrorKind::PermissionDenied
            ))),
            waits(),
            "access refused proves nothing"
        );
        assert_eq!(
            decide(temp.path(), started, |_| Err(io::Error::other("busy"))),
            waits()
        );
    }

    #[test]
    fn an_msi_handed_to_msiexec_keeps_the_grace_unless_locked() {
        let temp = tempfile::tempdir().unwrap();
        let started = now_ms();
        unpacked(temp.path(), "1.3.0", "rein-1.3.0.msi");
        assert_eq!(
            decide(temp.path(), started, |_| Ok(())),
            waits(),
            "msiexec may run it without holding the file"
        );
        assert_eq!(
            decide(temp.path(), started, |_| Err(sharing_violation())),
            LaunchDecision::LeaveToInstaller
        );
    }

    #[test]
    fn a_stale_locked_installer_does_not_hold_the_launch_back() {
        let temp = tempfile::tempdir().unwrap();
        let path = unpacked(temp.path(), "1.3.0", "rein-1.3.0-installer.exe");
        // Written by an earlier attempt, an hour before this install began.
        let started = now_ms() + 60 * 60 * 1000;
        assert!(path.exists());
        assert_eq!(
            probe_installer(temp.path(), "rein", "1.3.0", started, |_| Err(
                sharing_violation()
            )),
            InstallerProbe::Unknown
        );
        assert_eq!(
            decide(temp.path(), started, |_| Err(sharing_violation())),
            waits(),
            "and the wait ends with the grace, so it can't block a launch for good"
        );
    }
}
