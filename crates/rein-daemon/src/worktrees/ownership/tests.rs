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

    fn remove(&self, path: &Path, content: Content<'_>) -> Result<(), Refusal> {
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

const UNFINISHED: Content<'static> = Content::Unfinished { ignored: true };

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
    for (index, content) in [
        UNFINISHED,
        Content::Clean,
        Content::Discarded,
        Content::GivenUp,
    ]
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

/// A sign that a checkout holds what git's own look does not find keeps it and
/// its registration, also for a cancelled subagent whose own work may go. Rein
/// does not ask whether that is safe elsewhere. A person can give up all of it.
#[test]
fn any_sign_of_somebody_elses_work_keeps_a_checkout() {
    let fixture = Fixture::new();
    let library = Fixture::new();
    let url = library.repo.to_str().expect("path");
    let allow = "protocol.file.allow=always";
    let clone = |path: &Path| {
        std::fs::create_dir_all(path).expect("folder");
        run(path, &["clone", "-q", url, "."]);
    };
    type Sign<'a> = &'a dyn Fn(&Path);
    let signs: [(&str, &str, Sign<'_>); 11] = [
        ("own-ref", "a ref of its own: refs/worktree/keep", &|path| {
            run(path, &["update-ref", "refs/worktree/keep", "HEAD"]);
        }),
        ("own-name", "a ref of its own: WIP_HEAD", &|path| {
            run(path, &["update-ref", "WIP_HEAD", "HEAD"]);
        }),
        ("broken-ref", "could not read the refs", &|path| {
            let refs = admin(path).join("refs/bisect");
            std::fs::create_dir_all(&refs).expect("folder");
            std::fs::write(refs.join("bad"), "garbage\n").expect("ref");
        }),
        ("clone", "another git checkout at", &|path| {
            clone(&path.join("scratch.log/deep/clone"));
        }),
        ("renamed", "a bare git repository at", &|path| {
            clone(&path.join("clone.log"));
            std::fs::rename(path.join("clone.log/.git"), path.join("kept.log")).expect("rename");
            std::fs::remove_dir_all(path.join("clone.log")).expect("remove");
        }),
        ("worktree", "another git checkout at", &|path| {
            let inside = path.join("nested.log");
            let at = inside.to_str().expect("path");
            run(&fixture.repo, &["worktree", "add", "-q", "--detach", at]);
        }),
        ("away", "another worktree at", &|path| {
            let inside = path.join("nested.log");
            let at = inside.to_str().expect("path");
            run(&fixture.repo, &["worktree", "add", "-q", "--detach", at]);
            run(&fixture.repo, &["worktree", "lock", at]);
            std::fs::remove_dir_all(&inside).expect("its drive is away");
        }),
        ("submodule", "contains submodules", &|path| {
            run(
                path,
                &["-c", allow, "submodule", "--quiet", "add", url, "lib"],
            );
            run(path, &["commit", "-q", "-m", "lib"]);
        }),
        ("submodule-gone", "contains submodules", &|path| {
            run(
                path,
                &["-c", allow, "submodule", "--quiet", "add", url, "lib"],
            );
            run(path, &["commit", "-q", "-m", "lib"]);
            run(path, &["submodule", "--quiet", "deinit", "--all"]);
        }),
        ("assumed", "files hidden from git status", &|path| {
            run(path, &["update-index", "--assume-unchanged", "a.txt"]);
        }),
        ("skipped", "files hidden from git status", &|path| {
            run(path, &["update-index", "--skip-worktree", "a.txt"]);
        }),
    ];
    for (name, expected, sign) in signs {
        let path = fixture.whole(name);
        sign(&path);
        for content in [
            UNFINISHED,
            Content::Unfinished { ignored: false },
            Content::Clean,
            Content::Discarded,
        ] {
            let refused = fixture.remove(&path, content).expect_err(name).to_string();
            assert!(refused.contains(expected), "{name}: {refused}");
        }
        assert!(path.join("a.txt").is_file(), "{name}");
        assert!(fixture.registered_at(&path), "{name}");
        fixture.remove(&path, Content::GivenUp).expect(name);
        fixture.assert_gone(&path);
    }

    // The look is bounded, and one that hits its bound is a sign too.
    let path = fixture.whole("slow");
    super::super::NESTED_SCAN_LIMIT.with(|limit| limit.set(Some(Duration::ZERO)));
    let refused = fixture.remove(&path, Content::Clean);
    super::super::NESTED_SCAN_LIMIT.with(|limit| limit.set(None));
    assert!(matches!(refused, Err(Refusal::Holds { .. })), "{refused:?}");
    // What a sparse checkout leaves out hides nothing.
    run(&path, &["sparse-checkout", "set", "--no-cone", "/a.txt"]);
    assert!(!path.join("b/c.txt").exists());
    fixture.remove(&path, Content::Clean).expect("plain");
    fixture.assert_gone(&path);
}

/// Git calls a checkout clean that has files where a submodule belongs.
#[test]
fn a_file_where_a_submodule_belongs_keeps_a_checkout() {
    let fixture = Fixture::new();
    let library = Fixture::new();
    let allow = "protocol.file.allow=always";
    let url = library.repo.to_str().expect("path");
    let add = ["-c", allow, "submodule", "--quiet", "add", url, "library"];
    run(&fixture.repo, &add);
    run(&fixture.repo, &["commit", "-q", "-m", "library"]);

    let path = fixture.whole("unpopulated");
    std::fs::write(path.join("library/notes.md"), "mine").expect("file");
    for content in [UNFINISHED, Content::Clean] {
        let refused = fixture.remove(&path, content).expect_err("holds a file");
        assert!(refused.to_string().contains("library"), "{refused}");
    }
    assert!(path.join("library/notes.md").is_file());
    std::fs::remove_file(path.join("library/notes.md")).expect("moved out");
    fixture.remove(&path, Content::Clean).expect("plain");
    fixture.assert_gone(&path);

    // One never checked out is made; one cut short with files in it is named;
    // one that was checked out is left alone.
    let path = fixture.whole("unmade");
    let unmade = vec![(path.clone(), PathBuf::from("library"))];
    assert_eq!(unmade_submodules(&path, true).expect("read"), unmade);
    run(
        &path,
        &["-c", allow, "submodule", "--quiet", "update", "--init"],
    );
    assert!(unmade_submodules(&path, true).expect("read").is_empty());
    let index = git::gitfile_target(&path.join("library/.git")).expect("its repository");
    std::fs::remove_file(index.join("index")).expect("as before its checkout");
    let error = unmade_submodules(&path, true).expect_err("cut short");
    assert!(error.contains("library"), "{error}");
}

/// What a killed git left goes, only of the submodule that is to be made: not the
/// lock in one inside another, nor in one that was removed from the checkout, nor
/// while a git that runs may hold it.
#[test]
fn only_what_a_dead_git_left_of_the_unmade_submodule_is_removed() {
    let inner = Fixture::new();
    let library = Fixture::new();
    let allow = "protocol.file.allow=always";
    let add = |to: &Path, from: &Fixture, name: &str, at: &str| {
        let url = from.repo.to_str().expect("path");
        let add = ["-c", allow, "submodule", "--quiet", "add", "--name", name];
        run(to, &[&add[..], &[url, at]].concat());
    };
    add(&library.repo, &inner, "inner", "inner");
    run(&library.repo, &["commit", "-q", "-m", "inner"]);
    let fixture = Fixture::new();
    let path = fixture.whole("locks");
    // Its name is not its path.
    for (name, at) in [
        ("made", "made"),
        ("named", "libs/unmade"),
        ("removed", "removed"),
    ] {
        add(&path, &library, name, at);
    }
    run(&path, &["rm", "-q", "--cached", "removed"]);
    std::fs::remove_dir_all(path.join("removed")).expect("remove");
    let update = ["-c", allow, "submodule", "--quiet", "update", "--init"];
    run(&path.join("made"), &update);
    let modules = admin(&path).join("modules");
    let lock = |repository: &str| {
        let repository = modules.join(repository);
        std::fs::remove_file(repository.join("index")).expect("never written");
        std::fs::write(repository.join("index.lock"), "half").expect("lock");
        repository.join("index.lock")
    };
    let nested = lock("made/modules/inner");
    let removed = lock("removed");
    let unmade = lock("named");
    let name = Path::new("libs/unmade");
    // As the message about its files says; git's own link to it went, too.
    std::fs::remove_dir_all(path.join(name)).expect("remove");
    let untouched = || {
        for lock in [&nested, &removed] {
            assert_eq!(std::fs::read(lock).expect("kept"), b"half");
        }
    };

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        // As git runs: in the checkout.
        let mut git = std::process::Command::new("sleep")
            .arg("60")
            .current_dir(path.join("b"))
            .spawn()
            .expect("sleep");
        let refused = release_unmade(&path, name, &path);
        git.kill().expect("kill");
        git.wait().expect("wait");
        assert!(refused.expect_err("held").contains("Close it"));
        assert!(unmade.exists());
        untouched();
    }

    release_unmade(&path, name, &path).expect("nobody holds it");
    assert!(!unmade.exists() && modules.join("named/HEAD").is_file());
    untouched();
    release_unmade(&path, Path::new("nowhere"), &path).expect("nothing there");
    release_unmade(&path, Path::new("made"), &path).expect("it was made");
    untouched();
    assert!(modules.join("made/index").is_file());

    // One whose clone never came to its end goes, unless somebody has a branch
    // there.
    let half = modules.join("named");
    std::fs::write(half.join("HEAD"), "ref: refs/heads/.invalid\n").expect("HEAD");
    let refused = release_unmade(&path, name, &path).expect_err("a branch");
    assert!(refused.contains(&half.display().to_string()), "{refused}");
    std::fs::remove_dir_all(half.join("refs/heads")).expect("refs");
    std::fs::create_dir(half.join("refs/heads")).expect("refs");
    release_unmade(&path, name, &path).expect("nobody's");
    assert!(!half.exists());
    untouched();
}

/// A commit that only a ref of the worktree itself names stays with it, with the
/// folder or without, in both formats git keeps refs in. Once the ref is gone,
/// the empty folders git leaves for it keep nothing.
#[test]
fn a_ref_only_the_worktree_has_keeps_its_registration() {
    for format in ["files", "reftable"] {
        let fixture = Fixture::new();
        // Before git 2.45 there is only one format.
        let migrated = git::run(
            &fixture.repo,
            ["refs", "migrate", &format!("--ref-format={format}")],
        );
        if format != "files" && migrated.is_err() {
            continue;
        }
        let path = fixture.whole("refs");
        run(&path, &["checkout", "-q", "--detach"]);
        run(&path, &["commit", "-q", "--allow-empty", "-m", "only here"]);
        let commit = git::run(&path, ["rev-parse", "HEAD"]).expect("HEAD");
        let refused = fixture.remove(&path, Content::Clean).expect_err("detached");
        assert!(
            refused.to_string().contains("on no branch"),
            "{format}: {refused}"
        );
        for name in ["refs/worktree/keep", "WIP_HEAD"] {
            run(&path, &["update-ref", name, &commit]);
            run(&path, &["checkout", "-q", "refs"]);
            let admin = admin(&path);
            let kept = || {
                let git_dir = format!("--git-dir={}", admin.display());
                git::run(&fixture.repo, [git_dir.as_str(), "rev-parse", name]).expect("resolves")
            };
            let away = fixture.beside("away");
            for gone in [false, true] {
                if gone {
                    std::fs::rename(&path, &away).expect("away");
                }
                for content in [UNFINISHED, Content::Clean, Content::Discarded] {
                    let refused = fixture
                        .remove(&path, content)
                        .expect_err("kept")
                        .to_string();
                    assert!(refused.contains(name), "{format}, gone {gone}: {refused}");
                }
                assert_eq!(kept(), commit, "{format}, gone {gone}");
            }
            std::fs::rename(&away, &path).expect("back");
            run(&path, &["update-ref", "-d", name]);
        }
        fixture.remove(&path, Content::Clean).expect("nothing left");
        fixture.assert_gone(&path);
    }
}

/// Git makes the folders above a submodule's repository first, and leaves them
/// when the clone fails. They are no repository.
#[test]
fn the_folders_a_failed_clone_leaves_are_no_submodule() {
    let fixture = Fixture::new();
    for content in [UNFINISHED, Content::Clean, Content::Discarded] {
        let path = fixture.whole("empty-modules");
        let modules = admin(&path).join("modules");
        std::fs::create_dir_all(modules.join("vendor/deep")).expect("folders");
        std::fs::create_dir_all(modules.join("third/lib/objects")).expect("a repository");
        let refused = fixture.remove(&path, content).expect_err("a repository");
        assert!(refused.to_string().contains("submodules"), "{refused}");
        std::fs::remove_dir(modules.join("third/lib/objects")).expect("remove");
        fixture.remove(&path, content).expect("only folders");
        fixture.assert_gone(&path);
        run(&fixture.repo, &["branch", "-q", "-D", "empty-modules"]);
    }
}

/// Only the registration that was asked about is dropped, not against a lock,
/// not one that keeps a submodule's commits, and not one whose folder is back,
/// however clean it is and however late it came.
#[test]
fn a_registration_is_dropped_only_for_its_owner_and_without_a_folder() {
    let fixture = Fixture::new();
    let path = fixture.whole("gone");
    let away = fixture.beside("away");
    std::fs::rename(&path, &away).expect("away");
    let theirs = |theirs: bool| move |_: &Path, _: bool| theirs;
    let forget_with = |yes: bool, content: Content<'_>, before: &dyn Fn()| {
        forget(&fixture.repo, &path, &theirs(yes), content, &|_| {
            before();
            Ok(())
        })
    };
    let forget = |yes: bool, content: Content<'_>| forget_with(yes, content, &|| ());
    let all = [Content::Clean, Content::Discarded, Content::GivenUp];
    let at = path.to_str().expect("path");
    let modules = admin_of(&fixture, &path).join("modules");
    for content in all {
        assert!(matches!(forget(false, content), Err(Refusal::NotTheirs(_))));
        run(&fixture.repo, &["worktree", "lock", at]);
        assert_eq!(forget(true, content), Err(Refusal::Locked));
        run(&fixture.repo, &["worktree", "unlock", at]);

        std::fs::rename(&away, &path).expect("back");
        forget(true, content).expect_err("its folder is there");
        std::fs::rename(&path, &away).expect("away");
        let back = || std::fs::rename(&away, &path).expect("back");
        forget_with(true, content, &back).expect_err("back at the last moment");
        assert!(path.join("a.txt").is_file());
        assert!(fixture.registered_at(&path));
        std::fs::rename(&path, &away).expect("away");
    }
    std::fs::create_dir_all(modules.join("library/objects")).expect("a submodule's");
    for content in [Content::Clean, Content::Discarded] {
        let refused = forget(true, content).expect_err("its commits");
        assert!(refused.to_string().contains("submodules"), "{refused}");
    }
    assert!(modules.join("library").is_dir());
    std::fs::remove_dir_all(&modules).expect("remove");

    forget(true, Content::Clean).expect("its own");
    assert!(!fixture.registered_at(&path));
    forget(false, Content::Clean).expect("nothing is left to drop");
}

/// The admin dir of the registration at `path`, whose folder may be gone.
fn admin_of(fixture: &Fixture, path: &Path) -> PathBuf {
    let snapshot = git::registrations(&fixture.repo).expect("list");
    let admins = snapshot.admin_dirs(&git::norm_listed(path));
    admins.expect("registered")[0].clone()
}

/// An identity is one registration's, whether or not rein marked it, and stays
/// the same for as long as that is there.
#[test]
fn an_identity_is_one_registrations() {
    let fixture = Fixture::new();
    let path = fixture.beside("by-hand");
    let at = path.to_str().expect("path");
    let add = || run(&fixture.repo, &["worktree", "add", "-q", "--detach", at]);
    let now = || identity(&admin(&path)).expect("an identity");
    add();
    let first = now();
    std::fs::write(path.join("a.txt"), "work").expect("file");
    run(&path, &["checkout", "-q", "-b", "by-hand"]);
    run(&fixture.repo, &["worktree", "lock", at]);
    run(&fixture.repo, &["worktree", "unlock", at]);
    assert_eq!(now(), first);
    run(&fixture.repo, &["worktree", "remove", "--force", at]);
    add();
    assert_ne!(now(), first);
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
