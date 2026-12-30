//! Restacks against real temporary repositories and a local bare remote.

use std::path::PathBuf;
use std::process::Command;

use super::*;

/// A checkout, and the bare repository its `origin` points at.
struct Fixture {
    _dir: tempfile::TempDir,
    work: PathBuf,
    bare: PathBuf,
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

impl Fixture {
    /// `main` with one commit, published.
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let (work, bare) = (dir.path().join("work"), dir.path().join("bare"));
        for (path, extra) in [(&work, None), (&bare, Some("--bare"))] {
            std::fs::create_dir(path).expect("create");
            let mut args = vec!["init", "-q", "-b", "main"];
            args.extend(extra);
            git(path, &args);
        }
        git(&work, &["config", "user.name", "rein test"]);
        git(&work, &["config", "user.email", "test@example.invalid"]);
        git(&work, &["config", "commit.gpgsign", "false"]);
        git(&work, &["remote", "add", "origin", bare.to_str().unwrap()]);
        let fixture = Self {
            _dir: dir,
            work,
            bare,
        };
        fixture.commit("base.txt", "base\n", "Start");
        fixture.publish("main");
        fixture
    }

    fn commit(&self, file: &str, content: &str, message: &str) -> String {
        std::fs::write(self.work.join(file), content).expect("write");
        git(&self.work, &["add", "--", file]);
        git(&self.work, &["commit", "-q", "-m", message]);
        git(&self.work, &["rev-parse", "HEAD"])
    }

    fn branch(&self, name: &str, from: &str) {
        git(&self.work, &["checkout", "-q", "-b", name, from]);
    }

    fn checkout(&self, name: &str) {
        git(&self.work, &["checkout", "-q", name]);
    }

    fn publish(&self, branch: &str) {
        let refspec = format!("+refs/heads/{branch}:refs/heads/{branch}");
        git(&self.work, &["push", "-q", "origin", &refspec]);
    }

    /// What the forge has for `branch`.
    fn on_remote(&self, branch: &str) -> String {
        git(&self.bare, &["rev-parse", &full_ref(branch)])
    }

