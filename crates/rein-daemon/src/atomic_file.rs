//! Small data files that survive a power cut and a damaged byte (ADR-262).
//!
//! [`write_atomic`] replaces a file so that a crash leaves the old one or the
//! new one. [`read_json`] and [`set_aside`] keep a damaged file from stopping
//! the daemon: it is moved out of the way, so the next save cannot overwrite
//! what is left of it, and the daemon starts with the defaults. A whole file
//! this version does not understand (a newer rein wrote it) waits under a
//! fixed name for a version that does. [`read_secret_json`] is the same for an
//! encrypted file.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use rein_transport::keys::{KeyStoreError, move_secret_file, read_secret_file};
use serde::de::DeserializeOwned;

/// Writes `bytes` to a fresh temp file beside `path`, syncs it, then renames.
///
/// The temp name is unique per write, so two writers that somehow overlap can
/// never truncate each other's file, and a reader sees either the old file or
/// the new one, never half of either. A failed write removes its temp file.
/// Only this user can read the file.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let directory = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "settings.json".to_owned());
    let temporary = directory.join(format!(".{name}.{}.tmp", uuid::Uuid::now_v7().simple()));
    let result = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temporary, path)?;
        // Make the rename itself durable, not just the bytes it points at.
        #[cfg(unix)]
        if let Ok(directory) = std::fs::File::open(directory) {
            let _ = directory.sync_all();
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

/// Reads a JSON file. `None` is a missing file, or one that was moved out of
/// the way: a damaged one is [set aside](set_aside), and whole JSON of another
/// shape is [kept for a later start](keep_for_later). A file that cannot be
/// read is an error.
///
/// With no file at `path`, one that was kept is taken back once it reads.
pub(crate) fn read_json<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(take_back(Storage::Plain, path));
        }
        Err(error) => return Err(error),
    };
    Ok(parse(Storage::Plain, path, &bytes))
}

