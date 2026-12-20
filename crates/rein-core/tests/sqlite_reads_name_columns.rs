//! SQLite reads name their columns (WP66).
//!
//! SQLite re-prepares a statement whose table gained a column after the
//! connection read the schema. A `*` then expands to more columns than sqlx
//! counted at prepare time, which panics the connection's worker thread and
//! silently drops the read's rows. This test fails on any `SELECT *`,
//! `SELECT t.*` or `RETURNING *` in the SQLite stores, so a new wildcard
//! cannot bring that back.

use std::path::{Path, PathBuf};

/// The crates whose SQLite stores are scanned (every `.rs` file under `src`).
///
/// rein-skills is left out until its follow-up names its columns: its tables
/// never gain a column today, so its wildcards cannot misread yet.
const SCANNED: &[&str] = &[
    "rein-core",
    "rein-daemon",
    "rein-harness",
    "rein-mcp",
    "rein-memory",
    "rein-meter",
];

/// Tables a wildcard may still read: they have never been ALTERed, so every
/// connection sees the same columns. Adding a column to one of them means
/// naming its columns first and removing it from this list.
const NEVER_ALTERED: &[&str] = &["workflow_steps", "workflow_triggers"];

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// Byte offsets just past each `SELECT` / `RETURNING` keyword whose next
/// non-space token is `*` or `alias.*`.
fn wildcards(code: &str) -> Vec<usize> {
    let bytes = code.as_bytes();
    let mut found = Vec::new();
    for keyword in ["SELECT", "RETURNING"] {
        let mut from = 0;
        while let Some(at) = code[from..].find(keyword) {
            let start = from + at;
            let end = start + keyword.len();
            from = end;
            let word_start = start == 0 || !is_word(bytes[start - 1]);
            let word_end = end < bytes.len() && bytes[end].is_ascii_whitespace();
            if !word_start || !word_end {
                continue;
            }
            let rest = code[end..].trim_start();
            let rest = rest.trim_start_matches(|c: char| c.is_ascii_alphanumeric() || c == '_');
            if rest.starts_with('*') || rest.starts_with(".*") {
                found.push(end);
            }
        }
    }
    found
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// The file with comment lines blanked, so prose about `SELECT *` is ignored.
fn without_comments(source: &str) -> String {
    source
        .lines()
        .map(|line| {
            if line.trim_start().starts_with("//") {
                ""
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn sqlite_stores_never_read_a_wildcard() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut files = Vec::new();
    for name in SCANNED {
        rust_files(&crates.join(name).join("src"), &mut files);
    }
    assert!(files.len() > 50, "the scan found the crates' sources");

    let mut offenders = Vec::new();
    for file in files {
        let code = without_comments(&std::fs::read_to_string(&file).unwrap());
        for end in wildcards(&code) {
            // The statement's table follows within a line or two.
            let window: String = code[end..].chars().take(160).collect();
            if NEVER_ALTERED
                .iter()
                .any(|table| window.contains(&format!("FROM {table}")))
            {
                continue;
            }
            let line = code[..end].lines().count();
            offenders.push(format!("{}:{line}", file.display()));
        }
    }
    assert!(
        offenders.is_empty(),
        "name the columns instead of `*` (a table that gains a column breaks \
         wildcard reads on pooled connections): {offenders:#?}"
    );
}

#[test]
fn the_scan_catches_every_wildcard_shape() {
    assert_eq!(wildcards("SELECT * FROM t").len(), 1);
    assert_eq!(wildcards("\"SELECT\n   s.* FROM t s\"").len(), 1);
    assert_eq!(wildcards("UPDATE t SET a = 1 RETURNING *").len(), 1);
    assert!(wildcards("SELECT COUNT(*) FROM t").is_empty());
    assert!(wildcards("SELECT a, b FROM t RETURNING a").is_empty());
    assert!(wildcards("RESELECT * x").is_empty());
}
