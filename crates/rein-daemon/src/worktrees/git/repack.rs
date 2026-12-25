//! A bounded repack of what rein's own fetches add (ADR-207).
//!
//! Daemon git never starts Git's automatic maintenance
//! ([`super::NO_AUTO_MAINTENANCE_CONFIG`], t3code #41200): a failing
//! `gc --auto` reruns after every fetch and leaves a full-size `tmp_pack_*`
//! behind each time, and it competes with the agent's own git for `gc.pid`.
//! With that off, nothing rein does would pack what its fetches add, so after
//! a fetch a repository past its own `gc.auto` / `gc.autoPackLimit`
//! thresholds gets a geometric repack (t3code #49648). It merges loose
//! objects and packs until each pack is at least twice the size of the next
//! smaller one, so a repository's one large pack usually stays untouched;
//! but with many packs of similar size it may rewrite all of them, and the
//! old packs stay on disk until the new one is written, so peak disk use is
//! not capped (only the time is: [`REPACK_TIMEOUT`]). At most hourly per
//! repository, a day after a failure, one at a time, off the caller's thread.
//!
//! A repository whose owner turned automatic gc off (`gc.auto=0`,
//! `gc.autoPackLimit=0` or `maintenance.auto=false`) is left alone, as Git's
//! own `gc --auto` would leave it. So is one with a multi-pack-index (written
//! by `git maintenance` or Scalar): `repack -d` would drop it and its bitmap.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::{common_dir, observation_timeout, read_command, run_raw_command, run_with_timeout};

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

/// Reserves `common` for the next `delay` when nothing reserved it; checking
/// and reserving under one lock, so of callers racing for one repository
/// (several released by the same fetch) exactly one goes ahead.
fn admit(common: &Path, delay: Duration) -> bool {
    let now = Instant::now();
    let mut guard = NOT_BEFORE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    if map.get(common).is_some_and(|until| now < *until) {
        return false;
    }
    if map.len() >= 256 {
        map.retain(|_, until| *until > now);
    }
    map.insert(common.to_path_buf(), now + delay);
    true
}

/// Keeps `common` from being checked again for `delay` from now.
fn defer(common: &Path, delay: Duration) {
    let mut guard = NOT_BEFORE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard
        .get_or_insert_with(HashMap::new)
        .insert(common.to_path_buf(), Instant::now() + delay);
}

/// Starts a repack of `repo`'s objects in the background when one is due and
/// the repository is past its own thresholds. Call it after a fetch; it
/// returns at once.
pub(crate) fn repack_fetched_objects_when_due(repo: &Path) {
    let repo = repo.to_path_buf();
    let spawned = std::thread::Builder::new()
        .name("rein-git-repack".into())
        .spawn(move || {
            let Ok(common) = common_dir(&repo, observation_timeout()) else {
                return;
            };
            if !admit(&common, REPACK_INTERVAL) {
                return;
            }
            let _one = REPACKS
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let outcome = auto_limits(&repo).and_then(|limits| match limits {
                Some(limits) => repack_if_crowded(&repo, &common, limits),
                None => Ok(false),
            });
            if let Err(error) = outcome {
                defer(&common, FAILURE_COOLDOWN);
                tracing::warn!(%error, "could not repack a fetch's git objects");
            }
        });
    if let Err(error) = spawned {
        tracing::debug!(%error, "could not start a git repack");
    }
}

/// When a repository counts as crowded: more packs or loose objects than
/// these.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Limits {
    packs: u64,
    loose: u64,
}

/// A config integer as git reads it: an optional sign, digits and a `k`, `m`
/// or `g` suffix.
fn config_int(value: &str) -> Option<i64> {
    let value = value.trim().to_ascii_lowercase();
    let (digits, scale) = match value.strip_suffix('k') {
        Some(digits) => (digits, 1 << 10),
        None => match value.strip_suffix('m') {
            Some(digits) => (digits, 1 << 20),
            None => match value.strip_suffix('g') {
                Some(digits) => (digits, 1 << 30),
                None => (value.as_str(), 1),
            },
        },
    };
    digits.parse::<i64>().ok()?.checked_mul(scale)
}

