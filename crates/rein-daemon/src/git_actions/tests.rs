//! Git action tests against real temporary repositories.

use std::path::Path;
use std::process::Command;

use super::*;

/// A temporary repository with one initial commit and two tracked files.
struct Repo {
    dir: tempfile::TempDir,
}

impl Repo {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = Self { dir };
        repo.git(&["init", "-b", "main"]);
        repo.git(&["config", "user.name", "rein test"]);
        repo.git(&["config", "user.email", "test@example.invalid"]);
        repo.git(&["config", "commit.gpgsign", "false"]);
        repo.write("a.txt", "one\n");
        repo.write("b.txt", "two\n");
        repo.git(&["add", "a.txt", "b.txt"]);
        repo.git(&["commit", "-m", "Initial commit"]);
        repo
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn write(&self, name: &str, content: &str) {
        let path = self.path().join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create parent directories");
        }
        std::fs::write(path, content).expect("write file");
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.path().join(name)).expect("read file")
    }

    fn git(&self, args: &[&str]) -> String {
        let output = self.try_git(args);
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    fn try_git(&self, args: &[&str]) -> std::process::Output {
        Command::new("git")
            .arg("-C")
            .arg(self.path())
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .expect("run git")
    }

    fn head(&self) -> String {
        self.git(&["rev-parse", "HEAD"])
    }
}

/// A bare repository to push to.
struct Bare {
    dir: tempfile::TempDir,
}

impl Bare {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let output = Command::new("git")
            .args(["init", "--bare", "-b", "main"])
            .arg(dir.path())
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .expect("git init --bare");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Self { dir }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }
}

fn repo_with_remote() -> (Repo, Bare) {
    let repo = Repo::new();
    let bare = Bare::new();
    repo.git(&["remote", "add", "origin", bare.path().to_str().unwrap()]);
    (repo, bare)
}

