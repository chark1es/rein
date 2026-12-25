use super::*;

fn run(dir: &Path, args: &[&str]) {
    git::run(dir, args).unwrap_or_else(|error| panic!("git {args:?}: {error}"));
}

/// A repository with `a.txt`, `b/c.txt` and an ignore rule, and room beside it.
struct Fixture {
    root: tempfile::TempDir,
    repo: PathBuf,
}

const TOKEN: &str = "mine";

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("root");
        let repo = git::norm(root.path()).join("repo");
        std::fs::create_dir(&repo).expect("repo");
        run(&repo, &["init", "-q", "-b", "main"]);
        run(&repo, &["config", "user.email", "own@example.invalid"]);
        run(&repo, &["config", "user.name", "own"]);
        std::fs::create_dir(repo.join("b")).expect("folder");
        std::fs::write(repo.join("a.txt"), "a\n").expect("file");
        std::fs::write(repo.join("b/c.txt"), "c\n").expect("file");
        std::fs::write(repo.join(".gitignore"), "*.log\n").expect("file");
        run(&repo, &["add", "."]);
        run(&repo, &["commit", "-q", "-m", "init"]);
        Self { root, repo }
    }

    fn beside(&self, name: &str) -> PathBuf {
        git::norm(self.root.path()).join(name)
    }

    /// A worktree as a create or restore of rein's leaves it when it is killed
    /// before the checkout, with the token it wrote.
    fn registered(&self, name: &str) -> PathBuf {
        let path = self.beside(name);
        let at = path.to_str().expect("path");
        run(
            &self.repo,
            &["worktree", "add", "-q", "--no-checkout", "-b", name, at],
        );
        assert!(mark(&admin(&path), TOKEN));
        path
    }

    /// The same with its files.
    fn whole(&self, name: &str) -> PathBuf {
        let path = self.registered(name);
        run(&path, &["checkout", "-q", name]);
        path
    }

    fn remove(&self, path: &Path, content: Content) -> Result<(), Refusal> {
        remove(&Removal {
            path,
            common_dir: &self.repo,
            token: TOKEN,
            claimed: false,
            content,
            running: &|| in_use(path),
            before: &|_| Ok(()),
        })
    }

    fn registered_at(&self, path: &Path) -> bool {
        let registrations = git::registrations(&self.repo).expect("list");
        registrations
            .iter()
            .any(|found| found.path == git::norm_listed(path))
    }

    fn assert_gone(&self, path: &Path) {
        assert!(!path.exists());
        assert!(!self.registered_at(path));
    }
}

fn admin(path: &Path) -> PathBuf {
    git::checkout_at(path).expect("a checkout").admin
}

const UNFINISHED: Content = Content::Unfinished { ignored: true };

/// What an interrupted checkout left goes when git could write all of it again,
/// and stays with anything else in it.
#[test]
fn an_unfinished_checkout_goes_only_without_anybody_elses_file() {
    let fixture = Fixture::new();
    // Nothing checked out, and some of it.
    let path = fixture.registered("empty");
    fixture.remove(&path, UNFINISHED).expect("nothing in it");
    fixture.assert_gone(&path);
    let partial = |name: &str| {
        let path = fixture.registered(name);
        std::fs::write(path.join("a.txt"), "a\n").expect("file");
        path
    };
    let path = partial("partial");
    fixture.remove(&path, UNFINISHED).expect("as git wrote it");
    fixture.assert_gone(&path);

    for (name, file) in [
        ("untracked", "notes.md"),
        ("modified", "a.txt"),
        ("other", "b/c.txt"),
        ("ignored", "env.log"),
    ] {
        let path = partial(name);
        std::fs::create_dir_all(path.join("b")).expect("folder");
        std::fs::write(path.join(file), "mine\n").expect("file");
        let refused = fixture.remove(&path, UNFINISHED).expect_err(name);
        let Refusal::Holds { files, .. } = &refused else {
            panic!("{name}: {refused:?}");
        };
        assert_eq!(files, &[file.to_owned()], "{name}");
        assert!(refused.to_string().contains(file), "{refused}");
        let kept = std::fs::read_to_string(path.join(file)).expect("kept");
        assert_eq!(kept, "mine\n", "{name}");
        assert!(fixture.registered_at(&path), "{name}");
    }

    // A folder nothing but a file somebody made is in.
    let path = fixture.registered("only-theirs");
    std::fs::write(path.join("notes.md"), "mine\n").expect("file");
    fixture.remove(&path, UNFINISHED).expect_err("theirs");
    assert!(path.join("notes.md").is_file());
}

