//! A bounded repack of what rein's own fetches add (ADR-207).
//!
//! Daemon git never starts Git's automatic maintenance
//! ([`super::NO_AUTO_MAINTENANCE_CONFIG`], t3code #41200): a failing
//! `gc --auto` reruns after every fetch and leaves a full-size `tmp_pack_*`
//! behind each time, and it competes with the agent's own git for `gc.pid`.
//! With that off, nothing rein does would pack what its fetches add, so after
//! a fetch a repository past Git's own thresholds gets a geometric repack
//! (t3code #49648): it merges loose objects and small packs and leaves a large
//! pack alone, unlike gc's full rewrite. At most hourly per repository, a day
//! after a failure, one at a time, off the caller's thread.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::{common_dir, observation_timeout, run_with_timeout};

/// Git's default `gc.autoPackLimit`.
const PACK_LIMIT: u64 = 50;
/// Git's default `gc.auto`.
const LOOSE_LIMIT: u64 = 6_700;
/// The shortest time between two repack checks of one repository.
const REPACK_INTERVAL: Duration = Duration::from_secs(60 * 60);
/// As long as git itself waits after a failed `gc --auto` (`gc.logExpiry`).
const FAILURE_COOLDOWN: Duration = Duration::from_secs(24 * 60 * 60);
const REPACK_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// When each repository (by common dir) may be checked again.
static NOT_BEFORE: Mutex<Option<HashMap<PathBuf, Instant>>> = Mutex::new(None);
/// One repack at a time, across repositories.
static REPACKS: Mutex<()> = Mutex::new(());

fn defer(common: &Path, delay: Duration) {
    let now = Instant::now();
    let mut guard = NOT_BEFORE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    if map.len() >= 256 {
        map.retain(|_, until| *until > now);
    }
    map.insert(common.to_path_buf(), now + delay);
}

/// Starts a repack of `repo`'s objects in the background when one is due and
/// the repository is past Git's own thresholds. Call it after a fetch.
pub(crate) fn repack_fetched_objects_when_due(repo: &Path) {
    let Ok(common) = common_dir(repo, observation_timeout()) else {
        return;
    };
    {
        let now = Instant::now();
        let guard = NOT_BEFORE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard
            .as_ref()
            .and_then(|map| map.get(&common))
            .is_some_and(|until| now < *until)
        {
            return;
        }
    }
    defer(&common, REPACK_INTERVAL);
    let repo = repo.to_path_buf();
    let spawned = std::thread::Builder::new()
        .name("rein-git-repack".into())
        .spawn(move || {
            let _one = REPACKS
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Err(error) = repack_if_crowded(&repo, PACK_LIMIT, LOOSE_LIMIT) {
                defer(&common, FAILURE_COOLDOWN);
                tracing::warn!(%error, "could not repack a fetch's git objects");
            }
        });
    if let Err(error) = spawned {
        tracing::debug!(%error, "could not start a git repack");
    }
}

/// `packs:` and `count:` (loose objects) from `git count-objects -v`.
fn object_counts(text: &str) -> (u64, u64) {
    let field = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(name))
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or(0)
    };
    (field("packs:"), field("count:"))
}

/// Git's version as (major, minor), from `git version 2.47.3`,
/// `git version 2.47.1.windows.1` or `git version 2.39.5 (Apple Git-154)`.
fn parse_version(text: &str) -> Option<(u32, u32)> {
    let number = text.trim().strip_prefix("git version ")?;
    let mut parts = number.split(|c: char| !c.is_ascii_digit());
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    Some((major, minor))
}

/// The installed git's version, asked once.
fn git_version(dir: &Path) -> Option<(u32, u32)> {
    static VERSION: OnceLock<Option<(u32, u32)>> = OnceLock::new();
    *VERSION.get_or_init(|| {
        run_with_timeout(dir, ["--version"], observation_timeout())
            .ok()
            .as_deref()
            .and_then(parse_version)
    })
}

/// Whether `repo` is a partial clone (objects a promisor remote may supply).
fn is_partial_clone(repo: &Path) -> bool {
    run_with_timeout(
        repo,
        [
            "config",
            "--get-regexp",
            r"^(extensions\.partialclone|remote\..*\.promisor)$",
        ],
        observation_timeout(),
    )
    .is_ok_and(|out| {
        out.lines()
            .any(|line| !line.ends_with(" false") && !line.trim().is_empty())
    })
}

