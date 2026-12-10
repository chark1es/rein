//! Pure parsing of the local paths an agent names in Markdown (ADR-128).
//!
//! Nothing here touches the filesystem, so every platform's spelling (POSIX,
//! `C:\…`, `C:/…`, `file://`) is tested on every platform. The daemon of the
//! thread's host does the parsing, never the client: a phone or the web app
//! is usually on another machine than the path.

use std::collections::HashSet;

/// A local file a Markdown destination points at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalTarget {
    /// The path, absolute on the daemon's host.
    pub path: String,
    /// One-based line from `:42`, `#L42` or `#L42-L50`.
    pub line: Option<u32>,
    /// One-based column from `:42:7` or `#L42C7`.
    pub column: Option<u32>,
}

/// Every inline link, image and reference-definition destination in `text`,
/// as written (angle brackets removed, escapes kept).
///
/// This is a scanner, not a CommonMark parser: it may find a destination
/// inside a code span that no renderer shows as a link. That only widens what
/// counts as "named by the agent", which is the agent's own text either way.
pub fn markdown_destinations(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let bytes = text.as_bytes();
    let mut index = 0;
    while let Some(offset) = text[index..].find("](") {
        let start = index + offset + 2;
        if let Some((destination, end)) = read_destination(text, start) {
            found.push(destination);
            index = end;
        } else {
            index = start;
        }
        if index >= bytes.len() {
            break;
        }
    }
    for line in text.lines() {
        if let Some(destination) = definition_destination(line) {
            found.push(destination);
        }
    }
    found
}

/// Reads one destination starting at `start` (just after `](`).
fn read_destination(text: &str, start: usize) -> Option<(String, usize)> {
    let rest = &text[start..];
    let trimmed = rest.trim_start_matches([' ', '\t']);
    let skipped = rest.len() - trimmed.len();
    if let Some(inner) = trimmed.strip_prefix('<') {
        let close = inner.find(['>', '\n'])?;
        if inner.as_bytes()[close] != b'>' {
            return None;
        }
        let end = start + skipped + 1 + close + 1;
        return Some((inner[..close].to_owned(), end));
    }
    let mut depth = 0usize;
    let mut escaped = false;
    for (offset, ch) in trimmed.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '(' => depth += 1,
            ')' if depth == 0 => {
                return non_empty(&trimmed[..offset], start + skipped + offset);
            }
            ')' => depth -= 1,
            c if c.is_whitespace() => {
                return non_empty(&trimmed[..offset], start + skipped + offset);
            }
            _ => {}
        }
    }
    non_empty(trimmed, text.len())
}

fn non_empty(destination: &str, end: usize) -> Option<(String, usize)> {
    (!destination.is_empty()).then(|| (destination.to_owned(), end))
}

/// `[label]: destination` at the start of a line.
fn definition_destination(line: &str) -> Option<String> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return None;
    }
    let rest = line[indent..].strip_prefix('[')?;
    let close = rest.find("]:")?;
    if close == 0 {
        return None;
    }
    let value = rest[close + 2..].trim();
    if let Some(inner) = value.strip_prefix('<') {
        return inner.split_once('>').map(|(path, _)| path.to_owned());
    }
    let destination = value.split_whitespace().next()?;
    Some(destination.to_owned())
}

/// Removes CommonMark backslash escapes (`\` before ASCII punctuation).
pub fn unescape(destination: &str) -> String {
    let mut out = String::with_capacity(destination.len());
    let mut chars = destination.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\'
            && let Some(next) = chars.peek()
            && next.is_ascii_punctuation()
        {
            out.push(*next);
            chars.next();
            continue;
        }
        out.push(ch);
    }
    out
}

/// Whether `path` starts with a drive: `C:\` or `C:/`.
pub fn is_windows_drive_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
}

/// `C:%5C…` or `C:%2F…`: a drive path a Markdown renderer percent-encoded.
fn is_encoded_drive(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() >= 5
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (value[2..5].eq_ignore_ascii_case("%5C") || value[2..5].eq_ignore_ascii_case("%2F"))
}

/// Whether `value` starts with a URI scheme (`https:`, `mailto:`), which a
/// drive letter is not.
fn has_scheme(value: &str) -> bool {
    if is_windows_drive_path(value) {
        return false;
    }
    let Some(colon) = value.find(':') else {
        return false;
    };
    let scheme = &value[..colon];
    let mut chars = scheme.chars();
    matches!(chars.next(), Some(first) if first.is_ascii_alphabetic())
        && chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.'))
        // `src/a.ts:42` is a path with a line, not a scheme.
        && !scheme.contains(['/', '\\'])
        && !value[colon + 1..].chars().next().is_some_and(|ch| ch.is_ascii_digit())
}