/// Whole files go unless git calls something in them work. What git ignores
/// goes with a create nobody saw, and not with a restore in a known place.
#[test]
fn a_whole_checkout_goes_only_when_git_calls_it_clean() {
    let fixture = Fixture::new();
    let path = fixture.whole("clean");
    fixture.remove(&path, UNFINISHED).expect("clean");
    fixture.assert_gone(&path);

    let path = fixture.whole("log");
    std::fs::write(path.join("env.log"), "x").expect("file");
    fixture.remove(&path, UNFINISHED).expect_err("ignored");
    let seen = Content::Unfinished { ignored: false };
    fixture.remove(&path, seen).expect("git's contract");
    fixture.assert_gone(&path);

    type Change<'a> = &'a dyn Fn(&Path);
    let changes: [(&str, Change<'_>); 5] = [
        ("staged", &|path| {
            std::fs::write(path.join("new.txt"), "new").expect("file");
            run(path, &["add", "new.txt"]);
        }),
        ("hidden", &|path| {
            run(path, &["update-index", "--assume-unchanged", "a.txt"]);
            std::fs::write(path.join("a.txt"), "hidden").expect("file");
        }),
        ("detached", &|path| {
            run(path, &["checkout", "-q", "--detach"]);
            run(
                path,
                &["commit", "-q", "--allow-empty", "-m", "on no branch"],
            );
        }),
        ("bisecting", &|path| run(path, &["bisect", "start"])),
        ("edited", &|path| {
            std::fs::write(path.join("a.txt"), "edited").expect("file");
        }),
    ];
    for (name, change) in changes {
        let path = fixture.whole(name);
        change(&path);
        for content in [UNFINISHED, Content::Clean] {
            let refused = fixture.remove(&path, content).expect_err(name);
            assert!(
                matches!(refused, Refusal::Holds { .. }),
                "{name}: {refused:?}"
            );
        }
        assert!(path.join("b/c.txt").is_file(), "{name}");
    }
}

/// Neither a given up checkout nor one with nothing in it goes against a lock,
/// a program that works there, or without the token.
#[test]
fn a_lock_a_program_and_a_missing_token_each_keep_a_checkout() {
    let fixture = Fixture::new();
    for (index, content) in [UNFINISHED, Content::Clean, Content::GivenUp]
        .into_iter()
        .enumerate()
    {
        let name = format!("kept-{index}");
        let path = fixture.whole(&name);
        let at = path.to_str().expect("path").to_owned();
        run(&fixture.repo, &["worktree", "lock", &at]);
        assert_eq!(fixture.remove(&path, content), Err(Refusal::Locked));
        run(&fixture.repo, &["worktree", "unlock", &at]);

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            let mut program = std::process::Command::new("sleep")
                .arg("60")
                .current_dir(path.join("b"))
                .spawn()
                .expect("sleep");
            let refused = fixture.remove(&path, content);
            program.kill().expect("kill");
            program.wait().expect("wait");
            assert_eq!(refused, Err(Refusal::InUse));
        }

        let marker = admin(&path).join(OWNER_MARKER);
        for token in ["theirs", ""] {
            std::fs::write(&marker, token).expect("marker");
            let refused = fixture.remove(&path, content).expect_err("not its own");
            assert!(matches!(refused, Refusal::NotTheirs(_)), "{refused:?}");
        }
        assert!(!mark(&path.join("nowhere"), TOKEN));
        std::fs::write(&marker, TOKEN).expect("marker");
        assert!(path.join("a.txt").is_file());
        fixture.remove(&path, content).expect("free, and its own");
        fixture.assert_gone(&path);
    }
}

