//! Removing a thread's worktree with the project's own command (ADR-280).
//!
//! `worktree.remove` in `rein.json` stands in for the step that takes the
//! checkout away. It applies only to a worktree rein made for a thread, and
//! only after every check rein's own removal makes: the entry is not in use,
//! the folder proves to be that worktree's checkout, and (without force) it
//! holds no work. What the command leaves behind is then finished by the
//! ordinary path: a registration whose folder is gone is dropped there.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rein_protocol::TrackedWorktree;

use super::{
    LOCKED, NOT_PROVEN, Prepared, checkout_at, clear_reason, content, exact_registration, git,
    ownership, snapshot, trash, verify_current,
};
use crate::process_tree::Cancel;
use crate::project_config::ProjectConfigStore;
use crate::project_config::worktree_commands::{
    self, NotApproved, REMOVE_FAILED, REMOVE_LIMIT, REMOVE_NOT_APPROVED, WorktreeStep,
    WorktreeTarget,
};

/// Why the automatic cleanup (ADR-267) leaves a worktree to a person.
pub(super) const LEFT_TO_A_PERSON: &str = "the project's rein.json has its own worktree remove command, which the cleanup does not run; remove it in the list of worktrees";

/// Whether the project at `repo` names a remove command, approved or not.
/// Blocking.
pub(super) fn declared(store: Option<&Arc<ProjectConfigStore>>, repo: &Path) -> bool {
    store.is_some_and(|store| {
        !matches!(
            worktree_commands::resolve(store, repo, WorktreeStep::Remove),
            Ok(None)
        )
    })
}

/// Runs the project's remove command for `entry`, when it applies. Blocking.
///
/// Answers the state [`super::execute`] then starts from: the folder gone
/// when the command took it away, or `prepared` unchanged when rein removes
/// it itself (no command, not a worktree rein made, or a forced removal whose
/// command is not approved or did not work).
pub(super) fn remove_first(
    entry: &TrackedWorktree,
    force: bool,
    prepared: Prepared,
    store: Option<&Arc<ProjectConfigStore>>,
    commons: &git::CommonDirs,
) -> Result<Prepared, String> {
    // A subagent's worktree is rein's own from start to end.
    let Some(store) = store.filter(|_| !entry.owned && prepared.was_dir) else {
        return Ok(prepared);
    };
    let path = PathBuf::from(&entry.path);
    let repo = PathBuf::from(&entry.repo);
    let (common, registrations) = snapshot(&repo, commons)?;
    // Anything unusual about the registration is refused by the ordinary
    // path, in its own words.
    let Some(registration) = exact_registration(&registrations, &path) else {
        return Ok(prepared);
    };
    let admin = match registrations.admin_dirs(&path) {
        Ok([admin]) => admin.clone(),
        _ => return Ok(prepared),
    };
    if !super::create::made_by_rein(&admin, &path) {
        return Ok(prepared);
    }
    // The main checkout's file: the worktree's own copy is the agent's to edit.
    let command = match worktree_commands::resolve(store, &repo, WorktreeStep::Remove) {
        Ok(Some(command)) => command,
        Ok(None) => return Ok(prepared),
        Err(NotApproved) if force => return Ok(prepared),
        Err(NotApproved) => return Err(REMOVE_NOT_APPROVED.into()),
    };
    if registration.locked {
        return Err(LOCKED.into());
    }
    if !checkout_at(&path)? {
        return Ok(Prepared {
            was_dir: false,
            ..prepared
        });
    }
    verify_current(
        entry,
        &registrations,
        &common,
        true,
        force,
        prepared.unseen,
        false,
    )?;
    trash::prove(&path, &admin).map_err(|why| {
        tracing::info!(path = %path.display(), "a worktree to remove did not prove its identity: {why}");
        NOT_PROVEN.to_owned()
    })?;
    // The same last check as before rein's own removal (ADR-264).
    ownership::may_delete(&ownership::Delete {
        admin: &admin,
        path: &path,
        folder: &path,
        whose: ownership::Whose::Picked(prepared.identity.as_deref()),
        content: content(force),
        running: &|| ownership::in_use(&path),
        own_lock: false,
    })
    .map_err(clear_reason)?;
    let target = WorktreeTarget {
        repo: &repo,
        path: &path,
        branch: entry.branch.as_deref(),
        base: None,
        new_branch: false,
        force,
    };
    crate::server::check_effect().map_err(|e| e.message)?;
    let ran = command.run(&target, &Cancel::new(), REMOVE_LIMIT);
    let gone = is_gone(&path);
    match ran {
        Ok(()) if gone => Ok(Prepared {
            was_dir: false,
            ..prepared
        }),
        // Remove anyway means it goes: rein takes over from here.
        Ok(()) if force => Ok(prepared),
        Ok(()) => Err(format!(
            "{REMOVE_FAILED} finished, but the folder is still there"
        )),
        Err(error) if force => {
            tracing::warn!(
                path = %path.display(),
                "the project's worktree remove command failed on a forced removal; rein removes it: {error}"
            );
            Ok(Prepared {
                was_dir: !gone,
                ..prepared
            })
        }
        Err(error) => Err(format!("{REMOVE_FAILED} failed: {error}")),
    }
}

