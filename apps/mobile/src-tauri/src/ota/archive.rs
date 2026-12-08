//! Downloading and unpacking an interface bundle (ADR-120).
//!
//! The archive is hashed and counted as it streams to disk, and refused the
//! moment it grows past the size its signed manifest gives. Unpacking takes
//! only plain files and folders with relative paths: absolute paths, `..`,
//! symlinks, hard links and device entries are refused outright rather than
//! skipped, because a bundle that carries one was not made by the publish
//! script. Everything lands in a fresh folder that is renamed into
//! `bundles/<id>` only once it is complete and has an `index.html`.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};

/// The most files one bundle may hold.
const MAX_ENTRIES: usize = 20_000;
/// The most bytes one bundle may unpack to (the archive itself is capped at
/// 50 MB; this stops a small archive from expanding without bound).
const MAX_UNPACKED_BYTES: u64 = 400 * 1024 * 1024;

/// Copies `source` to `dest`, refusing more than `expected_size` bytes, and
/// checks the size and SHA-256 at the end.
pub fn download_verified(
    mut source: impl Read,
    dest: &Path,
    expected_size: u64,
    expected_sha256: &str,
) -> Result<(), String> {
    let mut file =
        fs::File::create(dest).map_err(|error| format!("create {}: {error}", dest.display()))?;
    let mut hasher = Sha256::new();
    let mut total: u64 = 0;
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = match source.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(format!("download interrupted: {error}")),
        };
        total += read as u64;
        if total > expected_size {
            return Err(format!(
                "the download is larger than the {expected_size} bytes the manifest gives"
            ));
        }
        hasher.update(&buffer[..read]);
        file.write_all(&buffer[..read])
            .map_err(|error| format!("write {}: {error}", dest.display()))?;
    }
    if total != expected_size {
        return Err(format!(
            "the download is {total} bytes; the manifest gives {expected_size}"
        ));
    }
    let actual = hex(&hasher.finalize());
    if actual != expected_sha256 {
        return Err("the download does not match the manifest's SHA-256".into());
    }
    file.sync_all()
        .map_err(|error| format!("sync {}: {error}", dest.display()))?;
    Ok(())
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

/// Unpacks `archive` (gzip'd tar) into `scratch`, checks it, then renames it
/// to `target`. `scratch` must not exist; it is removed on failure.
pub fn unpack_bundle(archive: &Path, scratch: &Path, target: &Path) -> Result<(), String> {
    let result = unpack_into(archive, scratch).and_then(|()| check_bundle(scratch));
    if let Err(error) = result {
        let _ = fs::remove_dir_all(scratch);
        return Err(error);
    }
    if target.exists() {
        // A complete folder under this id can only come from an earlier
        // rename of the same signed bundle; replace it to be sure.
        fs::remove_dir_all(target)
            .map_err(|error| format!("replace {}: {error}", target.display()))?;
    }
    fs::rename(scratch, target).map_err(|error| {
        let _ = fs::remove_dir_all(scratch);
        format!("move the bundle into place: {error}")
    })
}

fn unpack_into(archive: &Path, scratch: &Path) -> Result<(), String> {
    fs::create_dir_all(scratch.parent().unwrap_or(scratch))
        .map_err(|error| format!("create {}: {error}", scratch.display()))?;
    fs::create_dir(scratch).map_err(|error| format!("create {}: {error}", scratch.display()))?;
    let file =
        fs::File::open(archive).map_err(|error| format!("open {}: {error}", archive.display()))?;
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(io::BufReader::new(file)));
    let entries = tar
        .entries()
        .map_err(|error| format!("read the bundle: {error}"))?;
    let mut count = 0usize;
    let mut unpacked: u64 = 0;
    for entry in entries {
        let mut entry = entry.map_err(|error| format!("read the bundle: {error}"))?;
        count += 1;
        if count > MAX_ENTRIES {
            return Err(format!("the bundle has more than {MAX_ENTRIES} entries"));
        }
        let kind = entry.header().entry_type();
        // PAX headers carry metadata for the next entry; the tar crate folds
        // long names in, and a global header writes nothing.
        if kind.is_pax_global_extensions() || kind.is_pax_local_extensions() {
            continue;
        }
        let raw = entry.path_bytes().into_owned();
        let relative = safe_relative_path(&raw)?;
        if kind.is_dir() {
            if let Some(relative) = relative {
                fs::create_dir_all(scratch.join(relative))
                    .map_err(|error| format!("create a bundle folder: {error}"))?;
            }
            continue;
        }
        if !kind.is_file() {
            return Err(format!(
                "the bundle has a {} entry at {}; only files and folders are allowed",
                kind_name(kind),
                String::from_utf8_lossy(&raw)
            ));
        }
        let Some(relative) = relative else {
            return Err("the bundle has a file with an empty name".into());
        };
        let dest = scratch.join(&relative);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("create a bundle folder: {error}"))?;
        }
        let mut out = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dest)
            .map_err(|error| format!("write {}: {error}", relative.display()))?;
        let budget = MAX_UNPACKED_BYTES - unpacked;
        let copied = io::copy(&mut (&mut entry).take(budget + 1), &mut out)
            .map_err(|error| format!("unpack {}: {error}", relative.display()))?;
        if copied > budget {
            return Err(format!(
                "the bundle unpacks to more than {MAX_UNPACKED_BYTES} bytes"
            ));
        }
        unpacked += copied;
        out.sync_all()
            .map_err(|error| format!("sync {}: {error}", relative.display()))?;
    }
    Ok(())
}

