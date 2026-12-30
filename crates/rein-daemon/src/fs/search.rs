//! Streamed workspace search over `ignore` + `grep-searcher`.
//!
//! The walker uses the same ignore stack as the file tree (`.gitignore`,
//! global excludes, hidden files shown), and `grep-searcher` handles line
//! numbers, binary detection and bounded buffers. Results are pushed in bounded
//! batches so a huge hit set cannot stall the socket or allocate the world:
//! the client renders them as they arrive and can dismiss the search.

use std::io::{self, Read as _};
use std::path::{Path, PathBuf};

use grep_matcher::{ByteSet, LineMatchKind, Match, Matcher, NoCaptures, NoError};
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::{BinaryDetection, SearcherBuilder, Sink, SinkMatch};
use rein_protocol::FsSearchMatch;
use tokio::sync::mpsc;

use super::paths::FsError;

/// How many matches travel in one batch.
pub(crate) const BATCH: usize = 50;

/// Files larger than this are not searched: a minified bundle or a log that
/// is not ignored would otherwise be read whole (t3code #52888).
const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;

/// The most memory the searcher may use for one line. A longer line ends the
/// search of its file instead of growing the buffer without bound.
const HEAP_LIMIT: usize = 2 * 1024 * 1024;

/// The most characters of a matched line a result carries.
const PREVIEW_CHARS: usize = 240;

/// How much of a long line is kept before the match it is cut around.
const PREVIEW_LEAD: usize = 60;

/// One search request after the service has authorised the root.
#[derive(Clone, Debug)]
pub struct SearchOptions {
    /// Canonical workspace root.
    pub workspace: PathBuf,
    /// Literal text or regular expression.
    pub query: String,
    /// Treat `query` as a regular expression.
    pub regex: bool,
    /// Match case exactly.
    pub case_sensitive: bool,
    /// Optional glob filter.
    pub glob: Option<String>,
    /// Hard result cap.
    pub max_results: usize,
}

/// Builds the matcher and starts the worker thread.
///
/// A malformed regular expression is rejected here, before any work starts, so
/// the client gets an error response rather than an empty result set. The
/// worker stops at the next file once the receiver is dropped: the search was
/// cancelled, replaced, or its connection closed.
pub fn spawn(
    search_id: &str,
    options: SearchOptions,
) -> Result<mpsc::Receiver<rein_protocol::FsSearchBatch>, FsError> {
    static WORKERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(32);
    let slot = WORKERS
        .try_acquire()
        .map_err(|_| FsError::Io("Too many active searches. Try again.".into()))?;
    let matcher = matcher(&options)?;
    let (tx, rx) = mpsc::channel(32);
    let id = search_id.to_owned();

    std::thread::Builder::new()
        .name("rein-fssearch".into())
        .spawn(crate::server::checked_worker(move || {
            let _slot = slot;
            run(&id, &options, &matcher, &tx);
        }))
        .map_err(|error| FsError::Io(format!("spawn search worker: {error}")))?;

    Ok(rx)
}

/// The query's matcher. The searcher hands an anchored pattern one line at a
/// time and takes off its "\n"; this takes off a "\r" as well, so `$` finds the
/// end of a line in files with either ending. A pattern without anchors is
/// looked for in the whole buffer, which is much faster.
struct LineMatcher {
    inner: RegexMatcher,
    regex: bool,
    explicit_cr: bool,
}

impl LineMatcher {
    // Use the same line for matching and for finding the preview column.
    // Only retry with the ending intact when the pattern asks for it.
    fn on_line<T>(
        &self,
        haystack: &[u8],
        at: usize,
        find: impl Fn(&[u8], usize) -> Result<Option<T>, NoError>,
    ) -> Result<Option<T>, NoError> {
        if at > haystack.len() {
            return Ok(None);
        }
        if self.regex
            && let Some(line) = haystack.strip_suffix(b"\r")
        {
            let found = if at <= line.len() {
                find(line, at)?
            } else {
                None
            };
            if found.is_some() || !self.explicit_cr {
                return Ok(found);
            }
        }
        find(haystack, at)
    }
}

impl Matcher for LineMatcher {
    type Captures = NoCaptures;
    type Error = NoError;

    fn find_at(&self, haystack: &[u8], at: usize) -> Result<Option<Match>, NoError> {
        self.on_line(haystack, at, |line, at| self.inner.find_at(line, at))
    }

    fn new_captures(&self) -> Result<NoCaptures, NoError> {
        Ok(NoCaptures::new())
    }