/// The local file a Markdown destination names, or `None` for a web URL, an
/// anchor, a network share, a `~` path, or a relative path with no workspace.
///
/// A relative path joins `workspace`, the thread's workspace on this host.
pub fn local_target(raw: &str, workspace: Option<&str>) -> Option<LocalTarget> {
    let mut value = raw.trim();
    if let Some(inner) = value.strip_prefix('<').and_then(|v| v.strip_suffix('>')) {
        value = inner.trim();
    }
    if value.is_empty() || value.starts_with(['#', '?']) {
        return None;
    }
    let (path, fragment) = if value.len() >= 5 && value[..5].eq_ignore_ascii_case("file:") {
        file_url_path(value)?
    } else {
        // A Markdown renderer percent-encodes a destination, so a client may
        // send `C:%5Ca.png` for `C:\a.png`.
        let decoded;
        if is_encoded_drive(value) {
            decoded = percent_decode(value);
            value = &decoded;
        }
        // Network paths (`\\host\share`, `//host`) are never read.
        if value.starts_with("//") || value.starts_with("\\\\") || has_scheme(value) {
            return None;
        }
        let (path, fragment) = match value.rfind('#') {
            Some(hash) => (&value[..hash], Some(value[hash + 1..].to_owned())),
            None => (value, None),
        };
        (percent_decode(path), fragment)
    };
    let (path, mut line, mut column) = split_position(&path);
    if line.is_none()
        && let Some(fragment) = fragment.as_deref()
        && let Some((hash_line, hash_column)) = hash_position(fragment)
    {
        line = Some(hash_line);
        column = hash_column;
    }
    if path.is_empty() || path.starts_with('~') || path.starts_with("\\\\") {
        return None;
    }
    let path = if path.starts_with('/') || is_windows_drive_path(&path) {
        path
    } else {
        join_workspace(workspace?, &path)
    };
    Some(LocalTarget { path, line, column })
}

fn file_url_path(value: &str) -> Option<(String, Option<String>)> {
    let url = url::Url::parse(value).ok()?;
    if url.scheme() != "file" {
        return None;
    }
    match url.host_str() {
        None | Some("") | Some("localhost") => {}
        // `file://server/share` is a network path.
        Some(_) => return None,
    }
    let mut path = percent_decode(url.path());
    // `file:///C:/a.png` names `C:/a.png`.
    if path.len() >= 4 && path.starts_with('/') && is_windows_drive_path(&path[1..]) {
        path.remove(0);
    }
    Some((path, url.fragment().map(str::to_owned)))
}

/// Decodes `%20` and friends when the result is valid UTF-8; otherwise the
/// path keeps its spelling, since a file name may contain a literal `%`.
fn percent_decode(value: &str) -> String {
    if !value.contains('%') {
        return value.to_owned();
    }
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) = (hex(bytes[index + 1]), hex(bytes[index + 2]))
        {
            out.push(high * 16 + low);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| value.to_owned())
}

fn hex(byte: u8) -> Option<u8> {
    (byte as char).to_digit(16).map(|digit| digit as u8)
}

fn digits(value: &str) -> Option<u32> {
    (!value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()))
        .then(|| value.parse().ok())
        .flatten()
        .filter(|n| *n > 0)
}

/// Splits `:42`, `:42:7` or `:42-50` off the end of a path.
fn split_position(path: &str) -> (String, Option<u32>, Option<u32>) {
    let parts: Vec<&str> = path.rsplitn(3, ':').collect();
    // `a.ts:42:7`
    if parts.len() == 3
        && let (Some(column), Some(line)) = (digits(parts[0]), digits(parts[1]))
        && !parts[2].is_empty()
        && !is_bare_drive(parts[2])
    {
        return (parts[2].to_owned(), Some(line), Some(column));
    }
    if parts.len() >= 2 {
        let last = parts[0];
        let head = &path[..path.len() - last.len() - 1];
        let line = match last.split_once('-') {
            Some((start, end)) if digits(end).is_some() => digits(start),
            Some(_) => None,
            None => digits(last),
        };
        if let Some(line) = line
            && !head.is_empty()
            && !is_bare_drive(head)
        {
            return (head.to_owned(), Some(line), None);
        }
    }
    (path.to_owned(), None, None)
}

/// `C` alone: what is left of `C:42`, which is not a path with a line.
fn is_bare_drive(head: &str) -> bool {
    head.len() == 1 && head.as_bytes()[0].is_ascii_alphabetic()
}

