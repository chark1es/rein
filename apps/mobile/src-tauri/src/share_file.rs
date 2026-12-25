//! Hands a picture (or any file) to the system share sheet.
//!
//! The sheet takes a file, not bytes, so the shared copy goes into a folder of
//! its own in the app's cache, under a name built here: the name the UI sends
//! comes from an agent or another device and must never choose a path. Copies
//! older than a day are deleted at the next start, since the app that received
//! one may read it well after the sheet closed.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

/// The daemon's own limit for one attachment.
const MAX_SHARE_FILE: usize = 50 * 1024 * 1024;
/// The longest file name kept, in bytes, without its extension.
const MAX_STEM: usize = 100;
/// The longest extension kept, in bytes.
const MAX_EXTENSION: usize = 10;
/// How long a shared copy stays in the cache.
const KEEP: Duration = Duration::from_secs(24 * 60 * 60);

#[cfg(any(target_os = "android", target_os = "ios"))]
#[derive(serde::Serialize)]
struct ShareFileArgs<'a> {
    path: &'a str,
    mime: &'a str,
}

/// The bare file name for `name`: its last part, with nothing a path or a
/// file system reads specially.
fn leaf_name(name: &str) -> String {
    let leaf = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let clean: String = leaf
        .chars()
        .filter(|character| !character.is_control())
        .map(|character| match character {
            ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            other => other,
        })
        .collect();
    let clean = clean.trim_matches(|character: char| character == '.' || character.is_whitespace());
    if clean.is_empty() {
        return "file".into();
    }
    let (stem, extension) = match clean.rsplit_once('.') {
        Some((stem, extension)) if extension.len() <= MAX_EXTENSION => (stem, Some(extension)),
        _ => (clean, None),
    };
    let mut end = stem.len().min(MAX_STEM);
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    let stem = &stem[..end];
    match extension {
        Some(extension) => format!("{stem}.{extension}"),
        None => stem.to_string(),
    }
}

/// The media type to offer the file as; anything malformed is plain bytes.
fn media_type(mime: &str) -> &str {
    let valid = mime.len() <= 128
        && mime.split('/').count() == 2
        && mime.split('/').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&byte))
        });
    if valid {
        mime
    } else {
        "application/octet-stream"
    }
}

/// The file's bytes from the base64 the UI sends, up to [`MAX_SHARE_FILE`].
fn decode(data: &str) -> Result<Vec<u8>, String> {
    if data.is_empty() {
        return Err("there is nothing to share".into());
    }
    // Checked on the text first, so an oversized one is never decoded.
    if data.len() > MAX_SHARE_FILE.div_ceil(3) * 4 {
        return Err(format!("the file is larger than {MAX_SHARE_FILE} bytes"));
    }
    STANDARD
        .decode(data)
        .map_err(|error| format!("the file could not be read: {error}"))
}

/// Milliseconds since the epoch; names each shared copy's folder.
fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

/// Where shared copies live inside the app's cache folder.
fn share_root(cache: &Path) -> PathBuf {
    cache.join("shared")
}

/// Writes one copy under `cache` and returns its path.
fn write_copy(cache: &Path, name: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
    let folder = share_root(cache).join(now_ms().to_string());
    std::fs::create_dir_all(&folder)?;
    let path = folder.join(leaf_name(name));
    std::fs::write(&path, bytes)?;
    Ok(path)
}

/// Deletes the copies older than [`KEEP`], and anything not named by
/// [`write_copy`].
fn clear_old(cache: &Path) {
    let Ok(entries) = std::fs::read_dir(share_root(cache)) else {
        return;
    };
    let oldest = now_ms().saturating_sub(KEEP.as_millis());
    for entry in entries.flatten() {
        let made = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u128>().ok());
        if made.is_none_or(|made| made < oldest) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// Deletes old shared copies off the main thread; called once at start.
pub fn clear_old_copies(app: &tauri::AppHandle) {
    use tauri::Manager;
    let Ok(cache) = app.path().app_cache_dir() else {
        return;
    };
    std::thread::spawn(move || clear_old(&cache));
}

/// Opens the system share sheet with a file. `data` is its bytes as base64:
/// Android's IPC carries text only.
#[tauri::command(async)]
pub fn share_file(
    app: tauri::AppHandle,
    name: String,
    mime: String,
    data: String,
) -> Result<(), String> {
    use tauri::Manager;
    let bytes = decode(&data)?;
    let cache = app
        .path()
        .app_cache_dir()
        .map_err(|error| error.to_string())?;
    let path = write_copy(&cache, &name, &bytes).map_err(|error| error.to_string())?;
    let mime = media_type(&mime);

    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let path = path.to_str().ok_or("the cache folder has no usable path")?;
        app.state::<crate::ShareBridge>()
            .0
            .run_mobile_plugin::<()>("shareFile", ShareFileArgs { path, mime })
            .map_err(|error| error.to_string())
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = (path, mime);
        Err("the share sheet is only implemented on the mobile shells".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shared_name_never_leaves_its_folder() {
        assert_eq!(leaf_name("shot.png"), "shot.png");
        assert_eq!(leaf_name("../../etc/passwd"), "passwd");
        assert_eq!(leaf_name("C:\\temp\\a b.jpg"), "a b.jpg");
        assert_eq!(leaf_name(".."), "file");
        assert_eq!(leaf_name("  "), "file");
        assert_eq!(leaf_name("reports/"), "file");
        assert_eq!(leaf_name(".hidden.png"), "hidden.png");
        assert_eq!(leaf_name("a\u{0}b\n:c.png"), "ab_c.png");
    }

    #[test]
    fn a_long_name_keeps_its_extension() {
        let name = leaf_name(&format!("{}.png", "é".repeat(200)));
        assert!(name.ends_with(".png"));
        assert!(name.len() <= MAX_STEM + 4);
    }

    #[test]
    fn a_malformed_media_type_is_plain_bytes() {
        assert_eq!(media_type("image/svg+xml"), "image/svg+xml");
        assert_eq!(media_type("image"), "application/octet-stream");
        assert_eq!(media_type("image/png; a=\"b\""), "application/octet-stream");
    }

    #[test]
    fn a_shared_file_is_bounded() {
        assert!(decode("").is_err());
        assert!(decode("not base64!").is_err());
        assert_eq!(decode("aGk=").expect("decodes"), b"hi");
        let oversized = "A".repeat(MAX_SHARE_FILE.div_ceil(3) * 4 + 4);
        assert!(decode(&oversized).is_err());
    }

    #[test]
    fn old_copies_go_and_recent_ones_stay() {
        let cache = std::env::temp_dir().join(format!("rein-share-{}", std::process::id()));
        let recent = write_copy(&cache, "../new.png", b"new").expect("writes");
        assert!(recent.starts_with(share_root(&cache)));
        let old = share_root(&cache).join("1000");
        std::fs::create_dir_all(&old).expect("creates");
        std::fs::write(old.join("old.png"), b"old").expect("writes");
        clear_old(&cache);
        assert!(recent.exists());
        assert!(!old.exists());
        let _ = std::fs::remove_dir_all(&cache);
    }
}
