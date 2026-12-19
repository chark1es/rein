//! Reading files from a downloaded bundle folder (ADR-120). Tauri-free, so
//! the provider's choices are tested on any host.

use std::borrow::Cow;
use std::fs;
use std::path::{Component, Path, PathBuf};

/// One file: from the downloaded bundle when one is served, else built in.
pub fn pick<'a>(
    serving: Option<&Path>,
    key: &str,
    embedded: impl FnOnce() -> Option<Cow<'a, [u8]>>,
) -> Option<Cow<'a, [u8]>> {
    match serving {
        Some(dir) => read_bundle_file(dir, key).map(Cow::Owned),
        None => embedded(),
    }
}

/// Whether an asset key is the bundle's page, which every start loads
/// first (Tauri also answers unknown paths with it).
pub fn is_page(key: &str) -> bool {
    key.trim_start_matches('/') == "index.html"
}

/// Maps an asset key (`/assets/a.js`) to a file under `dir`, refusing any key
/// that could leave it.
pub fn bundle_path(dir: &Path, key: &str) -> Option<PathBuf> {
    let relative = key.trim_start_matches('/');
    if relative.is_empty() || relative.contains('\\') || relative.contains('\0') {
        return None;
    }
    let mut path = dir.to_path_buf();
    for component in Path::new(relative).components() {
        match component {
            Component::Normal(part) => path.push(part),
            _ => return None,
        }
    }
    Some(path)
}

/// Reads one file of a downloaded bundle. Unpacking never creates links, so a
/// plain file under `dir` is the bundle's own.
pub fn read_bundle_file(dir: &Path, key: &str) -> Option<Vec<u8>> {
    let path = bundle_path(dir, key)?;
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() {
        return None;
    }
    fs::read(path).ok()
}

/// Every file's asset key under `dir`, for `Assets::iter`.
pub fn bundle_files(dir: &Path) -> Vec<String> {
    let mut keys = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if kind.is_dir() {
                stack.push(path);
            } else if kind.is_file()
                && let Ok(relative) = path.strip_prefix(dir)
            {
                let parts: Vec<String> = relative
                    .components()
                    .map(|part| part.as_os_str().to_string_lossy().into_owned())
                    .collect();
                keys.push(format!("/{}", parts.join("/")));
            }
        }
    }
    keys.sort();
    keys
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ota::archive::tests::scratch;

    /// `OtaAssets::get`, with the built-in assets standing in as a closure.
    fn resolve(
        serving: Option<&Path>,
        key: &str,
        embedded: impl Fn(&str) -> Option<Vec<u8>>,
    ) -> Option<Vec<u8>> {
        pick(serving, key, || embedded(key).map(Cow::Owned)).map(Cow::into_owned)
    }

    #[test]
    fn a_downloaded_bundle_serves_its_own_files() {
        let dir = scratch("assets");
        fs::create_dir_all(dir.join("assets")).expect("assets");
        fs::write(dir.join("index.html"), b"ota page").expect("index");
        fs::write(dir.join("assets/a.js"), b"ota js").expect("js");
        let embedded = |_: &str| Some(b"built-in".to_vec());

        assert_eq!(
            resolve(Some(&dir), "/index.html", embedded).as_deref(),
            Some(&b"ota page"[..])
        );
        assert_eq!(
            resolve(Some(&dir), "/assets/a.js", embedded).as_deref(),
            Some(&b"ota js"[..])
        );
        // Not per file: a miss is a miss, never a built-in file of another build.
        assert_eq!(resolve(Some(&dir), "/assets/other.js", embedded), None);
        // Nothing outside the bundle folder is reachable.
        for key in [
            "/../secret",
            "/assets/../../secret",
            "/assets\\..\\x",
            "/",
            "",
        ] {
            assert_eq!(resolve(Some(&dir), key, embedded), None, "{key:?}");
        }
        // A folder is not a file.
        assert_eq!(resolve(Some(&dir), "/assets", embedded), None);
        assert_eq!(bundle_files(&dir), vec!["/assets/a.js", "/index.html"]);
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn without_a_downloaded_bundle_the_built_in_one_is_served() {
        let embedded = |key: &str| (key == "/index.html").then(|| b"built-in".to_vec());
        assert_eq!(
            resolve(None, "/index.html", embedded).as_deref(),
            Some(&b"built-in"[..])
        );
    }

    #[test]
    fn only_the_page_counts_as_the_page() {
        assert!(is_page("index.html"));
        assert!(is_page("/index.html"));
        assert!(!is_page("/assets/index.html"));
        assert!(!is_page("/assets/a.js"));
        assert!(!is_page("/"));
    }
}