/// The commit a branch points at in a bare repository.
fn bare_head(path: &Path, name: &str) -> String {
    let output = Command::new("git")
        .args(["--git-dir", path.to_str().unwrap(), "rev-parse", name])
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .expect("rev-parse");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// Advances a bare remote from another clone, so a local branch is behind it.
/// Returns the remote's new head.
fn advance_remote(bare: &Bare) -> String {
    let clone = tempfile::tempdir().expect("clone dir");
    let path = clone.path().join("clone");
    let output = Command::new("git")
        .args(["clone"])
        .arg(bare.path())
        .arg(&path)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .expect("clone");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .arg("-C")
            .arg(&path)
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .expect("git");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    git(&["config", "user.name", "Someone Else"]);
    git(&["config", "user.email", "else@example.invalid"]);
    git(&["config", "commit.gpgsign", "false"]);
    std::fs::write(path.join("remote.txt"), "from the other clone\n").expect("write");
    git(&["add", "remote.txt"]);
    git(&["commit", "-m", "Remote change"]);
    git(&["push", "origin", "main"]);
    git(&["rev-parse", "HEAD"])
}

/// Writes an executable hook in a repository.
fn write_hook(repo: &Path, name: &str, body: &str) {
    write_hook_in(&repo.join(".git/hooks"), name, body);
}

/// Writes an executable hook in a hooks directory (a submodule's hooks live in
/// its own git dir).
fn write_hook_in(hooks: &Path, name: &str, body: &str) {
    std::fs::create_dir_all(hooks).expect("hooks dir");
    let hook = hooks.join(name);
    std::fs::write(&hook, body).expect("hook");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
}

/// A throwaway HTTP server that answers every request with 403, so git echoes
/// the whole push URL in its failure.
fn forbidden_server(address: &str) -> std::net::SocketAddr {
    use std::io::{Read, Write};

    let listener = std::net::TcpListener::bind(address).expect("bind");
    let address = listener.local_addr().expect("local addr");
    std::thread::spawn(move || {
        // git may open one connection for the ref advertisement and another
        // for the push; answer each until the test process ends.
        for stream in listener.incoming().take(8) {
            let Ok(mut stream) = stream else { continue };
            let mut buffer = [0u8; 4096];
            let _ = stream.read(&mut buffer);
            let _ = stream.write_all(
                b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
            let _ = stream.flush();
        }
    });
    address
}

/// The throwaway 403 server on the IPv6 loopback.
fn ipv6_forbidden_server() -> std::net::SocketAddr {
    forbidden_server("[::1]:0")
}

#[test]
fn branch_preflight_never_walks_files_and_empty_remotes_skip_push_config() {
    let repo = Repo::new();
    repo.write("untracked", "x");
    let start = git::spawns_under(repo.path());
    network_guard(repo.path(), "pushing").unwrap();
    let commands = git::invocations(repo.path());
    assert_eq!(commands.len() - start, 1);
    assert!(commands.last().unwrap().contains("REVERT_HEAD"));
    assert!(commands.last().unwrap().contains("--git-path\0index"));
    let status = status_blocking(repo.path()).unwrap();
    assert!(status.push_target.is_none());
    assert_eq!(status.untracked.count, 1);
    assert!(
        !git::invocations(repo.path())[start..]
            .iter()
            .any(|line| line.contains("pushdefault"))
    );
    std::fs::write(repo.path().join(".git/MERGE_HEAD"), repo.head()).unwrap();
    assert!(network_guard(repo.path(), "pushing").is_err());
}

#[test]
fn a_cut_status_compares_names_and_kinds_beyond_the_visible_paths() {
    let status = |last: &[u8]| {
        let mut names = b"M\0file\0".repeat(MAX_GIT_PATHS);
        names.extend_from_slice(last);
        name_status_changes(names, true)
    };
    let first = status(b"M\0last\0");
    for other in [status(b"M\0next\0"), status(b"D\0last\0")] {
        assert_eq!(first.paths, other.paths);
        assert_eq!(first.count, other.count);
        assert_ne!(first.digest, other.digest);
    }
    assert_ne!(status(b"R100\0old\0last\0"), status(b"R100\0other\0last\0"));
}

#[test]
fn status_counts_staged_unstaged_and_untracked_paths() {
    let repo = Repo::new();
    repo.write("a.txt", "staged\n");
    repo.git(&["add", "a.txt"]);
    repo.write("b.txt", "unstaged\n");
    repo.write("new.txt", "untracked\n");

    let status = status_blocking(repo.path()).expect("status");
    assert_eq!(status.branch.as_deref(), Some("main"));
    assert_eq!(status.upstream, None);
    assert_eq!(status.staged.count, 1);
    assert_eq!(status.staged.paths, vec!["a.txt".to_owned()]);
    assert_eq!(status.unstaged.count, 1);
    assert_eq!(status.unstaged.paths, vec!["b.txt".to_owned()]);
    assert_eq!(status.untracked.count, 1);
    assert_eq!(status.untracked.paths, vec!["new.txt".to_owned()]);
    assert!(status.is_dirty());
    assert_eq!(status.operation, None);
    assert_eq!(status.default_branch.as_deref(), Some("main"));
    assert_eq!(status.push_target, None, "a repository without a remote");
}

/// A repository's own `core.fsmonitor` names a command git would run on each
/// status, diff and untracked listing. Neither the thread status (read on
/// every thread focus, with no agent turn) nor a commit-message input read may
/// run it (t3code #1873).
#[cfg(unix)]
#[test]
fn status_and_commit_input_never_run_the_repositorys_fsmonitor_command() {
    use std::os::unix::fs::PermissionsExt;
    let repo = Repo::new();
    let scratch = tempfile::tempdir().expect("scratch");
    let marker = scratch.path().join("ran");
    let hook = scratch.path().join("monitor.sh");
    std::fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).expect("hook");
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    repo.git(&["config", "core.fsmonitor", &hook.display().to_string()]);
    repo.write("a.txt", "staged\n");
    repo.git(&["add", "a.txt"]);
    repo.write("b.txt", "unstaged\n");
    repo.write("new.txt", "untracked\n");
    // The plain git above may have run it while staging; only rein's reads
    // count.
    let _ = std::fs::remove_file(&marker);

    let status = status_blocking(repo.path()).expect("status");
    assert_eq!(status.staged.count, 1);
    assert_eq!(status.unstaged.count, 1);
    assert_eq!(status.untracked.count, 1);
    assert!(
        !marker.exists(),
        "the thread status ran the repository's core.fsmonitor command"
    );

    let input = commit_input_blocking(repo.path(), true, None).expect("commit input");
    assert!(input.diff.contains("unstaged"), "{}", input.diff);
    let changes = commit_changes_blocking(repo.path(), true, None).expect("changes");
    assert!(!changes.is_empty());
    assert!(
        !marker.exists(),
        "a commit input read ran the repository's core.fsmonitor command"
    );

    // Proof the hook is live: a plain `git status` does run it.
    repo.git(&["status", "--porcelain"]);
    assert!(marker.exists(), "the fsmonitor hook never ran at all");
}

/// The ahead-of-default count of a status's push target.
fn ahead_of_default(repo: &Repo) -> Option<u32> {
    status_blocking(repo.path())
        .expect("status")
        .push_target
        .expect("a push target")
        .ahead_of_default
}

#[test]
fn status_counts_commits_ahead_of_the_default_branch_without_an_upstream() {
    let (repo, bare) = repo_with_remote();
    repo.git(&["push", "origin", "main"]);
    repo.git(&["fetch", "origin"]);
    repo.git(&["switch", "-c", "feature/widget"]);
    assert_eq!(
        ahead_of_default(&repo),
        Some(0),
        "a fresh branch has nothing a pull request could carry"
    );
    repo.write("a.txt", "first\n");
    repo.git(&["commit", "-am", "First"]);
    repo.write("a.txt", "second\n");
    repo.git(&["commit", "-am", "Second"]);

    let status = status_blocking(repo.path()).expect("status");
    assert_eq!(status.upstream, None);
    assert_eq!(
        status.ahead, 0,
        "ahead follows the upstream, and there is none"
    );
    let target = status.push_target.expect("a push target");
    assert_eq!(target.ahead_of_default, Some(2));
    assert_eq!(target.remote, "origin");
    assert!(!target.remote_branch_exists);
    assert_eq!(target.default_branch.as_deref(), Some("main"));

    // The forge's copy of main is the base: a local main that moved ahead
    // without being pushed does not hide the branch's own commits.
    repo.git(&["switch", "main"]);
    repo.write("b.txt", "local only\n");
    repo.git(&["commit", "-am", "Local main"]);
    repo.git(&["switch", "feature/widget"]);
    assert_eq!(ahead_of_default(&repo), Some(2));
    drop(bare);
}

#[test]
fn status_has_no_count_against_the_default_branch_on_a_detached_head() {
    let repo = Repo::new();
    let head = repo.head();
    repo.git(&["checkout", "--detach", &head]);
    let status = status_blocking(repo.path()).expect("status");
    assert_eq!(status.branch, None);
    assert_eq!(status.push_target, None);
}

#[test]
fn status_reports_each_in_progress_operation() {
    let repo = Repo::new();
    std::fs::create_dir(repo.path().join(".git/rebase-merge")).expect("rebase dir");
    assert_eq!(
        status_blocking(repo.path()).expect("status").operation,
        Some(GitOperation::Rebase)
    );
    std::fs::remove_dir(repo.path().join(".git/rebase-merge")).expect("remove");
    std::fs::write(repo.path().join(".git/MERGE_HEAD"), "0".repeat(40)).expect("merge head");
    assert_eq!(
        status_blocking(repo.path()).expect("status").operation,
        Some(GitOperation::Merge)
    );
    std::fs::remove_file(repo.path().join(".git/MERGE_HEAD")).expect("remove");
    std::fs::write(repo.path().join(".git/CHERRY_PICK_HEAD"), "0".repeat(40)).expect("pick head");
    assert_eq!(
        status_blocking(repo.path()).expect("status").operation,
        Some(GitOperation::CherryPick)
    );
}

#[test]
fn staged_only_commit_leaves_unstaged_changes_alone() {
    let repo = Repo::new();
    repo.write("a.txt", "staged\n");
    repo.git(&["add", "a.txt"]);
    repo.write("b.txt", "left alone\n");

    let result = commit_blocking(repo.path(), "Only a", false, None).expect("commit");
    assert_eq!(result.subject, "Only a");
    assert_eq!(result.status.staged.count, 0);
    assert_eq!(result.status.unstaged.paths, vec!["b.txt".to_owned()]);
    assert_eq!(repo.head(), result.commit);

    repo.write("b.txt", "included\n");
    repo.write("c.txt", "new file\n");
    let result = commit_blocking(repo.path(), "Include everything", true, None).expect("commit");
    assert_eq!(result.status.staged.count, 0);
    assert_eq!(result.status.unstaged.count, 0);
    assert_eq!(result.status.untracked.count, 0);
    assert_eq!(repo.read("b.txt"), "included\n");
}

#[test]
fn paths_stage_only_what_was_named() {
    let repo = Repo::new();
    repo.write("a.txt", "a changed\n");
    repo.write("b.txt", "b changed\n");
    let paths = vec!["a.txt".to_owned()];
    let result = commit_blocking(repo.path(), "Only a.txt", true, Some(&paths)).expect("commit");
    assert_eq!(result.status.staged.count, 0);
    assert_eq!(result.status.unstaged.paths, vec!["b.txt".to_owned()]);
}

#[test]
fn a_path_limited_commit_leaves_other_staged_paths_alone() {
    let repo = Repo::new();
    repo.write("a.txt", "a staged\n");
    repo.git(&["add", "a.txt"]);
    repo.write("b.txt", "b staged\n");
    repo.git(&["add", "b.txt"]);

    let paths = vec!["a.txt".to_owned()];
    let result = commit_blocking(repo.path(), "Only a", false, Some(&paths)).expect("commit");
    let committed = repo.git(&["show", "--name-only", "--format=", "HEAD"]);
    assert_eq!(committed, "a.txt");
    assert_eq!(
        result.status.staged.paths,
        vec!["b.txt".to_owned()],
        "b.txt is still staged"
    );
}

#[test]
fn a_staged_selection_refuses_unseen_edits_before_adding_anything() {
    let repo = Repo::new();
    repo.write("a.txt", "staged a\n");
    repo.write("b.txt", "staged b\n");
    repo.git(&["add", "a.txt", "b.txt"]);
    let head = repo.head();
    let index = repo.git(&["write-tree"]);
    repo.write("a.txt", "newer a\n");
    repo.write("b.txt", "newer b\n");

    let paths = ["a.txt".to_owned(), "b.txt".to_owned()];
    // The panel chose only a, or named both and warned only about b.
    for (chosen, whole) in [(&paths[..1], &paths[..0]), (&paths[..], &paths[1..])] {
        let error = commit_pinned(
            repo.path(),
            "Only what I saw",
            false,
            Some(chosen),
            Some(whole),
            None,
            None,
        )
        .unwrap_err();
        assert!(matches!(error, GitActionError::Conflict(_)), "{error}");
        assert!(error.to_string().contains("a.txt"), "{error}");
        assert_eq!(repo.head(), head);
        assert_eq!(repo.git(&["write-tree"]), index);
    }

    // A file that was only touched has nothing new in it: what is staged of it goes.
    // Git names a touched binary file even where it counts lines.
    for (content, message) in [("staged a\n", "Text"), ("\0\u{1}\n", "Binary")] {
        repo.write("a.txt", content);
        repo.git(&["add", "a.txt"]);
        std::fs::File::options()
            .write(true)
            .open(repo.path().join("a.txt"))
            .unwrap()
            .set_modified(std::time::SystemTime::UNIX_EPOCH)
            .unwrap();
        commit_pinned(
            repo.path(),
            message,
            false,
            Some(&paths[..1]),
            Some(&paths[..0]),
            None,
            None,
        )
        .expect("nothing new in it");
        assert_eq!(repo.git(&["log", "-1", "--format=%s"]), message);
    }
    repo.write("a.txt", "newer a\n");

    // Once warned, the person can take a whole, keeping b staged as it was.
    commit_pinned(
        repo.path(),
        "All of a",
        false,
        Some(&paths[..1]),
        Some(&paths[..1]),
        None,
        None,
    )
    .expect("confirmed whole file");
    assert_eq!(repo.git(&["show", "HEAD:a.txt"]), "newer a");
    assert_eq!(repo.git(&["show", ":b.txt"]), "staged b");
}

#[test]
fn a_path_limited_commit_ignores_a_change_staged_elsewhere() {
    let repo = Repo::new();
    repo.write("b.txt", "b staged\n");
    repo.git(&["add", "b.txt"]);
    let head = repo.head();

    let paths = vec!["a.txt".to_owned()];
    let error = commit_blocking(repo.path(), "Nothing here", true, Some(&paths))
        .expect_err("no change under a.txt");
    assert!(
        error.to_string().contains("nothing under those paths"),
        "{error}"
    );
    assert_eq!(repo.head(), head, "nothing was committed");
    assert_eq!(
        status_blocking(repo.path()).expect("status").staged.paths,
        vec!["b.txt".to_owned()]
    );
}

#[test]
fn path_batches_keep_every_path_in_order_and_each_run_fits_a_command_line() {
    let count = PATHS_PER_COMMAND_LINE / 50 * 3;
    let paths: Vec<String> = (0..count)
        .map(|index| format!("src/{index:06}/{}.rs", "n".repeat(40)))
        .collect();
    let batches = path_batches(Some(paths.as_slice()));
    assert!(batches.len() > 1, "a big selection is split");
    let mut joined = Vec::new();
    for batch in batches {
        let batch = batch.expect("a selection");
        let cost: usize = batch.iter().map(|path| command_line_cost(path)).sum();
        assert!(cost <= PATHS_PER_COMMAND_LINE, "{cost}");
        joined.extend(batch.iter().cloned());
    }
    assert_eq!(joined, paths);

    // One path longer than a whole run still goes, on its own.
    let long = vec![
        "a".to_owned(),
        "x".repeat(PATHS_PER_COMMAND_LINE + 10),
        "b".to_owned(),
    ];
    let batches = path_batches(Some(long.as_slice()));
    assert_eq!(batches.len(), 3);
    assert_eq!(path_batches(None), vec![None]);

    let small = vec!["a.txt".to_owned()];
    assert!(fits_command_line(&small, 0));
    assert!(!fits_command_line(&paths, 0));
    let input = nul_pathspecs(&paths);
    assert_eq!(input.iter().filter(|byte| **byte == 0).count(), paths.len());
}

/// The commit's message shares the command line with its paths: paths that
/// fit alone go on the input when a long message comes with them.
#[test]
fn a_long_message_counts_against_the_command_line() {
    let path = "p".repeat(997);
    let paths: Vec<String> = (0..(PATHS_PER_COMMAND_LINE / 1_000).saturating_sub(1))
        .map(|_| path.clone())
        .collect();
    assert!(fits_command_line(&paths, 0));
    let message = "m".repeat(MESSAGE_MAX_CHARS);
    assert!(!fits_command_line(&paths, message_cost(&message)));
    // Quotes and backslashes cost their escapes too.
    // Five bytes, one quote and one backslash to escape, and the two quotes
    // plus a separator.
    assert_eq!(message_cost(r#"a"b\c"#), 5 + 2 + 3);
}

#[test]
fn the_git_version_is_read_from_its_banner() {
    assert_eq!(parse_git_version("git version 2.47.1"), Some((2, 47, 1)));
    assert_eq!(
        parse_git_version("git version 2.39.2.windows.1\n"),
        Some((2, 39, 2))
    );
    assert_eq!(
        parse_git_version("git version 2.45.0 (Apple Git-154)"),
        Some((2, 45, 0))
    );
    assert_eq!(parse_git_version("git version 2.25"), Some((2, 25, 0)));
    assert_eq!(
        parse_git_version("git version 2.26.0-rc1"),
        Some((2, 26, 0))
    );
    assert_eq!(parse_git_version("not git"), None);
    let version = git_version(Path::new(".")).expect("the installed git has a version");
    assert!(version.0 >= 2, "{version:?}");
}

/// Runs `body` as if git were `version`, on this thread.
fn as_git<T>(version: (u32, u32, u32), body: impl FnOnce() -> T) -> T {
    GIT_VERSION_FOR_TESTS.with(|cell| cell.set(Some(version)));
    let result = body();
    GIT_VERSION_FOR_TESTS.with(|cell| cell.set(None));
    result
}

/// Paths that don't exist, enough to fill at least one whole command line.
fn filler(tag: &str) -> Vec<String> {
    let path = |index: usize| format!("missing/{tag}/{index:06}-{}.txt", "f".repeat(60));
    let cost = command_line_cost(&path(0));
    (0..PATHS_PER_COMMAND_LINE / cost + 10).map(path).collect()
}

fn changed_folder(repo: &Repo) {
    for name in ["src/a", "src/b", "src/c", "other.txt"] {
        repo.write(name, "one\n");
    }
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-m", "files"]);
    for name in ["src/a", "src/b", "src/c", "other.txt"] {
        repo.write(name, "one\ntwo\n");
    }
}

/// A choice names files: a folder's name chooses none of the files in it, for
/// a commit and for what a model reads alike.
#[test]
fn a_folder_is_no_choice_of_the_files_in_it() {
    let repo = Repo::new();
    changed_folder(&repo);
    let head = repo.head();
    let before = porcelain(&repo);
    let chosen = ["src".to_owned()];
    refused_everywhere(&repo, &chosen, "src/");
    assert_eq!(repo.head(), head);
    assert_eq!(porcelain(&repo), before);
}

/// Chosen files in different batches are each described once, in git's order,
/// as one command would.
#[test]
fn selections_across_a_batch_boundary_count_each_file_once() {
    let repo = Repo::new();
    changed_folder(&repo);
    let one = commit_changes_blocking(
        repo.path(),
        true,
        Some(&["src/a".to_owned(), "src/b".to_owned(), "src/c".to_owned()]),
    )
    .expect("changes");
    let one: Vec<String> = one.into_iter().map(|(_, path)| path).collect();
    assert_eq!(one, ["src/a", "src/b", "src/c"]);

    for (first, last) in [("src/a", "src/c"), ("src/c", "src/a")] {
        let mut selection = vec![first.to_owned(), "src/b".to_owned()];
        selection.extend(filler("x"));
        selection.push(last.to_owned());
        let batches = path_batches(Some(selection.as_slice()));
        assert!(batches.len() > 1, "the two land in different batches");
        assert!(batches[0].unwrap().contains(&first.to_owned()));
        assert!(!batches[0].unwrap().contains(&last.to_owned()));

        let changes =
            commit_changes_blocking(repo.path(), true, Some(&selection)).expect("changes");
        let changed: Vec<String> = changes.into_iter().map(|(_, path)| path).collect();
        assert_eq!(changed, one, "{first} then {last}");

        let input = commit_input_blocking(repo.path(), true, Some(&selection)).expect("input");
        assert_eq!(
            input.diff.matches("diff --git a/src/a b/src/a").count(),
            1,
            "{}",
            input.diff
        );
        let order: Vec<usize> = ["src/a", "src/b", "src/c"]
            .iter()
            .map(|name| {
                input
                    .diff
                    .find(&format!("diff --git a/{name} "))
                    .expect(name)
            })
            .collect();
        assert!(
            order.windows(2).all(|pair| pair[0] < pair[1]),
            "git's order"
        );
        assert!(!input.diff.contains("other.txt"));
    }
}

#[test]
fn merged_batches_match_one_diff_over_the_whole_selection() {
    let repo = Repo::new();
    changed_folder(&repo);
    let raw = |paths: &[&str]| {
        let mut args = vec![
            "--literal-pathspecs",
            "diff-index",
            "--raw",
            "-z",
            "--no-renames",
            "HEAD",
            "--",
        ];
        args.extend(paths);
        repo.try_git(&args).stdout
    };
    let numstat = |paths: &[&str]| {
        let mut args = vec![
            "--literal-pathspecs",
            "diff-index",
            "--numstat",
            "-z",
            "--no-renames",
            "HEAD",
            "--",
        ];
        args.extend(paths);
        repo.try_git(&args).stdout
    };
    let whole_raw = raw(&["src", "src/a", "other.txt"]);
    let whole_numstat = numstat(&["src", "src/a", "other.txt"]);
    for order in [
        vec![vec!["src"], vec!["src/a"], vec!["other.txt"]],
        vec![vec!["other.txt"], vec!["src/a"], vec!["src"]],
        vec![vec!["src/a", "other.txt"], vec!["src"]],
    ] {
        let merged = merge_batched_diffs(
            order.iter().map(|batch| raw(batch)).collect(),
            DiffRecords::HeaderThenPath,
        );
        assert_eq!(merged, whole_raw, "{order:?}");
        let merged = merge_batched_diffs(
            order.iter().map(|batch| numstat(batch)).collect(),
            DiffRecords::Numstat,
        );
        assert_eq!(merged, whole_numstat, "{order:?}");
    }
}

/// On a git older than 2.26 (no `--pathspec-from-file`), a selection too
/// long for one command line is refused before anything is staged while
/// other changes are staged, naming the version.
#[test]
fn an_older_git_refuses_an_oversized_selection_with_other_changes_staged() {
    let repo = Repo::new();
    repo.write("a.txt", "staged elsewhere\n");
    repo.git(&["add", "a.txt"]);
    repo.write("new.txt", "selected\n");
    let mut selection = vec!["new.txt".to_owned()];
    selection.extend(filler("y"));

    let error = as_git((2, 24, 1), || {
        commit_blocking(repo.path(), "Selected", true, Some(&selection))
    })
    .expect_err("refused");
    let message = error.to_string();
    assert!(message.contains("git 2.24.1"), "{message}");
    assert!(message.contains("2.26"), "{message}");
    assert_eq!(
        repo.git(&["diff", "--cached", "--name-only"]),
        "a.txt",
        "nothing new was staged"
    );
}

/// On a git older than 2.26 with nothing else staged, an oversized selection
/// is staged in batches and committed: exactly the named files.
#[test]
fn an_older_git_commits_an_oversized_selection_in_batches() {
    let repo = Repo::new();
    let mut paths = Vec::new();
    let path = |index: usize| format!("many/{index:06}-{}.txt", "x".repeat(60));
    let count = PATHS_PER_COMMAND_LINE / command_line_cost(&path(0)) + 20;
    for index in 0..count {
        repo.write(&path(index), "new\n");
        paths.push(path(index));
    }
    repo.write("b.txt", "not named\n");
    assert!(path_batches(Some(paths.as_slice())).len() > 1);

    let result = as_git((2, 25, 0), || {
        commit_blocking(repo.path(), "Many files", true, Some(&paths))
    })
    .expect("commit");
    assert_eq!(repo.head(), result.commit);
    let committed = repo.git(&["show", "--name-only", "--format=", "-z", "HEAD"]);
    let mut committed: Vec<&str> = committed
        .split('\0')
        .filter(|path| !path.is_empty())
        .collect();
    committed.sort_unstable();
    let mut expected: Vec<&str> = paths.iter().map(String::as_str).collect();
    expected.sort_unstable();
    assert!(
        committed == expected,
        "exactly the named files were committed"
    );
    assert_eq!(result.status.unstaged.paths, vec!["b.txt".to_owned()]);
}

/// A selection too long for any command line (Windows caps one at 32,767
/// characters; Linux at about 2 MB) stages, describes and commits exactly the
/// files named, a glob-shaped name included (t3code #35128).
#[test]
fn a_huge_selection_commits_exactly_the_named_files() {
    let repo = Repo::new();
    // Long enough to pass the platform's limit, short enough for its paths.
    #[cfg(windows)]
    let (count, folder, pad) = (1_200, "src/feature".to_owned(), 40);
    #[cfg(not(windows))]
    let (count, folder, pad) = (
        3_600,
        format!("{}/{}", "d".repeat(200), "e".repeat(200)),
        230,
    );
    let mut paths = Vec::with_capacity(count + 1);
    for index in 0..count {
        let path = format!("{folder}/{index:05}-{}.txt", "x".repeat(pad));
        repo.write(&path, "new\n");
        paths.push(path);
    }
    // `[id].tsx` is a glob for `i.tsx`; only the literal file is named.
    repo.write("[id].tsx", "route\n");
    repo.write("i.tsx", "not named\n");
    paths.push("[id].tsx".to_owned());
    repo.write("b.txt", "not named either\n");

    let changes = commit_changes_blocking(repo.path(), true, Some(&paths)).expect("changes");
    assert_eq!(changes.len(), paths.len());
    let input = commit_input_blocking(repo.path(), true, Some(&paths)).expect("input");
    assert!(!input.diff.contains("not named"), "{}", input.diff);

    let result = commit_blocking(repo.path(), "Many files", true, Some(&paths)).expect("commit");
    assert_eq!(repo.head(), result.commit);
    let committed = repo.git(&["show", "--name-only", "--format=", "-z", "HEAD"]);
    let mut committed: Vec<&str> = committed
        .split('\0')
        .filter(|path| !path.is_empty())
        .collect();
    committed.sort_unstable();
    let mut expected: Vec<&str> = paths.iter().map(String::as_str).collect();
    expected.sort_unstable();
    assert_eq!(committed.len(), expected.len());
    assert!(
        committed == expected,
        "exactly the named files were committed"
    );
    assert_eq!(result.status.unstaged.paths, vec!["b.txt".to_owned()]);
    assert_eq!(result.status.untracked.paths, vec!["i.tsx".to_owned()]);
}

#[test]
fn commit_input_covers_exactly_the_requested_paths() {
    let repo = Repo::new();
    repo.write("a.txt", "a changed\n");
    repo.write("b.txt", "b changed\n");
    let input =
        commit_input_blocking(repo.path(), true, Some(&["a.txt".to_owned()])).expect("input");
    assert!(input.diff.contains("+a changed"), "{}", input.diff);
    assert!(
        !input.diff.contains("b changed"),
        "a path outside the request is not sent: {}",
        input.diff
    );
}

/// `--only -- paths` records each named path's working-tree content, so the
/// message input has to describe `HEAD -- paths`, not just the index.
#[test]
fn commit_input_for_named_paths_includes_edits_that_were_not_staged() {
    let repo = Repo::new();
    repo.write("a.txt", "staged version\n");
    repo.git(&["add", "a.txt"]);
    repo.write("a.txt", "unstaged version\n");

    let input =
        commit_input_blocking(repo.path(), false, Some(&["a.txt".to_owned()])).expect("input");
    assert!(
        input.diff.contains("+unstaged version"),
        "the edit that will be committed is described: {}",
        input.diff
    );
    assert!(
        !input.diff.contains("+staged version"),
        "an intermediate index state is not what the commit records: {}",
        input.diff
    );
}

#[cfg(unix)]
#[test]
fn edge_spaces_name_distinct_files_through_status_and_commit() {
    let repo = Repo::new();
    let names = [" leading.txt", "leading.txt", "leading.txt "];
    for name in names {
        repo.write(name, "content\n");
    }
    for (i, name) in names.iter().enumerate() {
        let status = status_blocking(repo.path()).unwrap();
        assert_eq!(status.untracked.paths, names[i..]);
        commit_blocking(
            repo.path(),
            "space",
            true,
            Some(&[status.untracked.paths[0].clone()]),
        )
        .unwrap();
        let actual = repo.try_git(&[
            "diff-tree",
            "--no-commit-id",
            "-r",
            "--name-only",
            "-z",
            "HEAD",
        ]);
        assert_eq!(actual.stdout, format!("{name}\0").as_bytes());
        assert!(
            repo.try_git(&["diff", "--cached", "--name-only", "-z"])
                .stdout
                .is_empty()
        );
    }
}

#[test]
fn strip_cleanup_never_discards_an_entered_message_line() {
    let repo = Repo::new();
    repo.git(&["config", "commit.cleanup", "strip"]);
    let mut cases = vec![
        (None, "#123"),
        (None, "#123 fix\n\nBody"),
        (None, "Title\n\n#456"),
        (Some(":"), ":bug: fix"),
        (Some("auto"), "#789"),
    ];
    if git_version(repo.path()) >= Some((2, 45, 0)) {
        cases.push((Some(";;"), ";; custom"));
    }
    for (i, (prefix, message)) in cases.into_iter().enumerate() {
        if let Some(prefix) = prefix {
            let key = if prefix == ";;" {
                "core.commentString"
            } else {
                "core.commentChar"
            };
            repo.git(&["config", key, prefix]);
        }
        repo.write("a.txt", &format!("version {i}\n"));
        let paths = ["a.txt".to_owned()];
        commit_blocking(
            repo.path(),
            message,
            true,
            (i % 2 == 1).then_some(paths.as_slice()),
        )
        .unwrap();
        assert_eq!(repo.git(&["log", "-1", "--format=%B"]), message);
        assert!(!strips_user_lines(repo.path(), "plain", &CommitBudget::start()).unwrap());
    }
    repo.git(&["config", "commit.cleanup", "verbatim"]);
    assert!(!strips_user_lines(repo.path(), "#123", &CommitBudget::start()).unwrap());
}

#[test]
fn paths_outside_the_workspace_and_option_shaped_names_are_refused() {
    let repo = Repo::new();
    repo.write("a.txt", "changed\n");
    for path in [
        "../elsewhere",
        "/etc/passwd",
        "--amend",
        "-p",
        ":(top)a.txt",
        "a\0b",
        #[cfg(not(unix))]
        " a.txt",
    ] {
        let error = commit_blocking(repo.path(), "message", true, Some(&[path.to_owned()]))
            .expect_err(path);
        assert!(
            matches!(error, GitActionError::InvalidRequest(_)),
            "{path:?}: {error:?}"
        );
    }
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), repo.head());
}

#[test]
fn an_option_like_message_is_a_message_not_an_option() {
    let repo = Repo::new();
    repo.write("a.txt", "changed\n");
    repo.git(&["add", "a.txt"]);
    let before = repo.git(&["rev-list", "--count", "HEAD"]);
    let result =
        commit_blocking(repo.path(), "--amend\n\nnot a flag", false, None).expect("commit");
    assert_eq!(result.subject, "--amend");
    let after = repo.git(&["rev-list", "--count", "HEAD"]);
    assert_ne!(before, after);
    assert_eq!(result.commit, repo.head());
}

#[test]
fn a_failing_hook_is_reported_with_its_output_tail() {
    let repo = Repo::new();
    let hooks = repo.path().join(".git/hooks");
    std::fs::create_dir_all(&hooks).expect("hooks dir");
    let hook = hooks.join("pre-commit");
    std::fs::write(
        &hook,
        "#!/bin/sh\necho 'the hook says no' >&2\necho 'and names the file' >&2\nexit 1\n",
    )
    .expect("hook");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    repo.write("a.txt", "changed\n");
    repo.git(&["add", "a.txt"]);
    let head = repo.head();
    let error = commit_blocking(repo.path(), "Blocked", false, None).expect_err("hook fails");
    let message = error.to_string();
    assert!(message.contains("hook says no"), "{message}");
    assert!(message.contains("names the file"), "{message}");
    assert_eq!(repo.head(), head, "nothing was committed");
}

#[test]
fn a_detached_head_and_a_rebase_both_refuse_a_commit() {
    let repo = Repo::new();
    repo.write("a.txt", "changed\n");
    repo.git(&["add", "a.txt"]);
    repo.git(&["checkout", "--detach"]);
    let error = commit_blocking(repo.path(), "No branch", false, None).expect_err("detached");
    assert!(matches!(error, GitActionError::Conflict(_)));

    repo.git(&["checkout", "main"]);
    std::fs::create_dir(repo.path().join(".git/rebase-merge")).expect("rebase");
    let error = commit_blocking(repo.path(), "No rebase", false, None).expect_err("rebase");
    assert!(matches!(error, GitActionError::Conflict(_)));
}

#[test]
fn a_real_paused_rebase_is_named_instead_of_the_detached_head() {
    let repo = Repo::new();
    repo.git(&["checkout", "-b", "feature"]);
    repo.write("a.txt", "feature\n");
    repo.git(&["add", "a.txt"]);
    repo.git(&["commit", "-m", "Feature change"]);
    repo.git(&["checkout", "main"]);
    repo.write("a.txt", "main\n");
    repo.git(&["add", "a.txt"]);
    repo.git(&["commit", "-m", "Main change"]);
    repo.git(&["checkout", "feature"]);

    let paused = repo.try_git(&["rebase", "main"]);
    assert!(!paused.status.success(), "the rebase stops on a conflict");
    let status = status_blocking(repo.path()).expect("status");
    assert_eq!(status.operation, Some(GitOperation::Rebase));
    assert_eq!(status.branch, None, "a paused rebase has a detached HEAD");

    let error = commit_blocking(repo.path(), "Resolve it", false, None).expect_err("rebase");
    let message = error.to_string();
    assert!(message.contains("rebase is in progress"), "{message}");
    assert!(!message.contains("detached HEAD"), "{message}");

    let error = push_blocking(repo.path(), true).expect_err("rebase");
    let message = error.to_string();
    assert!(message.contains("rebase is in progress"), "{message}");
}

#[test]
fn nothing_staged_is_refused_with_a_clear_message() {
    let repo = Repo::new();
    let error = commit_blocking(repo.path(), "Nothing", false, None).expect_err("empty");
    assert!(matches!(error, GitActionError::InvalidRequest(_)));
    assert!(error.to_string().contains("nothing is staged"), "{error}");
}

#[tokio::test]
async fn push_needs_an_upstream_unless_asked_to_set_one() {
    let (repo, bare) = repo_with_remote();
    let error = push_blocking(repo.path(), false).expect_err("no upstream");
    assert!(matches!(error, GitActionError::InvalidRequest(_)));
    assert!(error.to_string().contains("no upstream"), "{error}");

    let pushed = push_blocking(repo.path(), true).expect("push");
    assert_eq!(pushed.branch, "main");
    assert_eq!(pushed.remote_branch, "origin/main");
    assert_eq!(pushed.status.ahead, 0);
    let remote_head = Command::new("git")
        .args(["rev-parse", "main"])
        .current_dir(bare.path())
        .output()
        .expect("rev-parse");
    assert_eq!(
        String::from_utf8_lossy(&remote_head.stdout).trim(),
        repo.head()
    );
}

/// `push.default=matching` would move every matching branch. rein names one
/// refspec, so only the checked-out branch moves.
#[tokio::test]
async fn push_default_matching_never_pushes_another_branch() {
    let (repo, bare) = repo_with_remote();
    repo.git(&["branch", "side"]);
    push_blocking(repo.path(), true).expect("push main");
    repo.git(&["checkout", "side"]);
    push_blocking(repo.path(), true).expect("push side");
    repo.git(&["checkout", "main"]);

    // Move both branches: only `main` is pushed and `side` stays where it was.
    repo.write("b.txt", "main moves\n");
    repo.git(&["add", "b.txt"]);
    repo.git(&["commit", "-m", "Main moves"]);
    let main_head = repo.head();
    repo.git(&["checkout", "side"]);
    repo.write("c.txt", "side moves\n");
    repo.git(&["add", "c.txt"]);
    repo.git(&["commit", "-m", "Side moves"]);
    repo.git(&["checkout", "main"]);

    repo.git(&["config", "push.default", "matching"]);
    push_blocking(repo.path(), false).expect("push");

    let bare_head = |name: &str| {
        let output = Command::new("git")
            .args(["rev-parse", name])
            .current_dir(bare.path())
            .output()
            .expect("rev-parse");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    assert_eq!(bare_head("main"), main_head);
    assert_ne!(
        bare_head("side"),
        repo.git(&["rev-parse", "side"]),
        "the other branch must not move"
    );
}

/// A configured `remote.origin.push=+…` must never turn the push into a force.
#[tokio::test]
async fn a_forced_push_refspec_in_config_is_not_followed() {
    let (repo, bare) = repo_with_remote();
    push_blocking(repo.path(), true).expect("first push");
    let remote_head = bare_head(bare.path(), "main");

    // Another clone advances the remote, so a forced push would lose its work.
    let clone = tempfile::tempdir().expect("clone dir");
    let clone_path = clone.path().join("clone");
    let output = Command::new("git")
        .args(["clone"])
        .arg(bare.path())
        .arg(&clone_path)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .expect("clone");
    assert!(output.status.success());
    let clone_git = |args: &[&str]| {
        let output = Command::new("git")
            .arg("-C")
            .arg(&clone_path)
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .expect("git");
        assert!(output.status.success());
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    clone_git(&["config", "user.name", "Someone Else"]);
    clone_git(&["config", "user.email", "else@example.invalid"]);
    clone_git(&["config", "commit.gpgsign", "false"]);
    std::fs::write(clone_path.join("remote.txt"), "from the other clone\n").expect("write");
    clone_git(&["add", "remote.txt"]);
    clone_git(&["commit", "-m", "Remote change"]);
    clone_git(&["push", "origin", "main"]);
    let advanced = clone_git(&["rev-parse", "HEAD"]);
    assert_ne!(advanced, remote_head);

    repo.write("local.txt", "local\n");
    repo.git(&["add", "local.txt"]);
    repo.git(&["commit", "-m", "Local change"]);
    repo.git(&["config", "remote.origin.push", "+refs/heads/*:refs/heads/*"]);

    let error = push_blocking(repo.path(), false).expect_err("rejected");
    assert!(matches!(error, GitActionError::Conflict(_)), "{error:?}");
    assert_eq!(
        bare_head(bare.path(), "main"),
        advanced,
        "the remote was not force-updated"
    );
}

/// A branch that tracks `origin/main` is still published as `origin/<branch>`.
#[tokio::test]
async fn a_branch_tracking_origin_main_pushes_under_its_own_name() {
    let (repo, bare) = repo_with_remote();
    push_blocking(repo.path(), true).expect("publish main");
    let main_head = bare_head(bare.path(), "main");

    repo.git(&["checkout", "-b", "feature/widget"]);
    repo.git(&["branch", "--set-upstream-to=origin/main"]);
    repo.write("feature.txt", "feature\n");
    repo.git(&["add", "feature.txt"]);
    repo.git(&["commit", "-m", "Feature work"]);
    let feature_head = repo.head();

    let pushed = push_blocking(repo.path(), true).expect("push");
    assert_eq!(pushed.branch, "feature/widget");
    assert_eq!(pushed.remote_branch, "origin/feature/widget");
    assert_eq!(bare_head(bare.path(), "feature/widget"), feature_head);
    assert_eq!(
        bare_head(bare.path(), "main"),
        main_head,
        "main is untouched"
    );
}

/// The `gh repo fork` layout: `origin` is the fork, `upstream` the main
/// project, and the work branch was cut from `upstream/main`. With no
/// `pushRemote` or `pushDefault` the push goes to `origin`: git's `simple`
/// push would not use `upstream` for a branch tracking another name. The
/// branch keeps tracking `upstream/main`.
#[tokio::test]
async fn a_fork_layout_pushes_to_origin_not_the_upstream_remote() {
    let repo = Repo::new();
    let fork = Bare::new();
    let upstream = Bare::new();
    repo.git(&["remote", "add", "origin", fork.path().to_str().unwrap()]);
    repo.git(&[
        "remote",
        "add",
        "upstream",
        upstream.path().to_str().unwrap(),
    ]);
    // Seed the upstream remote and cut the work branch from it.
    repo.git(&["push", "upstream", "main"]);
    repo.git(&["fetch", "upstream"]);
    repo.git(&["switch", "-c", "feature", "--track", "upstream/main"]);
    let upstream_head = bare_head(upstream.path(), "main");

    repo.write("local.txt", "fork work\n");
    repo.git(&["add", "local.txt"]);
    repo.git(&["commit", "-m", "Fork work"]);
    let head = repo.head();

    let pushed = push_blocking(repo.path(), true).expect("push");
    assert_eq!(pushed.remote_branch, "origin/feature");
    assert_eq!(bare_head(fork.path(), "feature"), head);
    assert_eq!(
        bare_head(upstream.path(), "main"),
        upstream_head,
        "the upstream remote is not written"
    );
    assert_eq!(
        repo.git(&["rev-parse", "--abbrev-ref", "feature@{upstream}"]),
        "upstream/main",
        "an upstream on another remote is never rewritten"
    );

    // A branch that tracks the same-name branch on its remote is pushed
    // there, as git's `simple` push does; an explicit `pushDefault` wins.
    repo.git(&["switch", "main"]);
    repo.git(&["branch", "--set-upstream-to=upstream/main"]);
    assert_eq!(
        push_remote(repo.path(), "main").expect("remote"),
        "upstream"
    );
    repo.git(&["config", "remote.pushDefault", "origin"]);
    assert_eq!(push_remote(repo.path(), "main").expect("remote"), "origin");
}

#[test]
fn a_configured_address_instead_of_a_remote_is_never_echoed() {
    for key in ["branch.main.pushRemote", "remote.pushDefault"] {
        let (repo, _bare) = repo_with_remote();
        repo.git(&["config", key, "https://sensitive:private@host/repo"]);
        let error = push_blocking(repo.path(), true).unwrap_err().to_string();
        assert!(error.contains(key));
        assert!(!error.contains("sensitive"));
        assert!(!error.contains("private"));
    }
}

/// An explicit `pushRemote = .` (git's "this repository") is refused rather
/// than read as unset and pushed to `origin`.
#[tokio::test]
async fn an_explicit_push_remote_that_is_not_a_remote_is_refused() {
    let repo = Repo::new();
    let origin = Bare::new();
    repo.git(&["remote", "add", "origin", origin.path().to_str().unwrap()]);
    repo.git(&["config", "branch.main.pushRemote", "."]);
    let error = push_remote(repo.path(), "main").expect_err("refused");
    assert!(
        error
            .to_string()
            .contains("branch.main.pushRemote must name"),
        "{error}"
    );
    assert!(push_blocking(repo.path(), true).is_err());
    let pushed = Command::new("git")
        .args(["--git-dir", origin.path().to_str().unwrap()])
        .args(["rev-parse", "--verify", "--quiet", "refs/heads/main"])
        .output()
        .expect("rev-parse");
    assert!(!pushed.status.success(), "nothing was pushed");
}

/// Finding D of round 3: a branch that tracks a local branch (`remote = .`,
/// from `git switch -c feature --track main`) tracks no remote, so its first
/// push sets the upstream to the pushed branch.
#[tokio::test]
async fn a_branch_tracking_a_local_branch_gets_its_upstream_on_first_push() {
    let repo = Repo::new();
    let origin = Bare::new();
    repo.git(&["remote", "add", "origin", origin.path().to_str().unwrap()]);
    repo.git(&["switch", "-c", "feature", "--track", "main"]);
    assert_eq!(repo.git(&["config", "branch.feature.remote"]), ".");
    repo.write("feature.txt", "feature\n");
    repo.git(&["add", "feature.txt"]);
    repo.git(&["commit", "-m", "Feature"]);
    push_blocking(repo.path(), true).expect("push");
    assert_eq!(
        repo.git(&["rev-parse", "--abbrev-ref", "feature@{upstream}"]),
        "origin/feature"
    );
}

/// Not a fork: a branch cut from `origin/main` and pushed for the first time
/// tracks `origin/<branch>` afterwards, exactly as before.
#[tokio::test]
async fn a_first_push_from_a_branch_cut_from_origin_main_re_points_its_upstream() {
    let repo = Repo::new();
    let origin = Bare::new();
    repo.git(&["remote", "add", "origin", origin.path().to_str().unwrap()]);
    repo.git(&["push", "-u", "origin", "main"]);
    repo.git(&["switch", "-c", "feature", "--track", "origin/main"]);
    repo.write("feature.txt", "feature\n");
    repo.git(&["add", "feature.txt"]);
    repo.git(&["commit", "-m", "Feature"]);
    push_blocking(repo.path(), true).expect("push");
    assert_eq!(
        repo.git(&["rev-parse", "--abbrev-ref", "feature@{upstream}"]),
        "origin/feature"
    );

    // The push before a pull request does the same.
    repo.git(&["switch", "-c", "second", "--track", "origin/main"]);
    repo.write("second.txt", "second\n");
    repo.git(&["add", "second.txt"]);
    repo.git(&["commit", "-m", "Second"]);
    assert!(
        push_for_pull_request_blocking(
            repo.path(),
            "origin",
            "second",
            Deadline::after(OPEN_PR_BUDGET),
            &Cancel::new(),
        )
        .expect("push")
    );
    assert_eq!(
        repo.git(&["rev-parse", "--abbrev-ref", "second@{upstream}"]),
        "origin/second"
    );
}

#[tokio::test]
async fn a_pull_request_push_uses_the_named_remote_not_the_upstream() {
    let repo = Repo::new();
    let fork = Bare::new();
    let upstream = Bare::new();
    repo.git(&["remote", "add", "origin", fork.path().to_str().unwrap()]);
    repo.git(&[
        "remote",
        "add",
        "upstream",
        upstream.path().to_str().unwrap(),
    ]);
    repo.git(&["push", "upstream", "main"]);
    repo.git(&["fetch", "upstream"]);
    repo.git(&["branch", "--set-upstream-to=upstream/main"]);
    let upstream_head = bare_head(upstream.path(), "main");

    repo.git(&["checkout", "-b", "feature/widget"]);
    repo.git(&["branch", "--set-upstream-to=upstream/main"]);
    repo.write("feature.txt", "feature\n");
    repo.git(&["add", "feature.txt"]);
    repo.git(&["commit", "-m", "Feature work"]);
    let head = repo.head();

    let pushed = push_for_pull_request(repo.path(), "origin", "feature/widget")
        .await
        .expect("push");
    assert!(pushed);
    assert_eq!(bare_head(fork.path(), "feature/widget"), head);
    assert_eq!(
        bare_head(upstream.path(), "main"),
        upstream_head,
        "the upstream remote is not written"
    );

    // A second call finds the branch published and does nothing.
    let pushed = push_for_pull_request(repo.path(), "origin", "feature/widget")
        .await
        .expect("no-op");
    assert!(!pushed);
}

#[tokio::test]
async fn a_rejected_push_is_reported_and_nothing_is_forced() {
    let (repo, bare) = repo_with_remote();
    push_blocking(repo.path(), true).expect("first push");

    // Another clone advances the remote, so the local branch is behind.
    let clone = tempfile::tempdir().expect("clone dir");
    let clone_path = clone.path().join("clone");
    let output = Command::new("git")
        .args(["clone"])
        .arg(bare.path())
        .arg(&clone_path)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .expect("clone");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let clone_git = |args: &[&str]| {
        let output = Command::new("git")
            .arg("-C")
            .arg(&clone_path)
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .expect("git");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    clone_git(&["config", "user.name", "Someone Else"]);
    clone_git(&["config", "user.email", "else@example.invalid"]);
    clone_git(&["config", "commit.gpgsign", "false"]);
    std::fs::write(clone_path.join("remote.txt"), "from the other clone\n").expect("write");
    clone_git(&["add", "remote.txt"]);
    clone_git(&["commit", "-m", "Remote change"]);
    clone_git(&["push", "origin", "main"]);
    let remote_head = clone_git(&["rev-parse", "HEAD"]);

    repo.write("local.txt", "local\n");
    repo.git(&["add", "local.txt"]);
    repo.git(&["commit", "-m", "Local change"]);
    let local_head = repo.head();

    let error = push_blocking(repo.path(), false).expect_err("rejected");
    assert!(matches!(error, GitActionError::Conflict(_)), "{error:?}");
    assert!(error.to_string().contains("never force-pushes"), "{error}");
    assert_eq!(repo.head(), local_head, "local history is untouched");
    let still_remote = Command::new("git")
        .args(["rev-parse", "main"])
        .current_dir(bare.path())
        .output()
        .expect("rev-parse");
    assert_eq!(
        String::from_utf8_lossy(&still_remote.stdout).trim(),
        remote_head,
        "the remote was not force-updated"
    );
}

#[test]
fn an_auth_failure_is_reported_as_unauthorized() {
    let error = classify_push_error(
        "fatal: Authentication failed for 'https://example.invalid/acme/widget.git/'",
    );
    assert!(matches!(error, GitActionError::Unauthorized(_)));
    let error = classify_push_error(
        "! [rejected]        main -> main (non-fast-forward)\nerror: failed to push some refs",
    );
    assert!(matches!(error, GitActionError::Conflict(_)));
}

#[test]
fn a_credential_in_push_output_is_redacted() {
    // Built at runtime so no credential-shaped literal lives in the repository.
    let prefix = format!("{}{}{}", "g", "hp", "_");
    let token = format!("{prefix}{}", "x".repeat(32));
    let url = format!("https://{token}@example.invalid/acme/widget.git");
    let message = format!("fatal: Authentication failed for '{url}'");
    let error = classify_push_error(&message);
    assert!(
        matches!(error, GitActionError::Unauthorized(_)),
        "{error:?}"
    );
    let shown = error.to_string();
    assert!(
        !shown.contains(&token),
        "the token is not repeated: {shown}"
    );
    assert!(shown.contains("[redacted]"), "{shown}");
}

#[tokio::test]
async fn a_pull_request_push_only_pushes_when_it_must() {
    let (repo, bare) = repo_with_remote();
    let pushed = push_for_pull_request(repo.path(), "origin", "main")
        .await
        .expect("push");
    assert!(pushed, "a branch without an upstream is pushed");

    let pushed = push_for_pull_request(repo.path(), "origin", "main")
        .await
        .expect("no-op");
    assert!(!pushed, "an up-to-date branch is not pushed");

    repo.write("a.txt", "ahead\n");
    repo.git(&["add", "a.txt"]);
    repo.git(&["commit", "-m", "Ahead"]);
    let pushed = push_for_pull_request(repo.path(), "origin", "main")
        .await
        .expect("ahead");
    assert!(pushed, "a branch ahead of its upstream is pushed");
    let remote_head = Command::new("git")
        .args(["rev-parse", "main"])
        .current_dir(bare.path())
        .output()
        .expect("rev-parse");
    assert_eq!(
        String::from_utf8_lossy(&remote_head.stdout).trim(),
        repo.head()
    );
}

/// The local remote-tracking ref is only what the last fetch saw. A branch
/// deleted on the forge must still be pushed before its pull request opens.
#[tokio::test]
async fn a_deleted_remote_branch_is_pushed_again_despite_a_stale_tracking_ref() {
    let (repo, bare) = repo_with_remote();
    repo.git(&["checkout", "-b", "feature/widget"]);
    repo.write("feature.txt", "feature\n");
    repo.git(&["add", "feature.txt"]);
    repo.git(&["commit", "-m", "Feature work"]);
    let head = repo.head();
    assert!(
        push_for_pull_request(repo.path(), "origin", "feature/widget")
            .await
            .expect("first push"),
    );

    // Delete the branch on the remote, without a fetch --prune here: the local
    // ref still names the same commit as HEAD.
    let deleted = Command::new("git")
        .args([
            "--git-dir",
            bare.path().to_str().unwrap(),
            "update-ref",
            "-d",
            "refs/heads/feature/widget",
        ])
        .output()
        .expect("delete remote branch");
    assert!(
        deleted.status.success(),
        "{}",
        String::from_utf8_lossy(&deleted.stderr)
    );
    assert_eq!(
        repo.git(&["rev-parse", "refs/remotes/origin/feature/widget"]),
        head,
        "the stale ref still matches HEAD"
    );

    let pushed = push_for_pull_request(repo.path(), "origin", "feature/widget")
        .await
        .expect("push a deleted branch again");
    assert!(pushed, "a branch missing on the remote is pushed");
    assert_eq!(bare_head(bare.path(), "feature/widget"), head);
}

/// A push names the remote branch it wrote; it never claims the branch's
/// tracking upstream changed when it was not asked to.
#[tokio::test]
async fn a_push_names_the_remote_branch_without_changing_tracking() {
    let (repo, bare) = repo_with_remote();
    push_blocking(repo.path(), true).expect("publish main");

    repo.git(&["checkout", "-b", "feature/widget"]);
    repo.write("feature.txt", "feature\n");
    repo.git(&["add", "feature.txt"]);
    repo.git(&["commit", "-m", "Feature work"]);
    push_blocking(repo.path(), true).expect("publish feature");
    repo.git(&["branch", "--set-upstream-to=origin/main"]);

    repo.write("more.txt", "more\n");
    repo.git(&["add", "more.txt"]);
    repo.git(&["commit", "-m", "More work"]);
    let head = repo.head();

    let pushed = push_blocking(repo.path(), false).expect("push without -u");
    assert_eq!(pushed.remote_branch, "origin/feature/widget");
    assert_eq!(
        pushed.status.upstream.as_deref(),
        Some("origin/main"),
        "set_upstream=false leaves tracking alone"
    );
    assert_eq!(bare_head(bare.path(), "feature/widget"), head);
}

#[test]
fn commit_input_sends_the_diff_and_recent_subjects() {
    let repo = Repo::new();
    repo.write("a.txt", "staged\n");
    repo.git(&["add", "a.txt"]);
    let input = commit_input_blocking(repo.path(), false, None).expect("input");
    assert!(input.diff.contains("+staged"), "{}", input.diff);
    assert!(input.recent_subjects.contains(&"Initial commit".to_owned()));
}

#[test]
fn commit_input_with_unstaged_names_untracked_files_without_reading_them() {
    let repo = Repo::new();
    repo.write("b.txt", "unstaged\n");
    repo.write("secret.txt", "never sent\n");
    let input = commit_input_blocking(repo.path(), true, None).expect("input");
    assert!(input.diff.contains("+unstaged"), "{}", input.diff);
    assert!(input.diff.contains("- secret.txt"), "{}", input.diff);
    assert!(
        !input.diff.contains("never sent"),
        "untracked contents are not sent: {}",
        input.diff
    );
}

#[test]
fn commit_input_is_capped() {
    let repo = Repo::new();
    // Each file is under the per-file budget, together well over the cap.
    let lines = |name: &str| {
        (0..1_000)
            .map(|index| format!("{name} line {index}\n"))
            .collect::<String>()
    };
    repo.write("a.txt", &lines("a"));
    repo.write("b.txt", &lines("b"));
    repo.git(&["add", "a.txt", "b.txt"]);
    let input = commit_input_blocking(repo.path(), false, None).expect("input");
    assert!(input.diff.chars().count() <= DIFF_MAX_CHARS + "\n[truncated]".chars().count());
    assert!(input.diff.ends_with("[truncated]"), "{}", input.diff);
}

/// A staged file far past what the message can use (a lockfile rewrite, a
/// generated dump) is named with its line counts, never read whole; the
/// small change next to it is still described.
#[test]
fn commit_input_names_a_huge_file_instead_of_reading_it() {
    let repo = Repo::new();
    let huge = (0..20_000)
        .map(|index| format!("generated row {index}\n"))
        .collect::<String>();
    repo.write("dump.sql", &huge);
    repo.write("a.txt", "small change\n");
    repo.git(&["add", "dump.sql", "a.txt"]);
    let input = commit_input_blocking(repo.path(), false, None).expect("input");
    assert!(input.diff.contains("+small change"), "{}", input.diff);
    assert!(input.diff.contains("- dump.sql (+20000"), "{}", input.diff);
    assert!(
        !input.diff.contains("generated row"),
        "the huge file was read: {}",
        &input.diff[..input.diff.len().min(400)]
    );
}

/// A one-line file counts `+1` in the plan, so its bytes are bounded at the
/// reader: a few megabytes on one line are cut to what the message can use.
#[test]
fn commit_input_bounds_a_huge_single_line_file_by_bytes() {
    let repo = Repo::new();
    let line = "x".repeat(4 * 1024 * 1024);
    repo.write("dist/app.min.js", &format!("{line}\n"));
    repo.git(&["add", "dist/app.min.js"]);

    let args = [
        "--literal-pathspecs",
        "diff",
        "--cached",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--",
        "dist/app.min.js",
    ];
    let (patch, cut) =
        git_read_capped(repo.path(), None, &args, INPUT_TIMEOUT, DIFF_READ_MAX_BYTES)
            .expect("read");
    assert!(cut, "the patch was not cut");
    assert_eq!(patch.len(), DIFF_READ_MAX_BYTES);

    let input = commit_input_blocking(repo.path(), false, None).expect("input");
    assert!(input.diff.chars().count() <= DIFF_MAX_CHARS + "\n[truncated]".chars().count());
    assert!(input.diff.ends_with("[truncated]"), "not marked as cut");
}

#[test]
fn a_capped_read_keeps_the_head_and_reads_to_the_end() {
    let data = vec![b'a'; 100_000];
    let (kept, cut) = read_capped(&data[..], 1_000);
    assert_eq!(kept.len(), 1_000);
    assert!(cut);
    let (kept, cut) = read_capped(&data[..10], 1_000);
    assert_eq!(kept.len(), 10);
    assert!(!cut);
}

#[test]
fn a_diff_plan_names_binary_large_and_over_budget_files() {
    let numstat = [
        "3\t1\tsrc/lib.rs",
        "-\t-\tlogo.png",
        "5000\t0\tCargo.lock",
        "1400\t0\tone.rs",
        "1400\t0\ttwo.rs",
        "1400\t0\tthree.rs",
    ]
    .join("\0");
    let plan = plan_diff(numstat.as_bytes());
    assert_eq!(plan.read, ["src/lib.rs", "one.rs", "two.rs"]);
    assert_eq!(
        plan.named,
        [
            "logo.png (binary)",
            "Cargo.lock (+5000 −0)",
            "three.rs (+1400 −0)"
        ]
    );
}

#[test]
fn pull_request_input_uses_commits_and_a_diff_stat() {
    let repo = Repo::new();
    repo.git(&["checkout", "-b", "feature"]);
    repo.write("a.txt", "feature\n");
    repo.git(&["add", "a.txt"]);
    repo.git(&["commit", "-m", "Feature change"]);
    let input = pull_request_input_blocking(repo.path(), Some("main")).expect("input");
    assert_eq!(input.base, "main");
    assert!(
        input.commits.contains("Feature change"),
        "{}",
        input.commits
    );
    assert!(input.diff_stat.contains("a.txt"), "{}", input.diff_stat);
}

#[test]
fn a_branch_name_cannot_be_option_shaped() {
    for branch in ["-x", "--upload-pack=evil", ".hidden", "a..b", ""] {
        assert!(validate_branch(branch).is_err(), "{branch:?}");
    }
    assert!(validate_branch("feature/one").is_ok());
}

#[test]
fn status_of_a_missing_workspace_is_an_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = dir.path().join("missing");
    assert!(status_blocking(&missing).is_err());
}

#[test]
fn a_directory_that_is_not_a_repository_is_refused_plainly() {
    let dir = tempfile::tempdir().expect("tempdir");
    let error = status_blocking(dir.path()).expect_err("not a repository");
    assert!(matches!(error, GitActionError::InvalidRequest(_)));
    assert!(error.to_string().contains("not inside a git working tree"));
}

#[test]
fn a_workspace_below_the_repository_root_reports_only_its_own_paths() {
    let repo = Repo::new();
    std::fs::create_dir(repo.path().join("sub")).expect("subdir");
    repo.write("sub/c.txt", "one\n");
    repo.git(&["add", "sub/c.txt"]);
    repo.git(&["commit", "-m", "Add sub"]);
    repo.write("sub/c.txt", "changed\n");
    repo.write("b.txt", "outside the workspace\n");
    let status = status_blocking(&repo.path().join("sub")).expect("status");
    assert_eq!(status.unstaged.count, 1);
    assert_eq!(status.unstaged.paths, vec!["c.txt".to_owned()]);
}

#[test]
fn a_commit_refuses_staged_changes_from_another_folder() {
    let repo = Repo::new();
    std::fs::create_dir(repo.path().join("sub")).expect("subdir");
    repo.write("sub/c.txt", "one\n");
    repo.git(&["add", "sub/c.txt"]);
    repo.git(&["commit", "-m", "Add sub"]);
    repo.write("b.txt", "staged at the root\n");
    repo.git(&["add", "b.txt"]);
    let error = commit_blocking(&repo.path().join("sub"), "Message", false, None)
        .expect_err("outside staged changes are refused");
    assert!(
        matches!(error, GitActionError::InvalidRequest(_)),
        "{error:?}"
    );
    assert!(
        error.to_string().contains("outside this workspace"),
        "{error}"
    );
}

#[test]
fn a_path_is_kept_verbatim() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = dir.path().canonicalize().expect("canonical");
    assert_eq!(
        validate_path(&workspace, "src/with space.rs").expect("path"),
        "src/with space.rs"
    );
    assert!(validate_path(&workspace, "src/../with space.rs").is_err());
}

/// A push URL may carry a credential in its query. Git echoes the whole URL
/// when the remote answers 403, so neither the lookup nor the push may pass
/// that text on, and the failure is a credential problem, not an internal one.
#[tokio::test]
async fn a_credential_in_the_push_url_never_reaches_the_client() {
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(ResponseTemplate::new(403))
        .mount(&server)
        .await;

    // Built at runtime so no credential-shaped literal lives in the tree.
    let credential = format!("{}{}", "fake", "credential-4f9c");
    let repo = Repo::new();
    let url = format!("{}/repo.git?access_token={credential}", server.uri());
    repo.git(&["remote", "add", "origin", &url]);

    let error = push_for_pull_request(repo.path(), "origin", "main")
        .await
        .expect_err("403");
    assert!(
        matches!(error, GitActionError::Unauthorized(_)),
        "{error:?}"
    );
    let shown = error.to_string();
    assert!(
        !shown.contains(&credential),
        "the credential is removed: {shown}"
    );
    assert!(
        !shown.contains("access_token"),
        "the query is removed: {shown}"
    );
    assert!(shown.contains("[redacted]"), "{shown}");
}

/// The lookup must ask the repository the push will write. `get-url --push`
/// expands `insteadOf` once, and passing that result to `ls-remote` can expand
/// a second rule and query another repository. A dry-run push resolves the
/// push URL exactly once, so it sees the real target; the decoy stays on its
/// older commit, so a push that lands there is caught.
#[tokio::test]
async fn the_lookup_asks_the_actual_push_target() {
    let repo = Repo::new();
    let real = Bare::new();
    let decoy = Bare::new();
    repo.git(&["remote", "add", "origin", decoy.path().to_str().unwrap()]);
    repo.git(&["checkout", "-b", "feature/widget"]);
    repo.write("feature.txt", "first\n");
    repo.git(&["add", "feature.txt"]);
    repo.git(&["commit", "-m", "First feature"]);
    let first = repo.head();
    // Both repositories hold the first commit; the local branch then moves to
    // a second one, so the decoy is genuinely behind.
    repo.git(&[
        "push",
        real.path().to_str().unwrap(),
        "refs/heads/feature/widget:refs/heads/feature/widget",
    ]);
    repo.git(&["push", "origin", "feature/widget"]);
    assert_eq!(bare_head(decoy.path(), "feature/widget"), first);
    repo.write("feature.txt", "second\n");
    repo.git(&["add", "feature.txt"]);
    repo.git(&["commit", "-m", "Second feature"]);
    let head = repo.head();
    // The local tracking ref claims the pushed head, as a fetch-less push does.
    repo.git(&["update-ref", "refs/remotes/origin/feature/widget", &head]);

    // The push URL is one rewrite away from the real target, and the expanded
    // path is another rewrite away from the decoy.
    let real_path = real.path().to_str().unwrap();
    let decoy_path = decoy.path().to_str().unwrap();
    repo.git(&["config", "remote.origin.pushurl", "rein-push:"]);
    repo.git(&[
        "config",
        &format!("url.{real_path}.insteadOf"),
        "rein-push:",
    ]);
    repo.git(&["config", &format!("url.{decoy_path}.insteadOf"), real_path]);
    assert_eq!(
        repo.git(&["remote", "get-url", "--push", "origin"]),
        real_path,
        "the expanded push URL is the real target"
    );

    let pushed = push_for_pull_request(repo.path(), "origin", "feature/widget")
        .await
        .expect("push");
    assert!(pushed, "the real target is behind, so the branch is pushed");
    assert_eq!(
        bare_head(real.path(), "feature/widget"),
        head,
        "the push went to the repository the push URL names"
    );
    assert_eq!(
        bare_head(decoy.path(), "feature/widget"),
        first,
        "the decoy stayed on its older commit"
    );
}

/// The lookup must ask the repository the push will write, not the one a
/// second `insteadOf` rewrite would name. Here the decoy is at `HEAD` and the
/// real push target is behind: a lookup that queried the decoy would think
/// the branch is published and skip the push.
#[tokio::test]
async fn the_lookup_does_not_stop_at_an_up_to_date_decoy() {
    let repo = Repo::new();
    let real = Bare::new();
    let decoy = Bare::new();
    let real_path = real.path().to_str().unwrap();
    let decoy_path = decoy.path().to_str().unwrap();
    repo.git(&["remote", "add", "origin", decoy_path]);
    repo.git(&["checkout", "-b", "feature/widget"]);
    repo.write("feature.txt", "first\n");
    repo.git(&["add", "feature.txt"]);
    repo.git(&["commit", "-m", "First feature"]);
    repo.git(&[
        "push",
        real_path,
        "refs/heads/feature/widget:refs/heads/feature/widget",
    ]);
    repo.write("feature.txt", "second\n");
    repo.git(&["add", "feature.txt"]);
    repo.git(&["commit", "-m", "Second feature"]);
    let head = repo.head();
    // The decoy holds `HEAD`; the real push target is a commit behind.
    repo.git(&[
        "push",
        decoy_path,
        "refs/heads/feature/widget:refs/heads/feature/widget",
    ]);
    repo.git(&["update-ref", "refs/remotes/origin/feature/widget", &head]);

    // `get-url --push` resolves to the real path, and the decoy rewrite claims
    // that path, so a lookup that re-expanded it would ask the decoy.
    repo.git(&["config", "remote.origin.pushurl", "rein-push:"]);
    repo.git(&[
        "config",
        &format!("url.{real_path}.insteadOf"),
        "rein-push:",
    ]);
    repo.git(&["config", &format!("url.{decoy_path}.insteadOf"), real_path]);
    assert_eq!(
        repo.git(&["remote", "get-url", "--push", "origin"]),
        real_path,
        "the expanded push URL is the real target"
    );

    let pushed = push_for_pull_request(repo.path(), "origin", "feature/widget")
        .await
        .expect("push");
    assert!(pushed, "the real target is behind, so the branch is pushed");
    assert_eq!(
        bare_head(real.path(), "feature/widget"),
        head,
        "the push went to the real target, not the decoy"
    );
}

#[cfg(unix)]
#[test]
fn a_running_pre_push_hook_is_cancellable_and_a_push_is_never_replayed() {
    let (repo, bare) = repo_with_remote();
    write_hook(
        repo.path(),
        "pre-push",
        "#!/bin/sh\necho started >> hook.log\nsleep 60\n",
    );
    let cancel = Cancel::new();
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| push_pinned(repo.path(), true, None, &cancel));
        let until = Instant::now() + Duration::from_secs(15);
        while !repo.path().join("hook.log").exists() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        cancel.cancel();
        let error = worker.join().unwrap().unwrap_err();
        assert!(error.to_string().contains("may have landed"), "{error}");
        assert_eq!(
            error.into_proto().code,
            rein_protocol::ProtoErrorCode::DeliveryUnclear
        );
    });
    assert_eq!(repo.read("hook.log"), "started\n");
    assert!(!ref_exists(bare.path(), "refs/heads/main"));
}

