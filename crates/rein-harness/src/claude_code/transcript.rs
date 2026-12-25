//! Whether a stored Claude conversation can be resumed at all (ADR-200).
//!
//! Claude Code reports a session at `system/init`, before it saves the first
//! prompt. A CLI stopped in that window (a daemon restart, an update) leaves a
//! transcript with only metadata lines, and `--resume` of that id can never
//! work: the CLI neither finds a conversation nor makes one again (t3code
//! #19637). Reading the transcript first lets the daemon start fresh with the
//! thread's history instead of spawning a CLI that can only fail.
//!
//! Only a transcript that exists and holds no message counts. A missing file
//! is left to the CLI, which knows where it keeps its conversations better
//! than this lookup, and an unreadable one is never treated as empty.

use std::io::BufRead;
use std::path::{Path, PathBuf};

use rein_protocol::HarnessKind;

use crate::SessionSpec;

/// The most project folders one lookup reads; a home with more is left to the
/// CLI.
const MAX_PROJECTS: usize = 4_000;

/// What one transcript file says about its conversation.
#[derive(Debug, PartialEq, Eq)]
enum Transcript {
    /// There is no such file in this project.
    Missing,
    /// It exists but could not be read to the end.
    Unreadable,
    /// It holds at least one user or assistant line.
    Conversation,
    /// It holds no user or assistant line.
    Empty,
}

/// Whether `session_id` names a Claude transcript that holds no message.
///
/// Reads Claude's config folder the way the launched CLI does: the session's
/// own `CLAUDE_CONFIG_DIR`, then the daemon's, then `~/.claude`. The file
/// reads run off the async runtime.
pub(super) async fn is_empty(spec: &SessionSpec, session_id: &str) -> bool {
    let Some(config) = config_home(spec) else {
        return false;
    };
    let session_id = session_id.to_owned();
    tokio::task::spawn_blocking(move || is_empty_in(&config, &session_id))
        .await
        .unwrap_or(false)
}

/// The config folder the CLI launched for `spec` keeps its transcripts in.
pub(super) fn config_home(spec: &SessionSpec) -> Option<PathBuf> {
    let home = crate::account_limits::process_home()?;
    let variable = crate::homes::home_variable(HarnessKind::ClaudeCode)?;
    let override_value = spec
        .env_overrides
        .get(variable)
        .map(std::ffi::OsString::from)
        .or_else(|| std::env::var_os(variable));
    // The CLI resolves a relative override against its own working folder.
    crate::homes::resolve_home(
        HarnessKind::ClaudeCode,
        &home,
        override_value.as_deref(),
        Some(&spec.workspace),
    )
    .ok()
}

/// [`is_empty`] against a known config folder.
///
/// Every project folder is read, because the CLI files a conversation under
/// the folder it ran in and a moved workspace changes that name. The id is
/// empty only when every copy of it is empty; any message, or any copy that
/// cannot be read, leaves the resume to the CLI.
pub(super) fn is_empty_in(config: &Path, session_id: &str) -> bool {
    is_empty_within(config, session_id, MAX_PROJECTS)
}

/// [`is_empty_in`] reading at most `max_projects` project folders: a home
/// with more is left to the CLI, as a copy past the cap could hold messages.
fn is_empty_within(config: &Path, session_id: &str, max_projects: usize) -> bool {
    if !safe_id(session_id) {
        return false;
    }
    let Ok(projects) = std::fs::read_dir(config.join("projects")) else {
        return false;
    };
    let file = format!("{session_id}.jsonl");
    let mut found = false;
    for (index, project) in projects.enumerate() {
        if index == max_projects {
            return false;
        }
        let Ok(project) = project else {
            return false;
        };
        match read(&project.path().join(&file)) {
            Transcript::Missing => {}
            Transcript::Empty => found = true,
            Transcript::Conversation | Transcript::Unreadable => return false,
        }
    }
    found
}

fn read(path: &Path) -> Transcript {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        // A stray file beside the project folders answers "not a directory".
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Transcript::Missing;
        }
        Err(_) => return Transcript::Unreadable,
    };
    for line in std::io::BufReader::new(file).split(b'\n') {
        let Ok(line) = line else {
            return Transcript::Unreadable;
        };
        if is_message(&line) {
            return Transcript::Conversation;
        }
    }
    Transcript::Empty
}