/// Another worktree of the same repository that took the place between the look
/// and the removal is not removed for the first one.
#[test]
fn one_that_takes_the_place_during_the_look_stays() {
    let fixture = Fixture::new();
    let path = fixture.whole("first");
    let at = path.to_str().expect("path");
    let away = fixture.beside("away");
    let swap = |_: &Path| {
        run(
            &fixture.repo,
            &["worktree", "move", at, away.to_str().expect("path")],
        );
        run(
            &fixture.repo,
            &["worktree", "add", "-q", "-b", "second", at],
        );
        std::fs::write(path.join("new.txt"), "new").expect("file");
        Ok(())
    };
    let refused = remove(&Removal {
        path: &path,
        common_dir: &fixture.repo,
        token: TOKEN,
        claimed: true,
        content: Content::GivenUp,
        running: &|| false,
        before: &swap,
    })
    .expect_err("another one");
    assert!(matches!(refused, Refusal::NotTheirs(_)), "{refused:?}");
    assert!(path.join("new.txt").is_file());
    assert!(away.join("a.txt").is_file());
}

/// The claim of the folder stands in for the token only until there is a file:
/// a person's own checkout on the same branch looks the same from then on.
#[test]
fn a_claim_proves_only_a_checkout_without_files() {
    let fixture = Fixture::new();
    let claimed = |path: &Path| {
        remove(&Removal {
            path,
            common_dir: &fixture.repo,
            token: TOKEN,
            claimed: true,
            content: UNFINISHED,
            running: &|| false,
            before: &|_| Ok(()),
        })
    };
    let unmarked = |path: &Path| std::fs::remove_file(admin(path).join(OWNER_MARKER));
    let path = fixture.registered("killed");
    unmarked(&path).expect("marker");
    assert!(
        fixture.remove(&path, UNFINISHED).is_err(),
        "no proof at all"
    );
    claimed(&path).expect("killed before the token");
    fixture.assert_gone(&path);

    let path = fixture.whole("by-hand");
    unmarked(&path).expect("marker");
    assert!(matches!(claimed(&path), Err(Refusal::NotTheirs(_))));
    assert!(path.join("a.txt").is_file());
}

/// Git calls a checkout clean that has files where a submodule belongs, and
/// refuses one whose submodules rein itself checked out.
#[test]
fn submodules_are_looked_into() {
    let fixture = Fixture::new();
    let library = Fixture::new();
    let allow = "protocol.file.allow=always";
    let url = library.repo.to_str().expect("path");
    run(
        &fixture.repo,
        &["-c", allow, "submodule", "--quiet", "add", url, "library"],
    );
    run(&fixture.repo, &["commit", "-q", "-m", "library"]);

    let path = fixture.whole("unpopulated");
    std::fs::write(path.join("library/notes.md"), "mine").expect("file");
    for content in [UNFINISHED, Content::Clean] {
        let refused = fixture.remove(&path, content).expect_err("holds a file");
        assert!(refused.to_string().contains("library"), "{refused}");
    }
    assert!(path.join("library/notes.md").is_file());

    let update = ["-c", allow, "submodule", "--quiet", "update", "--init"];
    let populated = |name: &str| {
        let path = fixture.whole(name);
        run(&path, &update);
        path
    };
    let path = populated("populated");
    assert!(unmade_submodules(&path, true).expect("read").is_empty());
    // Cut short: some files of it are not there.
    std::fs::remove_file(path.join("library/a.txt")).expect("remove");
    fixture
        .remove(&path, UNFINISHED)
        .expect("all from its remote");
    fixture.assert_gone(&path);

    let path = populated("edited");
    std::fs::write(path.join("library/a.txt"), "mine").expect("file");
    let refused = fixture.remove(&path, UNFINISHED).expect_err("an edit");
    assert!(refused.to_string().contains("a.txt"), "{refused}");

    let path = populated("committed");
    let inside = path.join("library");
    run(&inside, &["config", "user.email", "own@example.invalid"]);
    run(&inside, &["config", "user.name", "own"]);
    run(&inside, &["commit", "-q", "--allow-empty", "-m", "mine"]);
    let refused = fixture.remove(&path, UNFINISHED).expect_err("a commit");
    assert!(
        refused.to_string().contains("commits of its own"),
        "{refused}"
    );
    // It was checked out, so finishing a restore leaves it alone.
    assert!(unmade_submodules(&path, true).expect("read").is_empty());

    // One never checked out is made; one cut short with files in it is named.
    let path = fixture.whole("unmade");
    let unmade = vec![(path.clone(), PathBuf::from("library"))];
    assert_eq!(unmade_submodules(&path, true).expect("read"), unmade);
    run(&path, &update);
    let index = git::gitfile_target(&path.join("library/.git")).expect("its repository");
    std::fs::remove_file(index.join("index")).expect("as before its checkout");
    let error = unmade_submodules(&path, true).expect_err("cut short");
    assert!(error.contains("library"), "{error}");
}

