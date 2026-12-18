//! Where the Claude adapter keeps the MCP config, which holds the hub's bearer
//! token.
//!
//! Prefer a private temp directory and fall back to the system temp folder.
//! The file goes away with its session. After a crash, subsequent sessions
//! sweep both locations for stale files owned by this account. Claude reads
//! `--mcp-config` once at startup, so a day-old copy is safe to remove.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

#[cfg(windows)]
mod windows;

/// The file name every MCP config starts with.
const MCP_PREFIX: &str = "rein-claude-mcp-";
/// How old a config is before nothing can still need it.
const STALE_AFTER: Duration = Duration::from_secs(24 * 60 * 60);
/// How often a session start sweeps.
const SWEEP_EVERY: Duration = Duration::from_secs(60 * 60);

/// Use the system temp folder directly if the private folder cannot be
/// verified or written, including after an elevated Windows session.
pub(super) fn create_config_in(base: &Path) -> std::io::Result<tempfile::NamedTempFile> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(MCP_PREFIX).suffix(".json");
    if let Some(dir) = private_dir_in(base)
        && let Ok(file) = builder.tempfile_in(dir)
    {
        return Ok(file);
    }
    tracing::warn!(
        target: "rein_harness::claude",
        "private Claude config folder unavailable, using the system temp folder"
    );
    builder.tempfile_in(base)
}

/// Makes (or checks) the private folder under `base`.
///
/// On Unix it must be a real folder, not a link, owned by this user; a folder
/// of ours that others can read is narrowed to `0700`. Anything else is
/// refused. On Windows require ownership and protect the folder's access list.
pub(super) fn private_dir_in(base: &Path) -> Option<PathBuf> {
    let dir = base.join(dir_name());
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
        match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => return None,
        }
        let meta = std::fs::symlink_metadata(&dir).ok()?;
        if !meta.file_type().is_dir() || meta.uid() != effective_uid() {
            return None;
        }
        if meta.mode() & 0o077 != 0 {
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).ok()?;
        }
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(&dir).ok()?;
        #[cfg(windows)]
        windows::restrict_directory(&dir)?;
        if !std::fs::symlink_metadata(&dir).ok()?.file_type().is_dir() {
            return None;
        }
    }
    Some(dir)
}

#[cfg(unix)]
fn dir_name() -> String {
    format!("rein-claude-{}", effective_uid())
}

#[cfg(not(unix))]
fn dir_name() -> String {
    "rein-claude".to_owned()
}

#[cfg(unix)]
fn effective_uid() -> u32 {
    // SAFETY: `geteuid` takes no arguments, reads process state and cannot fail.
    unsafe { libc::geteuid() }
}

/// Sweeps stale configs, at most once per [`SWEEP_EVERY`], off the async
/// runtime's threads.
pub(super) fn sweep_if_due() {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    {
        let mut last = LAST.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if last.is_some_and(|at| at.elapsed() < SWEEP_EVERY) {
            return;
        }
        *last = Some(Instant::now());
    }
    let sweep = || {
        let now = SystemTime::now();
        let shared = std::env::temp_dir();
        let removed = private_dir_in(&shared).map_or(0, |dir| sweep_stale(&dir, now))
            + sweep_stale(&shared, now);
        if removed > 0 {
            tracing::info!(
                target: "rein_harness::claude",
                removed,
                "removed MCP configs left behind by sessions that ended without cleaning up"
            );
        }
    };
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => {
            handle.spawn_blocking(sweep);
        }
        Err(_) => sweep(),
    }
}

/// Removes the MCP configs in `dir` that are older than [`STALE_AFTER`]:
/// regular files only (never a link), named like rein's, and owned by
/// this user. Returns how many it removed.
pub(super) fn sweep_stale(dir: &Path, now: SystemTime) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with(MCP_PREFIX) || !name.ends_with(".json") {
            continue;
        }
        let path = entry.path();
        #[cfg(windows)]
        let removed_file = windows::remove_stale_owned(&path, now);
        #[cfg(not(windows))]
        let removed_file = {
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if meta.uid() != effective_uid() {
                    continue;
                }
            }
            meta.is_file() && stale(&meta, now) && std::fs::remove_file(&path).is_ok()
        };
        if removed_file {
            removed += 1;
        }
    }
    removed
}

fn stale(meta: &std::fs::Metadata, now: SystemTime) -> bool {
    meta.modified()
        .ok()
        .and_then(|modified| now.duration_since(modified).ok())
        .is_some_and(|age| age >= STALE_AFTER)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn aged(path: &Path, age: Duration) {
        std::fs::write(path, b"{}").expect("write");
        let file = std::fs::File::options()
            .write(true)
            .open(path)
            .expect("open");
        file.set_modified(SystemTime::now() - age).expect("age");
    }

    #[test]
    fn an_unusable_private_folder_still_allows_a_config_in_temp() {
        let base = tempfile::tempdir().unwrap();
        let occupied = base.path().join(dir_name());
        std::fs::write(&occupied, b"occupied").unwrap();
        let config = create_config_in(base.path()).expect("fallback config");
        assert_eq!(config.path().parent(), Some(base.path()));
        assert_eq!(std::fs::read(&occupied).unwrap(), b"occupied");
    }

    #[test]
    fn only_stale_mcp_configs_are_swept() {
        let dir = tempfile::tempdir().expect("tempdir");
        let day = Duration::from_secs(24 * 60 * 60);
        let old = dir.path().join(format!("{MCP_PREFIX}old.json"));
        let fresh = dir.path().join(format!("{MCP_PREFIX}fresh.json"));
        let other = dir.path().join("rein-claude-instructions-old.md");
        let unrelated = dir.path().join("someone-else.json");
        aged(&old, day + Duration::from_secs(60));
        #[cfg(windows)]
        windows::set_test_owner(&old);
        aged(&fresh, Duration::from_secs(60));
        aged(&other, day * 3);
        aged(&unrelated, day * 3);

        assert_eq!(sweep_stale(dir.path(), SystemTime::now()), 1);
        assert!(!old.exists(), "a config a day old is gone");
        assert!(fresh.exists(), "a live session's config stays");
        assert!(other.exists(), "only MCP configs are swept");
        assert!(unrelated.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_never_followed_or_removed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("target.json");
        aged(&target, Duration::from_secs(3 * 24 * 60 * 60));
        let link = dir.path().join(format!("{MCP_PREFIX}link.json"));
        std::os::unix::fs::symlink(&target, &link).expect("link");
        assert_eq!(sweep_stale(dir.path(), SystemTime::now()), 0);
        assert!(target.exists() && link.exists());
    }

    #[cfg(unix)]
    #[test]
    fn the_private_folder_is_narrowed_to_its_owner() {
        use std::os::unix::fs::PermissionsExt;
        let base = tempfile::tempdir().expect("tempdir");
        let made = private_dir_in(base.path()).expect("made");
        let mode = std::fs::metadata(&made).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        // A folder of ours that others could read is narrowed again.
        std::fs::set_permissions(&made, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(private_dir_in(base.path()), Some(made.clone()));
        let mode = std::fs::metadata(&made).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_the_folder_s_place_is_refused() {
        let base = tempfile::tempdir().expect("tempdir");
        let elsewhere = tempfile::tempdir().expect("elsewhere");
        std::os::unix::fs::symlink(elsewhere.path(), base.path().join(dir_name())).unwrap();
        assert_eq!(private_dir_in(base.path()), None);
    }
}