    fn subjects(&self, range: &str) -> Vec<String> {
        git(&self.bare, &["log", "--format=%s", "--reverse", range])
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// `a` on main and `b` on `a`, one commit each, both published.
    fn two_layers() -> Self {
        let fixture = Self::new();
        fixture.branch("a", "main");
        fixture.commit("a.txt", "a\n", "Add a");
        fixture.publish("a");
        fixture.branch("b", "a");
        fixture.commit("b.txt", "b\n", "Add b");
        fixture.publish("b");
        fixture
    }

    fn advance_main(&self, file: &str, content: &str) {
        self.checkout("main");
        self.commit(file, content, "Advance main");
        self.publish("main");
    }

    fn plan(&self, names: &[&str]) -> Plan {
        Plan {
            base: "main".into(),
            branches: names
                .iter()
                .enumerate()
                .map(|(index, name)| Branch {
                    number: u32::try_from(index).unwrap() + 1,
                    name: (*name).to_owned(),
                    head: self.on_remote(name),
                    parent: index.checked_sub(1),
                })
                .collect(),
            merged_heads: Vec::new(),
        }
    }

    fn restack(&self, plan: &Plan) -> Result<Restacked> {
        restack(
            &self.work,
            "origin",
            &crate::git_actions::RemotePin::read(&self.work, "origin").unwrap(),
            plan,
            Deadline::after(Duration::from_secs(120)),
        )
    }
}

#[test]
fn a_restack_moves_every_layer_and_leaves_the_checkout_alone() {
    let fixture = Fixture::two_layers();
    fixture.advance_main("main.txt", "new\n");
    std::fs::write(fixture.work.join("base.txt"), "unsaved work\n").unwrap();
    let refs = git(&fixture.work, &["for-each-ref", "refs/heads"]);
    let author = git(
        &fixture.bare,
        &["log", "-1", "--format=%an %ae %at %B", "b"],
    );

    let plan = fixture.plan(&["a", "b"]);
    let done = fixture.restack(&plan).unwrap();

    assert_eq!(done.published, [Published::Moved, Published::Moved]);
    assert_eq!(done.heads, [fixture.on_remote("a"), fixture.on_remote("b")]);
    assert_eq!(fixture.subjects("main..a"), ["Add a"]);
    assert_eq!(fixture.subjects("main..b"), ["Add a", "Add b"]);
    assert_eq!(
        git(
            &fixture.bare,
            &["log", "-1", "--format=%an %ae %at %B", "b"]
        ),
        author
    );
    assert_eq!(git(&fixture.work, &["for-each-ref", "refs/heads"]), refs);
    assert_eq!(
        git(&fixture.work, &["status", "--porcelain"]),
        "M base.txt",
        "only the unsaved work is there"
    );

    // A second run finds nothing to do and rewrites no commit.
    let again = fixture.restack(&fixture.plan(&["a", "b"])).unwrap();
    assert_eq!(again.published, [Published::Unchanged; 2]);
    assert_eq!(again.heads, done.heads);
}

/// The push must not make this checkout look as if it had seen a colleague's
/// commit: a later `--force-with-lease` from here would then delete it.
#[test]
fn a_restack_does_not_vouch_for_commits_this_checkout_never_fetched() {
    let fixture = Fixture::two_layers();
    git(&fixture.work, &["fetch", "-q", "origin"]);
    let seen = git(&fixture.work, &["rev-parse", "refs/remotes/origin/b"]);
    // A colleague pushes to `b` from elsewhere.
    let elsewhere = tempfile::tempdir().expect("tempdir");
    let theirs = elsewhere.path().join("clone");
    git(
        elsewhere.path(),
        &[
            "clone",
            "-q",
            "-b",
            "b",
            &fixture.bare.display().to_string(),
            "clone",
        ],
    );
    std::fs::write(theirs.join("theirs.txt"), "theirs\n").expect("write");
    git(&theirs, &["add", "theirs.txt"]);
    git(
        &theirs,
        &[
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@rein.invalid",
            "commit",
            "-q",
            "-m",
            "Theirs",
        ],
    );
    git(&theirs, &["push", "-q", "origin", "b"]);
    fixture.advance_main("main.txt", "new\n");

    let done = fixture.restack(&fixture.plan(&["a", "b"])).unwrap();
    assert_eq!(done.published, [Published::Moved, Published::Moved]);
    assert_eq!(
        git(&fixture.work, &["rev-parse", "refs/remotes/origin/b"]),
        seen
    );
    let stale = Command::new("git")
        .arg("-C")
        .arg(&fixture.work)
        .args(["push", "-q", "--force-with-lease", "origin", "b:b"])
        .output()
        .expect("run git");
    assert!(!stale.status.success(), "the lease must not hold");
    assert_eq!(fixture.subjects("main..b"), ["Add a", "Add b", "Theirs"]);
}

#[test]
fn a_moved_branch_stops_the_restack_before_any_push() {
    let fixture = Fixture::two_layers();
    let plan = fixture.plan(&["a", "b"]);
    fixture.advance_main("main.txt", "new\n");
    fixture.checkout("b");
    let theirs = fixture.commit("late.txt", "late\n", "Someone else");
    fixture.publish("b");

    let error = fixture.restack(&plan).unwrap_err().to_string();
    assert!(error.contains("b (#2) now ends at"), "{error}");
    assert_eq!(fixture.on_remote("a"), plan.branches[0].head);
    assert_eq!(fixture.on_remote("b"), theirs);
}

#[test]
fn a_push_that_lands_during_the_restack_changes_no_branch() {
    let fixture = Fixture::two_layers();
    fixture.advance_main("main.txt", "new\n");
    let plan = fixture.plan(&["a", "b"]);
    let runner = Git {
        dir: &fixture.work,
        remote: "origin",
        pin: &crate::git_actions::RemotePin::read(&fixture.work, "origin").unwrap(),
        deadline: Deadline::after(Duration::from_secs(120)),
    };
    let base = runner.fetch(&plan).unwrap();
    let heads = runner.rebase(&plan, &base).unwrap();
    // After the check and before the push.
    fixture.checkout("b");
    let theirs = fixture.commit("late.txt", "late\n", "Someone else");
    fixture.publish("b");

    let error = runner.publish(&plan, heads).unwrap_err().to_string();
    assert!(error.contains("No branch was changed"), "{error}");
    assert_eq!(
        fixture.on_remote("a"),
        plan.branches[0].head,
        "the branch whose lease held is not moved alone"
    );
    assert_eq!(fixture.on_remote("b"), theirs);
}

#[test]
fn a_conflict_names_the_layer_and_the_file() {
    let fixture = Fixture::two_layers();
    fixture.advance_main("b.txt", "main has its own b\n");
    let plan = fixture.plan(&["a", "b"]);
    let error = fixture.restack(&plan).unwrap_err().to_string();
    assert!(error.contains("#2 conflicts"), "{error}");
    assert!(error.contains("b.txt"), "{error}");
    assert_eq!(
        fixture.on_remote("a"),
        plan.branches[0].head,
        "the clean layer below it is not published on its own"
    );
}

#[test]
fn a_squashed_layer_is_not_replayed() {
    let fixture = Fixture::new();
    fixture.branch("a", "main");
    fixture.commit("a.txt", "one\n", "First draft of a");
    let merged = fixture.commit("a.txt", "two\n", "Finish a");
    fixture.branch("b", "a");
    fixture.commit("b.txt", "b\n", "Add b");
    fixture.publish("b");
    // The squash of `a`: its final content in one commit. Replaying the first
    // draft on top of it would conflict.
    fixture.advance_main("a.txt", "two\n");

    let mut plan = fixture.plan(&["b"]);
    assert!(fixture.restack(&plan).is_err());
    plan.merged_heads = vec![merged, "0".repeat(40)];
    let done = fixture.restack(&plan).unwrap();
    assert_eq!(done.published, [Published::Moved]);
    assert_eq!(fixture.subjects("main..b"), ["Add b"]);
}

#[test]
fn an_amended_lower_layer_is_not_brought_back() {
    let fixture = Fixture::two_layers();
    fixture.checkout("a");
    git(
        &fixture.work,
        &["commit", "-q", "--amend", "-m", "Add a, better"],
    );
    fixture.publish("a");

    let done = fixture.restack(&fixture.plan(&["a", "b"])).unwrap();
    assert_eq!(done.published, [Published::Unchanged, Published::Moved]);
    assert_eq!(fixture.subjects("main..b"), ["Add a, better", "Add b"]);
}

#[test]
fn what_a_rebase_would_lose_is_refused() {
    let fixture = Fixture::two_layers();
    fixture.advance_main("main.txt", "new\n");
    fixture.checkout("b");
    git(&fixture.work, &["merge", "-q", "--no-edit", "main"]);
    fixture.publish("b");
    let error = fixture
        .restack(&fixture.plan(&["a", "b"]))
        .unwrap_err()
        .to_string();
    assert!(error.contains("#2 has a merge commit"), "{error}");

    let fixture = Fixture::two_layers();
    fixture.advance_main("b.txt", "b\n");
    let error = fixture
        .restack(&fixture.plan(&["a", "b"]))
        .unwrap_err()
        .to_string();
    assert!(error.contains("nothing would be left"), "{error}");
}

#[test]
fn the_push_is_atomic_and_leases_each_branch() {
    let branch = Branch {
        number: 1,
        name: "a".into(),
        head: "1".repeat(40),
        parent: None,
    };
    let new = "2".repeat(40);
    let args = push_args("origin", &[(&branch, &new)]);
    assert!(args.contains(&"--atomic".to_owned()));
    assert!(args.contains(&format!("--force-with-lease=refs/heads/a:{}", branch.head)));
    assert_eq!(args.last().unwrap(), &format!("{new}:refs/heads/a"));
    assert!(!args.iter().any(|arg| arg == "--force" || arg == "-f"));
}

#[test]
fn a_rewritten_commit_keeps_its_words_and_loses_its_signature() {
    let raw = b"tree 1\nparent 2\nauthor A <a@x> 1 +0000\ncommitter B <b@x> 2 +0000\n\
                encoding ISO-8859-1\ngpgsig -----BEGIN\n line\n -----END\n\nSubject\n\nauthor \xe9\n";
    let out = rewrite(raw, "9", "8", "C <c@x> 3 +0000");
    let expected = b"tree 9\nparent 8\nauthor A <a@x> 1 +0000\ncommitter C <c@x> 3 +0000\n\
                encoding ISO-8859-1\n\nSubject\n\nauthor \xe9\n";
    assert_eq!(out, expected);
}

#[test]
fn restack_rechecks_the_destination_before_publishing_and_respects_other_writers() {
    let fixture = Fixture::two_layers();
    fixture.advance_main("main.txt", "new\n");
    let plan = fixture.plan(&["a", "b"]);
    let writer = crate::git_actions::Writer::claim(&fixture.work).unwrap();
    assert!(fixture.restack(&plan).is_err());
    drop(writer);
    let runner = Git {
        dir: &fixture.work,
        remote: "origin",
        pin: &crate::git_actions::RemotePin::read(&fixture.work, "origin").unwrap(),
        deadline: Deadline::after(Duration::from_secs(120)),
    };
    let base = runner.fetch(&plan).unwrap();
    let heads = runner.rebase(&plan, &base).unwrap();
    git(
        &fixture.work,
        &[
            "config",
            "--add",
            "remote.origin.pushurl",
            fixture.bare.to_str().unwrap(),
        ],
    );
    git(
        &fixture.work,
        &[
            "config",
            "--add",
            "remote.origin.pushurl",
            fixture.bare.to_str().unwrap(),
        ],
    );
    let error = runner.publish(&plan, heads).unwrap_err().to_string();
    assert!(error.contains("single push destination"), "{error}");
}

#[tokio::test]
async fn a_revocation_after_rebase_stops_the_atomic_push() {
    let fixture = Fixture::two_layers();
    fixture.advance_main("main.txt", "new\n");
    let plan = fixture.plan(&["a", "b"]);
    let runner = Git {
        dir: &fixture.work,
        remote: "origin",
        pin: &crate::git_actions::RemotePin::read(&fixture.work, "origin").unwrap(),
        deadline: Deadline::after(Duration::from_secs(120)),
    };
    let base = runner.fetch(&plan).unwrap();
    let heads = runner.rebase(&plan, &base).unwrap();
    let revoked = crate::server::Permission::new(|| {
        Err(rein_protocol::ProtoError::plain(
            rein_protocol::ProtoErrorCode::Forbidden,
            "device removed",
        ))
    });
    let result =
        crate::server::checked_task(Some(revoked), async { runner.publish(&plan, heads) }).await;
    assert!(result.unwrap_err().to_string().contains("device removed"));
    for branch in plan.branches {
        assert_eq!(fixture.on_remote(&branch.name), branch.head);
    }
}