/// The lookup, the push and the forge request share one budget that is
/// shorter than the dialog waits, and no step can outlive it.
#[test]
fn the_open_pull_request_budget_fits_inside_the_client_wait() {
    assert!(Deadline::for_client(false, false).remaining() <= Duration::from_secs(180));
    let legacy = Deadline::for_client(false, true);
    assert!(legacy.remaining() <= Duration::from_secs(220));
    assert_eq!(pr_push_budget(&legacy), Duration::from_secs(160));
    assert!(Deadline::for_client(true, false).remaining() > Duration::from_secs(1700));
    let deadline = Deadline::for_client(true, true);
    assert!(deadline.remaining() <= OPEN_PR_BUDGET);
    assert_eq!(deadline.step(PR_LOOKUP_TIMEOUT), PR_LOOKUP_TIMEOUT);
    assert_eq!(
        pr_push_budget(&deadline),
        crate::process_tree::LONG_WRITE_CEILING
    );
    assert_eq!(
        PR_LOOKUP_TIMEOUT + pr_push_budget(&deadline) + PR_FORGE_RESERVE,
        OPEN_PR_BUDGET,
        "lookup, push and forge request fill one budget"
    );
    assert!(
        OPEN_PR_BUDGET < Duration::from_secs(36 * 60),
        "the daemon answers before the dialog stops waiting"
    );

    // No step may run past the deadline, even a generous cap.
    let expired = Deadline::after(Duration::ZERO);
    assert_eq!(expired.step(PUSH_TIMEOUT), Duration::ZERO);
    assert_eq!(pr_push_budget(&expired), Duration::ZERO);
}

#[test]
fn only_ssh_logins_are_part_of_the_public_destination() {
    for (address, shown) in [
        ("ssh://alice@host/~/repo", "ssh://alice@host/~/repo"),
        (
            "ssh://alice:hidden@host:2200/~/repo",
            "ssh://alice@host:2200/~/repo",
        ),
        ("alice@host:~/repo", "alice@host:~/repo"),
        ("http://hidden@host/a/b", "http://[redacted]@host/a/b"),
        (
            "https://hidden:secret@host/a/b",
            "https://[redacted]@host/a/b",
        ),
    ] {
        assert_eq!(display_remote(address), shown);
        assert_eq!(
            redact_url_credentials(&format!("fatal: '{address}'")),
            format!("fatal: '{shown}'")
        );
    }
}

#[test]
fn changing_only_the_ssh_login_refuses_publication() {
    let (repo, _bare) = repo_with_remote();
    repo.git(&["remote", "set-url", "origin", "ssh://alice@host/~/repo"]);
    let target = push_target_blocking(repo.path(), "main").unwrap();
    let mut pin = GitTarget {
        head_commit: Some(repo.head()),
        branch: "main".into(),
        push_remote: Some(target.remote),
        push_url: Some(target.url),
        fetch_url: target.fetch_url.clone(),
        base_repo: None,
    };
    check_target(repo.path(), &pin, "pushed").unwrap();
    repo.git(&["remote", "set-url", "origin", "ssh://bob@host/~/repo"]);
    let error = push_pinned(repo.path(), true, Some(&pin), &Cancel::new()).unwrap_err();
    assert!(matches!(error, GitActionError::Conflict(_)), "{error}");
    assert!(error.to_string().contains("bob@host"));
    pin.push_url = Some("https://untrusted-token@host/~/repo".into());
    assert!(
        !check_target(repo.path(), &pin, "pushed")
            .unwrap_err()
            .to_string()
            .contains("untrusted-token")
    );
}

#[test]
fn a_private_destination_change_while_the_forge_answers_stops_the_push() {
    let (repo, _bare) = repo_with_remote();
    repo.git(&[
        "remote",
        "set-url",
        "origin",
        "https://first@host/owner/repo",
    ]);
    let destination = RemotePin::read(repo.path(), "origin").unwrap();
    let target = GitTarget {
        head_commit: Some(repo.head()),
        branch: "main".into(),
        push_remote: Some("origin".into()),
        push_url: Some(display_remote(&destination.push)),
        fetch_url: None,
        base_repo: None,
    };
    repo.git(&[
        "remote",
        "set-url",
        "origin",
        "https://second@host/owner/repo",
    ]);
    check_target(repo.path(), &target, "opened").unwrap();
    let Err(error) = push_pr_checked(
        repo.path(),
        "origin",
        "main",
        Deadline::after(OPEN_PR_BUDGET),
        Some(&target),
        Some(destination),
        &Cancel::new(),
    ) else {
        panic!("the full address changed")
    };
    assert!(matches!(error, GitActionError::Conflict(_)), "{error}");
    assert!(!error.to_string().contains("first"));
    assert!(!error.to_string().contains("second"));
}

/// A credential with no recognisable token shape is still removed from an
/// echoed URL: both the userinfo and the query can carry one.
#[test]
fn a_plain_credential_in_a_url_is_redacted() {
    let credential = format!("{}{}", "plain", "secret-2b7e");
    let message = format!(
        "fatal: unable to access 'https://user:{credential}@example.invalid/acme/widget.git?token={credential}': The requested URL returned error: 403"
    );
    let error = classify_push_error(&message);
    assert!(
        matches!(error, GitActionError::Unauthorized(_)),
        "{error:?}"
    );
    let shown = error.to_string();
    assert!(!shown.contains(&credential), "{shown}");
    assert!(!shown.contains("token="), "{shown}");
    assert!(shown.contains("[redacted]@"), "{shown}");
}

/// A real 403 from an IPv6 push URL is a credential problem, and neither the
/// userinfo nor the query token reaches the client.
#[tokio::test]
async fn an_ipv6_push_url_never_leaks_its_credential() {
    let address = ipv6_forbidden_server();
    // Built at runtime so no credential-shaped literal lives in the tree.
    let credential = format!("{}{}", "fake", "credential-9a4d");
    let repo = Repo::new();
    let url = format!(
        "http://git:{credential}@[{ip}]:{port}/repo.git?access_token={credential}",
        ip = address.ip(),
        port = address.port()
    );
    repo.git(&["remote", "add", "origin", &url]);

    let error = push_for_pull_request(repo.path(), "origin", "main")
        .await
        .expect_err("403");
    assert!(
        matches!(error, GitActionError::Unauthorized(_)),
        "{error:?}"
    );
    let shown = error.to_string();
    assert!(
        !shown.contains(&credential),
        "the credential is removed: {shown}"
    );
    assert!(
        !shown.contains("access_token"),
        "the query is removed: {shown}"
    );
    assert!(shown.contains("::1"), "the host is still named: {shown}");
}

/// A real 403 from every remote shape gives up its whole URL even when the
/// query or fragment holds a quote. Git prints the URL raw inside its
/// single-quoted field, so a quote is not where the URL ends.
#[tokio::test]
async fn a_403_from_any_host_shape_redacts_quotes_inside_the_url() {
    // Built at runtime so no credential-shaped literal lives in the tree.
    let credential = format!("{}{}", "fake", "credential-r4c1");
    let ipv4 = forbidden_server("127.0.0.1:0");
    let ipv6 = forbidden_server("[::1]:0");
    let hostname = forbidden_server("127.0.0.1:0");
    let cases = [
        (
            format!(
                "http://git:{credential}@127.0.0.1:{port}/repo.git?token=ab'{credential}&x=cd#part=\"{credential}",
                port = ipv4.port()
            ),
            "127.0.0.1",
        ),
        (
            format!(
                "http://git:{credential}@[::1]:{port}/repo.git?token=ab\"{credential}&x=cd#part='{credential}",
                port = ipv6.port()
            ),
            "::1",
        ),
        (
            format!(
                "http://git:{credential}@localhost:{port}/repo.git?token=ab'{credential}&x=cd#part=\"{credential}",
                port = hostname.port()
            ),
            "localhost",
        ),
    ];
    for (url, host) in cases {
        let repo = Repo::new();
        repo.git(&["remote", "add", "origin", &url]);
        let error = push_for_pull_request(repo.path(), "origin", "main")
            .await
            .expect_err("403");
        assert!(
            matches!(error, GitActionError::Unauthorized(_)),
            "{host}: {error:?}"
        );
        let shown = error.to_string();
        assert!(
            !shown.contains(&credential),
            "{host}: the credential survived: {shown}"
        );
        assert!(
            !shown.contains("token="),
            "{host}: the query survived: {shown}"
        );
        assert!(
            shown.contains(host),
            "{host}: the host stayed named: {shown}"
        );
        assert!(shown.contains("[redacted]"), "{host}: {shown}");
    }
}

/// Real git prints the field it opened with a quote whole, raw whitespace
/// inside the URL included. A real URL never contains whitespace, so the whole
/// field is replaced: nothing after the whitespace — where git puts the rest of
/// a token — reaches the client, and a 403 is still a credential problem.
#[tokio::test]
async fn a_403_url_with_raw_whitespace_is_replaced_whole() {
    // Built at runtime so no credential-shaped literal lives in the tree.
    let credential = format!("{}{}", "fake", "credential-8k2m");
    let tail = &credential[4..];
    // A no-break space, an ideographic space and an ASCII space. Git prints
    // each one raw inside the quoted field; an ASCII space makes git reject the
    // URL locally, so only an answer that really is a 403 is a 403.
    for separator in ["\u{00a0}", "\u{3000}", " "] {
        let address = forbidden_server("127.0.0.1:0");
        let repo = Repo::new();
        let url = format!(
            "http://git:{credential}@127.0.0.1:{port}/repo.git?token=ab{separator}{credential}#f{separator}{credential}",
            port = address.port()
        );
        repo.git(&["remote", "add", "origin", &url]);

        let error = push_for_pull_request(repo.path(), "origin", "main")
            .await
            .expect_err("the push fails");
        let shown = error.to_string();
        assert!(
            !shown.contains(&credential) && !shown.contains(tail),
            "{separator:?}: the credential survived: {shown}"
        );
        assert!(
            !shown.contains("token="),
            "{separator:?}: the query survived: {shown}"
        );
        assert!(
            shown.contains("[redacted URL]"),
            "{separator:?}: the field was not replaced whole: {shown}"
        );
        if shown.contains("403") {
            assert!(
                matches!(error, GitActionError::Unauthorized(_)),
                "{separator:?}: a 403 is a credential problem: {error:?}"
            );
        }
    }
}

/// Every host shape a remote URL can use gives up its userinfo, query and
/// fragment, while the host and port stay readable.
#[test]
fn every_url_shape_loses_its_credentials() {
    let credential = format!("{}{}", "plain", "secret-7c1f");
    let ipv4 = format!(
        "fatal: unable to access 'https://user:{credential}@192.0.2.10:8443/acme/widget.git?token={credential}'"
    );
    let ipv6 = format!(
        "fatal: unable to access 'http://[2001:db8::7]:8080/acme/widget.git?token={credential}#part-{credential}'"
    );
    let ipv6_userinfo = format!(
        "fatal: unable to access 'https://user:{credential}@[::1]:1234/acme/widget.git?access_token={credential}'"
    );
    let hostname = format!(
        "fatal: unable to access 'https://git.example.invalid/acme/widget.git?private_token={credential}'"
    );

    let cases = [
        (ipv4, "192.0.2.10:8443", true),
        (ipv6.clone(), "[2001:db8::7]:8080", false),
        (ipv6_userinfo, "[::1]:1234", true),
        (hostname, "git.example.invalid", false),
    ];
    for (text, host, userinfo) in cases {
        let redacted = redact_url_credentials(&text);
        assert!(!redacted.contains(&credential), "{redacted}");
        assert!(!redacted.contains("token="), "{redacted}");
        assert!(
            redacted.contains(host),
            "the host {host} is kept: {redacted}"
        );
        assert_eq!(
            redacted.contains("[redacted]@"),
            userinfo,
            "userinfo marker: {redacted}"
        );
        assert!(redacted.contains("?[redacted]"), "{redacted}");
    }

    let fragment = redact_url_credentials(&ipv6);
    assert!(fragment.contains("#[redacted]"), "{fragment}");
}

/// A quote inside a URL is not where the URL ends.
#[test]
fn a_quote_inside_a_url_does_not_end_the_redaction() {
    let credential = format!("{}{}", "plain", "secret-6d2a");
    let cases = [
        format!(
            "fatal: unable to access 'https://user:{credential}@192.0.2.10:8443/acme/widget.git?token=ab'{credential}&x=cd#part-{credential}': The requested URL returned error: 403"
        ),
        format!(
            "fatal: unable to access 'https://user:{credential}@[2001:db8::7]:8080/acme/widget.git?private_token=ab\"{credential}&x=\"cd': The requested URL returned error: 403"
        ),
        format!(
            "fatal: unable to access 'https://user:{credential}@git.example.invalid/acme/widget.git?token='{credential}'&x='{credential}#frag\"{credential}': The requested URL returned error: 403"
        ),
    ];
    for text in cases {
        let redacted = redact_url_credentials(&text);
        assert!(!redacted.contains(&credential), "{redacted}");
        assert!(!redacted.contains("token="), "{redacted}");
        assert!(redacted.contains("?[redacted]"), "{redacted}");
        assert!(redacted.contains("[redacted]@"), "{redacted}");
    }

    // A URL that is not in a quoted field ends at whitespace, quotes and all.
    let unquoted =
        format!("failed for http://git.example.invalid/repo.git?token=ab'{credential} now");
    let redacted = redact_url_credentials(&unquoted);
    assert!(!redacted.contains(&credential), "{redacted}");
    assert!(redacted.contains("?[redacted]"), "{redacted}");
    assert!(redacted.contains(" now"), "{redacted}");

    // A field whose closing quote is missing is still one URL to whitespace:
    // an internal quote must not cut it and leave the rest of the token behind.
    let unclosed = format!(
        "fatal: unable to access 'http://git.example.invalid/repo.git?token=ab'{credential} more"
    );
    let redacted = redact_url_credentials(&unclosed);
    assert!(!redacted.contains(&credential), "{redacted}");
    assert!(redacted.contains(" more"), "{redacted}");
}

