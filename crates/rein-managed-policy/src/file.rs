//! Where the policy file is, and whether only an administrator could have
//! written it.

use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

use crate::{MAX_FILE_BYTES, PolicyError};

const FILE: &str = "managed-policy.json";

#[cfg(target_os = "macos")]
pub(crate) fn system_path() -> Result<PathBuf, PolicyError> {
    Ok(Path::new("/Library/Application Support/rein").join(FILE))
}

#[cfg(all(unix, not(target_os = "macos")))]
pub(crate) fn system_path() -> Result<PathBuf, PolicyError> {
    Ok(Path::new("/etc/rein").join(FILE))
}

/// `Program Files` on the system drive: ordinary users cannot create files or
/// folders there, unlike in `ProgramData`. The drive comes from Windows, not
/// from `%ProgramFiles%`, which the person starting rein can change.
#[cfg(windows)]
pub(crate) fn system_path() -> Result<PathBuf, PolicyError> {
    use std::os::windows::ffi::OsStringExt;
    let mut buffer = [0u16; 512];
    // SAFETY: the buffer is writable for the length passed.
    let length = unsafe {
        windows_sys::Win32::System::SystemInformation::GetSystemWindowsDirectoryW(
            buffer.as_mut_ptr(),
            buffer.len() as u32,
        )
    } as usize;
    if length == 0 || length >= buffer.len() {
        return Err(PolicyError::new(
            "Windows did not say which drive it is installed on",
        ));
    }
    let windows = PathBuf::from(std::ffi::OsString::from_wide(&buffer[..length]));
    let drive = windows
        .parent()
        .ok_or_else(|| PolicyError::new("the Windows folder has no parent"))?;
    Ok(drive.join("Program Files").join("rein-policy").join(FILE))
}

/// The bytes of the policy file, or `None` when there is none.
pub(crate) fn read_trusted(path: &Path) -> Result<Option<Vec<u8>>, PolicyError> {
    read_trusted_as(path, Path::new("/"), 0)
}

/// [`read_trusted`], trusting files of `owner` in folders from `root` down
/// (tests cannot create files as root).
fn read_trusted_as(path: &Path, root: &Path, owner: u32) -> Result<Option<Vec<u8>>, PolicyError> {
    let unreadable = |error: std::io::Error| {
        PolicyError::new(format!(
            "could not read the managed policy {}: {error}",
            path.display()
        ))
    };
    let found = match std::fs::symlink_metadata(path) {
        Ok(found) => found,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(unreadable(error)),
    };
    // Checked before opening: opening a pipe would wait for its writer.
    if !found.is_file() {
        return Err(refused(path, "is not a regular file"));
    }
    check_owner(path, root, owner)?;
    let file = std::fs::File::open(path).map_err(unreadable)?;
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(unreadable)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(refused(path, "is larger than 1 MiB"));
    }
    Ok(Some(bytes))
}

fn refused(path: &Path, why: &str) -> PolicyError {
    PolicyError::new(format!(
        "refusing the managed policy {}: {} {why}",
        path.display(),
        path.display()
    ))
}

/// Refuses the file when anyone but `owner` could write it or replace it: the
/// file and each folder above it must be theirs, with no write permission for
/// the group or others, and none may be a link.
#[cfg(unix)]
fn check_owner(path: &Path, root: &Path, owner: u32) -> Result<(), PolicyError> {
    use std::os::unix::fs::MetadataExt;
    for part in path.ancestors().take_while(|part| part.starts_with(root)) {
        let metadata = std::fs::symlink_metadata(part).map_err(|error| {
            PolicyError::new(format!(
                "could not check who owns {}: {error}",
                part.display()
            ))
        })?;
        let why = if metadata.file_type().is_symlink() {
            "is a link"
        } else if metadata.uid() != owner {
            "is not owned by root"
        } else if metadata.mode() & 0o022 != 0 {
            "can be written by its group or by others"
        } else {
            continue;
        };
        return Err(PolicyError::new(format!(
            "refusing the managed policy {}: {} {why}",
            path.display(),
            part.display()
        )));
    }
    Ok(())
}

/// The permissions Windows keeps on `Program Files` are the check there.
#[cfg(not(unix))]
fn check_owner(_path: &Path, _root: &Path, _owner: u32) -> Result<(), PolicyError> {
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    struct Setup {
        _dir: tempfile::TempDir,
        root: PathBuf,
        path: PathBuf,
        owner: u32,
    }

    fn setup() -> Setup {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let folder = root.join("rein");
        std::fs::create_dir(&folder).unwrap();
        chmod(&root, 0o755);
        chmod(&folder, 0o755);
        let path = folder.join(FILE);
        std::fs::write(&path, "{}").unwrap();
        chmod(&path, 0o644);
        let owner = std::fs::metadata(&path).unwrap().uid();
        Setup {
            _dir: dir,
            root,
            path,
            owner,
        }
    }

    fn chmod(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn a_missing_file_is_no_policy_and_a_trusted_one_is_read() {
        let setup = setup();
        let read = |path: &Path| read_trusted_as(path, &setup.root, setup.owner);
        assert_eq!(read(&setup.root.join("none").join(FILE)), Ok(None));
        assert_eq!(read(&setup.path), Ok(Some(b"{}".to_vec())));
    }

    #[test]
    fn a_file_someone_else_could_write_is_refused() {
        let setup = setup();
        let read = |owner| read_trusted_as(&setup.path, &setup.root, owner);
        assert!(read(setup.owner + 1).is_err(), "owned by another user");
        chmod(&setup.path, 0o664);
        assert!(read(setup.owner).is_err(), "group-writable file");
        chmod(&setup.path, 0o644);
        let folder = setup.path.parent().unwrap();
        chmod(folder, 0o757);
        assert!(read(setup.owner).is_err(), "a folder others can write");
        chmod(folder, 0o755);
        assert!(read(setup.owner).is_ok());
    }

    #[test]
    fn a_link_or_a_folder_is_refused() {
        let setup = setup();
        let link = setup.path.with_file_name("link.json");
        std::os::unix::fs::symlink(&setup.path, &link).unwrap();
        assert!(read_trusted_as(&link, &setup.root, setup.owner).is_err());
        let linked = setup.root.join("linked");
        std::os::unix::fs::symlink(setup.path.parent().unwrap(), &linked).unwrap();
        assert!(read_trusted_as(&linked.join(FILE), &setup.root, setup.owner).is_err());
        let folder = setup.path.parent().unwrap();
        assert!(read_trusted_as(folder, &setup.root, setup.owner).is_err());
    }

    #[test]
    fn an_oversized_file_is_refused() {
        let setup = setup();
        std::fs::write(&setup.path, vec![b' '; MAX_FILE_BYTES as usize + 1]).unwrap();
        assert!(read_trusted_as(&setup.path, &setup.root, setup.owner).is_err());
    }
}
