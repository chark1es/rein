//! Codex appends renames to a per-home index. One scan shares one bounded
//! snapshot. Project discovery needs no titles, so load it on the blocking
//! worker only when listing sessions or preparing the first Codex thread.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::Deserialize;

const INDEX_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug)]
pub(super) struct CodexNames {
    path: PathBuf,
    entries: OnceLock<HashMap<String, String>>,
}

impl CodexNames {
    pub fn new(home: &Path) -> Self {
        Self {
            path: home.join("session_index.jsonl"),
            entries: OnceLock::new(),
        }
    }

    pub fn get(&self, session: Option<&str>) -> Option<&str> {
        let id = session?;
        self.entries
            .get_or_init(|| self.read().unwrap_or_default())
            .get(id)
            .map(String::as_str)
    }

    fn read(&self) -> std::io::Result<HashMap<String, String>> {
        #[derive(Deserialize)]
        struct Entry {
            id: String,
            thread_name: String,
        }

        let mut entries = HashMap::new();
        if !self.path.symlink_metadata()?.is_file() {
            return Ok(entries);
        }
        let mut file = File::open(&self.path)?;
        let size = file.metadata()?.len();
        // Include one preceding byte so a line starting exactly at the
        // boundary survives. A partial leading record is never parsed.
        let start = size.saturating_sub(INDEX_BYTES + 1);
        file.seek(SeekFrom::Start(start))?;
        let mut tail = Vec::new();
        file.take(size - start).read_to_end(&mut tail)?;
        let mut lines = tail.split(|byte| *byte == b'\n');
        if size > INDEX_BYTES {
            lines.next();
        }
        for line in lines.rev().take(super::MAX_RECORDS) {
            let Ok(Entry { id, thread_name }) = serde_json::from_slice(line) else {
                continue;
            };
            let name = thread_name.trim();
            if !id.is_empty() && !name.is_empty() {
                entries
                    .entry(id)
                    .or_insert_with(|| super::truncate_on_char(rein_forge::redact(name), 100));
            }
        }
        Ok(entries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_exact_and_local_to_a_home_and_scan() {
        let one = tempfile::tempdir().unwrap();
        let two = tempfile::tempdir().unwrap();
        let first = CodexNames::new(one.path());
        let second = CodexNames::new(two.path());
        assert!(second.get(Some("id")).is_none());
        std::fs::write(
            &first.path,
            concat!(
                "{\"id\":\"id\",\"thread_name\":\"Old\"}\n",
                "{\"id\":\"id\",\"thread_name\":\" Saved \"}\n",
                "{\"id\":\"id\",\"thread_name\":\" \"}\n",
                "{\"id\":\"id\",\"thread_name\":"
            ),
        )
        .unwrap();
        assert_eq!(first.get(Some("id")), Some("Saved"));
        assert_eq!(first.get(Some("ID")), None);
        std::fs::write(&second.path, r#"{"id":"id","thread_name":"Other"}"#).unwrap();
        assert_eq!(CodexNames::new(two.path()).get(Some("id")), Some("Other"));
        std::fs::remove_file(&first.path).unwrap();
        assert_eq!(first.get(Some("id")), Some("Saved"));
        assert_eq!(CodexNames::new(one.path()).get(Some("id")), None);
    }

    #[test]
    fn the_index_tail_drops_a_cut_line_and_redacts_before_shortening() {
        let home = tempfile::tempdir().unwrap();
        let names = CodexNames::new(home.path());
        let token = format!("ghp_{}", "a1B2c3D4e5F6".repeat(3));
        let entry =
            serde_json::json!({"id":"last", "thread_name":format!("{token} {}", "界".repeat(120))});
        let mut tail = format!("{{\"id\":\"cut\",\"thread_name\":\"discard\"}}\n{entry}\n");
        tail.push_str(&" ".repeat(INDEX_BYTES as usize - tail.len()));
        std::fs::write(&names.path, format!("partial{tail}")).unwrap();
        assert_eq!(names.get(Some("cut")), None);
        let title = names.get(Some("last")).unwrap();
        assert!(title.starts_with("[redacted] "));
        assert!(title.ends_with('…') && title.len() <= 103);
    }
}
