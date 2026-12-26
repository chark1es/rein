//! Downloading one registry program and unpacking it.
//!
//! The archive is untrusted. It is checked against the registry's checksum
//! when there is one, and every entry has to stay in the install's folder.

use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use rein_protocol::ProtoError;
use sha2::{Digest, Sha256};

use super::failed;

/// The largest download, and the largest it may unpack to.
const MAX_DOWNLOAD_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_UNPACKED_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_ENTRIES: usize = 200_000;
/// The download's name while it is unpacked.
const DOWNLOAD: &str = ".rein-download";

/// What a download is, by its address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    TarGz,
    Zip,
    /// The program itself.
    Program,
}

impl Kind {
    /// `None` for an archive rein cannot unpack.
    pub(super) fn of(url: &str) -> Option<Self> {
        let path = url
            .split(['?', '#'])
            .next()
            .unwrap_or(url)
            .to_ascii_lowercase();
        if path.ends_with(".tar.gz") || path.ends_with(".tgz") {
            return Some(Self::TarGz);
        }
        if path.ends_with(".zip") {
            return Some(Self::Zip);
        }
        let other = [
            ".tar", ".bz2", ".tbz2", ".xz", ".txz", ".zst", ".gz", ".7z", ".dmg", ".pkg", ".msi",
            ".deb", ".rpm", ".whl",
        ];
        (!other.iter().any(|end| path.ends_with(end))).then_some(Self::Program)
    }
}

/// Downloads `url` into `directory`, checks it and puts `program` in place.
pub(super) async fn fetch(
    http: &reqwest::Client,
    url: &str,
    sha256: Option<&str>,
    directory: &Path,
    program: &Path,
) -> Result<(), ProtoError> {
    let kind =
        Kind::of(url).ok_or_else(|| failed("this download is in a format rein cannot unpack"))?;
    let file = directory.join(DOWNLOAD);
    let actual = download(http, url, &file).await?;
    if let Some(expected) = sha256
        && !expected.eq_ignore_ascii_case(&actual)
    {
        return Err(failed(format!(
            "the download does not match the registry's checksum (expected {expected}, got {actual})"
        )));
    }
    let directory = directory.to_path_buf();
    let program = program.to_path_buf();
    tokio::task::spawn_blocking(move || put_in_place(kind, &file, &directory, &program))
        .await
        .map_err(|_| failed("unpacking the download stopped"))?
}

/// Streams `url` to `file` and returns its checksum.
async fn download(http: &reqwest::Client, url: &str, file: &Path) -> Result<String, ProtoError> {
    let cut =
        |error: reqwest::Error| failed(format!("the download failed: {}", error.without_url()));
    let disk = |error: std::io::Error| failed(format!("could not save the download: {error}"));
    let mut response = http
        .get(url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(cut)?;
    let mut output = tokio::fs::File::create(file).await.map_err(disk)?;
    let mut hash = Sha256::new();
    let mut size = 0_u64;
    while let Some(chunk) = response.chunk().await.map_err(cut)? {
        size += chunk.len() as u64;
        if size > MAX_DOWNLOAD_BYTES {
            return Err(failed("the download is larger than 1 GB"));
        }
        hash.update(&chunk);
        tokio::io::AsyncWriteExt::write_all(&mut output, &chunk)
            .await
            .map_err(disk)?;
    }
    tokio::io::AsyncWriteExt::flush(&mut output)
        .await
        .map_err(disk)?;
    if size == 0 {
        return Err(failed("the download is empty"));
    }
    Ok(hex::encode(hash.finalize()))
}

/// Unpacks a checked download and makes `program` runnable.
pub(super) fn put_in_place(
    kind: Kind,
    file: &Path,
    directory: &Path,
    program: &Path,
) -> Result<(), ProtoError> {
    let target = directory.join(program);
    let unpacked = match kind {
        Kind::Program => {
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(|error| failed(error.to_string()))?;
            }
            std::fs::rename(file, &target).map_err(|error| error.to_string())
        }
        Kind::TarGz => unpack_tar_gz(file, directory),
        Kind::Zip => unpack_zip(file, directory),
    };
    unpacked.map_err(|reason| failed(format!("could not unpack the download: {reason}")))?;
    if kind != Kind::Program {
        std::fs::remove_file(file)
            .map_err(|error| failed(format!("could not clear the download: {error}")))?;
    }
    // An archive can hold links; the program has to be a file of this install.
    let inside = std::fs::canonicalize(&target)
        .ok()
        .zip(std::fs::canonicalize(directory).ok())
        .is_some_and(|(target, directory)| target.starts_with(directory) && target.is_file());
    if !inside {
        return Err(failed(format!(
            "the download has no program at {}",
            program.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755))
            .map_err(|error| failed(format!("could not make the program runnable: {error}")))?;
    }
    Ok(())
}

fn unpack_tar_gz(file: &Path, directory: &Path) -> Result<(), String> {
    let text = |error: std::io::Error| error.to_string();
    let file = File::open(file).map_err(text)?;
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(file));
    let mut room = Room::default();
    for entry in archive.entries().map_err(text)? {
        let mut entry = entry.map_err(text)?;
        let kind = entry.header().entry_type();
        if kind.is_pax_global_extensions() {
            continue;
        }
        if !(kind.is_file() || kind.is_dir() || kind.is_symlink() || kind.is_hard_link()) {
            return Err("it holds something other than files, folders and links".into());
        }
        room.take(entry.size())?;
        // Refuses a path, or a write through a link, that leaves the folder.
        if !entry.unpack_in(directory).map_err(text)? {
            return Err("it writes outside its folder".into());
        }
    }
    Ok(())
}

fn unpack_zip(file: &Path, directory: &Path) -> Result<(), String> {
    let text = |error: std::io::Error| error.to_string();
    let mut archive =
        zip::ZipArchive::new(File::open(file).map_err(text)?).map_err(|error| error.to_string())?;
    let mut room = Room::default();
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(|error| error.to_string())?;
        let path: PathBuf = entry
            .enclosed_name()
            .map(|path| directory.join(path))
            .ok_or("it writes outside its folder")?;
        if entry.is_dir() {
            std::fs::create_dir_all(&path).map_err(text)?;
            continue;
        }
        if !entry.is_file() {
            return Err("it holds a link, which rein does not unpack from a zip".into());
        }
        // The size in the listing is a claim, so the copy is bounded by it.
        let size = entry.size();
        room.take(size)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(text)?;
        }
        let mode = entry.unix_mode();
        let mut output = File::create(&path).map_err(text)?;
        let copied =
            std::io::copy(&mut entry.by_ref().take(size + 1), &mut output).map_err(text)?;
        if copied != size {
            return Err("a file is not the size it says".into());
        }
        output.flush().map_err(text)?;
        #[cfg(unix)]
        if mode.is_some_and(|mode| mode & 0o111 != 0) {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                .map_err(text)?;
        }
        #[cfg(not(unix))]
        let _ = mode;
    }
    Ok(())
}

/// What is left of the unpacking limits.
#[derive(Default)]
struct Room {
    bytes: u64,
    entries: usize,
}

impl Room {
    fn take(&mut self, size: u64) -> Result<(), String> {
        self.bytes = self.bytes.saturating_add(size);
        self.entries += 1;
        if self.bytes > MAX_UNPACKED_BYTES || self.entries > MAX_ENTRIES {
            return Err("it unpacks to more than rein accepts".into());
        }
        Ok(())
    }
}