fn kind_name(kind: tar::EntryType) -> &'static str {
    if kind.is_symlink() {
        "symlink"
    } else if kind.is_hard_link() {
        "hard link"
    } else if kind.is_character_special() || kind.is_block_special() {
        "device"
    } else if kind.is_fifo() {
        "FIFO"
    } else {
        "special"
    }
}

/// A tar path made safe to join under the bundle folder, or `None` for the
/// archive root (`./`). Absolute paths, `..`, drive prefixes and backslashes
/// are refused.
fn safe_relative_path(raw: &[u8]) -> Result<Option<PathBuf>, String> {
    let text = std::str::from_utf8(raw)
        .map_err(|_| "the bundle has a path that is not UTF-8".to_string())?;
    if text.contains('\\') || text.contains('\0') {
        return Err(format!("the bundle has an unsafe path {text:?}"));
    }
    if text.starts_with('/') {
        return Err(format!("the bundle has an absolute path {text:?}"));
    }
    let mut out = PathBuf::new();
    for component in Path::new(text).components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("the bundle has an unsafe path {text:?}"));
            }
        }
    }
    Ok((!out.as_os_str().is_empty()).then_some(out))
}

/// A bundle must start at `index.html`, and its HTML must not carry inline
/// scripts, which would need the CSP hashes only the built-in bundle has.
fn check_bundle(root: &Path) -> Result<(), String> {
    let index = root.join("index.html");
    let meta =
        fs::symlink_metadata(&index).map_err(|_| "the bundle has no index.html".to_string())?;
    if !meta.is_file() {
        return Err("the bundle's index.html is not a file".into());
    }
    for html in html_files(root)? {
        let text = fs::read_to_string(&html)
            .map_err(|error| format!("read {}: {error}", html.display()))?;
        if let Some(problem) = inline_script(&text) {
            return Err(format!(
                "{} {problem}; an over-the-air bundle cannot carry inline code",
                html.strip_prefix(root).unwrap_or(&html).display()
            ));
        }
    }
    Ok(())
}

fn html_files(root: &Path) -> Result<Vec<PathBuf>, String> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries =
            fs::read_dir(&dir).map_err(|error| format!("read {}: {error}", dir.display()))?;
        for entry in entries {
            let entry = entry.map_err(|error| format!("read {}: {error}", dir.display()))?;
            let kind = entry
                .file_type()
                .map_err(|error| format!("read {}: {error}", dir.display()))?;
            let path = entry.path();
            if kind.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|ext| ext == "html") {
                out.push(path);
            }
        }
    }
    Ok(out)
}