/// The repository's own `gc.autoPackLimit` and `gc.auto` (`git config`
/// output, lower-case keys, the last one winning), or `None` when it turned
/// automatic gc off: either is 0 or less, or `maintenance.auto` is false. A
/// value git could not read either (its own gc would stop on it) also
/// leaves the repository alone.
fn parse_limits(text: &str) -> Option<Limits> {
    let mut limits = Limits {
        packs: PACK_LIMIT,
        loose: LOOSE_LIMIT,
    };
    let mut off = false;
    for line in text.lines() {
        let (key, value) = line.split_once(' ').unwrap_or((line.trim(), "true"));
        let number = || config_int(value).and_then(|number| u64::try_from(number).ok());
        match key {
            "gc.auto" => match number() {
                Some(loose) if loose > 0 => limits.loose = loose,
                _ => off = true,
            },
            "gc.autopacklimit" => match number() {
                Some(packs) if packs > 0 => limits.packs = packs,
                _ => off = true,
            },
            "maintenance.auto" => {
                let value = value.trim().to_ascii_lowercase();
                off = matches!(value.as_str(), "" | "false" | "no" | "off")
                    || config_int(&value) == Some(0);
            }
            _ => {}
        }
    }
    (!off).then_some(limits)
}

/// The repository's own automatic-gc thresholds ([`parse_limits`]). Read
/// with [`read_command`]: every [`super::git_command`] forces `gc.auto=0`.
fn auto_limits(repo: &Path) -> Result<Option<Limits>, String> {
    let mut config = read_command(repo);
    config.args([
        "config",
        "--get-regexp",
        r"^(gc\.(auto|autopacklimit)|maintenance\.auto)$",
    ]);
    let (status, stdout, stderr) = run_raw_command(&mut config, observation_timeout())?;
    match status.code() {
        Some(0) => Ok(parse_limits(&String::from_utf8_lossy(&stdout))),
        // None of them is set: Git's defaults.
        Some(1) => Ok(parse_limits("")),
        _ => Err(super::failure_message(status, &stderr)),
    }
}

