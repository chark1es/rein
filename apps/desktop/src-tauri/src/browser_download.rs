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
use std::time::{Duration, Instant};

/// Downloads the tabs may have running at once: a page can start them
/// without being asked.
const MAX_RUNNING: usize = 8;

/// How long the end of a refused download is waited for. The engine cancels
/// it at once and reports that like any failed download, or not at all.
const REFUSAL_ENDS_WITHIN: Duration = Duration::from_secs(5);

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
    /// A failure was reported that may have been this one's or a refused
    /// one's. From then on it no longer keeps its address or its place, but
    /// its file is still known should it be saved after all.
    doubtful_from: Option<Instant>,
}

impl Running {
    /// Whether it still keeps the page from another download.
    fn holds(&self, now: Instant) -> bool {
        self.doubtful_from.is_none_or(|from| now < from)
    }
}

/// A download that was refused and whose end has not been reported yet.
struct Refused {
    tab: String,
    url: String,
    at: Instant,
}

impl Refused {
    /// Whether its end should have come by `now`.
    fn is_late(&self, now: Instant) -> bool {
        now.duration_since(self.at) >= REFUSAL_ENDS_WITHIN
    }
}

/// The tabs' downloads: those running, and those saved that can be shown.
///
/// The engines name a download that ended by its tab and address. Only Windows
/// adds the file, and only when it was saved. So a tab downloads an address
/// once at a time. A failure while a refused one's end is still to come can be
/// either's: nothing is said of it, and the next event decides. When none
/// comes, the address is free again, since the running one may have ended.
#[derive(Default)]
pub struct Downloads {
    running: Vec<Running>,
    refused: Vec<Refused>,
    saved: VecDeque<(u64, PathBuf)>,
    last: u64,
}

impl Downloads {
    /// Where `tab`'s file from `url` goes in `dir`; none while too many run, or
    /// while the tab still downloads that address at `now`.
    pub fn start(
        &mut self,
        tab: &str,
        url: &str,
        dir: &Path,
        suggested: &str,
        now: Instant,
    ) -> Option<PathBuf> {
        let same = |running: &Running| running.tab == tab && running.url == url;
        let holding = self.running.iter().filter(|running| running.holds(now));
        if holding.clone().count() >= MAX_RUNNING || holding.clone().any(same) {
            return None;
        }
        // An older refusal's end is not coming any more, and must not hide this
        // one's. Of the doubtful ones before it only the last is remembered.
        self.refused
            .retain(|refused| refused.tab != tab || refused.url != url || !refused.is_late(now));
        if let Some(last) = self.running.iter().rposition(same) {
            let mut at = 0;
            self.running.retain(|running| {
                at += 1;
                at > last || !same(running)
            });
        }
        // One that runs may not have made its file yet.
        let path = unique(dir, &safe_name(suggested), |path| {
            path.symlink_metadata().is_ok() || self.running.iter().any(|other| other.path == path)
        });
        self.running.push(Running {
            tab: tab.to_owned(),
            url: url.to_owned(),
            path: path.clone(),
            doubtful_from: None,
        });
        Some(path)
    }

    /// `tab` was not let save `url`, for whatever reason, at `now`.
    pub fn refuse(&mut self, tab: &str, url: &str, now: Instant) {
        // One whose address nothing downloads any more has nothing to be
        // mistaken for.
        let running = &self.running;
        self.refused.retain(|refused| {
            !refused.is_late(now)
                || running
                    .iter()
                    .any(|running| running.tab == refused.tab && running.url == refused.url)
        });
        self.refused.push(Refused {
            tab: tab.to_owned(),
            url: url.to_owned(),
            at: now,
        });
    }