fn is_gone(path: &Path) -> bool {
    matches!(path.symlink_metadata(), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
}

#[cfg(all(test, unix))]
mod tests {
    use chrono::Utc;
    use rein_protocol::{
        PROJECT_CONFIG_FILE, WorktreeOrigin, WorktreeRequest, WorktreeSettings, WorktreeStatus,
    };

    use super::*;
    use crate::project_config::read_folder;
    use crate::worktrees::create::{CreateError, ProjectWorktreeOptions, WorktreeBase};

    struct Fixture {
        repo: tempfile::TempDir,
        data: tempfile::TempDir,
        store: Arc<ProjectConfigStore>,
    }

    impl Fixture {
        fn new(worktree: serde_json::Value) -> Self {
            let repo = tempfile::tempdir().expect("repo");
            for args in [
                &["init", "-q", "-b", "main"][..],
                &["config", "user.email", "wt@rein.invalid"],
                &["config", "user.name", "rein test"],
            ] {
                git::run(repo.path(), args).expect("git");
            }
            std::fs::write(
                repo.path().join(PROJECT_CONFIG_FILE),
                serde_json::json!({ "worktree": worktree }).to_string(),
            )
            .expect("rein.json");
            git::run(repo.path(), ["add", "."]).expect("add");
            git::run(repo.path(), ["commit", "-q", "-m", "init"]).expect("commit");
            Self {
                repo,
                data: tempfile::tempdir().expect("data"),
                store: Arc::new(ProjectConfigStore::in_memory()),
            }
        }

        fn approve(&self) {
            let hash = read_folder(self.repo.path()).hash.expect("hash");
            self.store
                .set_trust_covering(self.repo.path(), Some(&hash), true)
                .expect("approve");
        }

        /// A worktree made the way a thread's is, and its Settings row.
        fn worktree(&self) -> Result<TrackedWorktree, String> {
            let options = ProjectWorktreeOptions::resolve(&self.store, self.repo.path())?;
            let created = crate::worktrees::create::create_blocking_with(
                self.repo.path(),
                &WorktreeRequest::Generated(true),
                "Fix the login loop",
                &WorktreeSettings::default(),
                self.data.path(),
                None,
                WorktreeBase::Head,
                &options,
            )
            .map_err(|error: CreateError| error.to_string())?;
            created.keep();
            let now = Utc::now();
            let path = git::norm(&created.path);
            let (_, registrations) = snapshot(&created.repo, &git::CommonDirs::default())?;
            Ok(TrackedWorktree {
                identity: super::super::row_identity(&registrations, &path),
                path: path.to_string_lossy().into_owned(),
                repo: git::norm(&created.repo).to_string_lossy().into_owned(),
                branch: Some(created.branch.clone()),
                origin: WorktreeOrigin::Thread,
                status: WorktreeStatus::Settled,
                exists: true,
                dirty: Some(false),
                owned: false,
                subagent_id: None,
                task: None,
                accessed_by: Vec::new(),
                first_seen: now,
                last_seen: now,
            })
        }

        fn remove(&self, entry: &TrackedWorktree, force: bool) -> Result<bool, String> {
            remove_first(
                entry,
                force,
                Prepared {
                    was_dir: true,
                    identity: entry.identity.clone(),
                    last_look: None,
                    unseen: false,
                },
                Some(&self.store),
                &git::CommonDirs::default(),
            )
            .map(|prepared| prepared.was_dir)
        }

        fn ran(&self, name: &str) -> bool {
            self.repo.path().join(".git").join(name).exists()
        }
    }

    /// Both commands do what git would, and leave a marker in `.git`.
    fn both() -> serde_json::Value {
        serde_json::json!({
            "create": "git worktree add -q -b \"$REIN_WORKTREE_BRANCH\" \"$REIN_WORKTREE_PATH\" \"$REIN_WORKTREE_BASE\" && touch .git/created",
            "remove": "touch .git/removed && git worktree remove \"$REIN_WORKTREE_PATH\""
        })
    }

    #[test]
    fn approved_commands_make_and_remove_the_worktree() {
        let fixture = Fixture::new(both());
        let refused = fixture.worktree().expect_err("not approved");
        assert!(refused.contains("not approved"), "{refused}");
        assert!(!fixture.ran("created"));

        fixture.approve();
        let entry = fixture.worktree().expect("create");
        assert!(fixture.ran("created"));
        let path = PathBuf::from(&entry.path);
        assert!(path.join(PROJECT_CONFIG_FILE).is_file());
        assert_eq!(entry.branch.as_deref(), Some("rein/fix-the-login-loop"));

        // Work in it stops the command before it starts.
        std::fs::write(path.join("notes.txt"), "mine").unwrap();
        assert_eq!(
            fixture.remove(&entry, false),
            Err("has uncommitted changes".to_owned())
        );
        assert!(!fixture.ran("removed"));
        std::fs::remove_file(path.join("notes.txt")).unwrap();

        assert_eq!(fixture.remove(&entry, false), Ok(false), "the folder went");
        assert!(fixture.ran("removed"));
        assert!(!path.exists());
    }

    #[test]
    fn an_unapproved_remove_command_stops_a_plain_removal_only() {
        let fixture = Fixture::new(both());
        fixture.approve();
        let entry = fixture.worktree().expect("create");
        fixture.store.set_trust(fixture.repo.path(), None).unwrap();
        assert_eq!(
            fixture.remove(&entry, false),
            Err(REMOVE_NOT_APPROVED.to_owned())
        );
        // Remove anyway leaves it to rein, and never runs the command.
        assert_eq!(fixture.remove(&entry, true), Ok(true));
        assert!(!fixture.ran("removed"));
    }

    #[test]
    fn a_remove_command_that_leaves_the_folder_is_a_failure() {
        let fixture = Fixture::new(serde_json::json!({"remove": "true"}));
        fixture.approve();
        let entry = fixture.worktree().expect("create");
        let failed = fixture.remove(&entry, false).expect_err("left behind");
        assert!(failed.starts_with(REMOVE_FAILED), "{failed}");
        assert_eq!(fixture.remove(&entry, true), Ok(true));
    }

    #[test]
    fn a_create_command_that_makes_no_worktree_leaves_nothing() {
        let fixture = Fixture::new(serde_json::json!({
            "create": "mkdir -p \"$REIN_WORKTREE_PATH\" && touch \"$REIN_WORKTREE_PATH/x\""
        }));
        fixture.approve();
        let failed = fixture.worktree().expect_err("not a worktree");
        assert!(failed.contains("REIN_WORKTREE_PATH"), "{failed}");
        let branches = git::run(fixture.repo.path(), ["branch", "--list"]).unwrap();
        assert_eq!(branches.trim(), "* main");
        // Nothing holds the name: the next start gets it.
        let folder = fixture.data.path().join("worktrees");
        let left: Vec<_> = walk(&folder);
        assert!(left.is_empty(), "{left:?}");
    }

    /// Every folder below a project folder of `location`, `.claims` aside.
    fn walk(location: &Path) -> Vec<PathBuf> {
        let list = |dir: &Path| -> Vec<PathBuf> {
            std::fs::read_dir(dir)
                .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
                .unwrap_or_default()
        };
        list(location)
            .into_iter()
            .filter(|dir| !dir.ends_with(".claims"))
            .flat_map(|dir| list(&dir))
            .collect()
    }
}