/// Whether one transcript line is a user or assistant message.
fn is_message(line: &[u8]) -> bool {
    #[derive(serde::Deserialize)]
    struct Entry<'a> {
        #[serde(borrow, rename = "type")]
        kind: Option<std::borrow::Cow<'a, str>>,
    }
    serde_json::from_slice::<Entry<'_>>(line)
        .ok()
        .and_then(|entry| entry.kind)
        .is_some_and(|kind| kind == "user" || kind == "assistant")
}

/// A session id the CLI could have written as a file name.
fn safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(config: &Path, project: &str, id: &str, lines: &[&str]) -> PathBuf {
        let folder = config.join("projects").join(project);
        std::fs::create_dir_all(&folder).expect("project folder");
        let path = folder.join(format!("{id}.jsonl"));
        std::fs::write(&path, lines.join("\n")).expect("transcript");
        path
    }

    const METADATA: &str = r#"{"type":"summary","summary":"x"}"#;
    const USER: &str = r#"{"type":"user","message":{"role":"user","content":"hi"}}"#;

    #[test]
    fn a_transcript_with_only_metadata_is_empty() {
        let config = tempfile::tempdir().expect("tempdir");
        write(
            config.path(),
            "-w",
            "sess-1",
            &[METADATA, r#"{"type":"system"}"#],
        );
        assert!(is_empty_in(config.path(), "sess-1"));
    }

    #[test]
    fn a_transcript_with_a_message_is_not_empty() {
        let config = tempfile::tempdir().expect("tempdir");
        write(config.path(), "-w", "sess-1", &[METADATA, USER]);
        assert!(!is_empty_in(config.path(), "sess-1"));
        write(
            config.path(),
            "-v",
            "sess-2",
            &[r#"{"type":"assistant","message":{}}"#],
        );
        assert!(!is_empty_in(config.path(), "sess-2"));
    }

    /// A moved workspace files the same id under another project: any copy
    /// with a message keeps it resumable.
    #[test]
    fn every_project_is_read() {
        let config = tempfile::tempdir().expect("tempdir");
        write(config.path(), "-old", "sess-1", &[METADATA, USER]);
        write(config.path(), "-new", "sess-1", &[METADATA]);
        assert!(!is_empty_in(config.path(), "sess-1"));
    }

    /// A home with more project folders than one lookup reads is left to the
    /// CLI, even when every folder it read holds only an empty copy.
    #[test]
    fn a_home_past_the_cap_is_left_to_the_cli() {
        let config = tempfile::tempdir().expect("tempdir");
        write(config.path(), "-a", "sess-1", &[METADATA]);
        write(config.path(), "-b", "sess-1", &[METADATA]);
        assert!(is_empty_within(config.path(), "sess-1", 2));
        write(config.path(), "-c", "sess-1", &[METADATA]);
        assert!(!is_empty_within(config.path(), "sess-1", 2));
    }

    /// A missing transcript is the CLI's to judge, not an empty one.
    #[test]
    fn a_missing_transcript_is_not_empty() {
        let config = tempfile::tempdir().expect("tempdir");
        write(config.path(), "-w", "other", &[METADATA]);
        std::fs::write(config.path().join("projects").join("stray"), "x").expect("stray file");
        assert!(!is_empty_in(config.path(), "sess-1"));
        assert!(!is_empty_in(&config.path().join("absent"), "sess-1"));
    }

    /// A transcript that cannot be read is never treated as empty.
    #[cfg(unix)]
    #[test]
    fn an_unreadable_transcript_is_not_empty() {
        use std::os::unix::fs::PermissionsExt;
        let config = tempfile::tempdir().expect("tempdir");
        let path = write(config.path(), "-w", "sess-1", &[METADATA]);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).expect("chmod");
        // Root reads anything, so the case only holds for an ordinary user.
        if std::fs::File::open(&path).is_err() {
            assert!(!is_empty_in(config.path(), "sess-1"));
        }
        // Also a folder where the file is expected.
        write(config.path(), "-v", "sess-2", &[METADATA]);
        std::fs::create_dir_all(config.path().join("projects/-x/sess-2.jsonl")).expect("dir");
        assert!(!is_empty_in(config.path(), "sess-2"));
    }

    #[test]
    fn an_id_that_is_not_a_file_name_is_never_looked_up() {
        let config = tempfile::tempdir().expect("tempdir");
        write(config.path(), "-w", "sess-1", &[METADATA]);
        assert!(!is_empty_in(config.path(), "../-w/sess-1"));
        assert!(!is_empty_in(config.path(), ""));
    }
}