/// [`read_json`] for a file written with
/// [`rein_transport::keys::write_secret_file`]. One that does not decrypt is
/// damaged, and its key file goes wherever it goes.
pub(crate) fn read_secret_json<T: DeserializeOwned>(
    path: &Path,
) -> Result<Option<T>, KeyStoreError> {
    match read_secret_file(path) {
        Ok(Some(bytes)) => Ok(parse(Storage::Secret, path, &bytes)),
        Ok(None) => Ok(take_back(Storage::Secret, path)),
        // What is in the file (or in its key file) is wrong, not the reading.
        Err(KeyStoreError::Malformed(_)) => {
            set_aside_secret(path);
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// How a data file is stored.
#[derive(Clone, Copy)]
enum Storage {
    Plain,
    /// Encrypted, with its key in a file beside it.
    Secret,
}

impl Storage {
    /// Moves a file, and its key file when it has one. Whether it worked.
    fn rename(self, from: &Path, to: &Path) -> bool {
        match self {
            Self::Plain => std::fs::rename(from, to).is_ok(),
            Self::Secret => move_secret_file(from, to).is_ok(),
        }
    }
}

/// The value in `bytes`, read from `path`, or `None` once a file that has none
/// is out of the way.
fn parse<T: DeserializeOwned>(storage: Storage, path: &Path, bytes: &[u8]) -> Option<T> {
    match serde_json::from_slice(bytes) {
        Ok(value) => {
            let kept = kept_path(path);
            if kept.exists() {
                // What was saved since is the person's latest choice.
                tracing::info!(
                    path = %path.display(),
                    kept = %kept.display(),
                    "an earlier version of this data file, which another rein wrote, is still kept beside it"
                );
            }
            Some(value)
        }
        Err(_) if serde_json::from_slice::<serde::de::IgnoredAny>(bytes).is_ok() => {
            keep_for_later(storage, path);
            None
        }
        Err(error) => {
            match storage {
                Storage::Plain => set_aside(path, &error),
                Storage::Secret => set_aside_secret(path),
            }
            None
        }
    }
}

/// Moves whole JSON this version cannot use to [`kept_path`], where every
/// later start without a file at `path` tries it again. One already kept there
/// is older, and is set aside.
fn keep_for_later(storage: Storage, path: &Path) {
    let kept = kept_path(path);
    if kept.exists() {
        storage.rename(&kept, &aside_path(path));
    }
    let moved = storage.rename(path, &kept);
    tracing::warn!(
        path = %path.display(),
        kept = %kept.display(),
        moved,
        "a data file has a shape this version does not know, probably from a newer rein; it is kept, and rein starts without it"
    );
}

/// Puts the file [`keep_for_later`] moved back at `path` when this version can
/// read it.
fn take_back<T: DeserializeOwned>(storage: Storage, path: &Path) -> Option<T> {
    let kept = kept_path(path);
    let bytes = match storage {
        Storage::Plain => std::fs::read(&kept).ok()?,
        Storage::Secret => read_secret_file(&kept).ok()??,
    };
    let value = serde_json::from_slice(&bytes).ok()?;
    let moved = storage.rename(&kept, path);
    tracing::info!(
        path = %path.display(),
        moved,
        "took back a data file that an older rein could not read"
    );
    Some(value)
}

/// Where a file this version does not understand waits.
pub(crate) fn kept_path(path: &Path) -> PathBuf {
    path.with_extension("unread.json")
}

/// Moves the damaged file at `path` aside and says so in the log.
///
/// Best effort: if the move fails, the caller still starts with its defaults
/// and the file stays for inspection.
fn set_aside(path: &Path, error: &serde_json::Error) {
    let aside = aside_path(path);
    // Never log the serde detail: a data error quotes the unexpected value,
    // and that value can be a credential.
    let kind = match error.classify() {
        serde_json::error::Category::Io => "a read failure",
        serde_json::error::Category::Syntax => "invalid JSON",
        serde_json::error::Category::Data => "an unexpected shape",
        serde_json::error::Category::Eof => "a truncated file",
    };
    let moved = std::fs::rename(path, &aside);
    tracing::warn!(
        kind,
        line = error.line(),
        column = error.column(),
        path = %path.display(),
        aside = %aside.display(),
        moved = moved.is_ok(),
        "a data file is damaged; it was set aside and rein starts without it"
    );
}

/// [`set_aside`] for an encrypted file. Its key file moves with it, so the
/// pair can still be opened together and the next save makes a new key.
fn set_aside_secret(path: &Path) {
    let aside = aside_path(path);
    let moved = Storage::Secret.rename(path, &aside);
    tracing::warn!(
        path = %path.display(),
        aside = %aside.display(),
        moved,
        "an encrypted data file is damaged; it was set aside and rein starts without it"
    );
}

/// Where a damaged file is moved.
fn aside_path(path: &Path) -> PathBuf {
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%S");
    path.with_extension(format!("corrupt-{stamp}.json"))
}

/// The bytes a crash or a power cut leaves behind, for the stores' tests.
#[cfg(test)]
pub(crate) const DAMAGED: [&[u8]; 3] = [b"", b"\0\0\0\0\0\0\0\0", b"{\"trunc"];

/// What was set aside in `dir`, for the stores' tests.
#[cfg(test)]
pub(crate) fn set_aside_in(dir: &Path) -> Vec<Vec<u8>> {
    std::fs::read_dir(dir)
        .expect("read the data folder")
        .map(|entry| entry.expect("entry").path())
        .filter(|path| {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            name.contains(".corrupt-") && !name.ends_with(".key")
        })
        .map(|path| std::fs::read(path).expect("read the file set aside"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_write_replaces_the_file_privately_and_leaves_no_temp() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("settings.json");
        write_atomic(&path, b"one").expect("write");
        write_atomic(&path, b"two").expect("replace");
        assert_eq!(std::fs::read(&path).expect("read"), b"two");
        assert_eq!(std::fs::read_dir(dir.path()).expect("list").count(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).expect("stat").permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn a_failed_write_keeps_what_was_there() {
        let dir = tempfile::tempdir().expect("dir");
        // The rename cannot replace a folder that holds something.
        let path = dir.path().join("settings.json");
        std::fs::create_dir(&path).expect("folder");
        std::fs::write(path.join("kept"), b"kept").expect("content");
        write_atomic(&path, b"new").expect_err("the rename fails");
        assert_eq!(std::fs::read(path.join("kept")).expect("read"), b"kept");
        assert_eq!(std::fs::read_dir(dir.path()).expect("list").count(), 1);
    }

    #[test]
    fn a_damaged_file_is_kept_aside_and_a_missing_one_is_not_an_error() {
        for damaged in DAMAGED {
            let dir = tempfile::tempdir().expect("dir");
            let path = dir.path().join("list.json");
            assert_eq!(read_json::<Vec<u32>>(&path).expect("missing"), None);
            std::fs::write(&path, damaged).expect("damage");
            assert_eq!(read_json::<Vec<u32>>(&path).expect("damaged"), None);
            assert!(!path.exists());
            assert_eq!(set_aside_in(dir.path()), [damaged.to_vec()]);
            write_atomic(&path, b"[1]").expect("save");
            assert_eq!(read_json(&path).expect("read"), Some(vec![1u32]));
        }
    }

    /// A downgrade and the next update: the list the newer rein wrote comes
    /// back, unless something was saved meanwhile, and is never deleted.
    #[test]
    fn whole_json_of_another_shape_waits_for_a_version_that_reads_it() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("list.json");
        let kept = dir.path().join("list.unread.json");
        let newer = br#"[{"id":1}]"#;
        std::fs::write(&path, newer).expect("newer");
        // The older version starts without it, twice.
        for _ in 0..2 {
            assert_eq!(read_json::<Vec<u32>>(&path).expect("older"), None);
            assert_eq!(std::fs::read(&kept).expect("kept"), newer);
        }
        assert!(set_aside_in(dir.path()).is_empty());
        // The newer one takes it back.
        let read = read_json::<Vec<serde_json::Value>>(&path).expect("newer");
        assert_eq!(read, Some(vec![serde_json::json!({"id": 1})]));
        assert_eq!(std::fs::read(&path).expect("back"), newer);
        assert!(!kept.exists());

        // Saved by the older version meanwhile: that is used, the other kept.
        assert_eq!(read_json::<Vec<u32>>(&path).expect("older"), None);
        write_atomic(&path, b"[2]").expect("save");
        let read = read_json::<Vec<serde_json::Value>>(&path).expect("newer");
        assert_eq!(read, Some(vec![serde_json::json!(2)]));
        assert_eq!(std::fs::read(&kept).expect("kept"), newer);

        // A second downgrade keeps the newest and sets the first aside.
        write_atomic(&path, br#"[{"id":2}]"#).expect("save");
        assert_eq!(read_json::<Vec<u32>>(&path).expect("older"), None);
        assert_eq!(std::fs::read(&kept).expect("kept"), br#"[{"id":2}]"#);
        assert_eq!(set_aside_in(dir.path()), [newer.to_vec()]);
    }

    /// The same for an encrypted file, whose key has to come along each time.
    #[test]
    fn an_encrypted_file_of_another_shape_waits_with_its_key() {
        use rein_transport::keys::write_secret_file;
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("list.json");
        let kept = dir.path().join("list.unread.json");
        let newer = br#"[{"id":1}]"#;
        write_secret_file(&path, newer).expect("newer");
        for _ in 0..2 {
            assert_eq!(read_secret_json::<Vec<u32>>(&path).expect("older"), None);
            assert_eq!(
                read_secret_file(&kept).expect("kept").as_deref(),
                Some(&newer[..])
            );
        }
        assert!(set_aside_in(dir.path()).is_empty());
        let read = read_secret_json::<Vec<serde_json::Value>>(&path).expect("newer");
        assert_eq!(read, Some(vec![serde_json::json!({"id": 1})]));
        assert!(!kept.exists());

        // Saved by the older version meanwhile, under a key of its own.
        assert_eq!(read_secret_json::<Vec<u32>>(&path).expect("older"), None);
        write_secret_file(&path, b"[2]").expect("save");
        assert_eq!(read_secret_json(&path).expect("read"), Some(vec![2u32]));
        assert_eq!(
            read_secret_file(&kept).expect("kept").as_deref(),
            Some(&newer[..])
        );
    }

    #[test]
    fn a_file_that_cannot_be_read_stays_an_error() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("list.json");
        std::fs::create_dir(&path).expect("folder");
        assert!(read_json::<Vec<u32>>(&path).is_err());
        assert!(path.exists());
    }
}
