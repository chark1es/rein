//! A private bundle containing HEAD and two synthetic commits. Their trees
//! represent the real index and the working copy, including new files. No
//! stash, branch, commit or index change is made on the sending checkout.
use crate::{projects::repo::repo_key, worktrees::git};
use rein_protocol::MoveFailure as Failure;
use std::{path::Path, process::Command, time::Duration};

pub(crate) const MAX_BYTES: usize = 32 * 1024 * 1024;
const LIMIT: Duration = Duration::from_secs(90);
const REF: &str = "refs/heads/rein-snapshot";

fn command(dir: &Path) -> Command {
    let mut cmd = git::git_command();
    cmd.current_dir(dir)
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "submodule.recurse=false",
            "-c",
            "core.fsmonitor=false",
        ])
        .env("GIT_LFS_SKIP_SMUDGE", "1")
        .env("GIT_NO_LAZY_FETCH", "1");
    cmd
}

fn output(cmd: &mut Command) -> Result<String, Failure> {
    let bytes = git::run_command(cmd, LIMIT).map_err(|_| Failure::Git)?;
    Ok(String::from_utf8(bytes)
        .map_err(|_| Failure::Git)?
        .trim_end()
        .to_owned())
}

fn run(dir: &Path, args: &[&str]) -> Result<String, Failure> {
    output(command(dir).args(args))
}

pub(crate) fn repository(dir: &Path) -> Result<String, Failure> {
    if git::toplevel(dir).as_deref().map(git::norm) != Some(git::norm(dir)) {
        return Err(Failure::Repository);
    }
    repo_key(dir).ok_or(Failure::Repository)
}

fn validate_tree(dir: &Path, tree: &str) -> Result<(), Failure> {
    // Never initialise submodules, nor silently deliver LFS pointers as files.
    let listing = git::run_command(command(dir).args(["ls-tree", "-rz", tree]), LIMIT)
        .map_err(|_| Failure::Git)?;
    if listing
        .split(|b| *b == 0)
        .any(|row| row.starts_with(b"160000 ") || row.ends_with(b"\t.gitmodules"))
    {
        return Err(Failure::Submodules);
    }
    let (status, _, _) = git::run_raw_command_with_input(
        command(dir).args([
            "grep",
            "-q",
            "-I",
            "-e",
            "^version https://git-lfs.github.com/spec/v1$",
            tree,
            "--",
        ]),
        None,
        LIMIT,
    )
    .map_err(|_| Failure::Git)?;
    match status.code() {
        Some(1) => Ok(()),
        Some(0) => Err(Failure::Lfs),
        _ => Err(Failure::Git),
    }
}

pub(crate) fn pack(dir: &Path, repo: &str) -> Result<(String, Vec<u8>), Failure> {
    if repository(dir)? != repo {
        return Err(Failure::Repository);
    }
    let branch = run(dir, &["symbolic-ref", "--quiet", "HEAD"]).map_err(|_| Failure::Detached)?;
    let branch = branch
        .strip_prefix("refs/heads/")
        .ok_or(Failure::Detached)?;
    let head = run(dir, &["rev-parse", "--verify", "HEAD"])?;
    // New feature branches normally have no tracking branch yet.
    let base = [
        "@{upstream}",
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/main",
        "refs/remotes/origin/master",
    ]
    .iter()
    .find_map(|upstream| run(dir, &["merge-base", &head, upstream]).ok())
    .ok_or(Failure::Upstream)?;
    let git_dir = run(dir, &["rev-parse", "--absolute-git-dir"])?;
    if [
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "rebase-merge",
        "rebase-apply",
    ]
    .iter()
    .any(|file| Path::new(&git_dir).join(file).exists())
    {
        return Err(Failure::Git);
    }
    let scratch = tempfile::tempdir().map_err(|_| Failure::Git)?;
    let tmp = scratch.path();
    let format = run(dir, &["rev-parse", "--show-object-format"])?;
    run(
        tmp,
        &["init", "--bare", &format!("--object-format={format}")],
    )?;
    let objects = run(
        dir,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "objects",
        ],
    )?;
    let alternate = std::env::join_paths([objects]).map_err(|_| Failure::Git)?;
    let snapshot = |at: &Path| {
        let mut cmd = command(at);
        cmd.env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &alternate)
            .env("GIT_OBJECT_DIRECTORY", tmp.join("objects"))
            .env("GIT_INDEX_FILE", tmp.join("index"))
            .env("GIT_AUTHOR_NAME", "rein")
            .env("GIT_AUTHOR_EMAIL", "move@rein.invalid")
            .env("GIT_COMMITTER_NAME", "rein")
            .env("GIT_COMMITTER_EMAIL", "move@rein.invalid");
        cmd
    };
    // write-tree reads the user's index. Only the private index sees add -A.
    let staged = run(dir, &["write-tree"])?;
    output(snapshot(dir).args(["read-tree", &staged]))?;
    output(snapshot(dir).args(["add", "-A", "--", "."]))?;
    let working = output(snapshot(dir).arg("write-tree"))?;
    let mut parent = head.clone();
    for tree in [&staged, &working] {
        parent = output(snapshot(tmp).args([
            "commit-tree",
            tree,
            "-p",
            &parent,
            "-m",
            "rein thread move",
        ]))?;
    }
    output(snapshot(tmp).args(["update-ref", REF, &parent]))?;
    let file = tmp.join("work.bundle");
    output(
        snapshot(tmp)
            .args(["bundle", "create"])
            .arg(&file)
            .args([REF, &format!("^{base}")]),
    )?;
    if file.metadata().map_err(|_| Failure::Git)?.len() > MAX_BYTES as u64 {
        return Err(Failure::Size);
    }
    if head != run(dir, &["rev-parse", "HEAD"])? {
        return Err(Failure::Git);
    }
    Ok((
        branch.to_owned(),
        std::fs::read(file).map_err(|_| Failure::Git)?,
    ))
}