/// Whether the repository keeps a multi-pack-index (one file, or the
/// incremental chain of Git 2.47).
fn has_multi_pack_index(common: &Path) -> bool {
    let pack = common.join("objects").join("pack");
    pack.join("multi-pack-index").exists() || pack.join("multi-pack-index.d").exists()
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

/// Whether git has `git hook`, which came with 2.36. A version that cannot be
/// read is taken for a current one, which then says what is wrong itself.
pub(crate) fn has_hook_command(dir: &Path) -> bool {
    git_version(dir).is_none_or(|version| version >= (2, 36))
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

/// Repacks `repo` (whose common dir is `common`) geometrically when it holds
/// more packs or loose objects than `limits`. `Ok(true)` when it repacked.
///
/// A geometric repack corrupted repositories before Git 2.37 and broke on
/// alternates before 2.41, and before 2.53 it fails in a partial clone, so
/// those are left alone, as is a repository with a multi-pack-index.
fn repack_if_crowded(repo: &Path, common: &Path, limits: Limits) -> Result<bool, String> {
    let counts = run_with_timeout(repo, ["count-objects", "-v"], observation_timeout())?;
    let (packs, loose) = object_counts(&counts);
    if packs <= limits.packs && loose <= limits.loose {
        return Ok(false);
    }
    if has_multi_pack_index(common) {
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
        assert_eq!(parse_version("git version 2.47.1.windows.1"), Some((2, 47)));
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
        let loose = || object_counts(&run(repo, ["count-objects", "-v"]).expect("count")).1;
        assert_eq!(loose(), 3);
        let common = repo.join(".git");
        let limits = |loose| Limits { packs: 50, loose };
        // Within the limits: nothing happens.
        assert_eq!(repack_if_crowded(repo, &common, limits(3)), Ok(false));
        assert_eq!(loose(), 3);
        if git_version(repo).is_none_or(|version| version < (2, 41)) {
            return;
        }
        assert_eq!(repack_if_crowded(repo, &common, limits(1)), Ok(true));
        assert_eq!(loose(), 0);
    }

    /// `gc.auto=0`, `gc.autoPackLimit=0` or `maintenance.auto=false` means
    /// the owner turned automatic gc off; otherwise their thresholds apply.
    /// Read with `read_command`, since daemon git forces `gc.auto=0`.
    #[test]
    fn the_repositorys_own_gc_settings_decide() {
        let dir = tempfile::tempdir().expect("dir");
        let repo = dir.path();
        run(repo, ["init", "-q"]).expect("init");
        assert_eq!(
            auto_limits(repo),
            Ok(Some(Limits {
                packs: PACK_LIMIT,
                loose: LOOSE_LIMIT
            }))
        );
        run(repo, ["config", "gc.auto", "2k"]).expect("config");
        run(repo, ["config", "gc.autoPackLimit", "7"]).expect("config");
        assert_eq!(
            auto_limits(repo),
            Ok(Some(Limits {
                packs: 7,
                loose: 2048
            }))
        );
        for (key, value) in [
            ("gc.auto", "0"),
            ("gc.autoPackLimit", "0"),
            ("maintenance.auto", "false"),
        ] {
            run(repo, ["config", key, value]).expect("config");
            assert_eq!(auto_limits(repo), Ok(None), "{key}={value}");
            run(repo, ["config", "--unset", key]).expect("unset");
        }
        assert_eq!(parse_limits("gc.auto -1\n"), None);
        assert_eq!(parse_limits("gc.auto lots\n"), None);
    }

    /// `repack -d` drops a multi-pack-index (and its bitmap) that names a
    /// pack it removes, so a repository that keeps one is left alone.
    #[test]
    fn a_repository_with_a_multi_pack_index_is_left_alone() {
        let dir = tempfile::tempdir().expect("dir");
        let repo = dir.path();
        run(repo, ["init", "-q"]).expect("init");
        for n in 0..3 {
            std::fs::write(repo.join(format!("f{n}")), format!("{n}\n")).expect("write");
        }
        run(repo, ["add", "."]).expect("add");
        run(repo, ["repack", "-q", "-d"]).expect("repack");
        run(repo, ["multi-pack-index", "write"]).expect("midx");
        let midx = repo.join(".git/objects/pack/multi-pack-index");
        assert!(midx.exists());
        std::fs::write(repo.join("f3"), "3\n").expect("write");
        run(repo, ["add", "."]).expect("add");

        let crowded = Limits { packs: 0, loose: 0 };
        assert_eq!(
            repack_if_crowded(repo, &repo.join(".git"), crowded),
            Ok(false)
        );
        assert!(midx.exists(), "the multi-pack-index was dropped");
    }

    /// Callers racing for one repository (several released by one fetch):
    /// exactly one is admitted, and a second check within the interval is
    /// refused.
    #[test]
    fn exactly_one_racing_caller_is_admitted() {
        let dir = tempfile::tempdir().expect("dir");
        let common = dir.path().join("common");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(16));
        let admitted: usize = (0..16)
            .map(|_| {
                let common = common.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    admit(&common, REPACK_INTERVAL)
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|thread| usize::from(thread.join().expect("thread")))
            .sum();
        assert_eq!(admitted, 1);
        assert!(!admit(&common, REPACK_INTERVAL));
        // After a failure the cooldown replaces the reservation.
        defer(&common, Duration::ZERO);
        assert!(admit(&common, REPACK_INTERVAL));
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
        assert_eq!(
            packs(),
            1,
            "plain git did not auto-gc; the test proves nothing"
        );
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