    fn shortest_match_at(&self, haystack: &[u8], at: usize) -> Result<Option<usize>, NoError> {
        self.on_line(haystack, at, |line, at| {
            self.inner.shortest_match_at(line, at)
        })
    }

    fn non_matching_bytes(&self) -> Option<&ByteSet> {
        self.inner.non_matching_bytes()
    }

    fn find_candidate_line(&self, haystack: &[u8]) -> Result<Option<LineMatchKind>, NoError> {
        self.inner.find_candidate_line(haystack)
    }
}

// The matcher accepts hex escapes directly. Translate the control-letter
// spelling only in regexes, skipping escaped backslashes in every case.
fn cr_pattern(pattern: &str) -> (std::borrow::Cow<'_, str>, bool) {
    let mut explicit = false;
    let mut rewritten = String::new();
    let mut start = 0;
    let mut chars = pattern.char_indices();
    while let Some((at, c)) = chars.next() {
        if c == '\r' {
            explicit = true;
        } else if c == '\\' {
            let Some((_, escape)) = chars.next() else {
                break;
            };
            let rest = chars.as_str();
            match escape {
                'r' => explicit = true,
                'c' if rest.starts_with('M') => {
                    explicit = true;
                    rewritten.push_str(&pattern[start..at]);
                    rewritten.push_str(r"\r");
                    let _ = chars.next();
                    start = at + 3;
                }
                'x' | 'u' | 'U' => {
                    let width = match escape {
                        'x' => 2,
                        'u' => 4,
                        _ => 8,
                    };
                    explicit |= match rest.strip_prefix('{') {
                        Some(braced) => braced
                            .trim_start_matches('0')
                            .get(..2)
                            .is_some_and(|end| end.eq_ignore_ascii_case("d}")),
                        None => rest.get(..width).is_some_and(|digits| {
                            digits.trim_start_matches('0').eq_ignore_ascii_case("d")
                        }),
                    };
                }
                _ => {}
            }
        }
    }
    if start == 0 {
        return (pattern.into(), explicit);
    }
    rewritten.push_str(&pattern[start..]);
    (rewritten.into(), explicit)
}

fn matcher(options: &SearchOptions) -> Result<LineMatcher, FsError> {
    let (pattern, explicit_cr) = if options.regex {
        cr_pattern(&options.query)
    } else {
        (options.query.as_str().into(), false)
    };
    RegexMatcherBuilder::new()
        .case_insensitive(!options.case_sensitive)
        .fixed_strings(!options.regex)
        // `.` never matches a carriage return. A line terminator of the matcher's
        // own would refuse a portable pattern such as foo\r?$.
        .crlf(options.regex)
        .line_terminator(None)
        .build(&pattern)
        .map(|inner| LineMatcher {
            inner,
            regex: options.regex,
            explicit_cr,
        })
        .map_err(|error| FsError::Invalid(format!("invalid search pattern: {error}")))
}

