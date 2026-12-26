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
    let mut cmd = git::command_in(dir);
    cmd.args([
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

fn git_error(error: String) -> Failure {
    if git::timed_out(&error) {
        Failure::GitTimeout
    } else {
        Failure::Git
    }
}

fn explain(error: Failure, fallback: Failure) -> Failure {
    if error == Failure::Git {
        fallback
    } else {
        error
    }
}

fn output(cmd: &mut Command) -> Result<String, Failure> {
    let bytes = git::run_command(cmd, LIMIT).map_err(git_error)?;
    Ok(String::from_utf8(bytes)
        .map_err(|_| Failure::Git)?
        .trim_end()
        .to_owned())
}

fn run(dir: &Path, args: &[&str]) -> Result<String, Failure> {
    output(command(dir).args(args))
}

// A paused operation can leave a clean index and a published HEAD.
fn check_idle(dir: &Path) -> Result<(), Failure> {
    let git_dir = git::run_path_with_timeout(dir, ["rev-parse", "--absolute-git-dir"], LIMIT)
        .map_err(git_error)?;
    if !crate::worktrees::operation_idle(&git_dir) {
        return Err(Failure::Git);
    }
    Ok(())
}

/// A transfer carries the main repository only. A clean index is not
/// enough for another checkout to stay behind: HEAD must also be reachable
/// from at least one remote-tracking ref. Never fetch on the person's behalf.
pub(crate) fn check_secondary(dir: &Path) -> Result<(), Failure> {
    let readable = |args: &[&str]| run(dir, args).map_err(|_| Failure::SecondaryCheckout);
    check_idle(dir).map_err(|_| Failure::SecondaryCheckout)?;
    if !readable(&["rev-parse", "--show-prefix"])?.is_empty()
        || !readable(&[
            "--no-optional-locks",
            "status",
            "--porcelain=v1",
            "--untracked-files=normal",
            "--ignore-submodules=none",
        ])?
        .is_empty()
        || !readable(&["rev-list", "-1", "HEAD", "--not", "--remotes"])?.is_empty()
    {
        return Err(Failure::SecondaryCheckout);
    }
    Ok(())
}

pub(crate) fn repository(dir: &Path) -> Result<String, Failure> {
    let top = git::run_path_with_timeout(dir, ["rev-parse", "--show-toplevel"], LIMIT)
        .map_err(|e| explain(git_error(e), Failure::NotRoot))?;
    if git::norm(&top) != git::norm(dir) {
        return Err(Failure::NotRoot);
    }
    repo_key(dir).ok_or(Failure::Repository)
}

fn is_lfs_pointer(blob: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(blob) else {
        return false;
    };
    let mut lines = text.lines();
    if !matches!(
        lines.next(),
        Some(
            "version https://git-lfs.github.com/spec/v1"
                | "version https://hawser.github.com/spec/v1"
        )
    ) {
        return false;
    }
    let mut lines = lines.skip_while(|line| line.starts_with("ext-"));
    let Some(oid) = lines.next().and_then(|s| s.strip_prefix("oid sha256:")) else {
        return false;
    };
    let Some(size) = lines.next().and_then(|s| s.strip_prefix("size ")) else {
        return false;
    };
    oid.len() == 64
        && oid.bytes().all(|b| b.is_ascii_hexdigit())
        && !size.is_empty()
        && size.bytes().all(|b| b.is_ascii_digit())
        && lines.next().is_none()
}

fn cat_batch(dir: &Path, mode: &str, input: &str) -> Result<Vec<u8>, Failure> {
    let (status, out, _) = git::run_raw_command_with_input(
        command(dir).args(["cat-file", mode]),
        Some(input.as_bytes()),
        LIMIT,
    )
    .map_err(git_error)?;
    status.success().then_some(out).ok_or(Failure::Git)
}

/// Inspect HEAD once, then only the changed blobs, including an index-only
/// pointer that was overwritten before the move. Never read large blobs.
fn validate_snapshot(dir: &Path, head: &str, staged: &str, working: &str) -> Result<(), Failure> {
    let mut blobs = std::collections::HashSet::new();
    let mut add = |mode: &str, oid: &str, path: &[u8]| {
        if mode == "160000" || path == b".gitmodules" {
            return Err(Failure::Submodules);
        }
        blobs.insert(oid.to_owned());
        Ok(())
    };
    let listing =
        git::run_command(command(dir).args(["ls-tree", "-rz", head]), LIMIT).map_err(git_error)?;
    for row in listing.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let tab = row.iter().position(|b| *b == b'\t').ok_or(Failure::Git)?;
        let mut fields = std::str::from_utf8(&row[..tab])
            .map_err(|_| Failure::Git)?
            .split_whitespace();
        add(
            fields.next().ok_or(Failure::Git)?,
            fields.nth(1).ok_or(Failure::Git)?,
            &row[tab + 1..],
        )?;
    }
    for tree in [staged, working] {
        let diff = git::run_command(
            command(dir).args([
                "diff-tree",
                "--no-renames",
                "--no-abbrev",
                "--diff-filter=AMT",
                "-r",
                "-z",
                head,
                tree,
            ]),
            LIMIT,
        )
        .map_err(git_error)?;
        let mut rows = diff.split(|b| *b == 0);
        while let Some(row) = rows.next().filter(|r| !r.is_empty()) {
            let mut fields = std::str::from_utf8(row)
                .map_err(|_| Failure::Git)?
                .split_whitespace();
            add(
                fields.nth(1).ok_or(Failure::Git)?,
                fields.nth(1).ok_or(Failure::Git)?,
                rows.next().ok_or(Failure::Git)?,
            )?;
        }
    }
    let blobs: Vec<_> = blobs.into_iter().collect();
    for batch in blobs.chunks(4096) {
        let sizes = cat_batch(
            dir,
            "--batch-check=%(objectname) %(objectsize)",
            &(batch.join("\n") + "\n"),
        )?;
        let mut small = String::new();
        for row in std::str::from_utf8(&sizes)
            .map_err(|_| Failure::Git)?
            .lines()
        {
            let (oid, size) = row.split_once(' ').ok_or(Failure::Git)?;
            if size.parse::<u64>().map_err(|_| Failure::Git)? < 1024 {
                small.push_str(oid);
                small.push('\n');
            }
        }
        if small.is_empty() {
            continue;
        }
        let out = cat_batch(dir, "--batch=%(objectsize)", &small)?;
        let mut data = out.as_slice();
        while !data.is_empty() {
            let end = data.iter().position(|b| *b == b'\n').ok_or(Failure::Git)?;
            let size = std::str::from_utf8(&data[..end])
                .ok()
                .and_then(|s| s.parse::<usize>().ok())
                .filter(|n| *n < 1024)
                .ok_or(Failure::Git)?;
            data = &data[end + 1..];
            if is_lfs_pointer(data.get(..size).ok_or(Failure::Git)?) {
                return Err(Failure::Lfs);
            }
            data = data.get(size + 1..).ok_or(Failure::Git)?;
        }
    }
    Ok(())
}

/// Size before hashing untracked content, including individual files in
/// new directories. Disable rename detection so each record has one path.
fn check_changed_size(dir: &Path) -> Result<(), Failure> {
    let status = git::run_command(
        command(dir).args([
            "--no-optional-locks",
            "status",
            "--porcelain=v1",
            "-z",
            "--no-renames",
            "--untracked-files=all",
        ]),
        LIMIT,
    )
    .map_err(git_error)?;
    let mut total = 0u64;
    for row in status.split(|b| *b == 0).filter(|row| !row.is_empty()) {
        let name = row.get(3..).ok_or(Failure::Git)?;
        if row[1] == b'D' || row.starts_with(b"D ") {
            continue;
        }
        #[cfg(unix)]
        let name = {
            use std::os::unix::ffi::OsStrExt;
            std::ffi::OsStr::from_bytes(name)
        };
        #[cfg(not(unix))]
        let name = std::str::from_utf8(name).map_err(|_| Failure::Git)?;
        let meta = std::fs::symlink_metadata(dir.join(name)).map_err(|_| Failure::Git)?;
        total = total.saturating_add(meta.len());
        if total > MAX_BYTES as u64 {
            return Err(Failure::Size);
        }
    }
    Ok(())
}

pub(crate) fn pack(dir: &Path, repo: &str) -> Result<(String, Vec<u8>), Failure> {
    if repository(dir)? != repo {
        return Err(Failure::Repository);
    }
    let branch = run(dir, &["symbolic-ref", "--quiet", "HEAD"])
        .map_err(|e| explain(e, Failure::Detached))?;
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
    .find_map(
        |upstream| match run(dir, &["merge-base", &head, upstream]) {
            Err(Failure::Git) => None,
            result => Some(result),
        },
    )
    .ok_or(Failure::Upstream)??;
    check_idle(dir)?;
    check_changed_size(dir)?;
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
    // Retain stat and skip-worktree information. Even write-tree can update
    // the cache-tree extension, so run it only on the private copy.
    let index = git::run_path_with_timeout(
        dir,
        ["rev-parse", "--path-format=absolute", "--git-path", "index"],
        LIMIT,
    )
    .map_err(git_error)?;
    if index.try_exists().map_err(|_| Failure::Git)? {
        std::fs::copy(index, tmp.join("index")).map_err(|_| Failure::Git)?;
    }
    let staged = output(snapshot(dir).arg("write-tree"))?;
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

#[derive(Clone, Debug)]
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
    .map_err(|e| explain(e, Failure::Upstream))?;
    let working = result
        .strip_suffix(&format!(" {REF}"))
        .filter(|oid| {
            (oid.len() == 40 || oid.len() == 64) && oid.bytes().all(|b| b.is_ascii_hexdigit())
        })
        .ok_or(Failure::Git)?
        .to_owned();
    let staged = run(dir, &["rev-parse", "--verify", &format!("{working}^")])?;
    let head = run(dir, &["rev-parse", "--verify", &format!("{staged}^")])?;
    validate_snapshot(dir, &head, &staged, &working)?;
    let branch = match run(
        dir,
        &[
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
    ) {
        Ok(_) => format!(
            "rein/moved-{}-{branch}",
            &uuid::Uuid::now_v7().simple().to_string()[24..]
        ),
        Err(Failure::Git) => branch.to_owned(),
        Err(reason) => return Err(reason),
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

    /// Whether `dir` is as [`Self::restore`] left it and holds nothing else. All
    /// of that is still on the computer the thread did not leave.
    pub(crate) fn is_all_of(&self, dir: &Path) -> bool {
        let as_written = || {
            let head = run(dir, &["rev-parse", "HEAD"]).ok()?;
            run(
                dir,
                &["diff-index", "--cached", "--quiet", &self.staged, "--"],
            )
            .ok()?;
            let written = run(
                dir,
                &[
                    "rev-parse",
                    "--verify",
                    &format!("{}^{{tree}}", self.working),
                ],
            );
            let deadline = std::time::Instant::now() + LIMIT;
            let now = git::checkpoint_commit_within(dir, deadline).ok()??;
            (head == self.head && now.ignored.is_empty() && written.ok()? == now.tree).then_some(())
        };
        as_written().is_some()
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
    fn secondary_with_an_unfinished_operation_cannot_be_left_behind() {
        let (_tmp, a, _) = repos();
        check_secondary(&a).unwrap();
        let git_dir = run(&a, &["rev-parse", "--absolute-git-dir"]).unwrap();
        for name in ["rebase-merge", "sequencer"] {
            let marker = Path::new(&git_dir).join(name);
            fs::create_dir(&marker).unwrap();
            assert_eq!(check_secondary(&a), Err(Failure::SecondaryCheckout));
            fs::remove_dir(marker).unwrap();
        }
        fs::write(Path::new(&git_dir).join("BISECT_LOG"), "bisect start").unwrap();
        assert_eq!(check_secondary(&a), Err(Failure::SecondaryCheckout));
    }

    #[test]
    fn secondary_work_must_be_clean_and_on_a_remote_branch() {
        let (_tmp, a, _) = repos();
        check_secondary(&a).unwrap();
        fs::write(a.join("untracked"), "local").unwrap();
        assert_eq!(check_secondary(&a), Err(Failure::SecondaryCheckout));
        run(&a, &["add", "untracked"]).unwrap();
        assert_eq!(check_secondary(&a), Err(Failure::SecondaryCheckout));
        commit(&a);
        assert_eq!(check_secondary(&a), Err(Failure::SecondaryCheckout));
        run(&a, &["update-ref", "refs/remotes/origin/topic", "HEAD"]).unwrap();
        check_secondary(&a).unwrap();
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
        let mut created = create_blocking_from(
            &b,
            &rein_protocol::WorktreeRequest::Named(snapshot.branch.clone()),
            "",
            &Default::default(),
            tmp.path(),
            None,
            WorktreeBase::Moved(snapshot.head.clone()),
        )
        .unwrap();
        created.writes(snapshot.clone());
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
    fn thread_move_preserves_index_flags_and_reports_root_and_timeout() {
        let (tmp, a, b) = repos();
        assert_eq!(repository(tmp.path()), Err(Failure::NotRoot));
        fs::create_dir(a.join("sub")).unwrap();
        assert_eq!(repository(&a.join("sub")), Err(Failure::NotRoot));
        assert_eq!(
            explain(
                git_error("git timed out after 90s".into()),
                Failure::Upstream
            ),
            Failure::GitTimeout
        );
        run(&a, &["update-index", "--skip-worktree", "old"]).unwrap();
        fs::write(a.join("old"), "local only").unwrap();
        let original = fs::read(a.join(".git/index")).unwrap();
        let (branch, bytes) = pack(&a, REPO).unwrap();
        assert_eq!(fs::read(a.join(".git/index")).unwrap(), original);
        let snapshot = unpack(&b, REPO, &branch, &bytes).unwrap();
        assert_eq!(
            run(&b, &["show", &format!("{}:old", snapshot.working)]).unwrap(),
            "base"
        );
    }

    #[test]
    fn thread_move_accepts_pointer_examples_in_docs() {
        let (_tmp, a, b) = repos();
        let example = format!(
            "version https://git-lfs.github.com/spec/v1\noid sha256:{}\nsize 100\n",
            "a".repeat(64)
        );
        fs::write(a.join("README"), format!("Example:\n{example}")).unwrap();
        fs::write(a.join("large"), format!("{example}{}", " ".repeat(1024))).unwrap();
        fs::write(
            a.join("header"),
            "version https://git-lfs.github.com/spec/v1\n",
        )
        .unwrap();
        let (branch, bytes) = pack(&a, REPO).unwrap();
        assert_eq!(unpack(&b, REPO, &branch, &bytes).err(), None);
    }

    #[test]
    fn thread_move_preflights_changed_files_even_if_they_compress() {
        let (_tmp, a, _b) = repos();
        fs::create_dir(a.join("nested")).unwrap();
        for file in ["old", "nested/new file"] {
            fs::File::create(a.join(file))
                .unwrap()
                .set_len(MAX_BYTES as u64 / 2 + 1)
                .unwrap();
        }
        assert!(matches!(pack(&a, REPO), Err(Failure::Size)));
    }

    #[test]
    fn thread_move_checks_committed_and_index_only_pointers() {
        let (_tmp, a, b) = repos();
        let pointer = format!(
            "version https://git-lfs.github.com/spec/v1\noid sha256:{}\nsize 100\n",
            "a".repeat(64)
        );
        fs::write(a.join("old"), &pointer).unwrap();
        run(&a, &["add", "old"]).unwrap();
        fs::write(a.join("old"), "base").unwrap();
        let (branch, bytes) = pack(&a, REPO).unwrap();
        assert_eq!(unpack(&b, REPO, &branch, &bytes).err(), Some(Failure::Lfs));
        fs::write(a.join("old"), pointer).unwrap();
        commit(&a);
        let (branch, bytes) = pack(&a, REPO).unwrap();
        assert_eq!(unpack(&b, REPO, &branch, &bytes).err(), Some(Failure::Lfs));
    }

    #[test]
    fn thread_move_refuses_submodules_and_lfs_pointers() {
        let (_tmp, a, b) = repos();
        for (path, text, reason) in [
            (
                "image",
                "version https://git-lfs.github.com/spec/v1\noid sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\nsize 42\n",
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
