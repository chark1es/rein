//! Where the Claude adapter keeps the MCP config, which holds the hub's bearer
//! token.
//!
//! Each session writes its config to a `0600` temp file that is removed when
//! the session ends. A daemon that crashes or is killed never removes it, so
//! the token used to stay in the shared temp folder for good. The config now
//! lives in a folder only this user can list (`rein-claude-<uid>`, `0700`,
//! checked to be a real folder this user owns), and every session start (at
//! most once an hour) removes configs there that are more than a day old. The
//! CLI reads its `--mcp-config` once, at start, so a config a day old belongs
//! to no session that still needs it. Configs an older rein left in the
//! shared temp folder are swept the same way, but only files this user owns.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

/// The file name every MCP config starts with.
pub(super) const MCP_PREFIX: &str = "rein-claude-mcp-";
/// How old a config is before nothing can still need it.
const STALE_AFTER: Duration = Duration::from_secs(24 * 60 * 60);
/// How often a session start sweeps.
const SWEEP_EVERY: Duration = Duration::from_secs(60 * 60);

/// The private folder, or the system temp folder when it cannot be made
/// safely (another user owns that name): the config is still `0600` there.
pub(super) fn private_dir() -> PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let base = std::env::temp_dir();
        private_dir_in(&base).unwrap_or_else(|| {
            tracing::warn!(
                target: "rein_harness::claude",
                "rein's private temp folder is not usable; the MCP config goes to the system temp folder"
            );
            base
        })
    })
    .clone()
}

/// Makes (or checks) the private folder under `base`.
///
/// On Unix it must be a real folder, not a link, owned by this user; a folder
/// of ours that others can read is narrowed to `0700`. Anything else is
/// refused. On Windows the user's temp folder is already private.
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
        let private = private_dir();
        let mut removed = sweep_stale(&private, now);
        let shared = std::env::temp_dir();
        if shared != private {
            removed += sweep_stale(&shared, now);
        }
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
/// regular files only (never a link), named like rein's, and on Unix owned by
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
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_file() {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if meta.uid() != effective_uid() {
                continue;
            }
        }
        let stale = meta
            .modified()
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age >= STALE_AFTER);
        if stale && std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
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
    fn only_stale_mcp_configs_are_swept() {
        let dir = tempfile::tempdir().expect("tempdir");
        let day = Duration::from_secs(24 * 60 * 60);
        let old = dir.path().join(format!("{MCP_PREFIX}old.json"));
        let fresh = dir.path().join(format!("{MCP_PREFIX}fresh.json"));
        let other = dir.path().join("rein-claude-instructions-old.md");
        let unrelated = dir.path().join("someone-else.json");
        aged(&old, day + Duration::from_secs(60));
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
