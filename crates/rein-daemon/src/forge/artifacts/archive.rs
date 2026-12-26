//! A bounded reader for artifact archives.
//!
//! The archive is written by whoever opened the pull request. It is read from
//! memory and nothing is ever written to disk, so a path in it can name
//! nothing but another file in it. Its own numbers are not trusted: every
//! offset is checked against the bytes that are there, nothing is allocated
//! from a size it states, and a file stops unpacking at [`MAX_FILE_BYTES`].
//!
//! The `zip` crate is not used here because it reserves memory for as many
//! files as the archive claims, and searches the archive again for another
//! directory each time one turns out to be broken.

use std::collections::BTreeMap;
use std::io::Read;
use std::sync::{Arc, Mutex};

use rein_forge::ForgeError;
use rein_protocol::ForgeArtifactEntry;

/// The largest unpacked file that is read.
pub(super) const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;

/// The most files an archive may have.
const MAX_FILES: u64 = 20_000;

/// The longest path a file may have, in bytes.
const MAX_PATH_BYTES: usize = 512;

/// The most files one listing names, and the most path bytes in it, so the
/// answer fits one frame of the secure transport.
const MAX_LISTED: usize = 1_000;
const MAX_LISTED_PATH_BYTES: usize = 96 * 1024;

const END_SIGNATURE: u32 = 0x0605_4b50;
const END64_SIGNATURE: u32 = 0x0606_4b50;
const LOCATOR64_SIGNATURE: u32 = 0x0706_4b50;
const CENTRAL_SIGNATURE: u32 = 0x0201_4b50;
const LOCAL_SIGNATURE: u32 = 0x0403_4b50;

const END_BYTES: usize = 22;
const LOCATOR64_BYTES: usize = 20;
const END64_BYTES: u64 = 56;
const CENTRAL_BYTES: u64 = 46;
const LOCAL_BYTES: u64 = 30;

type Result<T> = std::result::Result<T, ForgeError>;

/// One readable file of the archive.
#[derive(Clone, Debug)]
struct Entry {
    method: u16,
    packed: u64,
    size: u64,
    /// Where its local header starts.
    header: u64,
}

/// An artifact archive held in memory.
pub(super) struct Archive {
    bytes: Vec<u8>,
    files: BTreeMap<String, Entry>,
    /// The file unpacked last: a client reads one file in several parts.
    last: Mutex<Option<(String, Arc<Vec<u8>>)>>,
}

impl Archive {
    /// Reads the archive's directory. Folders, links, encrypted files and
    /// files whose path leaves the archive are left out.
    pub(super) fn open(bytes: Vec<u8>) -> Result<Self> {
        let directory = find_directory(&bytes)?;
        if directory.files > MAX_FILES {
            return Err(ForgeError::TooLarge(format!(
                "the artifact has more than the {MAX_FILES} files rein opens"
            )));
        }
        let mut files = BTreeMap::new();
        let mut at = directory.start;
        for _ in 0..directory.files {
            if u32_at(&bytes, at)? != CENTRAL_SIGNATURE {
                return Err(damaged());
            }
            let name = u64::from(u16_at(&bytes, at + 28)?);
            let extra = u64::from(u16_at(&bytes, at + 30)?);
            let comment = u64::from(u16_at(&bytes, at + 32)?);
            let next = at + CENTRAL_BYTES + name + extra + comment;
            if next > directory.end {
                return Err(damaged());
            }
            let path = slice(&bytes, at + CENTRAL_BYTES, name)?;
            if let Some(path) = clean_path(path)
                && !is_special(&bytes, at)?
            {
                let extra = slice(&bytes, at + CENTRAL_BYTES + name, extra)?;
                files.insert(path, entry(&bytes, at, extra)?);
            }
            at = next;
        }
        Ok(Self {
            bytes,
            files,
            last: Mutex::new(None),
        })
    }

    /// How many readable files there are.
    pub(super) fn total(&self) -> u32 {
        u32::try_from(self.files.len()).unwrap_or(u32::MAX)
    }