#[cfg_attr(test, derive(Default))]
pub(crate) struct Snapshot {
    pub head: String,
    pub branch: String,
    staged: String,
    working: String,
}

/// Unbundle only into the object database. No ref or checkout is changed.
/// A failed attempt leaves only unreachable objects for Git's normal GC.
pub(crate) fn unpack(
    dir: &Path,
    repo: &str,
    branch: &str,
    bytes: &[u8],
) -> Result<Snapshot, Failure> {
    if bytes.len() > MAX_BYTES {
        return Err(Failure::Size);
    }
    if repository(dir)? != repo {
        return Err(Failure::Repository);
    }
    if !run(
        dir,
        &[
            "status",
            "--porcelain",
            "--untracked-files=normal",
            "--ignore-submodules=none",
        ],
    )?
    .is_empty()
    {
        return Err(Failure::Dirty);
    }
    if branch.trim() != branch
        || branch.starts_with('-')
        || branch.starts_with("@{")
        || branch.len() > 240
    {
        return Err(Failure::Git);
    }
    run(dir, &["check-ref-format", &format!("refs/heads/{branch}")])?;
    let mut file = tempfile::NamedTempFile::new().map_err(|_| Failure::Git)?;
    std::io::Write::write_all(&mut file, bytes).map_err(|_| Failure::Git)?;
    let result = output(
        command(dir)
            .args(["-c", "transfer.fsckObjects=true", "bundle", "unbundle"])
            .arg(file.path()),
    )
    .map_err(|_| Failure::Upstream)?;
    let working = result
        .strip_suffix(&format!(" {REF}"))
        .filter(|oid| {
            (oid.len() == 40 || oid.len() == 64) && oid.bytes().all(|b| b.is_ascii_hexdigit())
        })
        .ok_or(Failure::Git)?
        .to_owned();
    let staged = run(dir, &["rev-parse", "--verify", &format!("{working}^")])?;
    let head = run(dir, &["rev-parse", "--verify", &format!("{staged}^")])?;
    for tree in [&head, &staged, &working] {
        validate_tree(dir, tree)?;
    }
    let branch = if run(
        dir,
        &[
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
    )
    .is_ok()
    {
        format!(
            "rein/moved-{}-{branch}",
            &uuid::Uuid::now_v7().simple().to_string()[24..]
        )
    } else {
        branch.to_owned()
    };
    Ok(Snapshot {
        head,
        branch,
        staged,
        working,
    })
}

impl Snapshot {
    /// Only called in a newly claimed, private worktree.
    pub fn restore(&self, dir: &Path) -> Result<(), Failure> {
        if run(dir, &["rev-parse", "HEAD"])? != self.head {
            return Err(Failure::Git);
        }
        run(dir, &["read-tree", "--reset", "-u", &self.working])?;
        run(dir, &["read-tree", &self.staged])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worktrees::create::{WorktreeBase, create_blocking_from};
    use std::fs;
    const REPO: &str = "github.com/example/move";

    fn repos() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let a = tmp.path().join("source");
        let b = tmp.path().join("target");
        run(tmp.path(), &["init", "-b", "main", "source"]).unwrap();
        fs::write(a.join("old"), "base").unwrap();
        fs::write(a.join(".gitignore"), "private\n").unwrap();
        run(&a, &["add", "."]).unwrap();
        commit(&a);
        run(tmp.path(), &["clone", "source", "target"]).unwrap();
        for dir in [&a, &b] {
            run(
                dir,
                &[
                    "config",
                    "remote.origin.url",
                    "https://github.com/example/move.git",
                ],
            )
            .unwrap();
        }
        run(&a, &["update-ref", "refs/remotes/origin/main", "HEAD"]).unwrap();
        run(&a, &["switch", "-c", "feature/transfer"]).unwrap();
        (tmp, a, b)
    }
    fn commit(dir: &Path) {
        run(
            dir,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "-am",
                "work",
            ],
        )
        .unwrap();
    }

    #[test]
    fn thread_move_round_trip_preserves_the_index_binary_new_files_and_unpushed_commits() {
        let (tmp, a, b) = repos();
        fs::write(a.join("old"), "unpushed").unwrap();
        commit(&a);
        fs::write(a.join("old"), "staged").unwrap();
        run(&a, &["add", "old"]).unwrap();
        fs::write(a.join("old"), "working").unwrap();
        fs::write(a.join("private"), "ignored").unwrap();
        fs::write(a.join("new"), [0, 255, 16]).unwrap();
        let (branch, bytes) = pack(&a, REPO).unwrap();
        assert_eq!(branch, "feature/transfer");
        assert_eq!(run(&a, &["show", ":old"]).unwrap(), "staged");
        let snapshot = unpack(&b, REPO, &branch, &bytes).unwrap();
        let created = create_blocking_from(
            &b,
            &rein_protocol::WorktreeRequest::Named(snapshot.branch.clone()),
            "",
            &Default::default(),
            tmp.path(),
            None,
            WorktreeBase::Moved(snapshot.head.clone()),
        )
        .unwrap();
        snapshot.restore(&created.path).unwrap();
        let dest = &created.path;
        assert_eq!(run(dest, &["show", "HEAD:old"]).unwrap(), "unpushed");
        assert_eq!(run(dest, &["show", ":old"]).unwrap(), "staged");
        assert_eq!(fs::read(dest.join("new")).unwrap(), [0, 255, 16]);
        assert_eq!(fs::read_to_string(dest.join("old")).unwrap(), "working");
        assert!(!dest.join("private").exists());
        assert_eq!(
            run(dest, &["status", "--porcelain"]).unwrap(),
            run(&a, &["status", "--porcelain"]).unwrap()
        );
        assert_eq!(fs::read_to_string(b.join("old")).unwrap(), "base");
        assert!(created.rollback());
        assert!(!dest.exists());
    }

    #[test]
    fn thread_move_refuses_dirty_unrelated_detached_missing_base_and_large_transfers() {
        let (_tmp, a, b) = repos();
        assert!(matches!(
            unpack(&b, "another", "test", &[]),
            Err(Failure::Repository)
        ));
        fs::write(b.join("local"), "keep this").unwrap();
        assert!(matches!(unpack(&b, REPO, "test", &[]), Err(Failure::Dirty)));
        assert_eq!(fs::read_to_string(b.join("local")).unwrap(), "keep this");
        assert!(matches!(
            unpack(&b, REPO, "test", &vec![0; MAX_BYTES + 1]),
            Err(Failure::Size)
        ));
        run(&b, &["init", "--quiet", "empty"]).unwrap();
        let empty = b.join("empty");
        run(
            &empty,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/example/move.git",
            ],
        )
        .unwrap();
        run(
            &empty,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "--allow-empty",
                "-m",
                "empty",
            ],
        )
        .unwrap();
        assert_eq!(pack(&empty, REPO), Err(Failure::Upstream));
        run(&a, &["checkout", "--detach"]).unwrap();
        assert_eq!(pack(&a, REPO), Err(Failure::Detached));
    }

    #[test]
    fn thread_move_refuses_submodules_and_lfs_pointers() {
        let (_tmp, a, b) = repos();
        for (path, text, reason) in [
            (
                "image",
                "version https://git-lfs.github.com/spec/v1\n",
                Failure::Lfs,
            ),
            (".gitmodules", "", Failure::Submodules),
        ] {
            fs::write(a.join(path), text).unwrap();
            let (branch, bytes) = pack(&a, REPO).unwrap();
            assert_eq!(unpack(&b, REPO, &branch, &bytes).err(), Some(reason));
        }
    }
}