/// Text the URL parser cannot read is replaced whole: guessing where an
/// unparseable URL ends is how a token used to survive.
#[test]
fn an_unparseable_url_is_replaced_whole() {
    let credential = format!("{}{}", "plain", "secret-3e58");
    let text = format!(
        "fatal: cannot access https://user:{credential}@host:notaport/acme/widget.git?token={credential}"
    );
    let redacted = redact_url_credentials(&text);
    assert!(!redacted.contains(&credential), "{redacted}");
    assert!(!redacted.contains("token="), "{redacted}");
    assert!(redacted.contains("[redacted URL]"), "{redacted}");
}

/// The dry-run check before a pull request skips the pre-push hook. A hook
/// that fails, or is slow, must not stop an already-published branch from
/// opening its request.
#[tokio::test]
async fn a_failing_pre_push_hook_does_not_stop_an_up_to_date_pull_request() {
    let (repo, _bare) = repo_with_remote();
    assert!(
        push_for_pull_request(repo.path(), "origin", "main")
            .await
            .expect("first push")
    );
    write_hook(
        repo.path(),
        "pre-push",
        "#!/bin/sh\necho 'the hook says no' >&2\nexit 1\n",
    );

    let pushed = push_for_pull_request(repo.path(), "origin", "main")
        .await
        .expect("the check does not run hooks");
    assert!(!pushed, "the branch is already published");
}

#[tokio::test]
async fn a_slow_pre_push_hook_cannot_delay_an_up_to_date_pull_request() {
    let (repo, _bare) = repo_with_remote();
    assert!(
        push_for_pull_request(repo.path(), "origin", "main")
            .await
            .expect("first push")
    );
    write_hook(repo.path(), "pre-push", "#!/bin/sh\nsleep 8\n");

    let started = Instant::now();
    let pushed = push_for_pull_request_until(
        repo.path(),
        "origin",
        "main",
        Deadline::after(Duration::from_secs(2)),
    )
    .await
    .expect("the check does not run hooks");
    assert!(!pushed, "the branch is already published");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the hook did not run: {:?}",
        started.elapsed()
    );
}

/// The pre-PR probe runs no submodule's pre-push hook. With
/// `push.recurseSubmodules=on-demand` a dry run would otherwise push
/// unpublished submodule commits for real and run the nested hook, even
/// though the outer push asked to skip verification. The real push must
/// leave unpublished commits to a separate decision too.
#[tokio::test]
async fn neither_the_probe_nor_a_pr_push_publishes_submodules() {
    let repo = Repo::new();
    let super_remote = Bare::new();
    let sub_remote = Bare::new();
    let sub_source = Repo::new();
    let sub_path = repo.path().join("sub");
    let sub = sub_path.to_str().unwrap();
    repo.git(&[
        "remote",
        "add",
        "origin",
        super_remote.path().to_str().unwrap(),
    ]);
    repo.git(&[
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "add",
        sub_source.path().to_str().unwrap(),
        "sub",
    ]);
    repo.git(&["commit", "-m", "Add the submodule"]);
    repo.git(&["push", "origin", "main"]);
    repo.git(&[
        "-C",
        sub,
        "remote",
        "set-url",
        "origin",
        sub_remote.path().to_str().unwrap(),
    ]);
    repo.git(&["-C", sub, "config", "user.name", "rein test"]);
    repo.git(&["-C", sub, "config", "user.email", "test@example.invalid"]);

    // An unpublished submodule commit that the next superproject commit
    // records, so `on-demand` has something to push recursively.
    std::fs::write(sub_path.join("a.txt"), "second\n").expect("write");
    repo.git(&["-C", sub, "commit", "-am", "Submodule change"]);
    repo.git(&["add", "sub"]);
    repo.git(&["commit", "-m", "Bump the submodule"]);

    let marker = super_remote.path().join("subhook.log");
    let gitdir =
        std::path::PathBuf::from(repo.git(&["-C", sub, "rev-parse", "--absolute-git-dir"]));
    write_hook_in(
        &gitdir.join("hooks"),
        "pre-push",
        &format!("#!/bin/sh\necho ran >> \"{}\"\nexit 0\n", marker.display()),
    );
    repo.git(&["config", "push.recurseSubmodules", "on-demand"]);
    let pin = RemotePin::read(repo.path(), "origin").unwrap();
    let head = repo.head();
    let before = bare_head(super_remote.path(), "main");
    let error = Publish::prepare(repo.path(), "origin", &pin, "main", &head)
        .unwrap()
        .run(PUSH_TIMEOUT, &Cancel::new())
        .unwrap_err();
    assert!(
        error.to_string().contains("push covers only the parent"),
        "{error}"
    );
    assert!(!marker.exists());
    assert_eq!(bare_head(super_remote.path(), "main"), before);

    write_hook(repo.path(), "pre-push", "#!/bin/sh\nexit 1\n");
    assert!(
        push_for_pull_request(repo.path(), "origin", "main")
            .await
            .is_err()
    );
    assert!(!marker.exists());
    assert!(!ref_exists(sub_remote.path(), "refs/heads/main"));
    assert_eq!(bare_head(super_remote.path(), "main"), before);
}

#[test]
fn a_single_branch_push_never_follows_tags_or_mirrors_other_refs() {
    let (repo, bare) = repo_with_remote();
    repo.git(&["config", "push.followTags", "true"]);
    repo.git(&["tag", "-a", "private", "-m", "local only"]);
    repo.git(&["branch", "unrelated"]);
    repo.git(&["config", "remote.origin.mirror", "true"]);
    let error = push_blocking(repo.path(), true).unwrap_err();
    assert!(error.to_string().contains("mirror"), "{error}");
    assert!(!ref_exists(bare.path(), "refs/heads/main"));
    repo.git(&["config", "remote.origin.mirror", "false"]);
    repo.git(&["config", "remote.origin.push", "+refs/heads/*:refs/heads/*"]);
    push_blocking(repo.path(), true).unwrap();
    assert_eq!(bare_head(bare.path(), "main"), repo.head());
    assert!(!ref_exists(bare.path(), "refs/heads/unrelated"));
    assert!(!ref_exists(bare.path(), "refs/tags/private"));
}

#[test]
fn a_prepared_push_rechecks_the_address_and_sends_the_confirmed_oid_to_git_and_the_hook() {
    let (repo, bare) = repo_with_remote();
    let other = Bare::new();
    let url = bare.path().to_str().unwrap();
    repo.git(&["remote", "set-url", "origin", "alias:"]);
    repo.git(&["config", &format!("url.{url}.pushInsteadOf"), "alias:"]);
    repo.git(&["config", "core.hooksPath", ".custom"]);
    write_hook_in(
        &repo.path().join(".custom"),
        "pre-push",
        "#!/bin/sh\nprintf '%s\\n' \"$1\" \"$2\" >hook.txt\ncat >>hook.txt\n",
    );
    let head = repo.head();
    let pin = RemotePin::read(repo.path(), "origin").unwrap();
    let publish = Publish::prepare(repo.path(), "origin", &pin, "main", &head).unwrap();
    // The command has been prepared. Both names change before spawn.
    repo.git(&[
        "remote",
        "set-url",
        "origin",
        other.path().to_str().unwrap(),
    ]);
    repo.git(&["commit", "--allow-empty", "-m", "not confirmed"]);
    assert!(matches!(
        publish.run(PUSH_TIMEOUT, &Cancel::new()),
        Err(GitActionError::Conflict(_))
    ));
    repo.git(&["remote", "set-url", "origin", "alias:"]);
    Publish::prepare(repo.path(), "origin", &pin, "main", &head)
        .unwrap()
        .run(PUSH_TIMEOUT, &Cancel::new())
        .unwrap();
    assert_eq!(bare_head(bare.path(), "main"), head);
    assert_eq!(repo.git(&["rev-parse", "refs/remotes/origin/main"]), head);
    assert!(
        repo.git(&["ls-remote", other.path().to_str().unwrap()])
            .is_empty()
    );
    assert_eq!(
        repo.read("hook.txt"),
        format!(
            "origin\n{url}\n{head} {head} refs/heads/main {}\n",
            "0".repeat(head.len())
        )
    );
}

#[tokio::test]
async fn a_checkout_change_after_publication_does_not_deny_the_push() {
    let (repo, bare) = repo_with_remote();
    let head = repo.head();
    repo.git(&["branch", "other"]);
    write_hook_in(
        &repo.path().join(".git/hooks"),
        "pre-push",
        "#!/bin/sh\ngit symbolic-ref HEAD refs/heads/other\n",
    );
    let error = push_for_pull_request(repo.path(), "origin", "main")
        .await
        .unwrap_err();
    assert_eq!(bare_head(bare.path(), "main"), head);
    assert!(error.to_string().contains("confirmed the push"), "{error}");
    assert!(
        error.to_string().contains("No pull request was opened"),
        "{error}"
    );
}

#[test]
fn a_remote_changed_during_push_warns_that_the_push_may_have_landed() {
    let (repo, bare) = repo_with_remote();
    write_hook_in(
        &repo.path().join(".git/hooks"),
        "pre-push",
        "#!/bin/sh\ngit remote set-url origin elsewhere\n",
    );
    let error = push_blocking(repo.path(), true).unwrap_err();
    assert!(error.to_string().contains("may have landed"), "{error}");
    assert_eq!(
        error.into_proto().code,
        rein_protocol::ProtoErrorCode::DeliveryUnclear
    );
    assert_eq!(bare_head(bare.path(), "main"), repo.head());
}

/// No confirmation can show a second destination.
#[tokio::test]
async fn a_second_push_address_stops_the_push_before_either_destination_changes() {
    let repo = Repo::new();
    let first = Bare::new();
    let second = Bare::new();
    let first_path = first.path().to_str().unwrap();
    let second_path = second.path().to_str().unwrap();
    repo.git(&["remote", "add", "origin", first_path]);
    repo.git(&["config", "--add", "remote.origin.pushurl", first_path]);
    assert!(
        push_for_pull_request(repo.path(), "origin", "main")
            .await
            .expect("first push")
    );

    // A second destination appears after the branch was published to the first.
    repo.git(&["config", "--add", "remote.origin.pushurl", second_path]);
    let before = repo.head();
    repo.git(&["commit", "--allow-empty", "-m", "unpublished"]);
    assert!(matches!(
        push_for_pull_request(repo.path(), "origin", "main").await,
        Err(GitActionError::Conflict(_))
    ));
    assert!(matches!(
        push_pinned(repo.path(), true, None, &Cancel::new()),
        Err(GitActionError::Conflict(_))
    ));
    assert_eq!(bare_head(first.path(), "main"), before);
    assert!(!ref_exists(second.path(), "refs/heads/main"));
}

#[test]
fn a_fetch_redirect_or_a_second_writer_invalidates_an_open_pr() {
    let (repo, _remote) = repo_with_remote();
    let pin = RemotePin::read(repo.path(), "origin").unwrap();
    let (_, _, writer) = push_pr_checked(
        repo.path(),
        "origin",
        "main",
        Deadline::after(OPEN_PR_BUDGET),
        None,
        None,
        &Cancel::new(),
    )
    .unwrap();
    assert!(Writer::claim(repo.path()).is_err());
    drop(writer);
    assert!(Writer::claim(repo.path()).is_ok());
    repo.git(&["remote", "set-url", "--push", "origin", &pin.push]);
    repo.git(&[
        "remote",
        "set-url",
        "origin",
        "https://example.invalid/redirect",
    ]);
    assert!(pin.verify(repo.path(), "origin").is_err());
}

/// A porcelain record classifies a rejection even when stderr says only
/// "failed to push some refs": the record is what names the reason.
#[test]
fn a_porcelain_rejected_record_is_a_conflict() {
    let stdout = "!\trefs/heads/main:refs/heads/main\t[rejected] (non-fast-forward)";
    let stderr = "error: failed to push some refs to 'x'";
    let error = classify_push_failure(stdout, stderr);
    assert!(matches!(error, GitActionError::Conflict(_)), "{error:?}");
    let detail = error.to_string();
    assert!(
        detail.contains("[rejected] (non-fast-forward)"),
        "the porcelain record is shown: {detail}"
    );
}

/// A non-ASCII character before the scheme (git's localized quotes) never
/// splits a character, and the URL inside is still redacted.
#[test]
fn a_localized_quote_before_a_url_is_handled_without_panicking() {
    let secret = format!("{}-{}", "tok", "m4p8");
    let text = format!("fatal: \u{ab}http://git:{secret}@example.invalid/r.git?k={secret}\u{bb}");
    let redacted = redact_url_credentials(&text);
    assert!(!redacted.contains(&secret), "{redacted}");
    assert!(redacted.starts_with("fatal: \u{ab}"), "{redacted}");
}

/// Every git call runs in the C locale, so the messages rein parses keep the
/// English shape the redactor and classifier expect.
#[test]
fn git_commands_run_in_the_c_locale() {
    let mut command = std::process::Command::new("git");
    crate::worktrees::git::sanitize(&mut command);
    let envs: Vec<(String, Option<String>)> = command
        .get_envs()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.map(|v| v.to_string_lossy().into_owned()),
            )
        })
        .collect();
    assert!(
        envs.contains(&("LC_ALL".to_owned(), Some("C".to_owned()))),
        "{envs:?}"
    );
    assert!(envs.contains(&("LANGUAGE".to_owned(), None)), "{envs:?}");
}

/// The `To <url>` line of a push's output is unquoted and keeps the query raw,
/// whitespace included; nothing after that whitespace may reach the message.
#[test]
fn the_unquoted_to_line_never_leaks_a_query_past_whitespace() {
    let secret = format!("{}-{}", "tail", "q7x2");
    for separator in ['\u{a0}', '\u{3000}', ' '] {
        let stdout = format!(
            "To https://example.invalid/repo.git?token=ab{separator}{secret}#f{separator}{secret}\n\
             !\trefs/heads/main:refs/heads/main\t[rejected] (non-fast-forward)\nDone"
        );
        let stderr = "error: failed to push some refs to 'x'";
        let error = classify_push_failure(&stdout, stderr);
        assert!(matches!(error, GitActionError::Conflict(_)), "{error:?}");
        let detail = error.to_string();
        assert!(
            !detail.contains(&secret),
            "no part of the query survives after {separator:?}: {detail}"
        );
        assert!(detail.contains("To [redacted URL]"), "{detail}");
    }
}

/// A non-fast-forward rejection is still named when `advice.pushUpdateRejected`
/// is off: git then prints the record on stdout, not stderr.
#[tokio::test]
async fn a_rejected_push_is_named_even_when_git_advice_is_off() {
    let (repo, bare) = repo_with_remote();
    push_blocking(repo.path(), true).expect("first push");
    let remote_head = advance_remote(&bare);

    repo.write("local.txt", "local\n");
    repo.git(&["add", "local.txt"]);
    repo.git(&["commit", "-m", "Local change"]);
    repo.git(&["config", "advice.pushUpdateRejected", "false"]);

    let error = push_blocking(repo.path(), false).expect_err("rejected");
    assert!(matches!(error, GitActionError::Conflict(_)), "{error:?}");
    assert!(error.to_string().contains("never force-pushes"), "{error}");
    assert_eq!(
        bare_head(bare.path(), "main"),
        remote_head,
        "the remote was not moved"
    );

    let error = push_for_pull_request(repo.path(), "origin", "main")
        .await
        .expect_err("the lookup is rejected too");
    assert!(matches!(error, GitActionError::Conflict(_)), "{error:?}");
}

/// A repository with no commits has no `HEAD`; a path-limited message still
/// describes what the first commit would record, in either object format. The
/// empty tree is the repository's own, so a SHA-256 repository is not handed
/// the SHA-1 id (which git there cannot resolve).
#[test]
fn a_message_for_named_paths_works_before_the_first_commit() {
    for (format, id_len) in [("sha1", 40), ("sha256", 64)] {
        let dir = tempfile::tempdir().expect("tempdir");
        let workspace = dir.path();
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .arg("-C")
                .arg(workspace)
                .args(args)
                .env("GIT_TERMINAL_PROMPT", "0")
                .output()
                .expect("git");
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        };
        let init = Command::new("git")
            .arg("-C")
            .arg(workspace)
            .args(["init", "-b", "main", &format!("--object-format={format}")])
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .expect("git init");
        if !init.status.success() {
            // An older git cannot create every format; that is a skip, not a
            // failure of this repository's behaviour.
            eprintln!(
                "skipping {format}: {}",
                String::from_utf8_lossy(&init.stderr).trim()
            );
            continue;
        }
        git(&["config", "user.name", "rein test"]);
        git(&["config", "user.email", "test@example.invalid"]);
        assert_eq!(
            git(&["rev-parse", "--show-object-format"]),
            format,
            "the repository was created in the requested format"
        );
        let tree = empty_tree(workspace).expect("empty tree");
        assert_eq!(tree.chars().count(), id_len, "{format}: {tree}");

        std::fs::write(workspace.join("first.txt"), "hello\n").expect("write");
        git(&["add", "first.txt"]);

        let input = commit_input_blocking(workspace, false, Some(&["first.txt".to_owned()]))
            .expect("input");
        assert!(input.diff.contains("+hello"), "{format}: {}", input.diff);
        assert!(input.recent_subjects.is_empty());
    }
}

#[test]
fn generation_discards_unseen_edits_to_a_staged_selection() {
    let repo = Repo::new();
    repo.write("a.txt", "staged\n");
    repo.git(&["add", "a.txt"]);
    let paths = ["a.txt".to_owned()];
    let staged = Some((paths.as_slice(), &[][..]));
    let result = generation_input(repo.path(), None, staged, || {
        repo.write("a.txt", "private edit\n");
        commit_input_blocking(repo.path(), false, Some(&paths))
    });
    assert!(matches!(result, Err(GitActionError::Conflict(_))));
    let result = generation_input::<()>(repo.path(), None, staged, || {
        panic!("an unseen edit must be refused before collecting the diff")
    });
    assert!(matches!(result, Err(GitActionError::Conflict(_))));
    let warned = Some((paths.as_slice(), paths.as_slice()));
    let input = generation_input(repo.path(), None, warned, || {
        commit_input_blocking(repo.path(), false, Some(&paths))
    })
    .expect("the whole file was requested");
    assert!(input.diff.contains("private edit"));
}

#[test]
fn generation_discards_input_if_the_checkout_moves_during_collection() {
    let repo = Repo::new();
    let pin = GitTarget {
        branch: "main".into(),
        head_commit: Some(repo.head()),
        push_remote: None,
        push_url: None,
        fetch_url: None,
        base_repo: None,
    };
    let result = generation_input(repo.path(), Some(&pin), None, || {
        repo.git(&["switch", "-c", "private"]);
        Ok("other branch")
    });
    assert!(matches!(result, Err(GitActionError::Conflict(_))));
    let result = generation_input::<()>(repo.path(), Some(&pin), None, || {
        panic!("a stale request must not collect anything")
    });
    assert!(matches!(result, Err(GitActionError::Conflict(_))));
}

#[test]
fn a_pinned_target_matches_until_the_branch_or_push_remote_moves() {
    let (repo, _bare) = repo_with_remote();
    repo.git(&["switch", "-c", "feature"]);
    let pinned = GitTarget {
        head_commit: None,
        branch: "feature".into(),
        push_remote: Some("origin".into()),
        push_url: None,
        fetch_url: None,
        base_repo: None,
    };
    check_target(repo.path(), &pinned, "pushed").expect("the workspace matches");

    // Without origin, the branch's own remote decides; repointing it moves
    // the push and the pinned chain stops.
    let other = Bare::new();
    repo.git(&["remote", "rename", "origin", "work"]);
    repo.git(&["remote", "add", "mirror", other.path().to_str().unwrap()]);
    repo.git(&["config", "branch.feature.remote", "work"]);
    let work = GitTarget {
        head_commit: None,
        branch: "feature".into(),
        push_remote: Some("work".into()),
        push_url: None,
        fetch_url: None,
        base_repo: None,
    };
    check_target(repo.path(), &work, "pushed").expect("work is the push remote");
    repo.git(&["config", "branch.feature.remote", "mirror"]);
    let error = check_target(repo.path(), &work, "pushed").expect_err("the remote moved");
    assert!(
        error
            .to_string()
            .contains("would now go to mirror, not work"),
        "{error}"
    );

    repo.git(&["switch", "main"]);
    let error = check_target(repo.path(), &pinned, "committed").expect_err("branch moved");
    assert!(
        error
            .to_string()
            .contains("now on main, not feature, so nothing was committed"),
        "{error}"
    );
}

#[test]
fn status_counts_remotes_so_several_without_origin_is_not_no_remote() {
    let repo = Repo::new();
    let a = Bare::new();
    let b = Bare::new();
    repo.git(&["remote", "add", "a", a.path().to_str().unwrap()]);
    repo.git(&["remote", "add", "b", b.path().to_str().unwrap()]);
    let status = status_blocking(repo.path()).expect("status");
    assert_eq!(status.push_target, None);
    assert_eq!(status.remote_count, Some(2));
    assert_eq!(
        status_blocking(Repo::new().path())
            .expect("status")
            .remote_count,
        Some(0)
    );
}

#[test]
fn the_fallback_message_names_what_the_commit_would_record() {
    let repo = Repo::new();
    repo.write("a.txt", "changed\n");
    repo.write("new.txt", "new\n");
    repo.git(&["rm", "-q", "b.txt"]);

    let all = commit_changes_blocking(repo.path(), true, None).expect("changes");
    assert_eq!(
        fallback::commit_message(&all).as_deref(),
        Some(
            "Update a.txt, b.txt and new.txt\n\n- updated a.txt\n- deleted b.txt\n- added new.txt"
        )
    );
    // Without unstaged changes only the index counts: the staged delete.
    let staged = commit_changes_blocking(repo.path(), false, None).expect("changes");
    assert_eq!(
        fallback::commit_message(&staged).as_deref(),
        Some("Delete b.txt")
    );
}

#[test]
fn pull_request_input_lists_subjects_newest_first_for_the_fallback() {
    let repo = Repo::new();
    repo.git(&["switch", "-c", "feature"]);
    repo.write("a.txt", "1\n");
    repo.git(&["commit", "-qam", "First"]);
    repo.write("a.txt", "2\n");
    repo.git(&["commit", "-qam", "Second"]);
    let input = pull_request_input_blocking(repo.path(), Some("main")).expect("input");
    assert_eq!(
        input.subjects,
        vec!["Second".to_owned(), "First".to_owned()]
    );
    let (title, body) = input.fallback_text("Grow the widget");
    assert_eq!(title, "Grow the widget");
    assert!(
        body.starts_with("## Commits\n\n- First\n- Second"),
        "{body}"
    );
}

/// A status with its push target's forge repository named, as the daemon
/// answers `GitStatus`, with github.com known.
fn status_with_repo(repo: &Repo) -> GitThreadStatus {
    let mut hosts = rein_forge::ForgeHosts::empty();
    hosts.insert(
        "github.com",
        rein_protocol::ForgeKind::GitHub,
        "https://github.com",
    );
    let mut status = status_blocking(repo.path()).expect("status");
    if let Some(target) = status.push_target.as_mut() {
        resolve_push_repo(repo.path(), target, &hosts, true);
    }
    status
}

#[test]
fn naming_a_status_reuses_the_pinned_remote_with_labs_off() {
    let repo = Repo::new();
    let url = "https://github.com/acme/parent.git";
    repo.git(&["remote", "add", "origin", url]);
    let mut hosts = rein_forge::ForgeHosts::empty();
    hosts.insert(
        "github.com",
        rein_protocol::ForgeKind::GitHub,
        "https://github.com",
    );
    let naming = RepoNaming {
        hosts,
        fork_prs: false,
        branch_prefix: "rein/".into(),
    };
    let check = |split| {
        let mut status = status_blocking(repo.path()).expect("status");
        let before = git::spawns_under(repo.path());
        name_repo(repo.path(), &mut status, Some(&naming));
        assert_eq!(git::spawns_under(repo.path()), before);
        assert_eq!(status.push_target.unwrap().fetches_elsewhere, split);
    };
    // A write returns its status outside the passive read memo.
    check(false);
    repo.git(&[
        "remote",
        "set-url",
        "--push",
        "origin",
        "https://github.com/alice/fork.git",
    ]);
    check(true);
    // Passive status also has the configured URL, even after an insteadOf rewrite.
    repo.git(&["config", "url.file:///mirror.insteadOf", url]);
    with_read_memo(|| check(true));
}

#[test]
fn a_remote_that_fetches_the_parent_and_pushes_to_a_fork_names_the_fork() {
    let repo = Repo::new();
    repo.git(&[
        "remote",
        "add",
        "origin",
        "https://github.com/acme/parent.git",
    ]);
    repo.git(&[
        "remote",
        "set-url",
        "--push",
        "origin",
        "https://github.com/alice/fork.git",
    ]);
    repo.git(&["switch", "-c", "feature"]);
    let target = status_with_repo(&repo).push_target.expect("a push target");
    assert_eq!(target.remote, "origin");
    assert_eq!(target.url, "https://github.com/alice/fork.git");
    let repo_ref = target.repo.expect("a forge repository");
    assert_eq!(
        (repo_ref.owner.as_str(), repo_ref.repo.as_str()),
        ("alice", "fork"),
        "the pull request opens where the branch is pushed, not on the fetch URL's repository"
    );

    // A pinned chain refuses once the same remote name pushes elsewhere.
    let pinned = GitTarget {
        head_commit: None,
        branch: "feature".into(),
        push_remote: Some("origin".into()),
        push_url: Some(target.url),
        fetch_url: target.fetch_url.clone(),
        base_repo: None,
    };
    check_target(repo.path(), &pinned, "pushed").expect("unchanged");
    repo.git(&[
        "remote",
        "set-url",
        "--push",
        "origin",
        "https://github.com/acme/parent.git",
    ]);
    let error = check_target(repo.path(), &pinned, "pushed").expect_err("the push URL moved");
    assert!(
        error
            .to_string()
            .contains("origin now pushes to https://github.com/acme/parent.git"),
        "{error}"
    );
}

#[test]
fn a_rewrite_to_a_local_transport_keeps_the_configured_repository() {
    let (repo, bare) = repo_with_remote();
    repo.git(&[
        "remote",
        "set-url",
        "origin",
        "https://github.com/acme/widget.git",
    ]);
    repo.git(&[
        "config",
        &format!("url.{}.pushInsteadOf", bare.path().to_str().unwrap()),
        "https://github.com/acme/widget.git",
    ]);
    repo.git(&["switch", "-c", "feature"]);
    let target = status_with_repo(&repo).push_target.expect("a push target");
    assert_eq!(
        target.url,
        bare.path().to_str().unwrap(),
        "git's own push URL"
    );
    assert_eq!(target.repo.map(|repo| repo.repo), Some("widget".to_owned()));
}