    /// The files to show: pages first, `index.html` and the ones nearest the
    /// top before the rest.
    pub(super) fn entries(&self) -> Vec<ForgeArtifactEntry> {
        let mut entries: Vec<ForgeArtifactEntry> = self
            .files
            .iter()
            .map(|(path, entry)| ForgeArtifactEntry {
                path: path.clone(),
                size_bytes: entry.size,
                previewable: is_html(path) && entry.size <= MAX_FILE_BYTES,
            })
            .collect();
        // Stable, so files that tie stay in path order.
        entries.sort_by_key(|entry| {
            let name = entry.path.rsplit('/').next().unwrap_or_default();
            (
                !entry.previewable,
                entry.path.matches('/').count(),
                !name.eq_ignore_ascii_case("index.html"),
            )
        });
        let mut path_bytes = 0;
        entries.truncate(MAX_LISTED);
        entries
            .into_iter()
            .take_while(|entry| {
                path_bytes += entry.path.len();
                path_bytes <= MAX_LISTED_PATH_BYTES
            })
            .collect()
    }

    /// One file, unpacked.
    pub(super) fn read(&self, path: &str) -> Result<Arc<Vec<u8>>> {
        if let Some((last, bytes)) = &*self.lock_last()
            && last == path
        {
            return Ok(Arc::clone(bytes));
        }
        let entry = self
            .files
            .get(path)
            .ok_or_else(|| ForgeError::NotFound("the artifact has no such file".into()))?;
        let bytes = Arc::new(self.unpack(entry)?);
        *self.lock_last() = Some((path.to_owned(), Arc::clone(&bytes)));
        Ok(bytes)
    }

    fn lock_last(&self) -> std::sync::MutexGuard<'_, Option<(String, Arc<Vec<u8>>)>> {
        self.last
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn unpack(&self, entry: &Entry) -> Result<Vec<u8>> {
        if entry.size > MAX_FILE_BYTES {
            return Err(file_too_large());
        }
        if u32_at(&self.bytes, entry.header)? != LOCAL_SIGNATURE {
            return Err(damaged());
        }
        let name = u64::from(u16_at(&self.bytes, entry.header + 26)?);
        let extra = u64::from(u16_at(&self.bytes, entry.header + 28)?);
        let start = entry.header + LOCAL_BYTES + name + extra;
        let packed = slice(&self.bytes, start, entry.packed)?;
        let bytes = match entry.method {
            0 => read_capped(packed)?,
            8 => read_capped(flate2::read::DeflateDecoder::new(packed))?,
            _ => {
                return Err(ForgeError::Unsupported(
                    "the file is compressed in a way rein cannot read".into(),
                ));
            }
        };
        if bytes.len() as u64 != entry.size {
            return Err(damaged());
        }
        Ok(bytes)
    }
}

/// Reads to the end, or fails past [`MAX_FILE_BYTES`] whatever size the
/// archive stated.
fn read_capped(source: impl Read) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    source
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| damaged())?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(file_too_large());
    }
    Ok(bytes)
}

/// Where the list of files is.
struct Directory {
    start: u64,
    end: u64,
    files: u64,
}

/// Finds the list through the record at the very end of the archive.
fn find_directory(bytes: &[u8]) -> Result<Directory> {
    let not_zip = || {
        ForgeError::Unsupported(
            "the artifact is not a ZIP archive; download it on the forge's website".into(),
        )
    };
    let last = bytes.len().checked_sub(END_BYTES).ok_or_else(not_zip)?;
    // Only a comment of at most 64 KiB can follow the record.
    let record = (last.saturating_sub(usize::from(u16::MAX))..=last)
        .rev()
        .find(|&at| {
            u32_at(bytes, at as u64).is_ok_and(|value| value == END_SIGNATURE)
                && u16_at(bytes, at as u64 + 20)
                    .is_ok_and(|comment| at + END_BYTES + usize::from(comment) == bytes.len())
        })
        .ok_or_else(not_zip)?;
    let at = record as u64;
    let files = u16_at(bytes, at + 10)?;
    let size = u32_at(bytes, at + 12)?;
    let start = u32_at(bytes, at + 16)?;

    let (files, size, start, limit) = if files == u16::MAX || size == u32::MAX || start == u32::MAX
    {
        let locator = at.checked_sub(LOCATOR64_BYTES as u64).ok_or_else(damaged)?;
        if u32_at(bytes, locator)? != LOCATOR64_SIGNATURE {
            return Err(damaged());
        }
        let record = u64_at(bytes, locator + 8)?;
        if record
            .checked_add(END64_BYTES)
            .is_none_or(|end| end > locator)
            || u32_at(bytes, record)? != END64_SIGNATURE
        {
            return Err(damaged());
        }
        (
            u64_at(bytes, record + 32)?,
            u64_at(bytes, record + 40)?,
            u64_at(bytes, record + 48)?,
            record,
        )
    } else {
        (u64::from(files), u64::from(size), u64::from(start), at)
    };
    let end = start
        .checked_add(size)
        .filter(|end| *end <= limit)
        .ok_or_else(damaged)?;
    Ok(Directory { start, end, files })
}