/// The walk every look over a whole workspace uses: what the repository
/// ignores is left out, hidden files are not.
pub(super) fn walker(root: &Path) -> ignore::WalkBuilder {
    let mut builder = ignore::WalkBuilder::new(root);
    builder
        .hidden(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .parents(true);
    builder
}

// A cached canonical parent can be replaced by a link between two entries.
// Linux can check every component in the same operation that opens the file.
// Keep the portable pre-open check where that operation is unavailable.
#[derive(Default)]
struct Candidates {
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    portable: bool,
    #[cfg(test)]
    resolutions: usize,
}

impl Candidates {
    fn open(&mut self, path: &Path, cancelled: impl FnOnce() -> bool) -> io::Result<std::fs::File> {
        #[cfg(all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))]
        if !self.portable {
            match open_without_links(path) {
                Err(e) if matches!(e.raw_os_error(), Some(libc::ENOSYS | libc::EPERM)) => {
                    self.portable = true;
                }
                result => return result,
            }
        }
        #[cfg(test)]
        {
            self.resolutions += 1;
        }
        if path.canonicalize()? != path || cancelled() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        std::fs::File::open(path)
    }
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn open_without_links(path: &Path) -> io::Result<std::fs::File> {
    use std::os::fd::FromRawFd;
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: open_how consists of integer fields. The kernel requires
    // any fields we do not use to be zero.
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NONBLOCK) as u64;
    how.resolve = libc::RESOLVE_NO_SYMLINKS;
    // SAFETY: name is NUL terminated and both inputs live for the call.
    // The size passed is that of the initialized structure.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            libc::AT_FDCWD,
            name.as_ptr(),
            &raw const how,
            size_of::<libc::open_how>(),
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a successful openat2 returns a new descriptor we alone own.
    Ok(unsafe { std::fs::File::from_raw_fd(fd as libc::c_int) })
}

/// Walks and searches the workspace, sending batches to `tx`. Returns how
/// many walk entries it looked at.
fn run(
    id: &str,
    options: &SearchOptions,
    matcher: &LineMatcher,
    tx: &mpsc::Sender<rein_protocol::FsSearchBatch>,
) -> usize {
    let Ok(root) = super::PickerRoot::open(options.workspace.clone()) else {
        return 0;
    };
    if !options.workspace.is_absolute()
        || options
            .workspace
            .components()
            .any(|c| c == std::path::Component::ParentDir)
    {
        return 0;
    }
    let mut builder = walker(&options.workspace);
    builder
        .max_filesize(Some(MAX_FILE_BYTES))
        // The worktree trash holds checkouts on their way out (ADR-208).
        .filter_entry(|entry| {
            entry.file_name() != ".git"
                && entry.file_name() != crate::worktrees::trash::TRASH_DIR
        });
    if let Some(glob) = options.glob.as_deref() {
        match ignore::overrides::OverrideBuilder::new(&options.workspace).add(glob) {
            Ok(overrides) => {
                if let Ok(built) = overrides.build() {
                    builder.overrides(built);
                }
            }
            Err(error) => {
                tracing::warn!(pattern = glob, %error, "ignoring invalid search glob");
            }
        }
    }

    let mut searcher = SearcherBuilder::new()
        .line_number(true)
        .binary_detection(BinaryDetection::quit(b'\0'))
        .heap_limit(Some(HEAP_LIMIT))
        .build();
    let mut total = 0usize;
    let mut truncated = false;
    let mut visited = 0usize;
    let mut candidates = Candidates::default();

    for entry in builder.build() {
        // Nobody listens any more: stop before the next file, not after
        // the next full batch (which a rare query may never fill).
        if visited % 256 == 0 && crate::server::check_effect().is_err() {
            return visited;
        }
        if truncated || tx.is_closed() {
            break;
        }
        visited += 1;
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            continue;
        }
        let path = entry.path();
        let Ok(rel) = path.strip_prefix(&options.workspace) else {
            continue;
        };
        let Some(name) = rel.to_str() else { continue };
        if cfg!(unix) && name.contains('\\') {
            continue;
        }
        let relative = name.replace('\\', "/");
        let Ok(file) = candidates.open(path, || tx.is_closed()) else {
            continue;
        };
        let Ok(opened) = same_file::Handle::from_file(file) else {
            continue;
        };
        let mut sink = MatchSink {
            cancelled: Some(tx),
            relative,
            matcher,
            matches: Vec::new(),
            // One more than the cap allows, so reaching the cap is known.
            budget: options.max_results.saturating_sub(total).saturating_add(1),
        };
        if searcher
            .search_reader(matcher, opened.as_file().take(MAX_FILE_BYTES), &mut sink)
            .is_err()
            || sink.matches.is_empty()
            || tx.is_closed()
        {
            continue;
        }
        // A directory can be exchanged for a link between walking and
        // opening. Only publish matches from the same file inside the root.
        let Ok(resolved) = path.canonicalize() else {
            continue;
        };
        if resolved != path
            || root.check().is_err()
            || same_file::Handle::from_path(resolved).ok().as_ref() != Some(&opened)
        {
            continue;
        }
        // Hand off even a single verified match before the next filesystem
        // call can block. The socket forwarder groups small files by time.
        let remaining = options.max_results.saturating_sub(total);
        truncated = sink.matches.len() > remaining;
        sink.matches.truncate(remaining);
        total += sink.matches.len();
        let mut hits = sink.matches.into_iter();
        while !hits.as_slice().is_empty() {
            if tx
                .blocking_send(rein_protocol::FsSearchBatch {
                    search_id: id.to_owned(),
                    results: hits.by_ref().take(BATCH).collect(),
                    done: false,
                    truncated: false,
                })
                .is_err()
            {
                return visited;
            }
        }
    }

    let _ = tx.blocking_send(rein_protocol::FsSearchBatch {
        search_id: id.to_owned(),
        results: Vec::new(),
        done: true,
        truncated,
    });
    visited
}

