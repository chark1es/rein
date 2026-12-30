//! Transcript reads share a project allowance, measured after decoding.
//! Reaching zero is not EOF. Probe for the next byte so a complete final
//! record right at the limit cannot hide the rest of a larger rollout.

use std::cell::Cell;
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::process_tree::{Cancel, ChildTree, Watchdog};

use super::{MAX_FILE_BYTES, SkipReason};

pub(super) struct Budget {
    pub remaining: Cell<u64>,
    pub cancel: Cancel,
    /// Decoded bytes still available for finding a folder past the preview.
    pub search: Cell<u64>,
    pub deferred: Cell<bool>,
    pub lookup: bool,
}

impl Budget {
    pub fn new(bytes: u64) -> Self {
        Self {
            remaining: Cell::new(bytes.min(MAX_FILE_BYTES)),
            cancel: Cancel::new(),
            search: Cell::new(super::FOLDER_SEARCH_BYTES),
            deferred: Cell::new(false),
            lookup: false,
        }
    }

    pub fn open(&self, path: &Path) -> Result<impl io::BufRead, SkipReason> {
        if self.cancel.is_cancelled() {
            return Err(SkipReason::Unreadable);
        }
        let file = File::open(path).map_err(|_| SkipReason::Unreadable)?;
        if file.metadata().map_err(|_| SkipReason::Unreadable)?.len() > MAX_FILE_BYTES {
            return Err(SkipReason::ByteLimit);
        }
        let source: Box<dyn Read> = if compressed(path) {
            Box::new(Decoder::open(file)?)
        } else {
            Box::new(file)
        };
        Ok(BufReader::new(Bounded {
            source,
            budget: self,
        }))
    }
}

pub(super) fn compressed(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == "zst")
}

struct Bounded<'a> {
    source: Box<dyn Read>,
    budget: &'a Budget,
}

impl Read for Bounded<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if self.budget.cancel.is_cancelled() {
            return Err(io::Error::other("import cancelled"));
        }
        let left = self.budget.remaining.get();
        let n = out
            .len()
            .min(usize::try_from(left).unwrap_or(usize::MAX).max(1));
        let read = self.source.read(&mut out[..n])?;
        let remaining = left
            .checked_sub(read as u64)
            .ok_or(io::ErrorKind::FileTooLarge)?;
        self.budget.remaining.set(remaining);
        Ok(read)
    }
}

/// The optional host decoder gets only the open file on stdin, never a
/// transcript-controlled command line. Bound its window as well as output.
struct Decoder {
    tree: ChildTree,
    watchdog: Watchdog,
}

impl Decoder {
    fn open(file: File) -> Result<Self, SkipReason> {
        let mut command = Command::new("zstd");
        command
            .args(["-d", "-q", "-c", "-M32MB"])
            .stdin(file)
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let tree = ChildTree::spawn(&mut command, Command::spawn).map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                SkipReason::MissingDecoder
            } else {
                SkipReason::Unreadable
            }
        })?;
        let watchdog = tree.watchdog(Duration::from_secs(120));
        Ok(Self { tree, watchdog })
    }
}

impl Read for Decoder {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = self
            .tree
            .child()
            .stdout
            .as_mut()
            .expect("piped stdout")
            .read(out)?;
        if n == 0 && !out.is_empty() && (!self.tree.wait()?.success() || self.watchdog.fired()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid compressed rollout",
            ));
        }
        Ok(n)
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // A head read, a parse failure or a quota may stop well before EOF.
        self.tree.kill();
    }
}

impl From<io::Error> for SkipReason {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::FileTooLarge => Self::ByteLimit,
            io::ErrorKind::InvalidData => Self::BadStream,
            _ => Self::Unreadable,
        }
    }
}

/// A tiny Zstandard frame with a single raw block. No compressor needed.
#[cfg(test)]
pub(super) fn compressed_copy(path: &Path) -> std::path::PathBuf {
    let body = std::fs::read(path).unwrap();
    let size = u32::try_from(body.len()).unwrap();
    assert!(size < 128 * 1024);
    let mut data = vec![0x28, 0xb5, 0x2f, 0xfd, 0xa0];
    data.extend_from_slice(&size.to_le_bytes());
    data.extend_from_slice(&((size << 3) | 1).to_le_bytes()[..3]);
    data.extend_from_slice(&body);
    let compressed = path.with_extension("jsonl.zst");
    std::fs::write(&compressed, data).unwrap();
    compressed
}

#[test]
fn byte_budget_is_shared_and_never_silently_truncates() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("short.jsonl");
    std::fs::write(&path, b"123").unwrap();
    let budget = Budget::new(5);
    let mut buf = Vec::new();
    budget.open(&path).unwrap().read_to_end(&mut buf).unwrap();
    assert_eq!(budget.remaining.get(), 2);
    let error = budget
        .open(&path)
        .unwrap()
        .read_to_end(&mut buf)
        .unwrap_err();
    assert_eq!(SkipReason::from(error), SkipReason::ByteLimit);
    assert_eq!(buf.len(), 5);
}

#[test]
fn a_cancelled_scan_stops_at_the_next_buffer_refill() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("progress.jsonl");
    std::fs::write(&path, vec![b'x'; 32 * 1024]).unwrap();
    let budget = Budget::new(MAX_FILE_BYTES);
    let mut reader = budget.open(&path).unwrap();
    reader.read_exact(&mut [0]).unwrap();
    let left = budget.remaining.get();
    drop(super::StopOnDrop(budget.cancel.clone()));
    assert!(reader.read_to_end(&mut Vec::new()).is_err());
    assert_eq!(budget.remaining.get(), left);
}

#[test]
fn a_small_frame_cannot_expand_past_the_project_allowance() {
    // One final run-length block of 64 KiB. The whole file fits in 13 bytes.
    let size = 64 * 1024u32;
    let mut data = vec![0x28, 0xb5, 0x2f, 0xfd, 0xa0];
    data.extend_from_slice(&size.to_le_bytes());
    data.extend_from_slice(&((size << 3) | 3).to_le_bytes()[..3]);
    data.push(b'x');
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("small.jsonl.zst");
    std::fs::write(&path, data).unwrap();
    let budget = Budget::new(1024);
    let mut reader = budget
        .open(&path)
        .expect("compressed import tests require zstd");
    let mut out = Vec::new();
    let error = reader.read_to_end(&mut out).unwrap_err();
    assert_eq!(SkipReason::from(error), SkipReason::ByteLimit);
    assert_eq!(out.len(), 1024);
}