/// Why `html` would be refused for an inline `<script>`, or `None`.
///
/// Tauri's codegen gives the built-in bundle a SHA-256 for every inline
/// script and adds them to `script-src`. A bundle from disk gets none
/// (`OtaAssets::csp_hashes` returns nothing for it rather than the built-in
/// hashes), so an inline script would be blocked and the bundle would never
/// start. Inline styles are fine: the policy has `style-src 'unsafe-inline'`,
/// and with no nonce added for a downloaded bundle it stays in force. Vite
/// writes no inline script; this check keeps it so.
///
/// `packaging/scripts/ota-html-check.mjs` runs the same steps before a
/// bundle is published; both are tested against
/// `packaging/scripts/ota-html-cases.json`.
pub fn inline_script(html: &str) -> Option<&'static str> {
    let lower = html.to_ascii_lowercase();
    let mut rest = lower.as_str();
    while let Some(start) = rest.find("<script") {
        let after = &rest[start + "<script".len()..];
        // `<scripts>` or `<script-x>` is another element.
        if !after.starts_with(|ch: char| ch.is_ascii_whitespace() || ch == '>' || ch == '/') {
            rest = after;
            continue;
        }
        let Some(tag_end) = after.find('>') else {
            return Some("has an unterminated <script> tag");
        };
        let tag = &after[..tag_end];
        let body = &after[tag_end + 1..];
        let close = body.find("</script").unwrap_or(body.len());
        let inner = body[..close].trim_matches(|ch: char| ch.is_ascii_whitespace());
        if !tag.contains("src=") || !inner.is_empty() {
            return Some("has an inline <script>");
        }
        rest = &body[close..];
    }
    None
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A scratch folder under the target dir's tmp, not the shared /tmp.
    pub(crate) fn scratch(name: &str) -> PathBuf {
        let base = std::env::var_os("CARGO_TARGET_TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let mut random = [0u8; 8];
        getrandom::fill(&mut random).expect("random");
        let dir = base.join(format!("rein-ota-{name}-{}", hex(&random)));
        fs::create_dir_all(&dir).expect("create scratch");
        dir
    }

    pub(crate) enum Item<'a> {
        File(&'a str, &'a [u8]),
        Dir(&'a str),
        Symlink(&'a str, &'a str),
        HardLink(&'a str, &'a str),
        Device(&'a str),
    }

    /// Builds a gzip'd tar, writing names straight into the header so unsafe
    /// paths can be expressed (the tar crate's setters refuse them).
    pub(crate) fn tar_gz(items: &[Item<'_>]) -> Vec<u8> {
        let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::fast(),
        ));
        for item in items {
            let mut header = tar::Header::new_gnu();
            let (name, kind, data, link): (&str, tar::EntryType, &[u8], Option<&str>) = match item {
                Item::File(name, data) => (name, tar::EntryType::Regular, data, None),
                Item::Dir(name) => (name, tar::EntryType::Directory, b"", None),
                Item::Symlink(name, to) => (name, tar::EntryType::Symlink, b"", Some(to)),
                Item::HardLink(name, to) => (name, tar::EntryType::Link, b"", Some(to)),
                Item::Device(name) => (name, tar::EntryType::Char, b"", None),
            };
            {
                let raw = &mut header.as_old_mut().name;
                raw.fill(0);
                raw[..name.len()].copy_from_slice(name.as_bytes());
            }
            if let Some(link) = link {
                let raw = &mut header.as_old_mut().linkname;
                raw.fill(0);
                raw[..link.len()].copy_from_slice(link.as_bytes());
            }
            header.set_entry_type(kind);
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append(&header, data).expect("append");
        }
        builder
            .into_inner()
            .expect("finish tar")
            .finish()
            .expect("finish gzip")
    }

    fn unpack(items: &[Item<'_>]) -> (Result<(), String>, PathBuf) {
        let dir = scratch("unpack");
        let archive = dir.join("bundle.tar.gz");
        fs::write(&archive, tar_gz(items)).expect("write archive");
        let target = dir.join("bundles").join("1-a");
        fs::create_dir_all(target.parent().expect("parent")).expect("bundles");
        let result = unpack_bundle(&archive, &dir.join("tmp").join("x"), &target);
        (result, dir)
    }

    const INDEX: &[u8] =
        b"<!doctype html><html><head><script type=\"module\" src=\"/assets/a.js\"></script></head></html>";

    #[test]
    fn a_plain_bundle_unpacks_into_its_folder() {
        let (result, dir) = unpack(&[
            Item::Dir("./"),
            Item::File("./index.html", INDEX),
            Item::Dir("assets/"),
            Item::File("assets/a.js", b"console.log(1)"),
        ]);
        result.expect("unpacks");
        let target = dir.join("bundles").join("1-a");
        assert_eq!(fs::read(target.join("index.html")).expect("index"), INDEX);
        assert_eq!(
            fs::read(target.join("assets/a.js")).expect("js"),
            b"console.log(1)"
        );
        assert!(!dir.join("tmp").join("x").exists(), "scratch was renamed");
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn unsafe_entries_are_refused_and_leave_nothing_behind() {
        let cases: Vec<(&str, Vec<Item<'_>>)> = vec![
            (
                "parent",
                vec![Item::File("index.html", INDEX), Item::File("../evil", b"x")],
            ),
            (
                "nested parent",
                vec![
                    Item::File("index.html", INDEX),
                    Item::File("a/../../evil", b"x"),
                ],
            ),
            (
                "absolute",
                vec![
                    Item::File("index.html", INDEX),
                    Item::File("/etc/evil", b"x"),
                ],
            ),
            (
                "symlink",
                vec![
                    Item::File("index.html", INDEX),
                    Item::Symlink("assets", "/etc"),
                ],
            ),
            (
                "hard link",
                vec![
                    Item::File("index.html", INDEX),
                    Item::HardLink("b", "index.html"),
                ],
            ),
            (
                "device",
                vec![Item::File("index.html", INDEX), Item::Device("dev")],
            ),
            (
                "backslash",
                vec![
                    Item::File("index.html", INDEX),
                    Item::File("a\\..\\b", b"x"),
                ],
            ),
        ];
        for (why, items) in cases {
            let (result, dir) = unpack(&items);
            assert!(result.is_err(), "{why} was accepted");
            assert!(
                !dir.join("bundles").join("1-a").exists(),
                "{why} left a bundle"
            );
            assert!(!dir.join("tmp").join("x").exists(), "{why} left scratch");
            assert!(!dir.join("evil").exists(), "{why} escaped");
            fs::remove_dir_all(dir).ok();
        }
    }

    #[test]
    fn a_bundle_without_index_html_is_refused() {
        let (result, dir) = unpack(&[Item::File("assets/a.js", b"1")]);
        assert!(result.expect_err("no index").contains("index.html"));
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn inline_code_is_refused() {
        let (result, dir) = unpack(&[Item::File(
            "index.html",
            b"<html><script>alert(1)</script></html>",
        )]);
        assert!(result.expect_err("inline").contains("inline"));
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn the_inline_check_matches_what_vite_writes() {
        assert_eq!(
            inline_script(std::str::from_utf8(INDEX).expect("utf8")),
            None
        );
        // The UI's own source page: external scripts only.
        assert_eq!(
            inline_script(include_str!("../../../../ui/index.html")),
            None
        );
    }

    /// The same cases the publish check runs (`ota-html-check.mjs --self-test`),
    /// so the phone and the publisher refuse exactly the same HTML.
    #[test]
    fn the_inline_check_agrees_with_the_publish_check() {
        #[derive(serde::Deserialize)]
        struct Case {
            html: String,
            refused: Option<String>,
        }
        #[derive(serde::Deserialize)]
        struct Cases {
            cases: Vec<Case>,
        }
        let cases: Cases = serde_json::from_str(include_str!(
            "../../../../../packaging/scripts/ota-html-cases.json"
        ))
        .expect("parse the shared cases");
        assert!(cases.cases.len() >= 10);
        for case in cases.cases {
            assert_eq!(
                inline_script(&case.html),
                case.refused.as_deref(),
                "{:?}",
                case.html
            );
        }
    }

    #[test]
    fn inline_styles_are_allowed() {
        let (result, dir) = unpack(&[Item::File(
            "index.html",
            b"<html><style>p{}</style><script src=/a.js></script></html>",
        )]);
        result.expect("a <style> element is fine under style-src 'unsafe-inline'");
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_download_must_match_its_size_and_hash() {
        let dir = scratch("download");
        let data = b"bundle bytes".to_vec();
        let sha = hex(&Sha256::digest(&data));
        let dest = dir.join("a.tar.gz");
        download_verified(&data[..], &dest, data.len() as u64, &sha).expect("matches");
        assert_eq!(fs::read(&dest).expect("read"), data);

        let error = download_verified(&data[..], &dest, data.len() as u64 - 1, &sha)
            .expect_err("larger than the manifest");
        assert!(error.contains("larger"), "{error}");
        let error =
            download_verified(&data[..], &dest, data.len() as u64 + 1, &sha).expect_err("short");
        assert!(error.contains("bytes"), "{error}");
        let error = download_verified(&data[..], &dest, data.len() as u64, &"0".repeat(64))
            .expect_err("hash");
        assert!(error.contains("SHA-256"), "{error}");
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn an_oversized_stream_stops_at_the_cap() {
        // A reader that never ends: the copy must stop just past the size.
        struct Endless(u64);
        impl Read for Endless {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.0 += buf.len() as u64;
                buf.fill(7);
                Ok(buf.len())
            }
        }
        let dir = scratch("endless");
        let mut source = Endless(0);
        let error =
            download_verified(&mut source, &dir.join("x"), 1000, &"0".repeat(64)).expect_err("cap");
        assert!(error.contains("larger"), "{error}");
        assert!(source.0 <= 64 * 1024, "read {} bytes", source.0);
        fs::remove_dir_all(dir).ok();
    }
}