/// Whether the file at `at` in the list is encrypted or a symbolic link.
fn is_special(bytes: &[u8], at: u64) -> Result<bool> {
    let encrypted = u16_at(bytes, at + 8)? & 1 != 0;
    let unix = u16_at(bytes, at + 4)? >> 8 == 3;
    let mode = u32_at(bytes, at + 38)? >> 16;
    Ok(encrypted || (unix && mode & 0o170_000 == 0o120_000))
}

/// Reads one row of the list. Sizes that do not fit 32 bits are in `extra`.
fn entry(bytes: &[u8], at: u64, extra: &[u8]) -> Result<Entry> {
    let wide = u64::from(u32::MAX);
    let mut size = u64::from(u32_at(bytes, at + 24)?);
    let mut packed = u64::from(u32_at(bytes, at + 20)?);
    let mut header = u64::from(u32_at(bytes, at + 42)?);
    if size == wide || packed == wide || header == wide {
        let mut field = 0;
        while field + 4 <= extra.len() as u64 {
            let length = u64::from(u16_at(extra, field + 2)?);
            if u16_at(extra, field)? == 1 {
                let values = slice(extra, field + 4, length)?;
                let mut next = 0;
                for value in [&mut size, &mut packed, &mut header] {
                    if *value == wide {
                        *value = u64_at(values, next)?;
                        next += 8;
                    }
                }
                break;
            }
            field += 4 + length;
        }
    }
    // Later arithmetic on it cannot overflow.
    if header >= bytes.len() as u64 {
        return Err(damaged());
    }
    Ok(Entry {
        method: u16_at(bytes, at + 10)?,
        packed,
        size,
        header,
    })
}

/// A path with `/` separators and no empty, `.` or `..` parts, or `None` for
/// a folder and for a path that leaves the archive or cannot be shown.
fn clean_path(raw: &[u8]) -> Option<String> {
    if raw.len() > MAX_PATH_BYTES {
        return None;
    }
    let path = std::str::from_utf8(raw).ok()?.replace('\\', "/");
    if path.ends_with('/') || path.chars().any(char::is_control) {
        return None;
    }
    let parts: Vec<&str> = path
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    (!parts.is_empty() && !parts.contains(&"..")).then(|| parts.join("/"))
}

fn is_html(path: &str) -> bool {
    path.rsplit_once('.').is_some_and(|(_, extension)| {
        extension.eq_ignore_ascii_case("html") || extension.eq_ignore_ascii_case("htm")
    })
}

fn slice(bytes: &[u8], start: u64, length: u64) -> Result<&[u8]> {
    let end = start.checked_add(length).ok_or_else(damaged)?;
    let range = usize::try_from(start).ok().zip(usize::try_from(end).ok());
    range
        .and_then(|(start, end)| bytes.get(start..end))
        .ok_or_else(damaged)
}

fn array<const N: usize>(bytes: &[u8], at: u64) -> Result<[u8; N]> {
    slice(bytes, at, N as u64)?
        .try_into()
        .map_err(|_| damaged())
}

fn u16_at(bytes: &[u8], at: u64) -> Result<u16> {
    array(bytes, at).map(u16::from_le_bytes)
}

fn u32_at(bytes: &[u8], at: u64) -> Result<u32> {
    array(bytes, at).map(u32::from_le_bytes)
}

fn u64_at(bytes: &[u8], at: u64) -> Result<u64> {
    array(bytes, at).map(u64::from_le_bytes)
}

fn damaged() -> ForgeError {
    ForgeError::Parse("the artifact's archive is damaged".into())
}

fn file_too_large() -> ForgeError {
    ForgeError::TooLarge(format!(
        "the file is larger than the {} MiB rein reads from an artifact",
        MAX_FILE_BYTES / (1024 * 1024)
    ))
}

#[cfg(test)]
pub(super) mod tests {
    use std::io::{Cursor, Write};

    use super::*;

    /// An archive as the `zip` crate writes it.
    pub(in crate::forge::artifacts) fn zip(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (index, (name, bytes)) in files.iter().enumerate() {
            let method = if index % 2 == 0 {
                zip::CompressionMethod::Deflated
            } else {
                zip::CompressionMethod::Stored
            };
            writer
                .start_file(
                    *name,
                    zip::write::SimpleFileOptions::default().compression_method(method),
                )
                .expect("start file");
            writer.write_all(bytes).expect("write file");
        }
        writer.finish().expect("finish").into_inner()
    }