struct MatchSink<'a> {
    cancelled: Option<&'a mpsc::Sender<rein_protocol::FsSearchBatch>>,
    relative: String,
    matcher: &'a LineMatcher,
    matches: Vec<FsSearchMatch>,
    /// How many matches this file may still add before the search is full.
    budget: usize,
}

impl Sink for MatchSink<'_> {
    type Error = io::Error;

    fn matched(
        &mut self,
        _searcher: &grep_searcher::Searcher,
        mat: &SinkMatch<'_>,
    ) -> Result<bool, Self::Error> {
        if self.cancelled.is_some_and(mpsc::Sender::is_closed) {
            return Ok(false);
        }
        let bytes = mat.bytes();
        let Some(text) = std::str::from_utf8(bytes).ok() else {
            return Ok(self.matches.len() < self.budget);
        };
        let line = text.trim_end_matches(['\n', '\r']);
        let (start, end) = self.locate(text, line.len());
        self.matches.push(FsSearchMatch {
            path: self.relative.clone(),
            line_number: mat.line_number().unwrap_or(1).min(u32::MAX as u64) as u32,
            column: line[..start].chars().count().min(u32::MAX as usize - 1) as u32 + 1,
            preview: preview(line, start, end),
        });
        // Stop reading this file once the search cannot take more.
        Ok(self.matches.len() < self.budget)
    }
}

impl MatchSink<'_> {
    /// The byte range of the first match in `text`, a whole matched line, on
    /// character boundaries and within its first `len` bytes.
    ///
    /// Asked of the matcher itself: a lowercased copy of the line has other
    /// offsets wherever lowercasing changes a character's length.
    fn locate(&self, text: &str, len: usize) -> (usize, usize) {
        let line = text.strip_suffix('\n').unwrap_or(text);
        let Ok(Some(found)) = self.matcher.find(line.as_bytes()) else {
            return (0, 0);
        };
        let boundary = |at: usize| {
            let mut at = at.min(len);
            while !text.is_char_boundary(at) {
                at -= 1;
            }
            at
        };
        (boundary(found.start()), boundary(found.end()))
    }
}