/// Repacks `repo` geometrically when it holds more than `pack_limit` packs or
/// `loose_limit` loose objects. `Ok(true)` when it repacked.
///
/// A geometric repack corrupted repositories before Git 2.37 and broke on
/// alternates before 2.41, and before 2.53 it fails in a partial clone, so
/// those are left alone.
fn repack_if_crowded(repo: &Path, pack_limit: u64, loose_limit: u64) -> Result<bool, String> {
    let counts = run_with_timeout(repo, ["count-objects", "-v"], observation_timeout())?;
    let (packs, loose) = object_counts(&counts);
    if packs <= pack_limit && loose <= loose_limit {
        return Ok(false);
    }
    let Some(version) = git_version(repo) else {
        return Ok(false);
    };
    if version < (2, 41) || (version < (2, 53) && is_partial_clone(repo)) {
        return Ok(false);
    }
    run_with_timeout(
        repo,
        ["repack", "-d", "-l", "-q", "--geometric=2"],
        REPACK_TIMEOUT,
    )?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worktrees::git::run;

    #[test]
    fn counts_and_versions_parse() {
        assert_eq!(
            object_counts("count: 7\nsize: 28\nin-pack: 3\npacks: 2\nsize-pack: 1\n"),
            (2, 7)
        );
        assert_eq!(object_counts(""), (0, 0));
        assert_eq!(parse_version("git version 2.47.3\n"), Some((2, 47)));
        assert_eq!(
            parse_version("git version 2.47.1.windows.1"),
            Some((2, 47))
        );
        assert_eq!(
            parse_version("git version 2.39.5 (Apple Git-154)"),
            Some((2, 39))
        );
        assert_eq!(parse_version("nonsense"), None);
    }

    #[test]
    fn a_crowded_repository_is_repacked_and_a_tidy_one_is_left_alone() {
        let dir = tempfile::tempdir().expect("dir");
        let repo = dir.path();
        run(repo, ["init", "-q"]).expect("init");
        for n in 0..3 {
            std::fs::write(repo.join(format!("f{n}")), format!("{n}\n")).expect("write");
        }
        run(repo, ["add", "."]).expect("add");
        let loose = || {
            object_counts(&run(repo, ["count-objects", "-v"]).expect("count")).1
        };
        assert_eq!(loose(), 3);
        // Within the limits: nothing happens.
        assert_eq!(repack_if_crowded(repo, 50, 3), Ok(false));
        assert_eq!(loose(), 3);
        if git_version(repo).is_none_or(|version| version < (2, 41)) {
            return;
        }
        assert_eq!(repack_if_crowded(repo, 50, 1), Ok(true));
        assert_eq!(loose(), 0);
    }

    /// Daemon git never starts Git's own `gc --auto` (t3code #41200): with
    /// `gc.autoPackLimit=1` and two packs, a commit would consolidate them.
    #[test]
    fn a_daemon_commit_never_starts_auto_gc() {
        let dir = tempfile::tempdir().expect("dir");
        let repo = dir.path();
        run(repo, ["init", "-q"]).expect("init");
        for (key, value) in [
            ("user.name", "rein test"),
            ("user.email", "test@example.invalid"),
            ("commit.gpgsign", "false"),
            ("gc.autoPackLimit", "1"),
            ("gc.autoDetach", "false"),
        ] {
            run(repo, ["config", key, value]).expect("config");
        }
        let packs = || object_counts(&run(repo, ["count-objects", "-v"]).expect("count")).0;
        for n in 0..2 {
            std::fs::write(repo.join(format!("f{n}")), format!("{n}\n")).expect("write");
            run(repo, ["add", "."]).expect("add");
            run(repo, ["commit", "-qm", "c"]).expect("commit");
            run(repo, ["repack", "-q"]).expect("repack");
        }
        assert_eq!(packs(), 2);
        std::fs::write(repo.join("f2"), "2\n").expect("write");
        run(repo, ["add", "."]).expect("add");
        run(repo, ["commit", "-qm", "c"]).expect("commit");
        assert_eq!(packs(), 2, "a daemon commit packed the repository");

        // Proof the setup is live: the person's own git does run it.
        std::fs::write(repo.join("f3"), "3\n").expect("write");
        let plain = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(args)
                .output()
                .expect("git")
        };
        assert!(plain(&["add", "."]).status.success());
        assert!(plain(&["commit", "-qm", "c"]).status.success());
        assert_eq!(packs(), 1, "plain git did not auto-gc; the test proves nothing");
    }

    #[test]
    fn a_partial_clone_is_recognised() {
        let dir = tempfile::tempdir().expect("dir");
        run(dir.path(), ["init", "-q"]).expect("init");
        assert!(!is_partial_clone(dir.path()));
        run(dir.path(), ["config", "remote.origin.promisor", "true"]).expect("config");
        assert!(is_partial_clone(dir.path()));
    }
}
