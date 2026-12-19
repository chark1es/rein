//! Resolve an observed path in the immutable pre-turn tree. Never infer
//! absence from a failed git command, a missing object or a tool observation.

use std::path::Path;

use unicode_normalization::UnicodeNormalization;

use crate::worktrees::git;

/// Use the same repository environment as the original checkpoint.
fn run_git(root: &Path, args: &[&str]) -> Option<Vec<u8>> {
    git::run_bytes_with_timeout(&git::norm(root), args, git::observation_timeout()).ok()
}

pub(super) fn identity(path: &str) -> String {
    // Conservatively reject case and normalization aliases even on a
    // case-sensitive volume. Never let a second spelling win Revert All.
    path.nfd().collect::<String>().to_uppercase().to_lowercase()
}

/// Some(None) is a proven absence. None means we cannot safely decide.
pub(super) fn lookup(
    root: &Path,
    tree: &str,
    prefix: &str,
    ignored: &[String],
    rel: &str,
    cap: u64,
) -> Option<Option<Vec<u8>>> {
    let path = format!("{prefix}{rel}");
    let key = identity(&path);
    if ignored.iter().any(|name| {
        let ignored = identity(name.trim_end_matches('/'));
        key == ignored
            || key
                .strip_prefix(&ignored)
                .is_some_and(|tail| tail.starts_with('/'))
    }) || key
        .split('/')
        .any(|part| part == ".git" || part.contains(':') || part.ends_with([' ', '.']))
    {
        return None;
    }
    // Walk one directory at a time. A pathspec miss cannot distinguish a
    // case alias or a child of a symlink/submodule from a real absence.
    let mut object = tree.to_owned();
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        if !matches!(object.len(), 40 | 64) || !object.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let raw = run_git(
            root,
            &[
                "--no-replace-objects",
                "ls-tree",
                "-zl",
                "--full-tree",
                &object,
            ],
        )?;
        if !raw.is_empty() && raw.last() != Some(&0) {
            return None;
        }
        let mut found = None;
        let wanted = identity(part);
        for row in std::str::from_utf8(&raw).ok()?.split_terminator('\0') {
            let (header, name) = row.split_once('\t')?;
            if identity(name) == wanted {
                if name != part || found.is_some() {
                    return None;
                }
                found = Some(header);
            }
        }
        let Some(header) = found else {
            return Some(None);
        };
        let mut fields = header.split_whitespace();
        let mode = fields.next()?;
        let kind = fields.next()?;
        object = fields.next()?.to_owned();
        if parts.peek().is_some() {
            if kind != "tree" {
                return None;
            }
            continue;
        }
        if !matches!(mode, "100644" | "100755") || kind != "blob" {
            return None;
        }
        let size = fields.next()?.parse::<u64>().ok()?;
        if size > cap {
            return None;
        }
        let bytes = run_git(root, &["--no-replace-objects", "cat-file", "blob", &object])?;
        return (bytes.len() as u64 == size).then_some(Some(bytes));
    }
    None
}