    fn paths(archive: &Archive) -> Vec<String> {
        archive
            .entries()
            .into_iter()
            .map(|entry| entry.path)
            .collect()
    }

    /// Where the list of files starts in an archive without a comment.
    fn directory_start(bytes: &[u8]) -> usize {
        let at = bytes.len() - END_BYTES + 16;
        u32::from_le_bytes(bytes[at..at + 4].try_into().expect("four bytes")) as usize
    }

    #[test]
    fn reads_packed_and_stored_files_and_lists_pages_first() {
        let archive = Archive::open(zip(&[
            ("data/app.js", b"run()"),
            ("report/index.html", b"<p>deep"),
            ("about.html", b"<p>about"),
            ("index.html", b"<p>top"),
        ]))
        .expect("open");
        assert_eq!(
            paths(&archive),
            [
                "index.html",
                "about.html",
                "report/index.html",
                "data/app.js"
            ]
        );
        assert_eq!(archive.total(), 4);
        assert_eq!(
            archive.read("data/app.js").expect("packed").as_slice(),
            b"run()"
        );
        assert_eq!(
            archive.read("index.html").expect("stored").as_slice(),
            b"<p>top"
        );
        assert!(matches!(
            archive.read("missing.html"),
            Err(ForgeError::NotFound(_))
        ));
    }

    #[test]
    fn a_path_cannot_leave_the_archive() {
        let archive = Archive::open(zip(&[
            ("../../etc/passwd", b"x"),
            ("ok/../../up.html", b"x"),
            ("/./a//b.html", b"x"),
            ("dir\\page.html", b"x"),
            ("bad\nname.html", b"x"),
        ]))
        .expect("open");
        assert_eq!(paths(&archive), ["a/b.html", "dir/page.html"]);
    }

    #[test]
    fn a_file_stops_unpacking_at_the_limit_whatever_it_claims() {
        let large = vec![b' '; MAX_FILE_BYTES as usize + 1];
        let mut bytes = zip(&[("index.html", &large)]);
        let honest = Archive::open(bytes.clone()).expect("open");
        assert!(!honest.entries()[0].previewable);
        assert!(matches!(
            honest.read("index.html"),
            Err(ForgeError::TooLarge(_))
        ));
        // The same bomb, claiming ten bytes.
        let size = directory_start(&bytes) + 24;
        bytes[size..size + 4].copy_from_slice(&10_u32.to_le_bytes());
        let lying = Archive::open(bytes).expect("open");
        assert!(matches!(
            lying.read("index.html"),
            Err(ForgeError::TooLarge(_))
        ));
    }

    #[test]
    fn a_link_or_an_encrypted_file_is_left_out() {
        let plain = zip(&[("a.html", b"x"), ("b.html", b"x")]);
        let first = directory_start(&plain);
        let mut encrypted = plain.clone();
        encrypted[first + 8] |= 1;
        assert_eq!(paths(&Archive::open(encrypted).expect("open")), ["b.html"]);
        let mut link = plain;
        link[first + 5] = 3;
        link[first + 38..first + 42].copy_from_slice(&(0o120_777_u32 << 16).to_le_bytes());
        assert_eq!(paths(&Archive::open(link).expect("open")), ["b.html"]);
    }

    #[test]
    fn damaged_archives_are_refused_without_a_panic() {
        assert!(matches!(
            Archive::open(b"<html>not a zip</html>".to_vec()),
            Err(ForgeError::Unsupported(_))
        ));
        let whole = zip(&[("index.html", b"<p>hi"), ("app.js", b"run()")]);
        // More files than it has.
        let mut more = whole.clone();
        let count = more.len() - END_BYTES + 10;
        more[count..count + 2].copy_from_slice(&30_000_u16.to_le_bytes());
        assert!(matches!(
            Archive::open(more.clone()),
            Err(ForgeError::TooLarge(_))
        ));
        more[count..count + 2].copy_from_slice(&3_u16.to_le_bytes());
        assert!(matches!(Archive::open(more), Err(ForgeError::Parse(_))));
        // Any one byte changed, and any cut, is an error or a readable file.
        for at in 0..whole.len() {
            let mut changed = whole.clone();
            changed[at] ^= 0xff;
            for bytes in [changed, whole[..at].to_vec()] {
                if let Ok(archive) = Archive::open(bytes) {
                    for path in paths(&archive) {
                        let _ = archive.read(&path);
                    }
                }
            }
        }
    }
}