#[test]
fn the_default_branch_comes_from_the_push_remotes_head_even_when_it_is_not_origin() {
    // A clone whose remote is called `work` and whose default is `trunk`,
    // with no main or master anywhere.
    let source = tempfile::tempdir().expect("source");
    let git_in = |dir: &Path, args: &[&str]| {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .expect("git");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git_in(source.path(), &["init", "-b", "trunk"]);
    git_in(source.path(), &["config", "user.name", "rein test"]);
    git_in(
        source.path(),
        &["config", "user.email", "test@example.invalid"],
    );
    git_in(source.path(), &["config", "commit.gpgsign", "false"]);
    std::fs::write(source.path().join("a.txt"), "one\n").expect("write");
    git_in(source.path(), &["add", "a.txt"]);
    git_in(source.path(), &["commit", "-m", "Initial commit"]);
    let parent = tempfile::tempdir().expect("clone parent");
    let clone = parent.path().join("clone");
    let output = Command::new("git")
        .args(["clone", "--origin", "work"])
        .arg(source.path())
        .arg(&clone)
        .output()
        .expect("clone");
    assert!(output.status.success());

    let status = status_blocking(&clone).expect("status");
    assert_eq!(status.branch.as_deref(), Some("trunk"));
    let target = status.push_target.expect("a push target");
    assert_eq!(target.remote, "work");
    assert_eq!(
        target.default_branch.as_deref(),
        Some("trunk"),
        "read from work/HEAD, so pushing trunk is known to push the default branch"
    );
    assert_eq!(target.ahead_of_default, None, "the default branch itself");
}

#[test]
fn the_pull_request_text_compares_against_the_push_remotes_base() {
    // A clone whose only remote is `work`, on a feature branch, with no local
    // copy of the base: the range must come from work/trunk, not origin/trunk
    // or a local trunk.
    let source = tempfile::tempdir().expect("source");
    let git_in = |dir: &Path, args: &[&str]| {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .expect("git");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git_in(source.path(), &["init", "-b", "trunk"]);
    git_in(source.path(), &["config", "user.name", "rein test"]);
    git_in(
        source.path(),
        &["config", "user.email", "test@example.invalid"],
    );
    git_in(source.path(), &["config", "commit.gpgsign", "false"]);
    std::fs::write(source.path().join("a.txt"), "one\n").expect("write");
    git_in(source.path(), &["add", "a.txt"]);
    git_in(source.path(), &["commit", "-m", "Initial commit"]);
    let parent = tempfile::tempdir().expect("clone parent");
    let clone = parent.path().join("clone");
    let output = Command::new("git")
        .args(["clone", "--origin", "work"])
        .arg(source.path())
        .arg(&clone)
        .output()
        .expect("clone");
    assert!(output.status.success());
    git_in(&clone, &["config", "user.name", "rein test"]);
    git_in(&clone, &["config", "user.email", "test@example.invalid"]);
    git_in(&clone, &["config", "commit.gpgsign", "false"]);
    git_in(&clone, &["switch", "-c", "feature"]);
    git_in(&clone, &["branch", "-D", "trunk"]);
    std::fs::write(clone.join("a.txt"), "two\n").expect("write");
    git_in(&clone, &["commit", "-qam", "Feature change"]);

    let input = pull_request_input_blocking(&clone, Some("trunk")).expect("input");
    assert_eq!(input.base, "trunk");
    assert_eq!(input.subjects, vec!["Feature change".to_owned()]);
}

#[test]
fn push_readiness_follows_the_same_name_remote_branch_not_the_tracking_upstream() {
    let (repo, bare) = repo_with_remote();
    repo.git(&["push", "-q", "origin", "main"]);
    repo.git(&["switch", "-c", "feature"]);
    repo.write("a.txt", "feature\n");
    repo.git(&["commit", "-qam", "Feature"]);
    repo.git(&["push", "-q", "-u", "origin", "feature"]);
    // The branch tracks origin/main, and main moves on the remote.
    repo.git(&["fetch", "-q", "origin"]);
    repo.git(&["branch", "--set-upstream-to=origin/main"]);
    advance_remote(&bare);
    repo.git(&["fetch", "-q", "origin"]);

    let status = status_blocking(repo.path()).expect("status");
    assert_eq!(status.upstream.as_deref(), Some("origin/main"));
    assert_eq!(status.behind, 1, "behind its tracking upstream");
    let target = status.push_target.expect("a push target");
    assert!(target.remote_branch_exists);
    assert_eq!(
        (target.ahead, target.behind),
        (0, 0),
        "origin/feature, where the push lands, is level"
    );

    repo.write("a.txt", "more\n");
    repo.git(&["commit", "-qam", "More"]);
    let target = status_blocking(repo.path())
        .expect("status")
        .push_target
        .expect("a push target");
    assert_eq!((target.ahead, target.behind), (1, 0), "one commit to push");
    // And the push itself agrees: it lands on origin/feature.
    let pushed = push_blocking(repo.path(), true).expect("push");
    assert_eq!(pushed.remote_branch, "origin/feature");
}

#[test]
fn a_commit_only_pin_ignores_the_remote() {
    let (repo, _bare) = repo_with_remote();
    repo.git(&["switch", "-c", "feature"]);
    let pinned = GitTarget {
        head_commit: None,
        branch: "feature".into(),
        push_remote: None,
        push_url: None,
        fetch_url: None,
        base_repo: None,
    };
    repo.git(&["remote", "remove", "origin"]);
    check_target(repo.path(), &pinned, "committed").expect("a commit needs no remote");
}

#[test]
fn a_persistent_linked_index_lock_leaves_status_visible_and_read_only() {
    let repo = Repo::new();
    let trees = tempfile::tempdir().unwrap();
    let linked = trees.path().join("linked");
    repo.git(&["worktree", "add", "-b", "linked", linked.to_str().unwrap()]);
    let nested = linked.join("nested");
    std::fs::create_dir(&nested).unwrap();
    let index = git::index_path(&nested, STATUS_TIMEOUT).unwrap();
    assert_ne!(index, repo.path().join(".git/index"));
    let lock = index.with_file_name("index.lock");
    std::fs::write(&lock, "held").unwrap();
    std::fs::write(nested.join("notes"), "still visible").unwrap();
    let before = std::fs::read(&index).unwrap();
    let status = passive_status(&nested).unwrap();
    assert_eq!(status.branch.as_deref(), Some("linked"));
    assert_eq!(status.untracked.paths, ["notes"]);
    assert_eq!(status.index_lock.as_deref(), lock.to_str());
    assert!(!status.can_pull);
    assert_eq!(std::fs::read(&index).unwrap(), before);
    assert!(matches!(
        network_guard(&nested, "pushing"),
        Err(GitActionError::Locked { .. })
    ));
    assert_eq!(std::fs::read_to_string(&lock).unwrap(), "held");
    std::fs::remove_file(lock).unwrap();
    assert_eq!(passive_status(&nested).unwrap().index_lock, None);
    assert_eq!(std::fs::read(index).unwrap(), before);
}

/// A burst of status requests for one workspace shares its reads, and each
/// answer started after its request arrived (ADR-125).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_burst_of_status_requests_shares_its_git_reads() {
    let repo = Repo::new();
    repo.git(&[
        "remote",
        "add",
        "origin",
        "https://github.com/acme/widget.git",
    ]);
    let naming = || RepoNaming {
        hosts: rein_forge::ForgeHosts::empty(),
        fork_prs: false,
        branch_prefix: "rein/".into(),
    };
    let root = repo.path().to_path_buf();
    let spawned = || git::spawns_under(&root);

    let before = spawned();
    let alone = status_coalesced(root.clone(), naming())
        .await
        .expect("status");
    let one = spawned() - before;
    assert!(one >= 8, "a status reads git several times: {one}");

    let before = spawned();
    let answers =
        futures::future::join_all((0..10).map(|_| status_coalesced(root.clone(), naming()))).await;
    let burst = spawned() - before;
    for answer in answers {
        assert_eq!(answer.expect("status"), alone);
    }
    assert!(
        burst <= 2 * one,
        "ten concurrent requests cost at most two reads: {burst} vs {one} each"
    );

    // A write right after a read is always seen by the next request.
    repo.write("c.txt", "new\n");
    let after = status_coalesced(root.clone(), naming())
        .await
        .expect("status");
    assert_eq!(after.untracked.count, 1, "{after:?}");
    eprintln!(
        "git status spawns: one request {one}, ten concurrent {burst} (was {})",
        one * 10
    );
}

/// A commit that finds `index.lock` held by another git tries again for a
/// short while, then says another git is using the repository. The lock is
/// never deleted (ADR-194).
#[test]
fn a_commit_blocked_by_a_held_index_lock_says_so_and_keeps_the_lock() {
    let repo = Repo::new();
    repo.write("a.txt", "changed\n");
    let lock = repo.path().join(".git/index.lock");
    std::fs::write(&lock, "").expect("hold the lock");
    let started = Instant::now();
    let error = commit_blocking(repo.path(), "Blocked", true, None).expect_err("locked");
    assert!(
        error
            .to_string()
            .starts_with("Another git process is using this repository"),
        "{error}"
    );
    assert!(error.to_string().contains("index.lock"), "{error}");
    assert_eq!(error.into_proto().code, ProtoErrorCode::Conflict);
    assert!(
        started.elapsed() >= Duration::from_millis(400),
        "it waited for the lock before giving up"
    );
    assert!(lock.exists(), "rein never deletes a lock");
}

/// A lock released while the commit waits lets it through.
#[test]
fn a_commit_waits_out_a_lock_that_is_released() {
    let repo = Repo::new();
    repo.write("a.txt", "changed\n");
    let lock = repo.path().join(".git/index.lock");
    std::fs::write(&lock, "").expect("hold the lock");
    let release = {
        let lock = lock.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(250));
            std::fs::remove_file(lock).expect("release the lock");
        })
    };
    let result = commit_blocking(repo.path(), "Waited", true, None).expect("commit");
    release.join().expect("released");
    assert_eq!(result.subject, "Waited");
}

/// Neither message tells anyone to delete a file, and each names what is
/// actually held: `config.lock`, never the config; a ref another git moved,
/// never a lock file.
#[test]
fn a_lock_error_names_what_is_held_and_never_advises_deleting() {
    let config = GitActionError::Locked {
        path: ".git/config.lock".into(),
        ref_changed: false,
    };
    let moved = GitActionError::Locked {
        path: "refs/heads/main".into(),
        ref_changed: true,
    };
    assert!(
        config.to_string().contains("holds .git/config.lock"),
        "{config}"
    );
    assert!(
        moved
            .to_string()
            .contains("changed refs/heads/main at the same time"),
        "{moved}"
    );
    for error in [config, moved] {
        let proto = error.into_proto();
        assert_eq!(proto.code, ProtoErrorCode::Conflict);
        let text = format!("{} {}", proto.message, proto.hint.unwrap_or_default());
        assert!(!text.to_lowercase().contains("delet"), "{text}");
    }
}

#[cfg(unix)]
mod lock_retry_unix {
    use super::*;
    use crate::worktrees::git::network_unix_tests::{calls, fake_git, with_git};
    use std::os::unix::fs::PermissionsExt;

    fn executable(path: &Path, body: &str) {
        std::fs::write(path, body).expect("script");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    /// A git that runs the real one, then, the first time a run whose
    /// arguments contain ` <word> ` fails, runs `then` (standing in for the
    /// lock's holder finishing its own work and releasing the lock).
    fn wrapper(dir: &Path, word: &str, then: &str) -> PathBuf {
        let path = dir.join("git-wrapper");
        let mark = dir.join("released");
        executable(
            &path,
            &format!(
                "#!/bin/sh\ngit \"$@\"\nrc=$?\ncase \" $* \" in *' {word} '*)\n\
                 if [ $rc -ne 0 ] && [ ! -e '{mark}' ]; then : > '{mark}'\n{then}\nfi;;\nesac\nexit $rc\n",
                mark = mark.display(),
            ),
        );
        path
    }

    #[test]
    fn a_pull_does_not_retry_a_fetch_against_a_replaced_remote() {
        let (repo, _bare) = repo_with_remote();
        let scratch = tempfile::tempdir().unwrap();
        let fake = scratch.path().join("git");
        // The daemon names the folder with `-C`: the script itself runs in the
        // checkout that is being tested, whose remote is not to be touched.
        let dir = repo.path().display();
        executable(
            &fake,
            &format!(
                r#"#!/bin/sh
case " $* " in
    *' fetch '*)
        echo fetch >> '{dir}/attempts'
        git -C '{dir}' remote set-url origin elsewhere || exit 2
        echo 'Connection reset by 2001:db8::1 port 22' >&2
        exit 1;;
esac
exec git "$@"
"#
            ),
        );
        let error = with_git(fake, || pull_blocking(repo.path(), None)).unwrap_err();
        assert!(matches!(error, GitActionError::Conflict(_)), "{error}");
        assert_eq!(repo.read("attempts"), "fetch\n");
    }

    /// A pre-commit hook that fails with a lock message as its first line is
    /// the hook's failure: it runs once and its output is kept.
    #[test]
    fn a_failing_hook_that_mentions_a_lock_runs_once() {
        for (message, kept) in [
            (
                "error: could not lock config file .git/config: File exists",
                "could not lock config file",
            ),
            (
                "fatal: Unable to create '/elsewhere/.git/index.lock': File exists.",
                "/elsewhere/.git/index.lock",
            ),
        ] {
            let repo = Repo::new();
            repo.write("a.txt", "changed\n");
            let runs = repo.path().join("hook-runs");
            executable(
                &repo.path().join(".git/hooks/pre-commit"),
                &format!(
                    "#!/bin/sh\necho run >> '{}'\necho \"{message}\" >&2\nexit 1\n",
                    runs.display()
                ),
            );
            let error = commit_blocking(repo.path(), "Hooked", true, None).expect_err("hook");
            let ran = std::fs::read_to_string(&runs).expect("ran").lines().count();
            assert_eq!(ran, 1, "the hook ran once for {message}");
            assert!(matches!(error, GitActionError::Git(_)), "{error:?}");
            assert!(error.to_string().contains(kept), "{error}");
        }
    }

    /// A branch whose name ends in `index` has a ref lock ending in
    /// `index.lock`, which git takes after the pre-commit hook ran: a commit
    /// that finds it held is reported, never rerun, so the hook runs once.
    #[test]
    fn a_held_branch_lock_ending_in_index_runs_the_hook_once() {
        let repo = Repo::new();
        repo.git(&["checkout", "-q", "-b", "feature/search-index"]);
        repo.write("a.txt", "changed\n");
        let before = repo.head();
        let lock = repo
            .path()
            .join(".git/refs/heads/feature/search-index.lock");
        std::fs::write(&lock, "").expect("hold the branch lock");
        let runs = repo.path().join("hook-runs");
        executable(
            &repo.path().join(".git/hooks/pre-commit"),
            &format!("#!/bin/sh\necho run >> '{}'\nexit 0\n", runs.display()),
        );
        let error = commit_blocking(repo.path(), "Search", true, None).expect_err("ref locked");
        let ran = std::fs::read_to_string(&runs).expect("ran").lines().count();
        assert_eq!(ran, 1, "the pre-commit hook ran once");
        assert!(error.to_string().contains("search-index.lock"), "{error}");
        assert_eq!(repo.head(), before, "nothing was committed");
        assert!(lock.exists(), "rein never deletes a lock");
    }

    #[test]
    fn a_commit_rerun_refuses_a_draft_staged_in_the_same_file() {
        for stage_draft in [true, false] {
            let repo = Repo::new();
            repo.write("a.txt", "staged\n");
            repo.git(&["add", "a.txt"]);
            repo.write("a.txt", "staged\ndraft\n");
            let before = repo.head();
            let index = repo.path().join(".git/index");
            let lock = index.with_extension("lock");
            std::fs::copy(&index, &lock).expect("hold the index lock");
            let mut publish = format!("mv '{}' '{}'", lock.display(), index.display());
            if stage_draft {
                publish = format!(
                    "GIT_INDEX_FILE='{}' git -C '{}' add a.txt && {publish}",
                    lock.display(),
                    repo.path().display(),
                );
            }
            let fake = wrapper(repo.path(), "commit", &publish);
            let result = with_git(fake, || {
                commit_blocking(repo.path(), "Staged only", false, None)
            });
            assert!(
                repo.path().join("released").exists(),
                "the first try failed"
            );
            if stage_draft {
                let error = result.expect_err("the staged content changed");
                assert!(matches!(error, GitActionError::Conflict(_)), "{error:?}");
                assert_eq!(repo.head(), before, "nothing was committed");
                assert_eq!(repo.git(&["show", ":a.txt"]), "staged\ndraft");
            } else {
                result.expect("the staged content is unchanged");
                assert_eq!(repo.git(&["show", "HEAD:a.txt"]), "staged");
                assert_eq!(repo.read("a.txt"), "staged\ndraft\n");
            }
        }
    }

    /// The lock's holder stages a file in another folder and publishes the
    /// index while the commit waits: the rerun checks the index's scope again
    /// and refuses, rather than committing that file too.
    #[test]
    fn a_commit_rerun_checks_what_the_lock_holder_staged() {
        let repo = Repo::new();
        std::fs::create_dir(repo.path().join("sub")).expect("subdir");
        repo.write("sub/c.txt", "one\n");
        repo.git(&["add", "sub/c.txt"]);
        repo.git(&["commit", "-m", "Add sub"]);
        repo.write("sub/c.txt", "two\n");
        repo.git(&["add", "sub/c.txt"]);
        repo.write("b.txt", "the holder's change\n");
        let before = repo.head();
        let git_dir = repo.path().join(".git");
        std::fs::write(git_dir.join("index.lock"), "").expect("hold the lock");
        let scratch = repo.path().join("holder-index");
        let publish = format!(
            "cp '{git}/index' '{scratch}'\nGIT_INDEX_FILE='{scratch}' git -C '{root}' add b.txt\n\
             cp '{scratch}' '{git}/index.lock'\nmv '{git}/index.lock' '{git}/index'",
            git = git_dir.display(),
            scratch = scratch.display(),
            root = repo.path().display(),
        );
        let fake = wrapper(repo.path(), "commit", &publish);
        let error = with_git(fake, || {
            commit_blocking(&repo.path().join("sub"), "Only sub", false, None)
        })
        .expect_err("the sibling file is refused");
        assert!(
            matches!(&error, GitActionError::InvalidRequest(message) if message.contains("outside this workspace")),
            "{error:?}"
        );
        assert_eq!(repo.head(), before, "nothing was committed");
    }

    #[test]
    fn an_unreadable_default_does_not_fall_back_to_a_different_branch() {
        let repo = Repo::new();
        repo.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        repo.git(&["update-ref", "refs/remotes/origin/release", "HEAD"]);
        repo.git(&[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/release",
        ]);
        assert_eq!(default_branch(repo.path()).as_deref(), Some("release"));
        let temp = tempfile::tempdir().unwrap();
        let fake = temp.path().join("git");
        executable(
            &fake,
            "#!/bin/sh\ncase \" $* \" in *' for-each-ref '*|*' symbolic-ref '*) exit 128;; esac\nexec git \"$@\"\n",
        );
        with_git(fake, || {
            assert_eq!(default_branch(repo.path()), None);
            assert_eq!(remote_default_branch(repo.path(), "origin"), None);
        });
    }

    #[test]
    fn a_failed_config_or_ref_read_cannot_redirect_a_push_to_origin() {
        let (repo, _bare) = repo_with_remote();
        let scratch = tempfile::tempdir().unwrap();
        let fake = scratch.path().join("git");
        for exit in ["exit 128", "echo broken >&2; exit 1"] {
            executable(
                &fake,
                &format!(
                    "#!/bin/sh\ncase \" $* \" in *' config --get '*|*' --verify --quiet '*) {exit};; esac\nexec git \"$@\"\n"
                ),
            );
            with_git(fake.clone(), || {
                assert!(push_blocking(repo.path(), true).is_err());
                assert!(checked_ref(repo.path(), "refs/heads/main").is_err());
                assert!(base_reference(repo.path(), "main", Some("fork")).is_none());
            });
            assert!(repo.git(&["ls-remote", "origin"]).is_empty());
        }
    }

    #[test]
    fn unreadable_workspace_prefix_never_permits_a_whole_index_commit() {
        let repo = Repo::new();
        repo.write("a.txt", "at root\n");
        repo.git(&["add", "a.txt"]);
        std::fs::create_dir(repo.path().join("sub")).unwrap();
        let head = repo.head();
        let scratch = tempfile::tempdir().unwrap();
        let fake = scratch.path().join("git");
        executable(
            &fake,
            "#!/bin/sh\ncase \" $* \" in *' --show-prefix '*) exit 128;; esac\nexec git \"$@\"\n",
        );
        let error = with_git(fake, || {
            commit_blocking(&repo.path().join("sub"), "Rejected", false, None)
        })
        .unwrap_err();
        assert!(matches!(error, GitActionError::Git(_)));
        assert_eq!(repo.head(), head);
        assert_eq!(repo.git(&["show", ":a.txt"]), "at root");
    }

    #[test]
    fn an_external_switch_during_new_branch_validation_prevents_the_checkout() {
        let repo = Repo::new();
        repo.git(&["branch", "other"]);
        let fake_dir = tempfile::tempdir().unwrap();
        let fake = fake_dir.path().join("git");
        executable(
            &fake,
            &format!(
                "#!/bin/sh\ncase \" $* \" in *' --quiet refs/heads/new '*) git -C '{}' symbolic-ref HEAD refs/heads/other;; esac\nexec git \"$@\"\n",
                repo.path().display()
            ),
        );
        let error =
            with_git(fake, || create_branch_blocking(repo.path(), "new", None)).unwrap_err();
        assert!(matches!(error, GitActionError::Conflict(_)));
        assert_eq!(repo.git(&["symbolic-ref", "HEAD"]), "refs/heads/other");
        assert!(!ref_exists(repo.path(), "refs/heads/new"));
    }

    #[test]
    fn a_first_attempt_refuses_extra_staging_after_the_snapshot() {
        let repo = Repo::new();
        repo.write("a.txt", "approved\n");
        repo.git(&["add", "a.txt"]);
        repo.write("b.txt", "late\n");
        let head = repo.head();
        let tmp = tempfile::tempdir().unwrap();
        let fake = tmp.path().join("git");
        executable(
            &fake,
            &format!(
                "#!/bin/sh\ngit \"$@\" || exit $?\ncase \" $* \" in *' --no-abbrev --no-renames --no-relative '*) git -C '{}' add b.txt;; esac\n",
                repo.path().display()
            ),
        );
        let error = with_git(fake, || {
            commit_blocking(repo.path(), "Approved", false, None)
        })
        .unwrap_err();
        assert!(matches!(error, GitActionError::Conflict(_)), "{error}");
        assert_eq!(repo.head(), head);
        assert_eq!(repo.git(&["show", ":b.txt"]), "late");
    }

    #[test]
    fn a_whole_index_commit_refuses_a_name_the_dialog_cannot_show() {
        use std::os::unix::ffi::OsStrExt;
        for include in [true, false] {
            let repo = Repo::new();
            let head = repo.head();
            std::fs::create_dir(repo.path().join("hidden")).unwrap();
            let bad = std::ffi::OsStr::from_bytes(b"hidden/bad\xff");
            std::fs::write(repo.path().join(bad), "unseen").unwrap();
            if !include {
                repo.git(&["add", "hidden"]);
            }
            let error = commit_blocking(repo.path(), "Everything", include, None).unwrap_err();
            assert!(
                error.to_string().contains("UTF-8") && error.to_string().contains("hidden"),
                "{error}"
            );
            assert_eq!(repo.head(), head);
        }
    }

    #[test]
    fn a_concurrent_partial_add_during_preview_stops_the_real_add() {
        let repo = Repo::new();
        repo.write("a.txt", "all\n");
        install_hook(&repo, "pre-commit", "exit 1");
        let tmp = tempfile::tempdir().unwrap();
        let fake = tmp.path().join("git");
        executable(
            &fake,
            &format!(
                "#!/bin/sh\ngit \"$@\" || exit $?\ncase \" $* \" in *' add '*) if test -n \"$GIT_INDEX_FILE\"; then unset GIT_INDEX_FILE; cd '{}' || exit 1; echo partial > a.txt; git add a.txt; echo all > a.txt; fi;; esac\n",
                repo.path().display()
            ),
        );
        let error = with_git(fake, || {
            commit_blocking(repo.path(), "Rejected", true, None)
        })
        .unwrap_err();
        assert!(matches!(error, GitActionError::Conflict(_)), "{error}");
        assert_eq!(repo.git(&["show", ":a.txt"]), "partial");
        assert_eq!(repo.read("a.txt"), "all\n");
    }

    #[test]
    fn commits_without_rejecting_hooks_only_add_once() {
        let repo = Repo::new();
        repo.write("a.txt", "change");
        let tmp = tempfile::tempdir().unwrap();
        let fake = tmp.path().join("git");
        let calls = tmp.path().join("calls");
        executable(
            &fake,
            &format!(
                "#!/bin/sh\ncase \" $* \" in *' add '*) echo add >> '{}';; esac\nexec git \"$@\"\n",
                calls.display()
            ),
        );
        with_git(fake, || commit_blocking(repo.path(), "Once", true, None)).unwrap();
        assert_eq!(std::fs::read_to_string(calls).unwrap(), "add\n");
    }

    #[test]
    fn a_switch_before_the_first_add_does_not_offer_recovery() {
        let repo = Repo::new();
        repo.git(&["branch", "other"]);
        repo.write("a.txt", "change");
        install_hook(&repo, "pre-commit", "exit 1");
        let scratch = tempfile::tempdir().unwrap();
        let fake = scratch.path().join("git");
        executable(
            &fake,
            &format!(
                "#!/bin/sh\ngit \"$@\" || exit $?\ncase \" $* \" in *' add '*) if test -n \"$GIT_INDEX_FILE\"; then unset GIT_INDEX_FILE; git -C '{}' symbolic-ref HEAD refs/heads/other; fi;; esac\n",
                repo.path().display()
            ),
        );
        let error = with_git(fake, || {
            commit_pinned(
                repo.path(),
                "Rejected",
                true,
                None,
                None,
                None,
                Some(scratch.path()),
            )
        })
        .unwrap_err();
        assert!(matches!(error, GitActionError::Conflict(_)), "{error}");
        assert_eq!(repo.git(&["symbolic-ref", "HEAD"]), "refs/heads/other");
        assert!(!error.to_string().contains("GIT_INDEX_FILE"), "{error}");
    }

    #[test]
    fn a_switch_after_staging_stops_the_initial_commit_without_a_lock_retry() {
        let repo = Repo::new();
        repo.git(&["branch", "other"]);
        let tip = repo.head();
        repo.write("a.txt", "change");
        let scratch = tempfile::tempdir().unwrap();
        let fake = scratch.path().join("git");
        executable(
            &fake,
            &format!(
                "#!/bin/sh\ngit \"$@\" || exit $?\n[ -n \"$GIT_INDEX_FILE\" ] && exit 0\ncase \" $* \" in *' add '*) git -C '{}' symbolic-ref HEAD refs/heads/other;; esac\n",
                repo.path().display()
            ),
        );
        let error = with_git(fake, || {
            commit_blocking(repo.path(), "must not land", true, None)
        })
        .unwrap_err();
        assert!(matches!(error, GitActionError::Conflict(_)), "{error:?}");
        assert_eq!(repo.git(&["symbolic-ref", "HEAD"]), "refs/heads/other");
        assert_eq!(repo.head(), tip);
        assert_eq!(repo.git(&["show", ":a.txt"]), "change");
    }

    #[test]
    fn an_amend_by_a_post_commit_hook_cannot_become_the_pin() {
        for enabled in ["true", "false"] {
            let (repo, bare) = repo_with_remote();
            repo.git(&["config", "core.logAllRefUpdates", enabled]);
            let parent = repo.head();
            install_hook(
                &repo,
                "post-commit",
                "echo more > b.txt; git add b.txt; git -c core.hooksPath=/dev/null commit --amend --no-edit -q",
            );
            repo.write("a.txt", "intended");
            let made = commit_blocking(repo.path(), "Confirmed", true, None).unwrap();
            assert_ne!(made.commit, repo.head());
            assert_eq!(
                repo.git(&["rev-parse", &format!("{}^", made.commit)]),
                parent
            );
            assert_eq!(
                repo.git(&["show", &format!("{}:b.txt", made.commit)]),
                "two"
            );
            assert_eq!(repo.git(&["show", "HEAD:b.txt"]), "more");
            let pin = GitTarget {
                branch: "main".into(),
                head_commit: Some(made.commit),
                push_remote: None,
                push_url: None,
                fetch_url: None,
                base_repo: None,
            };
            assert!(matches!(
                push_pinned(repo.path(), true, Some(&pin), &Cancel::new()),
                Err(GitActionError::Conflict(_))
            ));
            assert!(!ref_exists(bare.path(), "refs/heads/main"));
        }
    }

    #[test]
    fn the_commit_id_returned_to_a_chain_excludes_a_post_commit_hooks_own_commit() {
        let (repo, _) = repo_with_remote();
        executable(
            &repo.path().join(".git/hooks/post-commit"),
            "#!/bin/sh\ngit -c core.hooksPath=/dev/null commit -q --allow-empty -m extra\n",
        );
        repo.write("a.txt", "change");
        let landed = commit_blocking(repo.path(), "requested", true, None).unwrap();
        assert_eq!(landed.commit, repo.git(&["rev-parse", "HEAD^"]));
        let pin = GitTarget {
            branch: "main".into(),
            head_commit: Some(landed.commit),
            push_remote: None,
            push_url: None,
            fetch_url: None,
            base_repo: None,
        };
        assert!(matches!(
            push_pinned(repo.path(), true, Some(&pin), &Cancel::new()),
            Err(GitActionError::Conflict(_))
        ));
    }

