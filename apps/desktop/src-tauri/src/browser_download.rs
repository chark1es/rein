//! What a browser tab's downloads are called and where they go (ADR-259).
//!
//! A person's tab saves a file its page sends to the system's Downloads
//! folder. The page chooses the name, so it is made safe first: no folder, no
//! hidden file, nothing that reads as another kind of file than it is, and
//! never over a file that is there. The shell keeps each download's path to
//! itself: the view only hears a name and an id, and can only ask for that
//! id's file to be shown.
//!
//! The rules are std only, so they are unit-tested without a webview.

// Linux has no browser tabs; the rules are still compiled there for the tests.
#![cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

/// Downloads the tabs may have running at once: a page can start them
/// without being asked.
const MAX_RUNNING: usize = 8;

/// Saved downloads the shell can still show.
const MAX_SAVED: usize = 64;

/// Longest file name kept, in characters; well under what file systems allow.
const MAX_NAME: usize = 120;

/// The name a page's file is saved under, from the one it `suggested`.
pub fn safe_name(suggested: &str) -> String {
    let last = suggested.rsplit(['/', '\\']).next().unwrap_or_default();
    let clean: String = last
        .chars()
        .filter(|c| !c.is_control() && !reorders(*c))
        .map(|c| if r#"<>:"|?*"#.contains(c) { '_' } else { c })
        .collect();
    // Windows drops trailing dots and spaces; a leading dot hides the file.
    let clean = clean
        .trim_start_matches(|c: char| c == '.' || c.is_whitespace())
        .trim_end_matches(|c: char| c == '.' || c.is_whitespace());
    if clean.is_empty() {
        return "download".into();
    }
    let (stem, extension) = split(clean);
    let room = MAX_NAME.saturating_sub(extension.chars().count()).max(1);
    let stem: String = stem.chars().take(room).collect();
    let extension: String = extension.chars().take(MAX_NAME - 1).collect();
    let guard = if reserved(&stem) { "_" } else { "" };
    format!("{guard}{stem}{extension}")
}

/// A character that changes the order text is shown in: with one, a name
/// that ends in `fdp.exe` can read as one that ends in `exe.pdf`.
fn reorders(c: char) -> bool {
    matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// A name Windows gives to a device, whatever extension follows it.
fn reserved(stem: &str) -> bool {
    let name = stem.split('.').next().unwrap_or_default().trim_end();
    let name = name.to_ascii_uppercase();
    let numbered = |prefix: &str| {
        name.strip_prefix(prefix)
            .is_some_and(|n| n.len() == 1 && n.chars().all(|c| c.is_ascii_digit()))
    };
    matches!(name.as_str(), "CON" | "PRN" | "AUX" | "NUL") || numbered("COM") || numbered("LPT")
}

/// A name's stem and its extension, dot included (empty when it has none).
fn split(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(at) if at > 0 => name.split_at(at),
        _ => (name, ""),
    }
}

/// `name` in `dir`, or `name (1)`, `name (2)`, ... when it is `taken`.
fn unique(dir: &Path, name: &str, taken: impl Fn(&Path) -> bool) -> PathBuf {
    let (stem, extension) = split(name);
    let mut path = dir.join(name);
    let mut count = 1;
    while taken(&path) {
        path = dir.join(format!("{stem} ({count}){extension}"));
        count += 1;
    }
    path
}

/// The name a saved path is shown by.
pub fn shown(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

struct Running {
    tab: String,
    url: String,
    path: PathBuf,
}

/// The tabs' downloads: those running, and those saved that can be shown.
#[derive(Default)]
pub struct Downloads {
    running: Vec<Running>,
    saved: VecDeque<(u64, PathBuf)>,
    last: u64,
}

impl Downloads {
    /// Where `tab`'s file from `url` goes in `dir`; none while too many run.
    pub fn start(&mut self, tab: &str, url: &str, dir: &Path, suggested: &str) -> Option<PathBuf> {
        if self.running.len() >= MAX_RUNNING {
            return None;
        }
        // One that runs may not have made its file yet.
        let path = unique(dir, &safe_name(suggested), |path| {
            path.symlink_metadata().is_ok() || self.running.iter().any(|other| other.path == path)
        });
        self.running.push(Running {
            tab: tab.to_owned(),
            url: url.to_owned(),
            path: path.clone(),
        });
        Some(path)
    }

    /// `tab`'s download of `url` ended. macOS does not say which file it was,
    /// so it is the oldest of that address; none for one that was refused.
    pub fn end(&mut self, tab: &str, url: &str) -> Option<PathBuf> {
        let at = self
            .running
            .iter()
            .position(|running| running.tab == tab && running.url == url)?;
        Some(self.running.remove(at).path)
    }

    /// Keeps a saved file, under the id it is shown by.
    pub fn keep(&mut self, path: PathBuf) -> u64 {
        self.last += 1;
        self.saved.push_back((self.last, path));
        if self.saved.len() > MAX_SAVED {
            self.saved.pop_front();
        }
        self.last
    }

    /// The saved file `id` names.
    pub fn saved(&self, id: u64) -> Option<PathBuf> {
        self.saved
            .iter()
            .find(|(known, _)| *known == id)
            .map(|(_, path)| path.clone())
    }

    /// `tab` closed, and its downloads with it.
    pub fn forget(&mut self, tab: &str) {
        self.running.retain(|running| running.tab != tab);
    }
}

/// Marks a saved file as downloaded, so macOS checks an app or a script in it
/// before it first opens, as it does for any browser's download. WebKit does
/// not promise an app that; WebView2 is Edge, which marks its own.
#[cfg(target_os = "macos")]
pub fn quarantine(path: &Path) {
    use std::os::unix::ffi::OsStrExt;

    let Ok(file) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    // flags;time;app;id: a file a browser downloaded, not opened yet.
    let value = format!("0081;{now:x};rein;");
    // SAFETY: both names are NUL-terminated and the value's length is its
    // own; a mark that is already there stays (`XATTR_CREATE`).
    let _ = unsafe {
        libc::setxattr(
            file.as_ptr(),
            c"com.apple.quarantine".as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
            libc::XATTR_CREATE,
        )
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_one_visible_file_and_nothing_else() {
        assert_eq!(safe_name("report.csv"), "report.csv");
        assert_eq!(safe_name("../../.ssh/authorized_keys"), "authorized_keys");
        assert_eq!(safe_name(r"..\..\Startup\run.bat"), "run.bat");
        assert_eq!(safe_name(".bashrc"), "bashrc");
        assert_eq!(safe_name("a\0b\n.txt"), "ab.txt");
        assert_eq!(safe_name("what?: \"x\".txt"), "what__ _x_.txt");
        assert_eq!(safe_name("report.pdf. . "), "report.pdf");
        assert_eq!(safe_name("report\u{202e}fdp.exe"), "reportfdp.exe");
        assert_eq!(safe_name("con.txt"), "_con.txt");
        assert_eq!(safe_name("COM1"), "_COM1");
        assert_eq!(safe_name("common.txt"), "common.txt");
        for empty in ["", "..", "/", " . "] {
            assert_eq!(safe_name(empty), "download", "{empty:?}");
        }
        assert_eq!(safe_name("日本語.pdf"), "日本語.pdf");
    }

    #[test]
    fn a_long_name_keeps_its_extension() {
        let name = safe_name(&format!("{}.csv", "é".repeat(400)));
        assert_eq!(name.chars().count(), MAX_NAME);
        assert!(name.ends_with(".csv"));
        assert!(safe_name(&format!("a.{}", "b".repeat(400))).chars().count() <= MAX_NAME);
    }

    #[test]
    fn a_download_never_lands_on_another_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("data.csv"), "mine").unwrap();
        let mut downloads = Downloads::default();
        let mut start = |name: &str| {
            let path = downloads.start("t1", "http://localhost/x", dir.path(), name);
            shown(&path.unwrap())
        };
        assert_eq!(start("data.csv"), "data (1).csv");
        // The first has not written its file yet; its name is taken all the same.
        assert_eq!(start("data.csv"), "data (2).csv");
        assert_eq!(start("LICENSE"), "LICENSE");
        assert_eq!(start("LICENSE"), "LICENSE (1)");
    }

    #[test]
    fn a_download_ends_once_in_its_own_tab() {
        let dir = tempfile::tempdir().unwrap();
        let mut downloads = Downloads::default();
        let first = downloads
            .start("t1", "http://a/x", dir.path(), "x")
            .unwrap();
        let second = downloads
            .start("t1", "http://a/x", dir.path(), "x")
            .unwrap();
        assert_eq!(downloads.end("t2", "http://a/x"), None);
        assert_eq!(downloads.end("t1", "http://a/x"), Some(first.clone()));
        assert_eq!(downloads.end("t1", "http://a/x"), Some(second));
        assert_eq!(downloads.end("t1", "http://a/x"), None, "it was refused");
        let id = downloads.keep(first.clone());
        assert_eq!(downloads.saved(id), Some(first));
        assert_eq!(downloads.saved(id + 1), None);
    }

    #[test]
    fn a_page_cannot_start_downloads_without_end() {
        let dir = tempfile::tempdir().unwrap();
        let mut downloads = Downloads::default();
        for _ in 0..MAX_RUNNING {
            assert!(
                downloads
                    .start("t1", "http://a/x", dir.path(), "x")
                    .is_some()
            );
        }
        assert!(
            downloads
                .start("t2", "http://a/x", dir.path(), "x")
                .is_none()
        );
        downloads.forget("t1");
        assert!(
            downloads
                .start("t2", "http://a/x", dir.path(), "x")
                .is_some()
        );
    }
}
