//! Reconstruct the small, unborn repository Git created before downloading.
//! Never run Git in an interrupted clone to decide whether it can be removed.

use super::{ProjectService, Unfinished, check_effect, git_at, holds_only_git, lock, same_folder};
use crate::worktrees::git;
use rein_protocol::CloneState;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Enough for three short Git runs on a busy computer.
const CHECK_WAIT: Duration = Duration::from_secs(5);

impl ProjectService {
    /// The job still owns the destination until this returns. A check that
    /// takes too long, or that a shutdown cuts short, leaves the folder and
    /// its record for a retry.
    pub(super) async fn clean_failed_clone(
        &self,
        record: &Unfinished,
        url: &str,
        opened: &same_file::Handle,
    ) -> bool {
        let path = &record.path;
        if super::is_empty_dir(path) {
            if record.fresh {
                let _ = std::fs::remove_dir(path);
            }
        } else {
            if !holds_only_git(path) {
                return false;
            }
            let deadline = Instant::now() + CHECK_WAIT;
            let Ok(Some(expected)) = tokio::time::timeout(CHECK_WAIT, pristine(record, url)).await
            else {
                return false;
            };
            if super::check_destination(path, opened).is_err()
                || self.unfinished_at(path).as_ref() != Some(record)
                || self.refuse_chats_root(path).is_err()
                || !super::discard_if(record, Some(deadline), |git| {
                    matches_template(git, &expected)
                })
            {
                return false;
            }
        }
        self.forget_unfinished(path, &record.owner);
        true
    }

    pub(super) async fn reclaim_leftover(&self, record: &Unfinished, url: &str) -> bool {
        let path = &record.path;
        if record.checked_out
            || record.owner.is_empty()
            || path.is_symlink()
            || !holds_only_git(path)
            || check_effect().is_err()
        {
            return false;
        }
        // No Git subprocess or await under the reservation lock.
        let Some(expected) = pristine(record, url).await else {
            return false;
        };
        let inline = lock(&self.destinations);
        let running: Vec<_> = lock(&self.clones)
            .values()
            .filter(|job| job.clone.state == CloneState::Running)
            .map(|job| job.path.clone())
            .collect();
        if inline.iter().chain(&running).any(|p| same_folder(p, path))
            || self.unfinished_at(path).as_ref() != Some(record)
            || self.refuse_chats_root(path).is_err()
        {
            return false;
        }
        super::discard_if(record, None, |git| matches_template(git, &expected))
    }
}

// None is a directory. Limit both the number and size of files before
// reading them, including when a custom template is in use.
type Layout = BTreeMap<PathBuf, Option<Vec<u8>>>;

/// A file that Git writes in `objects/pack` while it receives a repository.
fn downloaded(name: &str) -> bool {
    ["tmp_pack_", "tmp_idx_", "tmp_rev_"]
        .iter()
        .filter_map(|prefix| name.strip_prefix(prefix))
        .any(|end| end.len() == 6 && end.bytes().all(|b| b.is_ascii_alphanumeric()))
        || name
            .strip_prefix("pack-")
            .and_then(|rest| rest.split_once('.'))
            .is_some_and(|(hash, kind)| {
                matches!(hash.len(), 40 | 64)
                    && hash.bytes().all(|b| b.is_ascii_hexdigit())
                    && matches!(kind, "pack" | "idx" | "rev" | "keep")
            })
}