    /// A checkout to another branch while `git add` waits: the rerun stops
    /// instead of committing onto that branch.
    #[test]
    fn a_commit_rerun_stops_when_the_branch_changed() {
        let repo = Repo::new();
        repo.git(&["branch", "other"]);
        repo.write("a.txt", "changed\n");
        let before = repo.head();
        let git_dir = repo.path().join(".git");
        std::fs::write(git_dir.join("index.lock"), "").expect("hold the lock");
        let switch = format!(
            "git -C '{root}' symbolic-ref HEAD refs/heads/other\nrm -f '{git}/index.lock'",
            root = repo.path().display(),
            git = git_dir.display(),
        );
        let fake = wrapper(repo.path(), "add", &switch);
        let error = with_git(fake, || commit_blocking(repo.path(), "Moved", true, None))
            .expect_err("the branch changed");
        assert!(matches!(error, GitActionError::Conflict(_)), "{error:?}");
        assert_eq!(repo.git(&["rev-parse", "refs/heads/other"]), before);
        assert_eq!(repo.git(&["rev-parse", "refs/heads/main"]), before);
    }

    /// A recheck after a held lock that uses up the commit's budget ends the
    /// commit at the budget: each probe gets only what is left, and no write
    /// starts once nothing is (ADR-208).
    #[test]
    fn a_slow_recheck_after_a_held_lock_ends_at_the_budget() {
        let repo = Repo::new();
        repo.write("a.txt", "changed\n");
        let before = repo.head();
        let lock = repo.path().join(".git/index.lock");
        std::fs::write(&lock, "").expect("hold the lock");
        let scratch = tempfile::tempdir().expect("scratch");
        let released = scratch.path().join("released");
        let slowed = scratch.path().join("slowed");
        let adds = scratch.path().join("adds");
        let fake = scratch.path().join("git-wrapper");
        // The holder releases the lock when the first `add` fails; the
        // first probe after that (the recheck) hangs far past the budget.
        executable(
            &fake,
            &format!(
                "#!/bin/sh\ncase \" $* \" in *' --git-path '*|*' symbolic-ref '*)\n\
                 if [ -e '{released}' ] && [ ! -e '{slowed}' ]; then : > '{slowed}'; sleep 10; fi;;\n\
                 esac\ngit \"$@\"\nrc=$?\n[ -n \"$GIT_INDEX_FILE\" ] && exit $rc\ncase \" $* \" in *' add '*) echo add >> '{adds}'\n\
                 if [ $rc -ne 0 ] && [ ! -e '{released}' ]; then : > '{released}'; rm -f '{lock}'; fi;;\n\
                 esac\nexit $rc\n",
                released = released.display(),
                slowed = slowed.display(),
                adds = adds.display(),
                lock = lock.display(),
            ),
        );
        COMMIT_BUDGET.with(|budget| budget.set(Some(Duration::from_secs(3))));
        let started = Instant::now();
        let result = with_git(fake, || {
            commit_blocking(repo.path(), "Slow recheck", true, None)
        });
        let took = started.elapsed();
        COMMIT_BUDGET.with(|budget| budget.set(None));
        let error = result.expect_err("the budget ran out in the recheck");
        assert!(
            slowed.exists(),
            "the recheck ran after the lock was released"
        );
        assert!(error.to_string().contains("timed out"), "{error}");
        assert!(
            took < Duration::from_secs(7),
            "the recheck was capped by what was left of the budget: {took:?}"
        );
        let writes = std::fs::read_to_string(&adds)
            .expect("adds")
            .lines()
            .count();
        assert_eq!(writes, 1, "no write started past the budget");
        assert_eq!(repo.head(), before, "nothing was committed");
    }

    fn push(dir: &Path) -> Result<(), GitActionError> {
        let args = push_args("main", "origin", &"a".repeat(40));
        let args: Vec<_> = args.iter().map(String::as_str).collect();
        push_result(git::run_network_once(dir, &args, Duration::from_secs(20)))
    }

    /// A push whose transfer broke off is not repeated (a rerun would push
    /// whatever the branch names by then and rerun the pre-push hook): rein
    /// says the outcome is uncertain.
    #[test]
    fn a_push_that_lost_its_connection_is_not_repeated() {
        let dir = tempfile::tempdir().expect("dir");
        let fake = fake_git(
            dir.path(),
            100,
            1,
            "error: RPC failed; curl 28 Operation too slow. Less than 1000 bytes/sec transferred the last 30 seconds",
        );
        let error = with_git(fake, || push(dir.path())).expect_err("dropped");
        assert_eq!(calls(dir.path()).len(), 1);
        assert!(
            error.to_string().contains("may or may not have reached"),
            "{error}"
        );
        assert_eq!(
            error.into_proto().code,
            rein_protocol::ProtoErrorCode::DeliveryUnclear
        );
    }

    #[test]
    fn a_local_refusal_is_certain_even_if_the_receiver_also_reports_a_hangup() {
        for refusal in [
            "error: src refspec absent does not match any",
            "The following submodule paths contain changes that can\nnot be found on any remote:\n  sub\nfatal: Aborting.",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let fake = fake_git(
                dir.path(),
                100,
                128,
                &format!("{refusal}\nfatal: the remote end hung up unexpectedly"),
            );
            let error = with_git(fake, || push(dir.path())).unwrap_err();
            assert!(matches!(error, GitActionError::Git(_)), "{error}");
        }
    }

    #[test]
    fn an_ssh_hangup_alone_leaves_one_unconfirmed_push() {
        let dir = tempfile::tempdir().unwrap();
        let fake = fake_git(
            dir.path(),
            100,
            128,
            "fatal: the remote end hung up unexpectedly",
        );
        let error = with_git(fake, || push(dir.path())).unwrap_err();
        assert_eq!(calls(dir.path()).len(), 1);
        assert!(
            error.to_string().contains("may or may not have reached"),
            "{error}"
        );
        assert_eq!(
            error.into_proto().code,
            rein_protocol::ProtoErrorCode::DeliveryUnclear
        );
    }

    /// git's own refusal over a held lock is a Locked error; the same text
    /// from a failing pre-push hook (exit 1) is the push's failure.
    #[test]
    fn a_push_git_refused_over_a_lock_is_reported_as_locked() {
        let held = "fatal: Unable to create '/r/.git/packed-refs.lock': File exists.";
        let dir = tempfile::tempdir().expect("dir");
        let fake = fake_git(dir.path(), 100, 128, held);
        let error = with_git(fake, || push(dir.path())).expect_err("locked");
        assert_eq!(calls(dir.path()).len(), 1);
        assert!(
            matches!(&error, GitActionError::Locked { path, ref_changed: false } if path == "/r/.git/packed-refs.lock"),
            "{error:?}"
        );

        let hook = tempfile::tempdir().expect("dir");
        let fake = fake_git(hook.path(), 100, 1, held);
        let error = with_git(fake, || push(hook.path())).expect_err("hook");
        assert!(!matches!(error, GitActionError::Locked { .. }), "{error:?}");
    }
}

/// A commit's hooks (a test suite, lint-staged) and `git add`'s clean filters
/// are not raced against a three-minute deadline any more: only the long-write
/// leak guard bounds them (ADR-208, t3code #23802).
#[test]
fn staging_and_committing_are_bounded_only_by_the_leak_guard() {
    assert_eq!(COMMIT_TIMEOUT, crate::process_tree::LONG_WRITE_CEILING);
}

/// Installs an executable hook `name` with `body`.
#[cfg(unix)]
fn install_hook(repo: &Repo, name: &str, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let hooks = repo.path().join(".git/hooks");
    std::fs::create_dir_all(&hooks).expect("hooks dir");
    let hook = hooks.join(name);
    std::fs::write(&hook, format!("#!/bin/sh\n{body}\n")).expect("hook");
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

/// Staging and committing share one budget (ADR-208): a clean filter and a
/// pre-commit hook that each fit the budget alone, but not together, end
/// the request at the budget instead of each getting its own, so the app's
/// wait is never outlived by a commit that lands later.
#[cfg(unix)]
#[test]
fn staging_and_committing_share_one_budget() {
    let repo = Repo::new();
    repo.git(&["config", "filter.slow.clean", "sleep 1; cat"]);
    std::fs::write(repo.path().join(".gitattributes"), "*.txt filter=slow\n").expect("attrs");
    install_hook(&repo, "pre-commit", "sleep 2");
    repo.write("a.txt", "changed\n");
    let head = repo.head();

    COMMIT_BUDGET.with(|budget| budget.set(Some(Duration::from_millis(2500))));
    let started = std::time::Instant::now();
    let error = commit_blocking(repo.path(), "Too slow together", true, None)
        .expect_err("the shared budget ran out");
    let took = started.elapsed();
    COMMIT_BUDGET.with(|budget| budget.set(None));
    assert!(error.to_string().contains("timed out"), "{error}");
    assert!(
        took < Duration::from_millis(5000),
        "bounded by the one budget (plus the stop grace), not one per step: {took:?}"
    );
    assert_eq!(repo.head(), head, "nothing was committed");

    // The same work inside a budget that fits both steps lands.
    COMMIT_BUDGET.with(|budget| budget.set(Some(Duration::from_secs(20))));
    let done = commit_blocking(repo.path(), "Fits together", true, None);
    COMMIT_BUDGET.with(|budget| budget.set(None));
    done.expect("commit");
    assert_ne!(repo.head(), head);
}

#[cfg(unix)]
#[test]
fn a_commit_is_reported_when_post_commit_runs_out_the_clock() {
    let repo = Repo::new();
    install_hook(&repo, "post-commit", "sleep 60");
    repo.write("a.txt", "after\n");
    let parent = repo.head();
    COMMIT_BUDGET.with(|budget| budget.set(Some(Duration::from_secs(3))));
    let result = commit_blocking(repo.path(), "Recorded", true, None);
    COMMIT_BUDGET.with(|budget| budget.set(None));
    let made = result.expect("git recorded this commit before starting the hook");
    assert_ne!(made.commit, parent);
    assert_eq!(made.commit, repo.head());
    assert_eq!(made.subject, "Recorded");
    assert_eq!(made.status.staged.count, 0);
}

/// A post-commit hook that leaves a process holding git's output (a
/// watcher started with `&`) does not turn a commit that landed into a
/// timeout: the result comes back after the short output wait, with the
/// new commit (ADR-208).
#[cfg(unix)]
#[test]
fn a_commit_whose_hook_leaves_a_process_holding_the_output_still_succeeds() {
    let repo = Repo::new();
    let marker = repo.path().join(".git/helper.pid");
    install_hook(
        &repo,
        "post-commit",
        &format!("sleep 60 & echo $! > '{}'", marker.display()),
    );
    repo.write("a.txt", "changed\n");
    repo.git(&["add", "a.txt"]);
    let head = repo.head();
    crate::process_tree::OUTPUT_WAIT.with(|wait| wait.set(Some(Duration::from_millis(500))));
    let started = std::time::Instant::now();
    let result = commit_blocking(repo.path(), "With a watcher", false, None);
    let took = started.elapsed();
    crate::process_tree::OUTPUT_WAIT.with(|wait| wait.set(None));
    if let Some(pid) = std::fs::read_to_string(&marker)
        .ok()
        .and_then(|text| text.trim().parse::<libc::pid_t>().ok())
    {
        // SAFETY: the helper this test's hook started.
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
    let result = result.expect("the commit landed");
    assert_eq!(result.subject, "With a watcher");
    assert_ne!(repo.head(), head);
    assert!(
        took < Duration::from_secs(10),
        "the output wait, not the budget: {took:?}"
    );
}

/// Gives `name` an old mtime without changing its content, as a formatter
/// no-op, a stash and pop, or a branch switch and back would.
fn touch(repo: &Repo, name: &str) {
    let file = std::fs::File::options()
        .write(true)
        .open(repo.path().join(name))
        .expect("open");
    file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000))
        .expect("set mtime");
}

/// The checkout's index file: its bytes and its identity on disk.
fn index_state(repo: &Repo) -> (Vec<u8>, Option<std::time::SystemTime>, Option<u64>) {
    let index = repo.path().join(".git/index");
    let meta = std::fs::metadata(&index).expect("index");
    #[cfg(unix)]
    let inode = Some(std::os::unix::fs::MetadataExt::ino(&meta));
    #[cfg(not(unix))]
    let inode = None;
    (
        std::fs::read(&index).expect("read index"),
        meta.modified().ok(),
        inode,
    )
}

/// Porcelain `git diff` saves its stat refresh to the index under
/// `index.lock` even with `GIT_OPTIONAL_LOCKS=0`, so a status read beside an
/// agent's `git add` made that git fail on the lock (ADR-207, t3code #35770).
/// No read of the working tree may write the checkout's index.
#[test]
fn status_and_commit_input_reads_never_write_the_index() {
    let repo = Repo::new();
    touch(&repo, "a.txt");
    repo.write("b.txt", "unstaged\n");
    // The refresh a read makes is swapped in at most every few seconds; hold
    // it off so only the read itself is watched.
    git::hold_swaps(repo.path());
    let before = index_state(&repo);

    let status = status_blocking(repo.path()).expect("status");
    assert_eq!(status.unstaged.paths, vec!["b.txt".to_owned()]);
    assert_eq!(
        index_state(&repo),
        before,
        "the status read wrote the index"
    );

    let changes = commit_changes_blocking(repo.path(), true, None).expect("changes");
    let paths: Vec<_> = changes.iter().map(|(_, path)| path.as_str()).collect();
    assert_eq!(paths, ["b.txt"]);
    let input = commit_input_blocking(repo.path(), true, None).expect("input");
    assert!(input.diff.contains("unstaged"), "{}", input.diff);
    assert!(!input.diff.contains("a.txt"), "{}", input.diff);
    let named = commit_input_blocking(
        repo.path(),
        false,
        Some(&["a.txt".to_owned(), "b.txt".to_owned()]),
    );
    assert!(named.expect("named input").diff.contains("b.txt"));
    assert_eq!(
        index_state(&repo),
        before,
        "a commit input read wrote the index"
    );
}

/// Another git holding `index.lock` (an agent's `git add`) neither fails
/// the read nor loses its lock.
///
/// A regression guard: it passes before ADR-207 too, because porcelain
/// `git diff` silently skips its optional index write while the lock is
/// held. The swap's own guard is tested in `index_refresh`
/// (`a_held_lock_is_left_alone_and_the_read_still_works`).
#[test]
fn a_held_index_lock_does_not_fail_a_status_read() {
    let repo = Repo::new();
    touch(&repo, "a.txt");
    repo.write("b.txt", "unstaged\n");
    repo.write("new.txt", "untracked\n");
    let lock = repo.path().join(".git/index.lock");
    std::fs::write(&lock, "held").expect("lock");
    let before = index_state(&repo);

    let status = status_blocking(repo.path()).expect("status");
    assert_eq!(status.unstaged.paths, vec!["b.txt".to_owned()]);
    assert_eq!(status.untracked.paths, vec!["new.txt".to_owned()]);
    assert_eq!(std::fs::read_to_string(&lock).expect("lock"), "held");
    assert_eq!(index_state(&repo), before);
}

/// The plumbing reads answer what porcelain `git diff` answered: touched but
/// unchanged files, a CRLF checkout of an LF blob, deletions, an
/// intent-to-add file and a subfolder workspace.
#[test]
fn working_tree_reads_match_porcelain_diff() {
    let repo = Repo::new();
    repo.write(".gitattributes", "*.txt text=auto\n");
    repo.write("crlf.txt", "one\ntwo\n");
    repo.write("sub/c.txt", "c\n");
    repo.write("sub/d.txt", "d\n");
    repo.git(&["add", "."]);
    repo.git(&["commit", "-m", "More files"]);
    touch(&repo, "a.txt");
    touch(&repo, "sub/d.txt");
    repo.write("crlf.txt", "one\r\ntwo\r\n");
    touch(&repo, "crlf.txt");
    repo.write("b.txt", "changed\n");
    repo.write("sub/c.txt", "changed\n");
    std::fs::remove_file(repo.path().join("sub/d.txt")).expect("remove");
    repo.write("sub/new.txt", "new\n");
    repo.git(&["add", "-N", "sub/new.txt"]);
    git::hold_swaps(repo.path());

    for workspace in [repo.path().to_path_buf(), repo.path().join("sub")] {
        let unstaged = status_blocking(&workspace).expect("status").unstaged.paths;
        let changes: Vec<String> = commit_changes_blocking(&workspace, true, None)
            .expect("changes")
            .into_iter()
            .map(|(_, path)| path)
            .collect();
        // Porcelain last: it rewrites the index.
        let porcelain = |args: &[&str]| {
            let output = Command::new("git")
                .arg("-C")
                .arg(&workspace)
                .args(args)
                .output()
                .expect("git");
            assert!(output.status.success());
            name_status_changes(output.stdout, false).paths
        };
        let mut want_changes = porcelain(&[
            "diff",
            "HEAD",
            "--name-status",
            "-z",
            "--no-renames",
            "--relative",
        ]);
        want_changes.extend(nul_paths(
            Command::new("git")
                .arg("-C")
                .arg(&workspace)
                .args(["ls-files", "--others", "--exclude-standard", "-z"])
                .output()
                .expect("git")
                .stdout,
        ));
        assert_eq!(
            unstaged,
            porcelain(&["diff", "--relative", "--name-status", "-z"]),
            "{}",
            workspace.display()
        );
        assert_eq!(changes, want_changes, "{}", workspace.display());
        assert!(
            !unstaged
                .iter()
                .any(|path| path.ends_with("a.txt") || path.contains("crlf"))
        );
    }
}

