//! One workspace file read piece by piece for a download (ADR-256).

use std::fs::File;
use std::io::Read;
use std::path::Path;

use super::FsError;

/// Largest file a client may download, in bytes: what an attachment may be.
pub const MAX_DOWNLOAD_BYTES: u64 = 50 * 1024 * 1024;

/// An open file and how much of it is still to be read. Every piece comes from
/// the one handle, so a file replaced meanwhile never mixes with it.
#[derive(Debug)]
pub struct Download {
    /// The file's own name.
    pub name: String,
    /// Its size when it was opened; no more than this is read.
    pub size: u64,
    file: File,
    left: u64,
}

impl Download {
    pub(super) fn open(path: &Path, max: u64) -> Result<Self, FsError> {
        let file = File::open(path).map_err(|error| FsError::Io(error.to_string()))?;
        let meta = file
            .metadata()
            .map_err(|error| FsError::Io(error.to_string()))?;
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !meta.is_file() {
            return Err(FsError::Invalid(format!("{name:?} is not a file")));
        }
        let size = meta.len();
        if size > max {
            return Err(FsError::TooLarge(format!(
                "{name} is {} MiB; rein downloads files up to {} MiB.",
                size.div_ceil(1024 * 1024),
                max / (1024 * 1024)
            )));
        }
        Ok(Self {
            name,
            size,
            file,
            left: size,
        })
    }

    /// The next piece, at most `len` bytes; empty once the whole file was
    /// read. A file that got shorter meanwhile is an error.
    pub fn next_chunk(&mut self, len: usize) -> Result<Vec<u8>, FsError> {
        let want = self.left.min(len as u64);
        let mut bytes = Vec::with_capacity(want as usize);
        (&mut self.file)
            .take(want)
            .read_to_end(&mut bytes)
            .map_err(|error| FsError::Io(error.to_string()))?;
        if (bytes.len() as u64) < want {
            return Err(FsError::Conflict(format!(
                "{} changed while it was read",
                self.name
            )));
        }
        self.left -= want;
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pieces_add_up_to_the_file_as_it_was_opened() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.bin");
        let bytes: Vec<u8> = (0..100_000_u32).map(|value| (value % 251) as u8).collect();
        std::fs::write(&path, &bytes).unwrap();
        let mut download = Download::open(&path, 1 << 20).unwrap();
        assert_eq!((download.name.as_str(), download.size), ("a.bin", 100_000));
        // Bytes added after it was opened are not part of the promised size.
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .and_then(|mut file| std::io::Write::write_all(&mut file, b"more"))
            .unwrap();
        let mut read = Vec::new();
        loop {
            let chunk = download.next_chunk(30_000).unwrap();
            if chunk.is_empty() {
                break;
            }
            assert!(chunk.len() <= 30_000);
            read.extend(chunk);
        }
        assert_eq!(read, bytes);
    }

    #[test]
    fn a_file_over_the_cap_is_refused_and_a_shortened_one_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.bin");
        std::fs::write(&path, [7_u8; 100]).unwrap();
        assert!(matches!(
            Download::open(&path, 99),
            Err(FsError::TooLarge(_))
        ));
        let mut download = Download::open(&path, 100).unwrap();
        std::fs::write(&path, [7_u8; 10]).unwrap();
        assert!(matches!(
            download.next_chunk(100),
            Err(FsError::Conflict(_))
        ));
    }
}
