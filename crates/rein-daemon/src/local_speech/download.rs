//! Fetching one pinned file, and unpacking the program from its archives.
//!
//! A file is hashed as it arrives, so it is only ever kept when it is exactly
//! the one in the catalog. A connection that breaks continues where it
//! stopped, including after cancellation or a restart.

use std::io::Read as _;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use reqwest::StatusCode;
use reqwest::header::{CONTENT_RANGE, RANGE};
use sha1::Sha1;
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _, AsyncWriteExt as _};

use super::LocalSpeechError;
use super::catalog::{FileDigest, RemoteFile};

/// Failures in a row, without a byte between them, before giving up.
const MAX_FAILURES: u32 = 3;

/// The wait before the first retry; each later one doubles it.
#[cfg(not(test))]
const RETRY_WAIT: Duration = Duration::from_secs(1);
#[cfg(test)]
const RETRY_WAIT: Duration = Duration::from_millis(5);

/// Largest file unpacked from an archive; the libraries are under 40 MB.
const MAX_UNPACKED_BYTES: u64 = 256 * 1024 * 1024;

/// The digest of what has arrived so far.
enum Hasher {
    Sha256(Sha256),
    GitBlob(Sha1),
}

impl Hasher {
    fn new(file: &RemoteFile) -> Self {
        match file.digest {
            FileDigest::Sha256(_) => Self::Sha256(Sha256::new()),
            FileDigest::GitBlob(_) => {
                let mut hasher = Sha1::new();
                hasher.update(format!("blob {}\0", file.size).as_bytes());
                Self::GitBlob(hasher)
            }
        }
    }

    fn update(&mut self, bytes: &[u8]) {
        match self {
            Self::Sha256(hasher) => hasher.update(bytes),
            Self::GitBlob(hasher) => hasher.update(bytes),
        }
    }

    fn matches(self, file: &RemoteFile) -> bool {
        let actual = match self {
            Self::Sha256(hasher) => hex::encode(hasher.finalize()),
            Self::GitBlob(hasher) => hex::encode(hasher.finalize()),
        };
        match &file.digest {
            FileDigest::Sha256(expected) | FileDigest::GitBlob(expected) => actual == *expected,
        }
    }
}

/// Why one attempt stopped.
enum Stop {
    /// It may work if tried again.
    Brief(LocalSpeechError),
    /// It will not.
    Final(LocalSpeechError),
}

/// A file being received.
struct Partial<'a> {
    file: &'a RemoteFile,
    out: tokio::fs::File,
    hasher: Hasher,
    held: u64,
    /// The whole download's count, shown as its progress.
    received: &'a AtomicU64,
}

impl Partial<'_> {
    /// Forgets what arrived: the server sent the file from its start again.
    async fn restart(&mut self) -> Result<(), LocalSpeechError> {
        self.out.flush().await.map_err(disk)?;
        self.out.set_len(0).await.map_err(disk)?;
        self.out.rewind().await.map_err(disk)?;
        self.hasher = Hasher::new(self.file);
        self.received.fetch_sub(self.held, Ordering::Relaxed);
        self.held = 0;
        Ok(())
    }

    async fn attempt(&mut self, http: &reqwest::Client) -> Result<(), Stop> {
        let size = self.file.size;
        let unexpected = || {
            Stop::Final(LocalSpeechError::Download(
                "the server sent a different file from the one rein expects".into(),
            ))
        };
        let mut request = http.get(&self.file.url);
        if self.held > 0 {
            request = request.header(RANGE, format!("bytes={}-", self.held));
        }
        let mut response = request.send().await.map_err(network)?;
        let status = response.status();
        if status == StatusCode::PARTIAL_CONTENT && self.held > 0 {
            let wanted = format!("bytes {}-{}/{size}", self.held, size - 1);
            let given = response
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|value| value.to_str().ok());
            if given != Some(wanted.as_str())
                || response
                    .content_length()
                    .is_some_and(|length| length != size - self.held)
            {
                return Err(unexpected());
            }
        } else if status == StatusCode::OK {
            if self.held > 0 {
                self.restart().await.map_err(Stop::Final)?;
            }
            if response
                .content_length()
                .is_some_and(|length| length != size)
            {
                return Err(unexpected());
            }
        } else {
            let error = LocalSpeechError::Download(format!("the server answered {status}"));
            let brief = status.is_server_error()
                || status == StatusCode::TOO_MANY_REQUESTS
                || status == StatusCode::REQUEST_TIMEOUT;
            return Err(if brief {
                Stop::Brief(error)
            } else {
                Stop::Final(error)
            });
        }
        while let Some(chunk) = response.chunk().await.map_err(network)? {
            let length = chunk.len() as u64;
            if self.held + length > size {
                return Err(unexpected());
            }
            self.out
                .write_all(&chunk)
                .await
                .map_err(|error| Stop::Final(disk(error)))?;
            self.hasher.update(&chunk);
            self.held += length;
            self.received.fetch_add(length, Ordering::Relaxed);
        }
        if self.held < size {
            return Err(Stop::Brief(LocalSpeechError::Download(
                "the connection closed early".into(),
            )));
        }
        Ok(())
    }
}

/// A transport failure, without its address: a redirect's holds a signature.
fn network(error: reqwest::Error) -> Stop {
    Stop::Brief(LocalSpeechError::Download(format!(
        "could not reach the server: {}",
        error.without_url()
    )))
}