/// A nested repository committed as a gitlink, then moved on by one commit,
/// so the work tree's submodule differs from the index's.
fn add_moved_gitlink(repo: &Repo) {
    let nested = repo.path().join("nested");
    std::fs::create_dir(&nested).expect("nested");
    let nested_git = |args: &[&str]| {
        let output = Command::new("git")
            .arg("-C")
            .arg(&nested)
            .args(args)
            .output()
            .expect("git");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    nested_git(&["init", "-q"]);
    nested_git(&["config", "user.name", "rein test"]);
    nested_git(&["config", "user.email", "test@example.invalid"]);
    nested_git(&["config", "commit.gpgsign", "false"]);
    std::fs::write(nested.join("n.txt"), "one\n").expect("write");
    nested_git(&["add", "n.txt"]);
    nested_git(&["commit", "-qm", "one"]);
    repo.git(&["add", "nested"]);
    repo.git(&["commit", "-m", "Add a gitlink"]);
    std::fs::write(nested.join("n.txt"), "two\n").expect("write");
    nested_git(&["commit", "-qam", "two"]);
}

/// A moved file remains one rename. A pointer a commit would include
/// must remain visible even if porcelain hides the whole submodule.
#[test]
fn working_tree_reads_follow_renames_and_always_show_moved_gitlinks() {
    let repo = Repo::new();
    let body: String = (0..20).map(|n| format!("line {n}\n")).collect();
    repo.write("long.txt", &body);
    repo.git(&["add", "long.txt"]);
    repo.git(&["commit", "-m", "A long file"]);
    add_moved_gitlink(&repo);
    std::fs::rename(repo.path().join("long.txt"), repo.path().join("moved.txt")).expect("move");
    repo.git(&["add", "-N", "moved.txt"]);
    git::hold_swaps(repo.path());
    let porcelain = |args: &[&str]| name_status_changes(repo.try_git(args).stdout, false).paths;
    let unstaged = || status_blocking(repo.path()).expect("status").unstaged.paths;

    let default = unstaged();
    assert_eq!(
        default,
        porcelain(&[
            "diff",
            "--ignore-submodules=dirty",
            "--relative",
            "--name-status",
            "-z"
        ])
    );
    assert_eq!(default, ["moved.txt", "nested"]);

    repo.git(&["config", "diff.ignoreSubmodules", "all"]);
    let ignored = unstaged();
    assert_eq!(
        ignored,
        porcelain(&[
            "diff",
            "--ignore-submodules=dirty",
            "--relative",
            "--name-status",
            "-z"
        ])
    );
    assert_eq!(ignored, ["moved.txt", "nested"]);
    let changes: Vec<String> = commit_changes_blocking(repo.path(), true, None)
        .expect("changes")
        .into_iter()
        .map(|(_, path)| path)
        .collect();
    assert_eq!(
        changes,
        porcelain(&[
            "diff",
            "HEAD",
            "--ignore-submodules=dirty",
            "--name-status",
            "-z",
            "--no-renames",
            "--relative"
        ])
    );
    assert!(changes.contains(&"nested".to_owned()), "{changes:?}");
    let input = commit_input_blocking(repo.path(), true, None).expect("input");
    assert!(input.diff.contains("nested"), "{}", input.diff);
    assert!(input.diff.contains("Subproject"), "{}", input.diff);

    repo.git(&["config", "diff.renames", "false"]);
    let unpaired = unstaged();
    assert_eq!(
        unpaired,
        porcelain(&[
            "diff",
            "--ignore-submodules=dirty",
            "--relative",
            "--name-status",
            "-z"
        ])
    );
    assert_eq!(unpaired, ["long.txt", "moved.txt", "nested"]);
}

/// A status with nothing but the working tree: `git status --porcelain`.
fn porcelain(repo: &Repo) -> String {
    let output = repo.try_git(&["status", "--porcelain"]);
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Leaves `a.txt` conflicted by a stash pop, which starts no operation.
fn stash_pop_conflict(repo: &Repo) {
    repo.write("a.txt", "stashed\n");
    repo.git(&["stash"]);
    repo.write("a.txt", "committed\n");
    repo.git(&["commit", "-am", "Meanwhile"]);
    assert!(!repo.try_git(&["stash", "pop"]).status.success());
    assert!(repo.read("a.txt").contains("<<<<<<<"));
}

/// `git add` marks a conflicted file resolved whatever it holds, so a
/// conflict that leaves no operation in progress would be committed with its
/// markers (t3code #35132).
#[test]
fn a_file_with_conflict_markers_is_never_committed() {
    let repo = Repo::new();
    stash_pop_conflict(&repo);
    let head = repo.head();
    let unmerged = repo.git(&["ls-files", "-u"]);
    assert_eq!(
        status_blocking(repo.path()).expect("status").operation,
        None,
        "a stash pop is no operation"
    );

    for paths in [None, Some(vec!["a.txt".to_owned()])] {
        let error = commit_blocking(repo.path(), "Oops", true, paths.as_deref())
            .expect_err("the markers are refused");
        assert!(
            matches!(&error, GitActionError::Conflict(message) if message.contains("a.txt")),
            "{error:?}"
        );
        assert_eq!(repo.head(), head, "nothing was committed");
        assert_eq!(repo.git(&["ls-files", "-u"]), unmerged, "still unmerged");
    }

    repo.write("a.txt", "resolved\n=======\nunderlined\n");
    commit_blocking(repo.path(), "Resolved", true, None).expect("no markers left");
    assert_eq!(
        repo.git(&["show", "HEAD:a.txt"]),
        "resolved\n=======\nunderlined"
    );
}

#[test]
fn a_squash_merge_conflict_is_refused_for_named_paths_too() {
    let repo = Repo::new();
    repo.git(&["switch", "-c", "feature"]);
    repo.write("a.txt", "feature\n");
    repo.git(&["commit", "-am", "Feature"]);
    repo.git(&["switch", "main"]);
    repo.write("a.txt", "main\n");
    repo.git(&["commit", "-am", "Main"]);
    assert!(
        !repo
            .try_git(&["merge", "--squash", "feature"])
            .status
            .success()
    );
    let head = repo.head();
    let error = commit_blocking(repo.path(), "Squash", false, Some(&["a.txt".to_owned()]))
        .expect_err("conflict");
    assert!(matches!(error, GitActionError::Conflict(_)), "{error:?}");
    assert_eq!(repo.head(), head);
}

#[test]
fn conflict_markers_need_both_ends_at_the_start_of_a_line() {
    let marked = |text: &str| has_conflict_markers(text.as_bytes()).expect("read");
    assert!(marked("<<<<<<< ours\na\n=======\nb\n>>>>>>> theirs\n"));
    assert!(marked("<<<<<<<\r\na\r\n=======\r\nb\r\n>>>>>>>\r\n"));
    assert!(marked("<<<<<<<<<< ours\nb\n>>>>>>>>>> theirs"));
    assert!(!marked("Heading\n=======\n"));
    assert!(!marked("<<<<<<< ours\nno end\n"));
    assert!(!marked("  <<<<<<< ours\n  >>>>>>> theirs\n"));
    assert!(!marked("<<<<<<<x\n>>>>>>>x\n"));
    assert!(!marked("<<<<<< a\n>>>>>> b\n"));
    assert!(!marked(""));
    // A marker split across two reads of the file.
    let mut long = "x".repeat(64 * 1024 - 4);
    long.push_str("\n<<<<<<< ours\n>>>>>>> theirs\n");
    assert!(marked(&long));
}

/// A revert that stopped on a conflict is refused like a merge; one that was
/// asked not to commit is waiting for exactly this commit.
#[test]
fn a_stopped_revert_is_refused_and_a_prepared_one_commits() {
    let repo = Repo::new();
    repo.write("a.txt", "second\n");
    repo.git(&["commit", "-am", "Second"]);
    repo.write("a.txt", "third\n");
    repo.git(&["commit", "-am", "Third"]);

    assert!(!repo.try_git(&["revert", "HEAD~1"]).status.success());
    assert!(
        network_guard(repo.path(), "pushing")
            .unwrap_err()
            .to_string()
            .contains("a revert is in progress")
    );
    let error = commit_blocking(repo.path(), "Revert", true, None).expect_err("reverting");
    assert!(
        error.to_string().contains("a revert is in progress"),
        "{error}"
    );
    repo.git(&["revert", "--abort"]);

    repo.git(&["revert", "--no-commit", "HEAD"]);
    network_guard(repo.path(), "pushing").expect("prepared revert");
    commit_blocking(repo.path(), "Take it back", true, None).expect("commit");
    assert_eq!(repo.git(&["show", "HEAD:a.txt"]), "second");
}

/// A hook that rejects the commit leaves the index as the person had it:
/// hunks chosen with `git add -p` stay chosen and untracked files stay
/// untracked (t3code #48959).
#[cfg(unix)]
#[test]
fn a_rejected_commit_puts_the_index_back() {
    let repo = Repo::new();
    repo.write("a.txt", "one\nstaged\n");
    repo.git(&["add", "a.txt"]);
    repo.write("a.txt", "one\nstaged\nnot staged\n");
    repo.write("scratch.txt", "notes\n");
    let before = porcelain(&repo);
    let head = repo.head();
    install_hook(&repo, "pre-commit", "echo lint failed >&2; exit 1");

    for paths in [None, Some(vec!["a.txt".to_owned()])] {
        let error = commit_blocking(repo.path(), "Rejected", true, paths.as_deref())
            .expect_err("the hook rejects it");
        assert!(error.to_string().contains("lint failed"), "{error}");
        assert_eq!(porcelain(&repo), before);
        assert_eq!(repo.git(&["show", ":a.txt"]), "one\nstaged");
        assert_eq!(repo.head(), head);
    }
    let left: Vec<_> = std::fs::read_dir(repo.path().join(".git"))
        .expect("git dir")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("index"))
        .collect();
    assert_eq!(left, ["index"], "no lock and no private copy is left");

    // Without the hook the same commit takes everything.
    std::fs::remove_file(repo.path().join(".git/hooks/pre-commit")).expect("remove the hook");
    commit_blocking(repo.path(), "Accepted", true, None).expect("commit");
    assert_eq!(porcelain(&repo), "");
}

#[test]
fn a_signing_failure_without_hooks_restores_the_original_staging() {
    let repo = Repo::new();
    repo.write("a.txt", "partial\n");
    repo.git(&["add", "a.txt"]);
    repo.write("a.txt", "whole\n");
    repo.write("new.txt", "new\n");
    repo.git(&["config", "commit.gpgsign", "true"]);
    repo.git(&["config", "gpg.format", "openpgp"]);
    repo.git(&["config", "gpg.program", "rein-missing-signer"]);
    let start = git::spawns_under(repo.path());
    let head = repo.head();
    commit_blocking(repo.path(), "Unsigned", true, None).unwrap_err();
    let commands = git::invocations(repo.path());
    assert!(
        commands[start..]
            .iter()
            .any(|line| line.contains("\0commit\0") && !line.contains("--dry-run"))
    );
    assert_eq!(repo.head(), head);
    assert_eq!(repo.git(&["show", ":a.txt"]), "partial");
    assert_eq!(repo.git(&["ls-files", "new.txt"]), "");
}

#[cfg(unix)]
#[test]
fn rollback_covers_every_batch_and_keeps_files_staged_by_a_one_time_hook() {
    for hook in [false, true] {
        let repo = Repo::new();
        let limit = Duration::from_secs(30);
        repo.write("a.txt", "first\n");
        repo.write("b.txt", "second\n");
        if hook {
            install_hook(
                &repo,
                "post-index-change",
                "rm .git/hooks/post-index-change; echo extra > extra; git add extra",
            );
        }
        let mut backup = git::IndexBackup::take(repo.path(), limit).unwrap();
        for file in ["a.txt", "b.txt"] {
            let args = ["add", file];
            backup.prepare_add(repo.path(), &args, None, limit);
            assert!(backup.unchanged());
            repo.git(&args);
            backup.staged();
        }
        assert_eq!(repo.git(&["show", ":a.txt"]), "first");
        assert_eq!(repo.git(&["show", ":b.txt"]), "second");
        let result = backup.restore(repo.path(), limit, || true);
        if hook {
            assert_eq!(result, git::Restore::Partial);
            assert_eq!(repo.git(&["show", ":extra"]), "extra");
        } else {
            assert_eq!(result, git::Restore::Restored);
        }
        assert_eq!(repo.git(&["show", ":a.txt"]), "one");
        assert_eq!(repo.git(&["show", ":b.txt"]), "two");
    }
}

/// Another git can stage files between rein's copy of the index and its own
/// `add`: undoing the `add` keeps them.
#[test]
fn staging_that_lands_before_reins_own_is_kept() {
    let repo = Repo::new();
    let limit = Duration::from_secs(30);
    let mut backup = git::IndexBackup::take(repo.path(), limit).expect("backup");
    repo.write("agent.txt", "staged meanwhile\n");
    repo.git(&["add", "agent.txt"]);
    let before = {
        repo.write("a.txt", "changed\n");
        porcelain(&repo)
    };

    backup.before_add();
    backup.preview_add(repo.path(), &["add", "-A"], None, limit);
    repo.git(&["add", "-A"]);
    backup.staged();
    assert_ne!(porcelain(&repo), before);
    assert_eq!(
        backup.restore(repo.path(), limit, || true),
        git::Restore::Restored
    );
    assert_eq!(porcelain(&repo), before);

    // Between two of rein's runs it can no longer be told apart.
    let mut backup = git::IndexBackup::take(repo.path(), limit).expect("backup");
    backup.before_add();
    backup.preview_add(repo.path(), &["add", "a.txt"], None, limit);
    repo.git(&["add", "a.txt"]);
    backup.staged();
    repo.write("later.txt", "staged meanwhile\n");
    repo.git(&["add", "later.txt"]);
    backup.before_add();
    assert_eq!(
        backup.restore(repo.path(), limit, || true),
        git::Restore::Changed
    );
}

#[cfg(unix)]
#[test]
fn a_hook_replacing_a_staged_empty_file_with_intent_to_add_keeps_its_intent() {
    let repo = Repo::new();
    repo.write("new", "");
    install_hook(
        &repo,
        "pre-commit",
        "git rm -q --cached new && git add -N new; exit 1",
    );
    commit_blocking(repo.path(), "Rejected", true, None).unwrap_err();
    assert_eq!(repo.git(&["ls-files", "new"]), "new");
    assert_eq!(
        repo.git(&[
            "diff",
            "--cached",
            "--ita-invisible-in-index",
            "--name-only"
        ]),
        ""
    );
    assert_eq!(repo.git(&["diff", "--name-only"]), "new");
}

#[cfg(unix)]
#[test]
fn staged_only_rejection_offers_the_empty_blob_a_hook_replaced_with_intent_to_add() {
    let repo = Repo::new();
    let backups = tempfile::tempdir().unwrap();
    repo.write("empty", "");
    repo.git(&["add", "empty"]);
    install_hook(
        &repo,
        "pre-commit",
        "git rm -q --cached empty && git add -N empty; exit 1",
    );
    let error = commit_pinned(
        repo.path(),
        "Rejected",
        false,
        None,
        None,
        None,
        Some(backups.path()),
    )
    .unwrap_err();
    assert_eq!(repo.git(&["diff", "--name-only"]), "empty");
    assert!(error.to_string().contains("GIT_INDEX_FILE="), "{error}");
}

#[cfg(unix)]
#[test]
fn a_rejected_commit_that_resets_head_keeps_the_original_partial_staging() {
    for include_unstaged in [true, false] {
        let repo = Repo::new();
        let backups = tempfile::tempdir().unwrap();
        let initial = repo.head();
        repo.write("b.txt", "another commit\n");
        repo.git(&["commit", "-am", "Second"]);
        let original = repo.head();
        repo.write("a.txt", "partial\n");
        repo.git(&["add", "a.txt"]);
        repo.write("a.txt", "whole\n");
        install_hook(
            &repo,
            "pre-commit",
            "git reset --mixed HEAD^ || exit 2; exit 1",
        );
        let error = commit_pinned(
            repo.path(),
            "Rejected",
            include_unstaged,
            None,
            None,
            None,
            Some(backups.path()),
        )
        .unwrap_err();
        assert_eq!(repo.head(), initial);
        assert_eq!(repo.git(&["diff", "--cached", "--name-only"]), "");
        assert_original_staging(&repo, &error, "partial\n");
        assert!(
            error
                .to_string()
                .contains(&format!("git diff --cached {original} --"))
        );
    }
}

#[cfg(unix)]
#[test]
fn recovery_for_an_unborn_branch_compares_with_the_empty_tree() {
    let repo = Repo::new();
    repo.git(&["switch", "--orphan", "new"]);
    repo.write("a.txt", "first\n");
    repo.git(&["add", "a.txt"]);
    let backups = tempfile::tempdir().unwrap();
    install_hook(&repo, "pre-commit", "git rm -q --cached a.txt; exit 1");
    let error = commit_pinned(
        repo.path(),
        "First",
        false,
        None,
        None,
        None,
        Some(backups.path()),
    )
    .unwrap_err();
    let empty = empty_tree(repo.path()).unwrap();
    assert!(
        error
            .to_string()
            .contains(&format!("git diff --cached {empty} --"))
    );
}

#[cfg(unix)]
fn assert_original_staging(repo: &Repo, error: &GitActionError, expected: &str) {
    let message = error.to_string();
    let file = message
        .split_once("GIT_INDEX_FILE='")
        .unwrap()
        .1
        .split_once("' git diff --cached")
        .unwrap()
        .0;
    let original = Command::new("git")
        .current_dir(repo.path())
        .env("GIT_INDEX_FILE", file)
        .args(["show", ":a.txt"])
        .output()
        .unwrap();
    assert!(original.status.success());
    assert_eq!(original.stdout, expected.as_bytes());
}

#[cfg(unix)]
#[test]
fn a_filtered_rejected_commit_keeps_the_original_partial_staging_for_inspection() {
    let repo = Repo::new();
    let backups = tempfile::tempdir().unwrap();
    repo.write("a.txt", "partial\n");
    repo.git(&["add", "a.txt"]);
    repo.write("a.txt", "whole\n");
    repo.write(".gitattributes", "*.large filter=count\n");
    repo.git(&["config", "filter.count.clean", "cat"]);
    repo.write("new.large", "payload\n");
    install_hook(&repo, "pre-commit", "exit 1");
    let error = commit_pinned(
        repo.path(),
        "Rejected",
        true,
        None,
        None,
        None,
        Some(backups.path()),
    )
    .unwrap_err();
    assert_original_staging(&repo, &error, "partial\n");
    assert_eq!(repo.git(&["show", ":a.txt"]), "whole");
}

#[cfg(unix)]
#[test]
fn predicting_an_add_never_repeats_a_clean_filter() {
    let repo = Repo::new();
    repo.write(".gitattributes", "*.large filter=count\n");
    repo.git(&[
        "config",
        "filter.count.clean",
        "echo hit >> .git/count; cat",
    ]);
    repo.write("new.large", "only once\n");
    let limit = Duration::from_secs(10);
    let mut backup = git::IndexBackup::take(repo.path(), limit).unwrap();
    let args = ["add", "-A", "--", "."];
    backup.before_add();
    backup.preview_add(repo.path(), &args, None, limit);
    assert!(!repo.path().join(".git/count").exists());
    repo.git(&args);
    backup.staged();
    assert_eq!(
        backup.restore(repo.path(), limit, || true),
        git::Restore::Changed
    );
    assert_eq!(repo.read(".git/count"), "hit\n");
    assert_eq!(repo.git(&["show", ":new.large"]), "only once");
}

#[cfg(unix)]
#[test]
fn rejected_commit_restores_only_explained_staging() {
    // A was partially staged by the person, then fully staged by rein.
    // The two hooks can amend that path or stage other paths.
    for (during_add, before_commit, a, b, c) in [
        ("", "", "partial", "two", false),
        ("b.txt", "", "partial", "post", false),
        ("b.txt", "c.txt", "partial", "post", true),
        ("a.txt", "c.txt", "post", "two", true),
        ("b.txt", "a.txt", "pre", "post", false),
        ("b.txt", "b.txt", "partial", "pre", false),
    ] {
        let repo = Repo::new();
        repo.write("a.txt", "partial\n");
        repo.git(&["add", "a.txt"]);
        repo.write("a.txt", "all\n");
        if !during_add.is_empty() {
            install_hook(
                &repo,
                "post-index-change",
                &format!(
                    "if mkdir .git/once 2>/dev/null; then echo post > {during_add}; git add {during_add}; fi"
                ),
            );
        }
        let change = if before_commit.is_empty() {
            String::new()
        } else {
            format!("echo pre > {before_commit}; git add {before_commit};")
        };
        install_hook(
            &repo,
            "pre-commit",
            &format!("{change} echo refused >&2; exit 1"),
        );
        let error = commit_blocking(repo.path(), "Rejected", true, None).unwrap_err();
        assert!(error.to_string().contains("refused"), "{error}");
        assert_eq!(repo.git(&["show", ":a.txt"]), a);
        assert_eq!(repo.git(&["show", ":b.txt"]), b);
        assert_eq!(repo.try_git(&["show", ":c.txt"]).status.success(), c);
    }
}

/// What a hook staged itself is not rein's to undo.
#[cfg(unix)]
#[test]
fn a_rejected_commit_keeps_what_the_hook_staged() {
    let repo = Repo::new();
    repo.write("a.txt", "changed\n");
    repo.write("generated.txt", "untracked\n");
    repo.git(&["add", "a.txt"]);
    repo.write("a.txt", "newer work\n");
    install_hook(
        &repo,
        "pre-commit",
        "echo more >> b.txt; git add b.txt; exit 1",
    );
    let error = commit_blocking(repo.path(), "Rejected", true, None).expect_err("rejected");
    assert!(error.to_string().contains("are still staged"), "{error}");
    assert_eq!(repo.git(&["show", ":b.txt"]), "two\nmore");
    assert_eq!(repo.git(&["show", ":a.txt"]), "changed");
    assert!(porcelain(&repo).contains("?? generated.txt"));
    assert_eq!(
        std::fs::read_to_string(repo.path().join("a.txt")).unwrap(),
        "newer work\n"
    );
}

#[cfg(unix)]
#[test]
fn rollback_preserves_newer_staging_on_the_same_path_and_restores_a_deleted_sibling() {
    let repo = Repo::new();
    std::fs::create_dir(repo.path().join("nested")).unwrap();
    repo.write("nested/a", "base\n");
    repo.write("nested/gone", "base\n");
    repo.git(&["add", "nested"]);
    repo.git(&["commit", "-m", "nested"]);
    repo.write("nested/gone", "partial\n");
    repo.git(&["add", "nested/gone"]);
    std::fs::remove_file(repo.path().join("nested/gone")).unwrap();
    repo.write("nested/a", "ours\n");
    install_hook(
        &repo,
        "pre-commit",
        "echo hook > nested/a; git add nested/a; exit 1",
    );
    commit_blocking(&repo.path().join("nested"), "Rejected", true, None).unwrap_err();
    assert_eq!(repo.git(&["show", ":nested/a"]), "hook");
    assert_eq!(repo.git(&["show", ":nested/gone"]), "partial");
    assert!(!repo.path().join("nested/gone").exists());
}

#[test]
fn rollback_rechecks_the_checkout_after_taking_the_lock() {
    let repo = Repo::new();
    let limit = Duration::from_secs(30);
    let mut backup = git::IndexBackup::take(repo.path(), limit).unwrap();
    repo.write("a.txt", "staged\n");
    backup.before_add();
    backup.preview_add(repo.path(), &["add", "a.txt"], None, limit);
    repo.git(&["add", "a.txt"]);
    backup.staged();
    assert_eq!(
        backup.restore(repo.path(), limit, || {
            assert!(repo.path().join(".git/index.lock").exists());
            false
        }),
        git::Restore::Changed
    );
    assert_eq!(repo.git(&["show", ":a.txt"]), "staged");
}

/// The branch moved while a hook ran, so the index is left alone, and the
/// error says what that leaves behind.
#[cfg(unix)]
#[test]
fn a_rejected_commit_on_a_moved_branch_says_what_is_still_staged() {
    let moves = [
        "git symbolic-ref HEAD refs/heads/other",
        "git update-ref HEAD $(git commit-tree HEAD^{tree} -p HEAD -m moved)",
    ];
    for moved in moves {
        for paths in [None, Some(vec!["new.txt".to_owned()])] {
            let repo = Repo::new();
            repo.git(&["branch", "other"]);
            repo.write("new.txt", "staged by rein\n");
            install_hook(&repo, "pre-commit", &format!("{moved}; exit 1"));
            let error = commit_blocking(repo.path(), "Rejected", true, paths.as_deref())
                .expect_err("rejected");
            assert!(error.to_string().contains("are still staged"), "{error}");
            assert_eq!(porcelain(&repo), "A  new.txt\n", "{moved}");
        }
    }
    // Nothing of rein's is left where the hook committed it itself. What the
    // person staged on the side is not rein's to report.
    let repo = Repo::new();
    repo.write("b.txt", "staged by the person\n");
    repo.git(&["add", "b.txt"]);
    let mut backup = git::IndexBackup::take(repo.path(), Duration::from_secs(30)).expect("backup");
    backup.before_add();
    repo.write("new.txt", "staged by rein\n");
    repo.git(&["add", "new.txt"]);
    backup.staged();
    let staged = || backup.still_staged(repo.path(), Duration::from_secs(30));
    assert_eq!(staged(), Some(true));
    repo.git(&["commit", "-m", "Landed", "--only", "new.txt"]);
    assert_eq!(porcelain(&repo), "M  b.txt\n");
    assert_eq!(staged(), Some(false));
}

/// A git wrapper that runs `git` and then fails every `word` command.
#[cfg(unix)]
fn failing_after(dir: &Path, word: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let fake = dir.join("git-wrapper");
    std::fs::write(
        &fake,
        format!(
            "#!/bin/sh\ngit \"$@\"\nrc=$?\n\
             case \" $* \" in *' --dry-run '*) ;; *' {word} '*) echo cut short >&2; exit 1;; esac\n\
             exit $rc\n"
        ),
    )
    .expect("wrapper");
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    fake
}

/// A commit that landed and still reported a failure left nothing staged.
#[cfg(unix)]
#[test]
fn a_commit_that_landed_all_the_same_reports_no_staging() {
    use crate::worktrees::git::network_unix_tests::with_git;
    let repo = Repo::new();
    let head = repo.head();
    repo.write("new.txt", "staged by rein\n");
    let scratch = tempfile::tempdir().expect("scratch");
    let error = with_git(failing_after(scratch.path(), "commit"), || {
        commit_blocking(repo.path(), "Landed", true, None)
    })
    .expect_err("git reported a failure");
    assert_ne!(repo.head(), head);
    assert_eq!(porcelain(&repo), "");
    assert!(!error.to_string().contains("staged"), "{error}");
}

/// `git add` can fail and keep what it staged so far (`add.ignoreErrors`).
#[cfg(unix)]
#[test]
fn a_failed_add_that_staged_files_says_so() {
    use crate::worktrees::git::network_unix_tests::with_git;
    let repo = Repo::new();
    repo.write("new.txt", "staged by rein\n");
    let scratch = tempfile::tempdir().expect("scratch");
    let error = with_git(failing_after(scratch.path(), "add"), || {
        commit_blocking(repo.path(), "Rejected", true, None)
    })
    .expect_err("the add failed");
    assert_eq!(porcelain(&repo), "A  new.txt\n");
    assert!(error.to_string().contains("may still be staged"), "{error}");
}

#[cfg(unix)]
#[test]
fn a_rejected_first_commit_leaves_no_index() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = Repo { dir };
    repo.git(&["init", "-b", "main"]);
    repo.git(&["config", "user.name", "rein test"]);
    repo.git(&["config", "user.email", "test@example.invalid"]);
    repo.write("a.txt", "one\n");
    install_hook(&repo, "pre-commit", "exit 1");
    commit_blocking(repo.path(), "First", true, None).expect_err("the hook rejects it");
    assert_eq!(porcelain(&repo), "?? a.txt\n");
    assert!(!repo.path().join(".git/index").exists());
}

/// A staged deletion and the old name of a staged rename are in neither the
/// index nor the working tree, and `git add` refuses a path it cannot match.
#[test]
fn a_selection_can_name_a_staged_rename_and_a_staged_deletion() {
    let repo = Repo::new();
    repo.write("old.txt", "one\ntwo\nthree\nfour\n");
    repo.git(&["add", "old.txt"]);
    repo.git(&["commit", "-m", "Add old"]);
    repo.git(&["mv", "old.txt", "new.txt"]);
    repo.git(&["rm", "-q", "b.txt"]);
    let status = status_blocking(repo.path()).expect("status");
    assert_eq!(
        status.staged_renames,
        vec![GitRename {
            from: "old.txt".into(),
            to: "new.txt".into()
        }]
    );

    commit_blocking(
        repo.path(),
        "Rename",
        true,
        Some(&["new.txt".to_owned(), "old.txt".to_owned()]),
    )
    .expect("the rename commits");
    assert_eq!(porcelain(&repo), "D  b.txt\n", "the deletion stays staged");
    commit_blocking(repo.path(), "Delete", true, Some(&["b.txt".to_owned()]))
        .expect("the deletion commits");
    assert_eq!(porcelain(&repo), "");
}

/// The app adds the old name of a chosen rename to the selection. What is at
/// that path by now was never chosen, so it is neither committed nor shown to
/// a model.
#[test]
fn a_new_file_at_a_renamed_files_old_path_is_never_taken_along() {
    let repo = Repo::new();
    repo.write("old.txt", "one\ntwo\nthree\nfour\n");
    repo.git(&["add", "old.txt"]);
    repo.git(&["commit", "-m", "Add old"]);
    repo.git(&["mv", "old.txt", "new.txt"]);
    let head = repo.head();
    let chosen = ["new.txt".to_owned(), "old.txt".to_owned()];

    for replacement in ["old.txt", "old.txt/inside.txt"] {
        repo.write(replacement, "private\n");
        let before = porcelain(&repo);
        for error in [
            commit_blocking(repo.path(), "Rename", true, Some(&chosen)).expect_err("commit"),
            commit_input_blocking(repo.path(), true, Some(&chosen)).expect_err("input"),
            commit_changes_blocking(repo.path(), true, Some(&chosen)).expect_err("fallback"),
        ] {
            assert!(
                matches!(&error, GitActionError::Conflict(message) if message.contains(replacement)),
                "{error:?}"
            );
        }
        assert_eq!(repo.head(), head);
        assert_eq!(porcelain(&repo), before);
        assert_eq!(repo.read(replacement), "private\n");
        if replacement != "old.txt" {
            std::fs::remove_dir_all(repo.path().join("old.txt")).expect("remove");
        } else {
            std::fs::remove_file(repo.path().join("old.txt")).expect("remove");
        }
    }

    // The way the refusal names: the staged files as they are.
    repo.write("old.txt", "private\n");
    commit_blocking(repo.path(), "Rename", false, None).expect("the staged rename");
    assert_eq!(
        repo.git(&["ls-tree", "-r", "--name-only", "HEAD"]),
        "a.txt\nb.txt\nnew.txt"
    );
    assert_eq!(porcelain(&repo), "?? old.txt\n");
    assert_eq!(repo.read("old.txt"), "private\n");
}

/// Commit, Generate and its fallback all refuse `chosen`, naming `path`.
fn refused_everywhere(repo: &Repo, chosen: &[String], path: &str) {
    for (what, error) in [
        (
            "commit",
            commit_blocking(repo.path(), "Chosen", true, Some(chosen)).expect_err("commit"),
        ),
        (
            "input",
            commit_input_blocking(repo.path(), true, Some(chosen)).expect_err("input"),
        ),
        (
            "fallback",
            commit_changes_blocking(repo.path(), true, Some(chosen)).expect_err("fallback"),
        ),
    ] {
        assert!(
            matches!(&error, GitActionError::Conflict(message) if message.contains(path)),
            "{what}: {error:?}"
        );
    }
}

/// What the last commit recorded, one `<status>\t<path>` a line, renames taken
/// apart.
fn recorded(repo: &Repo) -> String {
    repo.git(&["show", "--name-status", "--no-renames", "--format=", "HEAD"])
}

/// A file's name is also the name of the folder that replaced it, and git
/// takes everything in there for it.
#[test]
fn a_chosen_deletion_never_takes_a_folders_files_along() {
    for staged_deletion in [true, false] {
        for staged_child in [true, false] {
            let repo = Repo::new();
            repo.write("config", "tracked\n");
            repo.git(&["add", "config"]);
            repo.git(&["commit", "-m", "Add config"]);
            if staged_deletion {
                repo.git(&["rm", "-q", "config"]);
            } else {
                std::fs::remove_file(repo.path().join("config")).expect("remove");
            }
            repo.write("config/local.txt", "private\n");
            repo.write("config/kept.txt", "shared\n");
            if staged_child {
                repo.git(&["add", "config/local.txt"]);
            }
            let head = repo.head();
            let before = porcelain(&repo);
            refused_everywhere(&repo, &["config".to_owned()], "config/");
            assert_eq!(repo.head(), head);
            assert_eq!(porcelain(&repo), before, "the index is put back");

            // A file of the folder without the deletion it stands for: only
            // the commit's own result shows it.
            let error = commit_blocking(
                repo.path(),
                "Child",
                true,
                Some(&["config/kept.txt".to_owned()]),
            )
            .expect_err("the deletion was not chosen");
            assert!(
                matches!(&error, GitActionError::Conflict(message) if message.contains("without config,")),
                "{error:?}"
            );
            assert_eq!(repo.head(), head);
            assert_eq!(porcelain(&repo), before, "the index is put back");

            // Both of them, and still not the third.
            let chosen = ["config".to_owned(), "config/kept.txt".to_owned()];
            let input = commit_input_blocking(repo.path(), true, Some(&chosen)).expect("input");
            assert!(!input.diff.contains("local.txt"), "{}", input.diff);
            commit_blocking(repo.path(), "Folder", true, Some(&chosen)).expect("commit");
            assert_eq!(recorded(&repo), "D\tconfig\nA\tconfig/kept.txt");
            let left = if staged_child { "A " } else { "??" };
            assert_eq!(porcelain(&repo), format!("{left} config/local.txt\n"));
        }
    }
}

/// The other way round: a file in a folder's place drops the files the folder
/// had. One of those deletions can be chosen alone; the new file cannot.
#[test]
fn a_chosen_file_never_takes_the_deletions_of_the_folder_it_replaced() {
    let repo = Repo::new();
    for name in ["dir/a", "dir/b"] {
        repo.write(name, "tracked\n");
    }
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-m", "Add dir"]);
    std::fs::remove_dir_all(repo.path().join("dir")).expect("remove");
    repo.write("dir", "a file now\n");
    let head = repo.head();
    let before = porcelain(&repo);
    for chosen in [
        vec!["dir".to_owned()],
        vec!["dir".to_owned(), "dir/a".to_owned()],
    ] {
        refused_everywhere(&repo, &chosen, "dir/");
        assert_eq!(repo.head(), head);
        assert_eq!(porcelain(&repo), before, "the index is put back");
    }

    commit_blocking(repo.path(), "One", true, Some(&["dir/a".to_owned()])).expect("one deletion");
    assert_eq!(recorded(&repo), "D\tdir/a");
    commit_blocking(
        repo.path(),
        "Rest",
        true,
        Some(&["dir".to_owned(), "dir/b".to_owned()]),
    )
    .expect("the file and the last deletion");
    assert_eq!(recorded(&repo), "A\tdir\nD\tdir/b");
    assert_eq!(porcelain(&repo), "");
}

/// A link in a folder's place: git reads a file of the folder through it, so
/// a chosen deletion would commit what the link points at.
#[cfg(unix)]
#[test]
fn a_link_in_a_folders_place_brings_nothing_unchosen() {
    let outside = tempfile::tempdir().expect("outside");
    std::fs::write(outside.path().join("a"), "private\n").expect("write");
    let repo = Repo::new();
    repo.write("dir/a", "tracked\n");
    repo.write("dir/b", "tracked\n");
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-m", "Add dir"]);
    std::fs::remove_dir_all(repo.path().join("dir")).expect("remove");
    std::os::unix::fs::symlink(outside.path(), repo.path().join("dir")).expect("link");
    let head = repo.head();
    for staged in [false, true] {
        if staged {
            repo.git(&["add", "-A"]);
        }
        let before = porcelain(&repo);
        refused_everywhere(&repo, &["dir".to_owned()], "dir/");
        commit_blocking(repo.path(), "Through", true, Some(&["dir/a".to_owned()]))
            .expect_err("never read through the link");
        assert_eq!(repo.head(), head);
        assert_eq!(porcelain(&repo), before, "the index is put back");
    }
    commit_blocking(repo.path(), "Everything", true, None).expect("commit");
    assert_eq!(recorded(&repo), "A\tdir\nD\tdir/a\nD\tdir/b");
}