/// Only the registration that was asked about is dropped, not against a lock,
/// and not one whose folder is back.
#[test]
fn a_registration_is_dropped_only_for_its_owner() {
    let fixture = Fixture::new();
    let path = fixture.whole("gone");
    let away = fixture.beside("away");
    std::fs::rename(&path, &away).expect("away");
    let theirs = |theirs: bool| move |_: &Path, _: bool| theirs;
    let forget =
        |yes: bool, settled: bool| forget(&fixture.repo, &path, &theirs(yes), settled, &|_| Ok(()));
    assert!(matches!(forget(false, true), Err(Refusal::NotTheirs(_))));
    let at = path.to_str().expect("path");
    run(&fixture.repo, &["worktree", "lock", at]);
    assert_eq!(forget(true, true), Err(Refusal::Locked));
    run(&fixture.repo, &["worktree", "unlock", at]);
    assert!(fixture.registered_at(&path));

    std::fs::rename(&away, &path).expect("back");
    std::fs::write(path.join("a.txt"), "edited").expect("file");
    assert!(forget(true, true).is_err(), "git finds the edit");
    assert!(path.join("a.txt").is_file());
    std::fs::rename(&path, &away).expect("away");

    forget(true, false).expect("its own");
    assert!(!fixture.registered_at(&path));
    forget(false, false).expect("nothing is left to drop");
}

/// A row without the token knows the one its own create minted: by the time,
/// and by the claim of its folder. Not an older one, nor a newer.
#[test]
fn a_row_without_the_token_knows_the_one_of_its_own_create() {
    let fixture = Fixture::new();
    let location = fixture.beside("worktrees");
    let path = location.join("repo").join("feat-x");
    let at = path.to_str().expect("path");
    run(
        &fixture.repo,
        &["worktree", "add", "-q", "-b", "feat/x", at],
    );
    let token = uuid::Uuid::now_v7().simple().to_string();
    assert!(mark(&admin(&path), &token));
    let claims = location.join(".claims");
    std::fs::create_dir(&claims).expect("claims");
    let claim = claims.join("repo--feat-x.lock");
    std::fs::write(&claim, &token).expect("claim");

    let made = minted(&token).expect("a time");
    let common = fixture.repo.join(".git");
    let row = |from, by| Claimant {
        path: &path,
        common_dir: &common,
        branch: None,
        token: None,
        restoring: None,
        minted: Some(Minted { from, by }),
    };
    let standing = |row: Claimant<'_>| row.present().map(|(standing, _)| standing);
    let minute = 60_000;
    assert_eq!(standing(row(made - 5, made + 5)), Some(Standing::Own));
    assert_eq!(standing(row(made + minute, made + 2 * minute)), None);
    assert_eq!(standing(row(made - 2 * minute, made - minute)), None);
    // Whatever the repository's place was when the row was written.
    let moved = fixture.beside("elsewhere");
    let elsewhere = Claimant {
        common_dir: &moved,
        ..row(made - 5, made + 5)
    };
    assert_eq!(standing(elsewhere), Some(Standing::Own));
    // Once a token is recorded, it decides.
    let recorded = Claimant {
        token: Some("another"),
        ..row(made - 5, made + 5)
    };
    assert_eq!(standing(recorded), None);

    std::fs::write(&claim, "another create's").expect("claim");
    assert_eq!(standing(row(made - 5, made + 5)), None);
    // Then only the recorded branch at the plain path is gone on with.
    let on_branch = Claimant {
        branch: Some("feat/x"),
        ..row(made - 5, made + 5)
    };
    assert_eq!(standing(on_branch), Some(Standing::Replacement));
    let elsewhere = Claimant {
        common_dir: &moved,
        ..on_branch
    };
    assert_eq!(standing(elsewhere), None);
    run(&path, &["checkout", "-q", "--detach"]);
    assert_eq!(standing(on_branch), None);
}