/// `L42`, `L42C7`, `L42-L50` or `L42-50`.
fn hash_position(fragment: &str) -> Option<(u32, Option<u32>)> {
    let rest = fragment.strip_prefix(['L', 'l'])?;
    let (line, tail) = match rest.find(|ch: char| !ch.is_ascii_digit()) {
        Some(at) => (&rest[..at], &rest[at..]),
        None => (rest, ""),
    };
    let line = digits(line)?;
    if tail.is_empty() {
        return Some((line, None));
    }
    if let Some(column) = tail.strip_prefix(['C', 'c']) {
        return Some((line, Some(digits(column)?)));
    }
    let end = tail.strip_prefix('-')?;
    let end = end.strip_prefix(['L', 'l']).unwrap_or(end);
    digits(end)?;
    Some((line, None))
}

fn join_workspace(workspace: &str, relative: &str) -> String {
    let relative = relative.trim_start_matches("./");
    if is_windows_drive_path(workspace) {
        format!(
            "{}\\{}",
            workspace.trim_end_matches(['\\', '/']),
            relative.replace('/', "\\")
        )
    } else {
        format!("{}/{}", workspace.trim_end_matches('/'), relative)
    }
}

/// One spelling for every way of writing the same path, for comparison only.
///
/// Drive paths compare case-insensitively with either slash, as Windows does,
/// and repeated separators fold. `.` and `..` are not folded: folding them as
/// text disagrees with the filesystem once a directory on the way is a
/// symlink, so a path that has them is never named or served
/// ([`has_dot_segment`]).
pub fn path_key(path: &str) -> String {
    if is_windows_drive_path(path) {
        let lowered = path.replace('/', "\\").to_lowercase();
        let (drive, rest) = lowered.split_at(2);
        let segments: Vec<&str> = rest.split('\\').filter(|s| !s.is_empty()).collect();
        return format!("{drive}\\{}", segments.join("\\"));
    }
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    format!("/{}", segments.join("/"))
}

/// Whether any segment of `path` is `.` or `..`, with either separator.
///
/// The OS resolves `..` after following the symlinks before it, so `/a/l/../x`
/// is `/b/x` when `/a/l` leads to `/b/inner`. Such a path is neither named nor
/// served, on every platform.
pub fn has_dot_segment(path: &str) -> bool {
    path.split(['/', '\\'])
        .any(|segment| segment == "." || segment == "..")
}

/// The comparison key of every local path `text` names, under both readings
/// of its backslashes (an escape, or a Windows separator).
pub fn referenced_keys(text: &str, workspace: Option<&str>, into: &mut HashSet<String>) {
    for destination in markdown_destinations(text) {
        for spelling in [destination.clone(), unescape(&destination)] {
            if let Some(target) = local_target(&spelling, workspace)
                && !has_dot_segment(&target.path)
            {
                into.insert(path_key(&target.path));
            }
        }
    }
}