fn layout(root: &Path) -> Option<Layout> {
    let mut entries = Layout::new();
    let mut dirs = vec![PathBuf::new()];
    while let Some(dir) = dirs.pop() {
        // Joining an empty path can append a slash, which would force
        // symlink_metadata to follow a link at the root.
        let folder = if dir.as_os_str().is_empty() {
            root.to_owned()
        } else {
            root.join(&dir)
        };
        if !folder.symlink_metadata().ok()?.is_dir() {
            return None;
        }
        for child in std::fs::read_dir(&folder).ok()? {
            let child = child.ok()?;
            let name = dir.join(child.file_name());
            if entries.len() >= 64 {
                return None;
            }
            let kind = child.file_type().ok()?;
            // What a download that was cut off leaves. Without a ref
            // nothing can point into it, and nobody edits it by hand.
            if kind.is_file()
                && dir == Path::new("objects/pack")
                && child.file_name().to_str().is_some_and(downloaded)
            {
                continue;
            }
            #[cfg(unix)]
            if kind.is_file() {
                use std::os::unix::fs::MetadataExt;
                if child.metadata().ok()?.nlink() != 1 {
                    return None;
                }
            }
            let contents = if kind.is_dir() {
                if ![
                    "branches",
                    "hooks",
                    "info",
                    "objects",
                    "objects/info",
                    "objects/pack",
                    "refs",
                    "refs/heads",
                    "refs/tags",
                ]
                .iter()
                .any(|p| name == Path::new(p))
                {
                    return None;
                }
                dirs.push(name.clone());
                None
            } else if kind.is_file()
                && (dir == Path::new("hooks")
                    || ["config", "HEAD", "description", "info/exclude"]
                        .iter()
                        .any(|p| name == Path::new(p)))
            {
                Some(git::read_metadata(&child.path(), false, 64 * 1024)?)
            } else {
                return None;
            };
            entries.insert(name, contents);
        }
    }
    Some(entries)
}

async fn pristine(record: &Unfinished, url: &str) -> Option<Layout> {
    // Same Git, filesystem and templates. If any have changed, keep the
    // clone. Have Git quote the URL exactly as it would for a new origin.
    let scratch = tempfile::Builder::new()
        .prefix(".rein-template-")
        .tempdir_in(record.path.parent()?)
        .ok()?;
    let opened = same_file::Handle::from_path(scratch.path()).ok()?;
    let timeout = Duration::from_secs(5);
    git_at(scratch.path(), &opened, &["init", "--quiet"], timeout)
        .await
        .ok()?;
    let root = scratch.path().join(".git");
    let core = git::read_bounded(&root.join("config"))?;
    // A custom template can itself supply config. Only permit Git's own
    // core settings, never additional sections, includes or remote keys.
    if !std::str::from_utf8(&core).ok()?.lines().all(|line| {
        matches!(line, "[core]" | "\trepositoryformatversion = 0")
            || line.trim().split_once(" = ").is_some_and(|(key, value)| {
                matches!(
                    key,
                    "filemode"
                        | "bare"
                        | "logallrefupdates"
                        | "ignorecase"
                        | "symlinks"
                        | "precomposeunicode"
                ) && matches!(value, "true" | "false")
            })
    }) {
        return None;
    }
    for args in [
        [
            "config",
            "--local",
            "rein.incomplete",
            record.owner.as_str(),
        ],
        ["config", "--local", "remote.origin.url", url],
    ] {
        git_at(scratch.path(), &opened, &args, timeout).await.ok()?;
    }
    layout(&root)
}

fn matches_template(root: &Path, expected: &Layout) -> bool {
    let Some(mut got) = layout(root) else {
        return false;
    };
    // Before the remote advertises its refs, newer Git writes a temporary
    // HEAD and format, and just the refs directory. No actual branch or tag
    // is allowed.
    if let Some(Some(head)) = got.get_mut(Path::new("HEAD"))
        && head.as_slice() == b"ref: refs/heads/.invalid\n"
    {
        let Some(Some(initial)) = expected.get(Path::new("HEAD")) else {
            return false;
        };
        head.clone_from(initial);
        if !got.contains_key(Path::new("refs/heads")) && !got.contains_key(Path::new("refs/tags")) {
            got.insert("refs/heads".into(), None);
            got.insert("refs/tags".into(), None);
        }
        const STARTED: &[u8] = b"[core]\n\trepositoryformatversion = 1\n";
        if let Some(Some(config)) = got.get_mut(Path::new("config"))
            && config.starts_with(STARTED)
        {
            config[STARTED.len() - 2] = b'0';
        }
    }
    // Git writes the standard fetch refspec later than the origin URL.
    if let Some(Some(config)) = got.get_mut(Path::new("config"))
        && let Some(prefix) =
            config.strip_suffix(b"\tfetch = +refs/heads/*:refs/remotes/origin/*\n")
    {
        config.truncate(prefix.len());
    }
    &got == expected
}