/// A failure to write, in words a person can act on.
pub(super) fn disk(error: std::io::Error) -> LocalSpeechError {
    LocalSpeechError::Local(match error.kind() {
        std::io::ErrorKind::StorageFull => "there is not enough free disk space".into(),
        std::io::ErrorKind::PermissionDenied => {
            "rein may not write to its data folder on this computer".into()
        }
        _ => error.to_string(),
    })
}

/// The catalog pins both the origin and the exact bytes. A different
/// revision cannot pick up an old download even when the name is reused.
pub(super) fn key(file: &RemoteFile) -> String {
    let mut hash = Sha256::new();
    hash.update(file.name);
    hash.update([0]);
    hash.update(&file.url);
    hash.update(file.size.to_le_bytes());
    match &file.digest {
        FileDigest::Sha256(value) | FileDigest::GitBlob(value) => hash.update(value),
    }
    hex::encode(hash.finalize())
}

/// Downloads `file` into its private cache entry. A file already complete
/// still goes through the same digest check before it can be installed.
pub(super) async fn fetch(
    http: &reqwest::Client,
    file: &RemoteFile,
    to: &Path,
    received: &AtomicU64,
    stopped: &mut tokio::sync::oneshot::Receiver<()>,
) -> Result<(), LocalSpeechError> {
    // A cancelled job no longer owns the download, so its result is
    // discarded. Let outstanding disk writes finish before a retry opens it.
    let cancelled = || LocalSpeechError::Download("download cancelled".into());
    let mut options = tokio::fs::OpenOptions::new();
    options.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    let mut out = options.open(to).await.map_err(disk)?;
    let metadata = out.metadata().await.map_err(disk)?;
    if !metadata.is_file() {
        return Err(LocalSpeechError::Local(
            "invalid speech download file".into(),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return Err(LocalSpeechError::Local(
                "unexpected link to a speech download".into(),
            ));
        }
    }
    if metadata.len() > file.size {
        out.set_len(0).await.map_err(disk)?;
    }
    let mut partial = Partial {
        file,
        out,
        hasher: Hasher::new(file),
        held: 0,
        received,
    };
    if metadata.len() > 0 && metadata.len() <= file.size {
        let mut buffer = vec![0; 256 * 1024];
        while partial.held < metadata.len() {
            let read = tokio::select! {
                biased;
                _ = &mut *stopped => return Err(cancelled()),
                read = partial.out.read(&mut buffer) => read.map_err(disk)?,
            };
            if read == 0 || partial.held + read as u64 > metadata.len() {
                return Err(LocalSpeechError::Local(
                    "a speech download changed while reading it".into(),
                ));
            }
            partial.hasher.update(&buffer[..read]);
            partial.held += read as u64;
            received.fetch_add(read as u64, Ordering::Relaxed);
        }
    }
    let mut failures = 0;
    while partial.held < file.size {
        let before = partial.held;
        let attempt = tokio::select! {
            biased;
            _ = &mut *stopped => {
                partial.out.flush().await.map_err(disk)?;
                return Err(cancelled());
            }
            attempt = partial.attempt(http) => attempt,
        };
        match attempt {
            Ok(()) => break,
            Err(Stop::Final(error)) => {
                partial.out.flush().await.map_err(disk)?;
                return Err(error);
            }
            Err(Stop::Brief(error)) => {
                failures = if partial.held > before {
                    1
                } else {
                    failures + 1
                };
                partial.out.flush().await.map_err(disk)?;
                if failures >= MAX_FAILURES {
                    return Err(error);
                }
                tokio::select! {
                    _ = &mut *stopped => return Err(cancelled()),
                    _ = tokio::time::sleep(RETRY_WAIT * 2_u32.pow(failures - 1)) => {}
                }
            }
        }
    }
    // A write that failed in the background is reported by the flush.
    partial.out.flush().await.map_err(disk)?;
    partial.out.sync_all().await.map_err(disk)?;
    if partial.hasher.matches(file) {
        Ok(())
    } else {
        drop(partial.out);
        tokio::fs::remove_file(to).await.map_err(disk)?;
        Err(LocalSpeechError::Download(
            "a downloaded file failed its integrity check".into(),
        ))
    }
}

/// Unpacks `program` and the shared libraries from the zip `archive` into
/// `into`, flat: only a file's own name is used, so no entry can land
/// anywhere else.
pub(super) fn unpack(archive: &Path, into: &Path, program: &str) -> Result<(), LocalSpeechError> {
    let broken = |error: zip::result::ZipError| {
        LocalSpeechError::Local(format!("could not unpack the speech program: {error}"))
    };
    let mut zip =
        zip::ZipArchive::new(std::fs::File::open(archive).map_err(disk)?).map_err(broken)?;
    for index in 0..zip.len() {
        let entry = zip.by_index(index).map_err(broken)?;
        if !entry.is_file() {
            continue;
        }
        let path = entry.name().to_owned();
        let Some(name) = Path::new(&path).file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let library = path.starts_with("sherpa_onnx/lib/")
            && [".so", ".dylib", ".dll"]
                .iter()
                .any(|suffix| name.ends_with(suffix));
        if name != program && !library {
            continue;
        }
        if entry.size() > MAX_UNPACKED_BYTES {
            return Err(LocalSpeechError::Local(
                "the speech program is unreasonably large".into(),
            ));
        }
        let target = into.join(name);
        let mut options = std::fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o700);
        }
        let mut out = options.open(&target).map_err(disk)?;
        std::io::copy(&mut entry.take(MAX_UNPACKED_BYTES), &mut out).map_err(disk)?;
        out.sync_all().map_err(disk)?;
    }
    Ok(())
}