/// The file name for fallback text: the last segment, never the full path.
pub fn file_name(path: &str) -> String {
    path.rsplit(['/', '\\'])
        .find(|segment| !segment.is_empty())
        .unwrap_or(path)
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(raw: &str) -> Option<LocalTarget> {
        local_target(raw, Some("/work/repo"))
    }

    #[test]
    fn finds_image_link_and_definition_destinations() {
        let text = "See ![shot](/tmp/a.png) and [code](src/a.ts:42).\n\
                    ![spaced](<C:\\Users\\me\\My Shots\\b.png>)\n\
                    [web](https://example.com/x.png) [p](/a/(b).png)\n\
                    [ref]: /tmp/def.png \"title\"\n";
        let found = markdown_destinations(text);
        assert_eq!(
            found,
            vec![
                "/tmp/a.png",
                "src/a.ts:42",
                "C:\\Users\\me\\My Shots\\b.png",
                "https://example.com/x.png",
                "/a/(b).png",
                "/tmp/def.png",
            ]
        );
    }

    #[test]
    fn parses_posix_windows_and_file_urls() {
        assert_eq!(target("/tmp/a.png").unwrap().path, "/tmp/a.png");
        assert_eq!(
            target("C:\\Users\\me\\a.png").unwrap().path,
            "C:\\Users\\me\\a.png"
        );
        assert_eq!(
            target("C:/Users/me/a.png").unwrap().path,
            "C:/Users/me/a.png"
        );
        assert_eq!(
            target("<C:\\Users\\me\\My Shots\\a.png>").unwrap().path,
            "C:\\Users\\me\\My Shots\\a.png"
        );
        assert_eq!(
            target("file:///tmp/a%20b.png").unwrap().path,
            "/tmp/a b.png"
        );
        assert_eq!(
            target("file:///C:/Users/me/a.png").unwrap().path,
            "C:/Users/me/a.png"
        );
        assert_eq!(
            target("file://localhost/tmp/a.png").unwrap().path,
            "/tmp/a.png"
        );
        assert_eq!(target("/tmp/a%20b.png").unwrap().path, "/tmp/a b.png");
    }

    #[test]
    fn reads_a_percent_encoded_drive_path() {
        assert_eq!(
            target("C:%5CUsers%5Cme%5CMy%20Shots%5Ca.png").unwrap().path,
            "C:\\Users\\me\\My Shots\\a.png"
        );
        assert_eq!(target("c:%2Fa.png").unwrap().path, "c:/a.png");
    }

    #[test]
    fn reads_lines_and_columns() {
        let at = target("/work/repo/src/a.ts:42").unwrap();
        assert_eq!(
            (at.path.as_str(), at.line, at.column),
            ("/work/repo/src/a.ts", Some(42), None)
        );
        let at = target("/work/repo/src/a.ts:42:7").unwrap();
        assert_eq!((at.line, at.column), (Some(42), Some(7)));
        let at = target("/work/repo/src/a.ts#L42").unwrap();
        assert_eq!(
            (at.path.as_str(), at.line),
            ("/work/repo/src/a.ts", Some(42))
        );
        let at = target("/work/repo/src/a.ts#L42-L50").unwrap();
        assert_eq!(at.line, Some(42));
        let at = target("/work/repo/src/a.ts#L42C3").unwrap();
        assert_eq!((at.line, at.column), (Some(42), Some(3)));
        let at = target("C:\\repo\\a.ts:12").unwrap();
        assert_eq!((at.path.as_str(), at.line), ("C:\\repo\\a.ts", Some(12)));
        let at = target("file:///tmp/a.ts#L9").unwrap();
        assert_eq!((at.path.as_str(), at.line), ("/tmp/a.ts", Some(9)));
    }

    #[test]
    fn relative_paths_join_the_workspace() {
        assert_eq!(target("src/a.ts").unwrap().path, "/work/repo/src/a.ts");
        assert_eq!(
            target("./shots/a.png").unwrap().path,
            "/work/repo/shots/a.png"
        );
        assert_eq!(
            local_target("shots/a.png", Some("C:\\repo")).unwrap().path,
            "C:\\repo\\shots\\a.png"
        );
        assert_eq!(local_target("shots/a.png", None), None);
    }

    #[test]
    fn urls_anchors_shares_and_home_paths_are_not_local() {
        for raw in [
            "https://example.com/a.png",
            "http://x/a.png",
            "//cdn.example.com/a.png",
            "mailto:me@example.com",
            "javascript:alert(1)",
            "data:image/png;base64,AAAA",
            "#heading",
            "\\\\server\\share\\a.png",
            "file://server/share/a.png",
            "~/a.png",
            "",
        ] {
            assert_eq!(target(raw), None, "{raw}");
        }
    }

    #[test]
    fn keys_match_any_spelling_of_one_path() {
        assert_eq!(
            path_key("C:\\Users\\Me\\a.png"),
            path_key("c:/users/me/a.png")
        );
        assert_eq!(path_key("/tmp//a.png"), path_key("/tmp/a.png"));
        assert_ne!(path_key("/tmp/A.png"), path_key("/tmp/a.png"));
        // `..` is left to the filesystem, never folded as text.
        assert_ne!(path_key("/tmp/x/../a.png"), path_key("/tmp/a.png"));
        assert_ne!(path_key("C:\\..\\a.png"), "c:\\a.png");
    }

    #[test]
    fn dot_segments_are_found_with_either_separator() {
        for path in [
            "/a/l/../shot.png",
            "/a/./shot.png",
            "C:\\a\\..\\shot.png",
            "C:/a/./shot.png",
            "/a/..",
        ] {
            assert!(has_dot_segment(path), "{path}");
        }
        for path in ["/a/..b/shot.png", "/a/.cache/shot.png", "C:\\a\\shot..png"] {
            assert!(!has_dot_segment(path), "{path}");
        }
    }

    #[test]
    fn a_path_with_dot_segments_is_never_named() {
        let mut keys = HashSet::new();
        referenced_keys("![a](/a/l/../shot.png) ![b](/a/./b.png)", None, &mut keys);
        assert!(keys.is_empty(), "{keys:?}");
    }

    #[test]
    fn referenced_keys_read_windows_backslashes_both_ways() {
        let mut keys = HashSet::new();
        referenced_keys(
            "![shot](C:\\Users\\me\\.cache\\a.png) and ![b](/tmp/b\\_c.png)",
            None,
            &mut keys,
        );
        assert!(keys.contains(&path_key("C:\\Users\\me\\.cache\\a.png")));
        assert!(keys.contains(&path_key("/tmp/b_c.png")));
    }

    #[test]
    fn file_names_never_carry_the_directory() {
        assert_eq!(file_name("C:\\Users\\me\\a.png"), "a.png");
        assert_eq!(file_name("/tmp/b.png"), "b.png");
    }
}