    /// `tab`'s download of `url` ended at `now`: its file, or none for one that
    /// was refused, or may have been. `file` is where the engine says it saved
    /// it.
    pub fn end(
        &mut self,
        tab: &str,
        url: &str,
        success: bool,
        file: Option<PathBuf>,
        now: Instant,
    ) -> Option<PathBuf> {
        let same = |running: &Running| running.tab == tab && running.url == url;
        // A refused download never succeeds. When the running one fails too,
        // either order of the two ends leaves one failure to report.
        if !success
            && let Some(at) = self
                .refused
                .iter()
                .position(|refused| refused.tab == tab && refused.url == url)
        {
            let late = self.refused.remove(at).is_late(now);
            let running = self
                .running
                .iter_mut()
                .rfind(|running| same(running) && running.doubtful_from.is_none())?;
            // So late it is most likely the running one's: the view hears it,
            // and hears better if the file is saved after all.
            running.doubtful_from = Some(if late { now } else { now + REFUSAL_ENDS_WITHIN });
            return late.then(|| running.path.clone());
        }
        // A doubtful one and a later one from the same address: the engine's
        // file, or the one that is there, says which was saved.
        let saved = |path: &Path| match &file {
            Some(file) => file == path,
            None => path.exists(),
        };
        let at = self
            .running
            .iter()
            .position(|running| success && same(running) && saved(&running.path))
            .or_else(|| self.running.iter().rposition(same))?;
        let chosen = self.running.remove(at).path;
        Some(file.unwrap_or(chosen))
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
        self.refused.retain(|refused| refused.tab != tab);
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
        let mut address = 0;
        let mut start = |name: &str| {
            address += 1;
            let url = format!("http://localhost/{address}");
            let path = downloads.start("t1", &url, dir.path(), name, Instant::now());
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
        let now = Instant::now();
        let mut start = |tab: &str, url: &str| downloads.start(tab, url, dir.path(), "x", now);
        let first = start("t1", "http://a/x").unwrap();
        let second = start("t1", "http://a/y").unwrap();
        let other = start("t2", "http://a/x").unwrap();
        let mut end = |tab: &str, url: &str, success| downloads.end(tab, url, success, None, now);
        assert_eq!(end("t3", "http://a/x", true), None);
        // Whatever order they end in, each is its own file.
        assert_eq!(end("t2", "http://a/x", false), Some(other));
        assert_eq!(end("t1", "http://a/y", true), Some(second));
        assert_eq!(end("t1", "http://a/x", true), Some(first.clone()));
        assert_eq!(end("t1", "http://a/x", true), None, "it ended already");
        let id = downloads.keep(first.clone());
        assert_eq!(downloads.saved(id), Some(first));
        assert_eq!(downloads.saved(id + 1), None);
    }

    /// Two at once from one address could not be told apart when they end, so
    /// the second is refused, and its own end is not taken for the first's.
    #[test]
    fn an_address_is_downloaded_once_at_a_time_in_a_tab() {
        const URL: &str = "http://a/x";
        let dir = tempfile::tempdir().unwrap();
        let now = Instant::now();
        // The refused one's end comes before or after the running one's, which
        // succeeds or fails.
        for refused_first in [true, false] {
            for success in [true, false] {
                let mut downloads = Downloads::default();
                let path = downloads.start("t1", URL, dir.path(), "x", now).unwrap();
                assert_eq!(downloads.start("t1", URL, dir.path(), "x", now), None);
                downloads.refuse("t1", URL, now);
                let ends = if refused_first {
                    [false, success]
                } else {
                    [success, false]
                };
                let ended: Vec<PathBuf> = ends
                    .into_iter()
                    .filter_map(|success| downloads.end("t1", URL, success, None, now))
                    .collect();
                assert_eq!(ended, [path], "{refused_first} {success}");
                assert!(downloads.start("t1", URL, dir.path(), "x", now).is_some());
            }
        }

        // An engine that never reports a refused one's end hides no failure.
        let mut downloads = Downloads::default();
        let path = downloads.start("t1", URL, dir.path(), "x", now).unwrap();
        downloads.refuse("t1", URL, now);
        let later = now + REFUSAL_ENDS_WITHIN;
        assert_eq!(
            downloads.end("t1", URL, false, None, later),
            Some(path.clone())
        );
        // Nor does one that reports it late hide that the file was saved.
        assert_eq!(downloads.end("t1", URL, true, None, later), Some(path));
    }

    /// The only failure that is reported may be the running one's, on an engine
    /// that says nothing of a refused one. The page can try again.
    #[test]
    fn a_failure_that_may_be_a_refusals_never_blocks_the_address() {
        const URL: &str = "http://a/x";
        let dir = tempfile::tempdir().unwrap();
        let now = Instant::now();
        let mut downloads = Downloads::default();
        let mut start =
            |downloads: &mut Downloads, at| downloads.start("t1", URL, dir.path(), "x", at);
        let first = start(&mut downloads, now).unwrap();
        assert_eq!(start(&mut downloads, now), None);
        downloads.refuse("t1", URL, now);
        assert_eq!(downloads.end("t1", URL, false, None, now), None);
        assert_eq!(start(&mut downloads, now), None, "it may still run");

        let later = now + REFUSAL_ENDS_WITHIN;
        let second = start(&mut downloads, later).unwrap();
        assert_ne!(second, first);
        // The first ran all the while, and both are saved.
        std::fs::write(&first, "first").unwrap();
        assert_eq!(
            downloads.end("t1", URL, true, None, later),
            Some(first.clone())
        );
        std::fs::remove_file(&first).unwrap();
        assert_eq!(downloads.end("t1", URL, true, None, later), Some(second));

        // Again and again, without filling the places other downloads need.
        let mut at = later;
        for _ in 0..MAX_RUNNING * 2 {
            let path = start(&mut downloads, at).unwrap();
            downloads.refuse("t1", URL, at);
            assert_eq!(downloads.end("t1", URL, false, None, at), None);
            at += REFUSAL_ENDS_WITHIN;
            assert!(downloads.running.len() <= 2, "{}", path.display());
        }
        assert!(
            downloads
                .start("t1", "http://a/y", dir.path(), "y", at)
                .is_some()
        );
    }

    #[test]
    fn the_file_the_engine_names_is_the_one_shown() {
        let dir = tempfile::tempdir().unwrap();
        let mut downloads = Downloads::default();
        downloads
            .start("t1", "http://a/x", dir.path(), "x", Instant::now())
            .unwrap();
        let file = dir.path().join("elsewhere");
        let ended = downloads.end("t1", "http://a/x", true, Some(file.clone()), Instant::now());
        assert_eq!(ended, Some(file));
    }

    #[test]
    fn a_page_cannot_start_downloads_without_end() {
        let dir = tempfile::tempdir().unwrap();
        let now = Instant::now();
        let mut downloads = Downloads::default();
        for address in 0..MAX_RUNNING {
            assert!(
                downloads
                    .start("t1", &format!("http://a/{address}"), dir.path(), "x", now)
                    .is_some()
            );
        }
        assert!(
            downloads
                .start("t2", "http://a/x", dir.path(), "x", now)
                .is_none()
        );
        downloads.forget("t1");
        assert!(
            downloads
                .start("t2", "http://a/x", dir.path(), "x", now)
                .is_some()
        );
    }
}