/// A nested repository is listed with a slash and recorded without one. It is
/// one choice; the file it replaced is another.
#[test]
fn a_nested_repository_is_committed_only_when_it_is_chosen() {
    let repo = Repo::new();
    repo.git(&["rm", "-q", "b.txt"]);
    let nested = repo.path().join("b.txt");
    let init = |args: &[&str]| {
        let output = Command::new("git")
            .arg("-C")
            .arg(&nested)
            .args([
                "-c",
                "user.name=n",
                "-c",
                "user.email=n@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .expect("git");
        assert!(output.status.success(), "git {args:?}");
    };
    std::fs::create_dir(&nested).expect("folder");
    init(&["init", "-q", "-b", "main"]);
    init(&["commit", "-q", "--allow-empty", "-m", "Nested"]);
    assert_eq!(
        status_blocking(repo.path())
            .expect("status")
            .untracked
            .paths,
        vec!["b.txt/".to_owned()]
    );
    let head = repo.head();
    refused_everywhere(&repo, &["b.txt".to_owned()], "b.txt/");
    assert_eq!(repo.head(), head);

    // `diff.ignoreSubmodules` does not hide it from the check.
    repo.git(&["config", "diff.ignoreSubmodules", "all"]);
    commit_blocking(repo.path(), "Nested", true, Some(&["b.txt/".to_owned()])).expect("commit");
    assert_eq!(recorded(&repo), "T\tb.txt");
}

/// A name that differs only in case, and one that looks like a pattern, is
/// another file.
#[test]
fn a_choice_is_compared_byte_for_byte() {
    let chosen = ["Foo.txt".to_owned(), "[a].txt".to_owned()];
    refuse_unchosen(&chosen, [b"Foo.txt".as_slice(), b"[a].txt"]).expect("chosen");
    for path in [
        b"foo.txt".as_slice(),
        b"a.txt",
        b"Foo.txt/x",
        b"Foo",
        b"\xff",
    ] {
        refuse_unchosen(&chosen, [path]).expect_err("not chosen");
    }
}

#[test]
fn a_porcelain_listing_names_every_staged_path() {
    let listing = b"D  config\0A  config/a b\0 M edited\0?? new\0R  to\0from\0MD both\0";
    assert_eq!(
        porcelain_staged(listing),
        [b"config".as_slice(), b"config/a b", b"to", b"from", b"both"]
    );
}

/// In a workspace below the repository's root the paths are its own, and a
/// path above it is never one of them.
#[test]
fn a_choice_in_a_subfolder_never_drops_a_file_above_it() {
    let repo = Repo::new();
    repo.write("sub", "a file\n");
    repo.git(&["add", "sub"]);
    repo.git(&["commit", "-m", "Add sub"]);
    std::fs::remove_file(repo.path().join("sub")).expect("remove");
    repo.write("sub/sub", "new\n");
    let head = repo.head();
    let before = porcelain(&repo);
    let error = commit_blocking(
        &repo.path().join("sub"),
        "Inside",
        true,
        Some(&["sub".to_owned()]),
    )
    .expect_err("the file above was not chosen");
    assert!(
        matches!(&error, GitActionError::Conflict(message) if message.contains("without /sub,")),
        "{error:?}"
    );
    assert_eq!(repo.head(), head);
    assert_eq!(porcelain(&repo), before);

    repo.git(&["rm", "-q", "--cached", "sub"]);
    repo.git(&["commit", "-m", "Drop the file"]);
    commit_blocking(
        &repo.path().join("sub"),
        "Inside",
        true,
        Some(&["sub".to_owned()]),
    )
    .expect("commit");
    assert_eq!(recorded(&repo), "A\tsub/sub");
}

/// A hook that stages files does so for the commit, as with git itself: its
/// files are the project's choice, not a slip of rein's.
#[cfg(unix)]
#[test]
fn a_file_a_hook_stages_is_part_of_a_commit_of_chosen_files() {
    let repo = Repo::new();
    install_hook(
        &repo,
        "pre-commit",
        "echo generated > generated.txt; git add generated.txt",
    );
    repo.write("a.txt", "chosen\n");
    repo.write("b.txt", "not chosen\n");
    commit_blocking(repo.path(), "Chosen", true, Some(&["a.txt".to_owned()])).expect("commit");
    assert_eq!(recorded(&repo), "M\ta.txt\nA\tgenerated.txt");
}

/// Without unstaged changes a chosen deletion means the deletion, which a
/// commit of chosen paths cannot record while a new file is there. With them,
/// it means the new file.
#[test]
fn a_chosen_deletion_never_commits_the_file_that_replaced_it() {
    let repo = Repo::new();
    repo.write("a.txt", "staged\n");
    repo.git(&["add", "a.txt"]);
    repo.git(&["rm", "-q", "b.txt"]);
    repo.write("b.txt", "replaced\n");
    let head = repo.head();
    let chosen = ["b.txt".to_owned()];
    let error = commit_blocking(repo.path(), "Delete", false, Some(&chosen)).expect_err("refused");
    assert!(matches!(error, GitActionError::Conflict(_)), "{error:?}");
    assert_eq!(repo.head(), head);

    commit_blocking(repo.path(), "Replace", true, Some(&chosen)).expect("the new file");
    assert_eq!(repo.git(&["show", "HEAD:b.txt"]), "replaced");
    assert_eq!(repo.git(&["show", "HEAD:a.txt"]), "one");
}

/// A file taken out of git, ignored and kept on disk cannot be part of a
/// commit of chosen files, which says so instead of git's words about an
/// ignored path. The rest of the choice commits, and so does everything.
#[test]
fn a_file_taken_out_of_git_but_kept_says_how_to_commit_it() {
    let repo = Repo::new();
    repo.write(".gitignore", "b.txt\n");
    repo.git(&["rm", "-q", "--cached", "b.txt"]);
    repo.write("a.txt", "changed\n");
    let head = repo.head();
    let staged = repo.git(&["diff", "--cached", "--name-status"]);
    let chosen = [".gitignore".to_owned(), "b.txt".to_owned()];
    refused_everywhere(&repo, &chosen, "b.txt was taken out of git");
    assert_eq!(repo.head(), head);
    assert_eq!(repo.git(&["diff", "--cached", "--name-status"]), staged);

    commit_blocking(repo.path(), "Ignore", true, Some(&chosen[..1])).expect("the rest");
    assert_eq!(recorded(&repo), "A\t.gitignore");
    commit_blocking(repo.path(), "All", true, None).expect("everything");
    assert_eq!(recorded(&repo), "M\ta.txt\nD\tb.txt");
    assert!(repo.path().join("b.txt").is_file(), "it stays on disk");
}

/// `diff.ignoreSubmodules` hides a staged submodule from `git diff`, not from
/// a commit: its deletion is protected like a file's, and a commit of the
/// whole index counts it as staged outside the selection.
#[test]
fn an_ignored_submodule_still_counts_as_staged() {
    let repo = Repo::new();
    add_moved_gitlink(&repo);
    repo.git(&["config", "diff.ignoreSubmodules", "all"]);
    repo.git(&["add", "nested"]);
    repo.git(&["config", "diff.submodule", "log"]);
    repo.write("nested/n.txt", "nested edit only\n");
    let status = status_blocking(repo.path()).unwrap();
    assert_eq!(status.staged.paths, ["nested"]);
    assert_eq!(status.unstaged.count, 0);
    let draft = commit_input_blocking(repo.path(), false, None).unwrap();
    assert!(draft.diff.contains("Subproject commit"), "{}", draft.diff);
    repo.write("a.txt", "also staged\n");
    repo.git(&["add", "a.txt"]);
    let draft = commit_input_blocking(repo.path(), false, None).unwrap();
    assert!(draft.diff.contains("Subproject commit") && draft.diff.contains("also staged"));
    let limited = commit_input_blocking(repo.path(), false, Some(&["a.txt".into()])).unwrap();
    assert!(!limited.diff.contains("nested"));
    repo.git(&[
        "restore",
        "--source=HEAD",
        "--staged",
        "--worktree",
        "a.txt",
    ]);
    let head = repo.head();
    repo.write("new.txt", "selected\n");
    let mut selection = vec!["new.txt".to_owned()];
    selection.extend(filler("z"));
    let error = as_git((2, 24, 1), || {
        commit_blocking(repo.path(), "Selected", true, Some(&selection))
    })
    .expect_err("the submodule would come along");
    assert!(error.to_string().contains("git 2.24.1"), "{error:?}");
    assert_eq!(repo.head(), head);

    repo.git(&["rm", "-q", "-f", "--cached", "nested"]);
    std::fs::remove_dir_all(repo.path().join("nested")).expect("remove");
    repo.write("nested", "replaced\n");
    let chosen = ["nested".to_owned()];
    let error = commit_blocking(repo.path(), "Delete", false, Some(&chosen)).expect_err("refused");
    assert!(matches!(error, GitActionError::Conflict(_)), "{error:?}");
    assert_eq!(repo.head(), head);
}

/// A branch that shares its name with a tag is read by its own name, so it is
/// pushed, pinned and named correctly (t3code #24258).
#[tokio::test]
async fn a_branch_that_shares_its_name_with_a_tag_is_pushed() {
    let (repo, bare) = repo_with_remote();
    repo.git(&["switch", "-c", "rel"]);
    repo.git(&["tag", "rel"]);
    repo.write("a.txt", "release\n");
    repo.git(&["commit", "-am", "Release"]);
    let status = status_blocking(repo.path()).expect("status");
    assert_eq!(status.branch.as_deref(), Some("rel"));
    check_target(
        repo.path(),
        &GitTarget {
            head_commit: None,
            branch: "rel".into(),
            push_remote: Some("origin".into()),
            push_url: None,
            fetch_url: None,
            base_repo: None,
        },
        "pushed",
    )
    .expect("the pin names the branch");
    let result = push_blocking(repo.path(), true).expect("push");
    assert_eq!(result.branch, "rel");
    assert_eq!(bare_head(bare.path(), "refs/heads/rel"), repo.head());
}

/// `log.showSignature` prints each check on stdout, before the subject.
#[test]
fn a_signature_check_is_never_part_of_a_subject() {
    let repo = Repo::new();
    repo.git(&["config", "log.showSignature", "true"]);
    repo.git(&["switch", "-c", "feature"]);
    // An unsigned commit prints nothing; a broken signature does.
    let tree = repo.git(&["write-tree"]);
    let parent = repo.head();
    let raw = format!(
        "tree {tree}\nparent {parent}\nauthor a <a@example.invalid> 1700000000 +0000\n\
         committer a <a@example.invalid> 1700000000 +0000\n\
         gpgsig -----BEGIN SSH SIGNATURE-----\n nonsense\n -----END SSH SIGNATURE-----\n\n\
         Signed work\n"
    );
    std::fs::write(repo.path().join(".git/signed"), raw).expect("commit object");
    let signed = repo.git(&["hash-object", "-t", "commit", "-w", ".git/signed"]);
    repo.git(&["reset", "--hard", &signed]);

    let input = pull_request_input_blocking(repo.path(), Some("main")).expect("input");
    assert_eq!(input.subjects, ["Signed work"]);
    repo.write("a.txt", "more\n");
    let subjects = commit_input_blocking(repo.path(), true, None)
        .expect("input")
        .recent_subjects;
    assert_eq!(subjects, ["Signed work", "Initial commit"]);
}

/// The status a write left behind, when the real one cannot be read.
#[test]
fn a_landed_write_describes_itself_without_a_status() {
    let (repo, _bare) = repo_with_remote();
    repo.git(&["push", "-u", "origin", "main"]);
    repo.write("a.txt", "staged\n");
    repo.git(&["add", "a.txt"]);
    repo.write("new.txt", "untracked\n");
    let before = status_blocking(repo.path()).expect("status");

    let staged_only = status_after_commit(before.clone(), false, false);
    assert_eq!(staged_only.staged.count, 0);
    assert_eq!(staged_only.untracked.count, 1);
    let committed = status_after_commit(before, true, false);
    assert!(!committed.is_dirty());
    assert_eq!(committed.ahead, 1);
    assert_eq!(committed.push_target.as_ref().expect("target").ahead, 1);

    let pushed = status_after_push(committed, "origin/main", false);
    assert_eq!(pushed.ahead, 0);
    assert_eq!(pushed.push_target.expect("target").ahead, 0);
}

/// Reads after a commit or a push that landed cannot make it a failure: a
/// chain would stop before the push, and a retry would find nothing to
/// commit (t3code #32705).
#[cfg(unix)]
#[test]
fn a_status_that_fails_after_the_write_does_not_fail_the_write() {
    use crate::worktrees::git::network_unix_tests::with_git;
    use std::os::unix::fs::PermissionsExt;

    let (repo, bare) = repo_with_remote();
    repo.write("a.txt", "changed\n");
    let scratch = tempfile::tempdir().expect("scratch");
    // Once `commit` or `push` has run, the listing every status needs fails.
    let fake = scratch.path().join("git-wrapper");
    std::fs::write(
        &fake,
        format!(
            "#!/bin/sh\ncase \" $* \" in *' ls-files --others '*) [ -e '{landed}' ] && exit 9;; esac\n\
             git \"$@\"\nrc=$?\n\
             case \" $* \" in *' commit '*|*' push '*) : > '{landed}';; esac\nexit $rc\n",
            landed = scratch.path().join("landed").display(),
        ),
    )
    .expect("wrapper");
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).expect("chmod");

    let result = with_git(fake.clone(), || {
        commit_blocking(repo.path(), "Landed\n\nBody", true, None)
    })
    .expect("the commit landed");
    assert_eq!(result.commit, repo.head());
    assert_eq!(result.subject, "Landed");
    assert!(!result.status.is_dirty(), "{:?}", result.status);

    std::fs::remove_file(scratch.path().join("landed")).expect("reset");
    let result = with_git(fake, || push_blocking(repo.path(), true)).expect("the push landed");
    assert_eq!(result.remote_branch, "origin/main");
    assert_eq!(bare_head(bare.path(), "refs/heads/main"), repo.head());
    assert!(result.status_unavailable);
    let target = result.status.push_target.expect("target");
    assert!(target.remote_branch_exists);
    assert_eq!(target.ahead, 0);
}

#[test]
fn pull_requires_the_fetch_destination_from_status_even_with_an_explicit_push_url() {
    let (repo, bare) = repo_with_remote();
    let push = bare.path().to_str().unwrap();
    repo.git(&["remote", "set-url", "--push", "origin", push]);
    let target = push_target_blocking(repo.path(), "main").unwrap();
    assert!(target.fetch_url.is_none());
    let mut pin = GitTarget {
        head_commit: Some(repo.head()),
        branch: "main".into(),
        push_remote: Some(target.remote),
        push_url: Some(target.url),
        fetch_url: target.fetch_url,
        base_repo: None,
    };
    let other = tempfile::tempdir().unwrap();
    repo.git(&[
        "remote",
        "set-url",
        "origin",
        other.path().to_str().unwrap(),
    ]);
    let refused = pull_blocking(repo.path(), Some(&pin)).unwrap_err();
    assert!(matches!(refused, GitActionError::Conflict(_)), "{refused}");
    assert!(refused.to_string().contains("older app"));
    pin.fetch_url = push_target_blocking(repo.path(), "main").unwrap().fetch_url;
    assert!(pin.fetch_url.is_some());
    RemotePin::read(repo.path(), "origin")
        .unwrap()
        .confirm_pull(Some(&pin))
        .unwrap();
    repo.git(&["remote", "set-url", "origin", push]);
    assert!(matches!(
        pull_blocking(repo.path(), Some(&pin)),
        Err(GitActionError::Conflict(_))
    ));
}

/// Pull fast-forwards, and leaves everything else to a person.
#[test]
fn a_pull_only_ever_fast_forwards() {
    let (repo, bare) = repo_with_remote();
    repo.git(&["push", "-u", "origin", "main"]);
    pull_blocking(repo.path(), None).expect("nothing to pull is fine");
    let remote_head = advance_remote(&bare);
    assert_eq!(
        status_blocking(repo.path()).expect("status").behind,
        0,
        "git only knows what the last fetch saw"
    );
    // A stash would be the surprising way out; unrelated work stays.
    repo.git(&["config", "merge.autoStash", "true"]);
    repo.write("b.txt", "being edited\n");
    pull_blocking(repo.path(), None).expect("pull");
    assert_eq!(repo.head(), remote_head);
    assert_eq!(repo.read("b.txt"), "being edited\n");
    assert!(!repo.path().join(".git/FETCH_HEAD").exists());

    // A file the pull would overwrite.
    repo.git(&["reset", "--hard", "HEAD~1"]);
    repo.write("remote.txt", "mine\n");
    let behind = repo.head();
    let error = pull_blocking(repo.path(), None).expect_err("git refuses to overwrite it");
    assert!(
        matches!(&error, GitActionError::Conflict(message) if message.contains("remote.txt")),
        "{error:?}"
    );
    assert_eq!(repo.read("remote.txt"), "mine\n");
    assert_eq!(repo.head(), behind);

    // A branch that went its own way.
    std::fs::remove_file(repo.path().join("remote.txt")).expect("remove");
    repo.write("a.txt", "local\n");
    repo.git(&["commit", "-am", "Local"]);
    let local = repo.head();
    let error = pull_blocking(repo.path(), None).expect_err("diverged");
    assert!(error.to_string().contains("diverged"), "{error}");
    assert_eq!(repo.head(), local);
}

/// git calls an ignored file expendable and replaces it without a word when
/// the new commits hold one of that name.
#[test]
fn a_pull_never_replaces_an_ignored_file() {
    let (repo, bare) = repo_with_remote();
    repo.write(".gitignore", "remote.txt\n");
    repo.git(&["add", ".gitignore"]);
    repo.git(&["commit", "-m", "Ignore it"]);
    repo.git(&["push", "-u", "origin", "main"]);
    let remote = tempfile::tempdir().expect("clone dir");
    let clone = Repo { dir: remote };
    clone.git(&["clone", bare.path().to_str().unwrap(), "."]);
    clone.git(&["config", "user.name", "Someone Else"]);
    clone.git(&["config", "user.email", "else@example.invalid"]);
    clone.git(&["config", "commit.gpgsign", "false"]);
    clone.write("remote.txt", "theirs\n");
    clone.git(&["add", "-f", "remote.txt"]);
    clone.git(&["commit", "-m", "Track it"]);
    clone.git(&["push", "origin", "main"]);

    repo.write("remote.txt", "my secrets\n");
    let head = repo.head();
    let error = pull_blocking(repo.path(), None).expect_err("git would overwrite it");
    assert!(
        matches!(&error, GitActionError::Conflict(message) if message.contains("remote.txt")),
        "{error:?}"
    );
    assert_eq!(repo.read("remote.txt"), "my secrets\n");
    assert_eq!(repo.head(), head);
}

/// The fetch behind a status makes "behind" true, and does not ask the remote
/// again within the interval.
#[test]
fn a_due_fetch_counts_what_the_remote_has_and_then_rests() {
    let (repo, bare) = repo_with_remote();
    repo.git(&["push", "-u", "origin", "main"]);
    let behind = || {
        status_blocking(repo.path())
            .expect("status")
            .push_target
            .expect("target")
            .behind
    };
    advance_remote(&bare);
    assert_eq!(behind(), 0);
    fetch_when_due(repo.path());
    assert_eq!(behind(), 1);
    assert_eq!(
        status_blocking(repo.path()).expect("status").behind,
        1,
        "against the upstream too"
    );
    repo.git(&["update-ref", "-d", "refs/rein/remote/seen/origin%2Fmain"]);
    fetch_when_due(repo.path());
    assert_eq!(behind(), 0, "fetched less than a minute ago");
}

/// A branch the remote no longer has never keeps the other one from being
/// fetched, whichever of the two it is, and is no failing remote.
#[test]
fn a_status_fetch_goes_on_without_a_branch_the_remote_lost() {
    let failures = |repo: &Repo, branch: &str| {
        let common = git::common_dir(repo.path(), STATUS_TIMEOUT).expect("common dir");
        let slot = Arc::clone(
            FETCHES
                .lock()
                .expect("slots")
                .get(&(common, "origin".to_owned(), branch.to_owned()))
                .expect("a slot"),
        );
        slot.lock().expect("slot").failures
    };
    let seen = |repo: &Repo, name: &str| {
        repo.git(&[
            "rev-parse",
            &format!("refs/rein/remote/seen/origin%2F{name}"),
        ])
    };

    // The default branch was renamed; `origin/HEAD` still names the old one.
    let (repo, bare) = repo_with_remote();
    repo.git(&["push", "origin", "main", "main:feature"]);
    repo.git(&["remote", "set-head", "origin", "main"]);
    repo.git(&[
        "checkout",
        "-q",
        "-b",
        "feature",
        "--track",
        "origin/feature",
    ]);
    let ahead = advance_remote(&bare);
    let bare_git = |args: &[&str]| {
        let done = Command::new("git")
            .arg("--git-dir")
            .arg(bare.path())
            .args(args)
            .status()
            .expect("git");
        assert!(done.success(), "{args:?}");
    };
    bare_git(&["update-ref", "refs/heads/feature", &ahead]);
    bare_git(&["branch", "-m", "main", "trunk"]);
    fetch_when_due(repo.path());
    assert_eq!(seen(&repo, "feature"), ahead);
    assert_eq!(
        status_blocking(repo.path())
            .expect("status")
            .push_target
            .expect("target")
            .behind,
        1
    );
    assert_eq!(failures(&repo, "feature"), 0);

    // The checked-out branch was merged and deleted there.
    let (repo, bare) = repo_with_remote();
    repo.git(&["push", "origin", "main", "main:feature"]);
    repo.git(&[
        "checkout",
        "-q",
        "-b",
        "feature",
        "--track",
        "origin/feature",
    ]);
    let ahead = advance_remote(&bare);
    let deleted = Command::new("git")
        .arg("--git-dir")
        .arg(bare.path())
        .args(["branch", "-D", "feature"])
        .status()
        .expect("git");
    assert!(deleted.success());
    fetch_when_due(repo.path());
    assert_eq!(seen(&repo, "main"), ahead);
    assert_eq!(failures(&repo, "feature"), 0);

    // A remote that has neither, or is not there, counts as failing.
    std::fs::rename(bare.path(), bare.path().with_extension("gone")).expect("move the remote");
    let error = look_at_existing_branches(
        repo.path(),
        "origin",
        &["feature".to_owned(), "main".to_owned()],
    )
    .expect_err("no remote");
    std::fs::rename(bare.path().with_extension("gone"), bare.path()).expect("move it back");
    assert!(!lacks_branch(&error, "feature"), "{error}");
    look_at_existing_branches(repo.path(), "origin", &["feature".to_owned()])
        .expect_err("the only branch is gone");
}

#[test]
fn a_missing_branch_is_told_from_one_that_starts_like_it() {
    let error = "fatal: couldn't find remote ref refs/heads/topic/two\n";
    assert!(lacks_branch(error, "topic/two"));
    assert!(!lacks_branch(error, "topic"));
    assert!(!lacks_branch(error, "two"));
}

/// `push --force-with-lease` trusts the remote-tracking ref to be what its
/// caller has seen. A window that gains focus must not move it.
#[test]
fn a_status_fetch_leaves_an_agents_lease_alone() {
    let (repo, bare) = repo_with_remote();
    repo.git(&["push", "-u", "origin", "main"]);
    let seen_by_the_agent = repo.head();
    let theirs = advance_remote(&bare);
    look_at_branches(repo.path(), "origin", &["main"]).expect("fetch");
    assert_eq!(
        repo.git(&["rev-parse", "refs/remotes/origin/main"]),
        seen_by_the_agent
    );
    repo.git(&["commit", "--amend", "-m", "Rewritten"]);
    let pushed = repo.try_git(&["push", "--force-with-lease", "origin", "main"]);
    assert!(!pushed.status.success(), "the lease is stale");
    assert_eq!(bare_head(bare.path(), "refs/heads/main"), theirs);

    // Once git itself has looked, its ref is the one to count.
    let tracking = "refs/remotes/origin/main".to_owned();
    assert_ne!(last_seen(repo.path(), tracking.clone()), tracking);
    repo.git(&["fetch", "-q", "origin"]);
    assert_eq!(last_seen(repo.path(), tracking.clone()), tracking);
}

/// What status fetches keep never blocks a later branch name, and goes with
/// the remote branch.
#[test]
fn refs_of_deleted_remote_branches_are_dropped() {
    let (repo, _bare) = repo_with_remote();
    let kept = || repo.git(&["for-each-ref", "--format=%(refname)", "refs/rein/"]);
    repo.git(&["push", "-u", "origin", "main", "main:topic"]);
    look_at_branches(repo.path(), "origin", &["main", "topic"]).expect("fetch");
    assert!(kept().contains("origin%2Ftopic"), "{}", kept());

    repo.git(&["push", "origin", "--delete", "topic"]);
    repo.git(&["push", "origin", "main:topic/two"]);
    look_at_branches(repo.path(), "origin", &["main", "topic/two"]).expect("fetch");
    let kept = kept();
    assert!(kept.contains("origin%2Ftopic%2Ftwo"), "{kept}");
    assert_eq!(kept.lines().count(), 4, "{kept}");
}

#[test]
fn a_failing_remote_is_asked_less_and_less_often() {
    assert_eq!(fetch_wait(0), Duration::from_secs(60));
    assert_eq!(fetch_wait(1), Duration::from_secs(120));
    assert_eq!(fetch_wait(5), fetch_wait(50));
}

/// A new branch starts at `HEAD` with the index and the files as they were.
#[test]
fn a_new_branch_keeps_partial_staging_and_untracked_files() {
    let (repo, _bare) = repo_with_remote();
    repo.git(&["push", "-u", "origin", "main"]);
    repo.write("a.txt", "one\nstaged\n");
    repo.git(&["add", "a.txt"]);
    repo.write("a.txt", "one\nstaged\nnot staged\n");
    repo.write("new.txt", "untracked\n");
    let before = porcelain(&repo);
    let head = repo.head();

    create_branch_blocking(repo.path(), "rein/widget", None).expect("create");
    let status = status_blocking(repo.path()).expect("status");
    assert_eq!(status.branch.as_deref(), Some("rein/widget"));
    assert_eq!(status.upstream, None, "it tracks nothing yet");
    assert_eq!(porcelain(&repo), before);
    assert_eq!(repo.head(), head);

    for (name, why) in [
        ("main", "already exists"),
        ("-x", "not a valid branch name"),
        ("a..b", "not a valid branch name"),
        ("@{-1}", "not a valid branch name"),
        ("", "not a valid branch name"),
    ] {
        let error = create_branch_blocking(repo.path(), name, None).expect_err(name);
        assert!(error.to_string().contains(why), "{name}: {error}");
    }
    repo.git(&["update-ref", "refs/remotes/origin/theirs", "HEAD"]);
    let error = create_branch_blocking(repo.path(), "theirs", None).expect_err("on the remote");
    assert!(error.to_string().contains("origin already has"), "{error}");
}

#[test]
fn a_new_branch_in_a_repository_without_commits_moves_head() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = Repo { dir };
    repo.git(&["init", "-b", "main"]);
    repo.write("a.txt", "one\n");
    repo.git(&["add", "a.txt"]);
    create_branch_blocking(repo.path(), "first", None).expect("create");
    assert_eq!(repo.git(&["symbolic-ref", "HEAD"]), "refs/heads/first");
    assert_eq!(porcelain(&repo), "A  a.txt\n");
}

#[cfg(unix)]
#[test]
fn a_post_checkout_hook_cannot_redirect_a_publish_chain() {
    let repo = Repo::new();
    install_hook(
        &repo,
        "post-checkout",
        "git symbolic-ref HEAD refs/heads/main",
    );
    assert!(matches!(
        create_branch_blocking(repo.path(), "made", None),
        Err(GitActionError::Conflict(_))
    ));
    assert!(ref_exists(repo.path(), "refs/heads/made"));
}

/// A post-checkout hook that fails does so after git switched.
#[cfg(unix)]
#[test]
fn a_failing_post_checkout_hook_does_not_hide_the_new_branch() {
    let repo = Repo::new();
    install_hook(&repo, "post-checkout", "exit 3");
    create_branch_blocking(repo.path(), "made", None).expect("the branch was made");
    assert_eq!(repo.git(&["symbolic-ref", "HEAD"]), "refs/heads/made");
}

#[test]
fn a_branch_is_suggested_only_on_the_default_branch() {
    let (repo, _bare) = repo_with_remote();
    repo.git(&["push", "-u", "origin", "main"]);
    repo.git(&["branch", "rein/add-a-widget"]);
    repo.git(&[
        "update-ref",
        "refs/remotes/origin/rein/add-a-widget-2",
        "HEAD",
    ]);
    let suggest = || {
        let status = status_blocking(repo.path()).expect("status");
        suggest_branch(repo.path(), &status, "rein", "Add a widget!")
    };
    assert_eq!(suggest().as_deref(), Some("rein/add-a-widget-3"));
    repo.git(&["switch", "-c", "feature"]);
    assert_eq!(suggest(), None);
}

#[test]
fn a_pin_refuses_a_moved_tip_or_branch_before_a_commit_push_or_pr() {
    let (repo, _remote) = repo_with_remote();
    let mut pin = GitTarget {
        branch: "main".into(),
        head_commit: Some(String::new()),
        push_remote: Some("origin".into()),
        push_url: None,
        fetch_url: None,
        base_repo: None,
    };
    assert!(matches!(
        check_target(repo.path(), &pin, "pushed"),
        Err(GitActionError::Conflict(_))
    ));
    pin.head_commit = status_blocking(repo.path()).unwrap().head_commit;
    assert_eq!(pin.head_commit.as_deref(), Some(repo.head().as_str()));
    repo.git(&["switch", "-c", "same-tip"]);
    let other = commit_target(repo.path(), &CommitBudget::start()).unwrap();
    repo.git(&["switch", "main"]);
    check_target(repo.path(), &pin, "pushed").unwrap();
    assert!(check_captured(repo.path(), &other, &pin, "pushed").is_err());
    let mut wrong_address = pin.clone();
    wrong_address.push_url = Some("https://example.invalid/replaced.git".into());
    assert!(
        RemotePin::read(repo.path(), "origin")
            .unwrap()
            .confirm(Some(&wrong_address))
            .is_err()
    );
    repo.git(&["switch", "same-tip"]);
    assert!(matches!(
        push_pr_checked(
            repo.path(),
            "origin",
            "main",
            Deadline::after(OPEN_PR_BUDGET),
            Some(&pin),
            Some(RemotePin::read(repo.path(), "origin").unwrap()),
            &Cancel::new(),
        ),
        Err(GitActionError::Conflict(_))
    ));
    repo.git(&["switch", "main"]);
    repo.git(&["commit", "--allow-empty", "-m", "other"]);
    repo.write("a.txt", "change");
    assert!(matches!(
        commit_pinned(repo.path(), "wrong", true, None, None, Some(&pin), None),
        Err(GitActionError::Conflict(_))
    ));
    assert!(repo.git(&["diff", "--cached", "--name-only"]).is_empty());
    assert!(matches!(
        push_pinned(repo.path(), true, Some(&pin), &Cancel::new()),
        Err(GitActionError::Conflict(_))
    ));
    assert!(repo.git(&["ls-remote", "origin"]).is_empty());
}