/// At most [`PREVIEW_CHARS`] characters of `line` that show the match at bytes
/// `start..end`: the line's beginning when the match is in it, else a cut
/// that starts a little before the match.
fn preview(line: &str, start: usize, end: usize) -> String {
    if line.len() <= PREVIEW_CHARS || line.chars().count() <= PREVIEW_CHARS {
        return line.to_owned();
    }
    let from = if line[..end].chars().count() < PREVIEW_CHARS {
        0
    } else {
        line[..start]
            .char_indices()
            .rev()
            .nth(PREVIEW_LEAD - 1)
            .map_or(0, |(at, _)| at)
    };
    let mut out = String::new();
    if from > 0 {
        out.push('…');
    }
    let rest = &line[from..];
    // One character is kept for the closing mark, one more for the opening.
    let room = PREVIEW_CHARS - 1 - usize::from(from > 0);
    match rest.char_indices().nth(room) {
        Some((cut, _)) => {
            out.push_str(&rest[..cut]);
            out.push('…');
        }
        None => out.push_str(rest),
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(workspace: &std::path::Path, query: &str, max_results: usize) -> SearchOptions {
        SearchOptions {
            workspace: workspace.canonicalize().unwrap(),
            query: query.to_owned(),
            regex: false,
            case_sensitive: true,
            glob: None,
            max_results,
        }
    }

    fn collect(mut rx: mpsc::Receiver<rein_protocol::FsSearchBatch>) -> (Vec<FsSearchMatch>, bool) {
        let mut found = Vec::new();
        while let Some(batch) = rx.blocking_recv() {
            found.extend(batch.results);
            if batch.done {
                return (found, batch.truncated);
            }
        }
        panic!("the search ended without a final batch");
    }

    #[cfg(unix)]
    #[test]
    fn sibling_opens_count_resolutions_and_refuse_a_replaced_parent() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let folder = root.join("folder");
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(&folder).unwrap();
        let mut candidates = Candidates::default();
        for i in 0..20 {
            let file = folder.join(i.to_string());
            std::fs::write(&file, "ok").unwrap();
            candidates.open(&file, || false).unwrap();
        }
        let expected = 20;
        #[cfg(all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))]
        let expected = if candidates.portable { expected } else { 0 };
        assert_eq!(candidates.resolutions, expected);
        std::fs::write(outside.path().join("private"), "outside").unwrap();
        std::fs::rename(&folder, root.join("moved")).unwrap();
        std::os::unix::fs::symlink(outside.path(), &folder).unwrap();
        assert!(candidates.open(&folder.join("private"), || false).is_err());
    }

    #[test]
    fn a_sparse_match_reaches_the_forwarder_before_the_end_of_the_walk() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a"), "needle").unwrap();
        let mut rx = spawn("rare", options(dir.path(), "needle", 10)).unwrap();
        let first = rx.blocking_recv().unwrap();
        assert_eq!(first.results.len(), 1);
        assert!(!first.done);
        assert!(rx.blocking_recv().unwrap().done);
    }

    #[test]
    fn a_huge_file_is_skipped_and_small_ones_are_searched() {
        let dir = tempfile::tempdir().unwrap();
        // One 9 MB line with the needle in it, like a minified bundle.
        let mut huge = "x".repeat(9 * 1024 * 1024);
        huge.push_str(" needle\n");
        std::fs::write(dir.path().join("bundle.min.js"), huge).unwrap();
        std::fs::write(dir.path().join("notes.txt"), "a needle here\n").unwrap();
        let rx = spawn("s1", options(dir.path(), "needle", 100)).unwrap();
        let (found, truncated) = collect(rx);
        let paths: Vec<_> = found.iter().map(|found| found.path.as_str()).collect();
        assert_eq!(paths, vec!["notes.txt"], "the bundle is not read");
        assert!(!truncated);
    }

    #[test]
    fn a_file_stops_being_read_once_the_search_is_full() {
        let matcher = matcher(&options(std::path::Path::new("."), "hit", 5)).unwrap();
        let text = "hit\n".repeat(100_000);
        let mut sink = MatchSink {
            cancelled: None,
            relative: "many.txt".into(),
            matcher: &matcher,
            matches: Vec::new(),
            budget: 6,
        };
        SearcherBuilder::new()
            .line_number(true)
            .build()
            .search_slice(&matcher, text.as_bytes(), &mut sink)
            .unwrap();
        assert_eq!(sink.matches.len(), 6, "one past the cap, not every line");
    }

    /// A checkout on its way out of a worktree location is not searched
    /// (ADR-208).
    #[test]
    fn the_worktree_trash_is_not_searched() {
        let dir = tempfile::tempdir().unwrap();
        let moved = dir.path().join(".rein-trash").join("0123");
        std::fs::create_dir_all(&moved).unwrap();
        std::fs::write(moved.join("old.txt"), "needle\n").unwrap();
        std::fs::write(dir.path().join("live.txt"), "needle\n").unwrap();
        let rx = spawn("s-trash", options(dir.path(), "needle", 100)).unwrap();
        let (found, _) = collect(rx);
        let paths: Vec<_> = found.iter().map(|found| found.path.as_str()).collect();
        assert_eq!(paths, vec!["live.txt"]);
    }

    fn only_match(text: &str, options: SearchOptions) -> FsSearchMatch {
        std::fs::write(options.workspace.join("a.txt"), text).unwrap();
        let (mut found, _) = collect(spawn("s-one", options).unwrap());
        assert_eq!(found.len(), 1, "{found:?}");
        found.remove(0)
    }

    fn loose(workspace: &std::path::Path, query: &str) -> SearchOptions {
        SearchOptions {
            case_sensitive: false,
            ..options(workspace, query, 100)
        }
    }

    /// Lowercasing `İ` or `ẞ` changes how many bytes it takes, so an offset in
    /// a lowercased line is not one in the line.
    #[test]
    fn a_match_after_letters_that_change_length_in_lowercase_is_placed() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(only_match("İİİ ab\n", loose(dir.path(), "ab")).column, 5);
        assert_eq!(only_match("ẞéx\n", loose(dir.path(), "x")).column, 3);
        assert_eq!(
            only_match("ÉCOLE Été\r\n", loose(dir.path(), "été")).column,
            7
        );
    }

    #[test]
    fn a_match_far_along_a_line_is_in_its_preview() {
        let dir = tempfile::tempdir().unwrap();
        let line = format!("{}needle{}\n", "é".repeat(5_000), "z".repeat(5_000));
        let found = only_match(&line, loose(dir.path(), "NEEDLE"));
        assert_eq!(found.column, 5_001);
        assert_eq!(found.preview.chars().count(), PREVIEW_CHARS);
        let lead = format!("…{}needle", "é".repeat(PREVIEW_LEAD));
        assert!(found.preview.starts_with(&lead), "{}", found.preview);
        assert!(found.preview.ends_with("z…"), "{}", found.preview);

        // At the very end nothing follows, so nothing is marked as cut.
        let line = format!("{}needle\n", "é".repeat(5_000));
        let found = only_match(&line, loose(dir.path(), "needle"));
        assert!(found.preview.ends_with("éneedle"), "{}", found.preview);

        // A match near the start keeps the line's beginning.
        let line = format!("a needle {}\n", "z".repeat(5_000));
        let found = only_match(&line, loose(dir.path(), "needle"));
        assert!(found.preview.starts_with("a needle z"), "{}", found.preview);
        assert_eq!(found.preview.chars().count(), PREVIEW_CHARS);
    }

    #[test]
    fn regex_line_ends_exclude_the_carriage_return_and_keep_columns() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("mixed"), "é 1;\r\n犬 1;\nx 1;").unwrap();
        let find = |query| {
            collect(
                spawn(
                    "mixed",
                    SearchOptions {
                        regex: true,
                        ..options(dir.path(), query, 20)
                    },
                )
                .unwrap(),
            )
            .0
        };
        let hits = find("1;$");
        assert_eq!(hits.len(), 3);
        for (i, hit) in hits.iter().enumerate() {
            assert_eq!(hit.line_number, i as u32 + 1);
            assert_eq!(hit.column, 3);
            assert!(hit.preview.ends_with("1;"));
        }
        for query in [
            r"1;\r$",
            r"1;\x0d$",
            r"1;\x0D$",
            r"1;\u000D$",
            r"1;\U0000000d$",
            r"1;\u{D}$",
            r"1;\x{0d}$",
            r"1;\cM$",
            "1;\r$",
        ] {
            assert_eq!(find(query), &hits[..1], "{query:?}");
        }
        assert!(find(r"\s$").is_empty());
        assert!(find(r"\\r|\\cM|\\u000D|\s$").is_empty());
        assert_eq!(cr_pattern(r"\\cM\cM\cM").0, r"\\cM\r\r");
        assert!(find("1;.$").is_empty());
        // Without an anchor the whole buffer is searched at once.
        assert!(find("1;.").is_empty());
        // An empty line has nothing but its ending, and a full one is none.
        assert!(find("^$").is_empty());
        assert_eq!(find(r"1;\r?$"), hits);
        assert_eq!(
            collect(spawn("literal", options(dir.path(), "1;\r", 20)).unwrap())
                .0
                .len(),
            1
        );
    }

    #[test]
    fn a_regex_match_reports_its_own_column() {
        let dir = tempfile::tempdir().unwrap();
        let options = SearchOptions {
            regex: true,
            ..options(dir.path(), r"n\w+e", 100)
        };
        assert_eq!(only_match("a needle\n", options).column, 3);
    }

    #[test]
    fn a_capped_search_reports_truncation() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("many.txt"), "hit\n".repeat(1_000)).unwrap();
        let rx = spawn("s2", options(dir.path(), "hit", 10)).unwrap();
        let (found, truncated) = collect(rx);
        assert_eq!(found.len(), 10);
        assert!(truncated);
    }

    #[test]
    fn a_cancelled_search_stops_on_the_first_match_inside_a_file() {
        let matcher = matcher(&options(Path::new("."), "hit", 500)).unwrap();
        let (tx, rx) = mpsc::channel(1);
        let mut sink = MatchSink {
            cancelled: Some(&tx),
            relative: "a".into(),
            matcher: &matcher,
            matches: vec![],
            budget: 500,
        };
        drop(rx);
        SearcherBuilder::new()
            .build()
            .search_slice(&matcher, b"hit\nhit\n", &mut sink)
            .unwrap();
        assert!(sink.matches.is_empty());
    }

    #[test]
    fn a_search_nobody_listens_to_stops_at_the_next_entry() {
        let dir = tempfile::tempdir().unwrap();
        for index in 0..200 {
            std::fs::write(dir.path().join(format!("f{index}.txt")), "nothing\n").unwrap();
        }
        let options = options(dir.path(), "absent", 100);
        let matcher = matcher(&options).unwrap();
        let (tx, rx) = mpsc::channel(32);
        drop(rx);
        let visited = run("s3", &options, &matcher, &tx);
        assert_eq!(visited, 0, "a closed search walks nothing");
    }
}
