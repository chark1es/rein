//! This machine's worktree defaults: where new checkouts go and how their
//! branches are named.
//!
//! The settings live in `<data_dir>/worktree-settings.json`, beside the
//! tracker's database. They are per machine because the location is a path on
//! this host, and the daemon that would create the worktree reads them.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use rein_managed_policy::{ManagedPolicy, Section};
use rein_protocol::{MAX_CLEANUP_DAYS, WorktreeSettings};

use crate::managed_policy::ManagedSettings;

/// A validated `WorktreeSettings`, shared by the protocol edge and the
/// worktree creator.
#[derive(Clone)]
pub struct WorktreeSettingsStore {
    path: PathBuf,
    value: Arc<RwLock<WorktreeSettings>>,
    /// Only ever held for a moment: the receive loop takes a ticket here.
    order: Arc<Mutex<SaveOrder>>,
    /// Held by one ordered save at a time, across its write and fsync.
    writing: Arc<Mutex<()>>,
    /// What an administrator set for this machine.
    managed: ManagedSettings,
}

/// Keeps saves in the order they were asked for, though each checks the
/// location off the connection's receive loop (ADR-099).
#[derive(Default)]
struct SaveOrder {
    /// The last ticket handed out.
    issued: u64,
    /// The ticket of the save that applied last.
    applied: u64,
}

impl WorktreeSettingsStore {
    /// Opens `<data_dir>/worktree-settings.json`.
    ///
    /// An unreadable or malformed file falls back to the defaults with a
    /// warning: a bad preference must not stop the daemon from starting.
    pub fn open(data_dir: &Path) -> Result<Self, String> {
        Self::open_managed(data_dir, &Arc::default())
    }

    /// [`Self::open`] on a computer an administrator manages. A policy value
    /// that is no valid setting is an error: it cannot be enforced.
    pub fn open_managed(data_dir: &Path, policy: &Arc<ManagedPolicy>) -> Result<Self, String> {
        let managed = ManagedSettings::new(policy, Section::Worktrees);
        let path = data_dir.join("worktree-settings.json");
        let stored = std::fs::read(&path);
        let mut value = match &stored {
            Ok(bytes) => match serde_json::from_slice::<WorktreeSettings>(bytes) {
                // A value that no longer validates (saved before a check
                // existed, or edited by hand) must not stop the daemon: the
                // defaults are used and the next `set` fixes the file.
                Ok(settings) => normalize(settings).unwrap_or_else(|error| {
                    tracing::warn!(
                        %error,
                        path = %path.display(),
                        "ignoring invalid worktree settings; using defaults"
                    );
                    WorktreeSettings::default()
                }),
                Err(error) => {
                    tracing::warn!(
                        %error,
                        path = %path.display(),
                        "ignoring unreadable worktree settings"
                    );
                    WorktreeSettings::default()
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                WorktreeSettings::default()
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    path = %path.display(),
                    "could not read worktree settings; using defaults"
                );
                WorktreeSettings::default()
            }
        };
        if managed.active() {
            value = managed
                .effective(stored.as_deref().ok(), value)
                .and_then(normalize)
                .map_err(|error| format!("the managed policy: {error}"))?;
        }
        Ok(Self {
            path,
            value: Arc::new(RwLock::new(value)),
            order: Arc::default(),
            writing: Arc::default(),
            managed,
        })
    }

    /// An in-memory store for tests and embedders without a data directory.
    pub fn in_memory() -> Self {
        Self {
            path: PathBuf::new(),
            value: Arc::new(RwLock::new(WorktreeSettings::default())),
            order: Arc::default(),
            writing: Arc::default(),
            managed: ManagedSettings::new(&Arc::default(), Section::Worktrees),
        }
    }

    /// The current settings.
    pub fn get(&self) -> WorktreeSettings {
        self.value
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Check administrator locks before a client request inspects the filesystem.
    pub(crate) fn authorize(
        &self,
        settings: &WorktreeSettings,
    ) -> Result<(), rein_protocol::ProtoError> {
        self.managed.authorize(settings)
    }

    /// A ticket for one save, taken when the request arrives.
    pub fn ticket(&self) -> u64 {
        let mut order = self.order();
        order.issued += 1;
        order.issued
    }

    /// [`Self::set`] for the save that holds `ticket`. A save asked for
    /// later that already applied wins: this one changes nothing and returns
    /// the settings in force, so the result is the same as saving in order.
    ///
    /// Ordered saves run one at a time under their own lock, so the ticket
    /// lock is never held across the write and its fsync: a save arriving
    /// meanwhile takes its ticket at once.
    pub fn set_in_order(
        &self,
        ticket: u64,
        settings: WorktreeSettings,
    ) -> Result<WorktreeSettings, String> {
        let _writing = self
            .writing
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if ticket < self.order().applied {
            return Ok(self.get());
        }
        let saved = self.set(settings)?;
        self.order().applied = ticket;
        Ok(saved)
    }

    fn order(&self) -> std::sync::MutexGuard<'_, SaveOrder> {
        self.order
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Validates and saves new settings, returning what was saved.
    ///
    /// Without `naming` the stored choice stays: an app older than it saves
    /// the settings it knows and must not clear the rest (ADR-280). The same
    /// goes for `cleanup` (ADR-267).
    pub fn set(&self, mut settings: WorktreeSettings) -> Result<WorktreeSettings, String> {
        if settings.naming.is_none() {
            settings.naming = self.get().naming;
        }
        if settings.cleanup.is_none() {
            settings.cleanup = self.get().cleanup;
        }
        let settings = normalize(settings)?;
        self.managed.check(&settings)?;
        crate::server::check_effect().map_err(|e| e.message)?;
        if !self.path.as_os_str().is_empty() {
            let bytes = self
                .managed
                .encode(&self.path, &settings)
                .map_err(|error| format!("could not serialise worktree settings: {error}"))?;
            write_atomic(&self.path, &bytes)?;
        }
        *self
            .value
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = settings.clone();
        Ok(settings)
    }
}

/// Trims and validates settings: the location must be absolute or a `~` path,
/// and the branch prefix must be able to start a valid git branch name.
fn normalize(mut settings: WorktreeSettings) -> Result<WorktreeSettings, String> {
    // An explicit empty prefix is a choice (add nothing); only a missing field
    // falls back to the default, which serde supplies when reading.
    settings.location = match settings.location.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(location) => {
            validate_location(location)?;
            Some(location.to_owned())
        }
    };
    validate_prefix(&settings.branch_prefix)?;
    if let Some(naming) = &mut settings.naming {
        super::branch_naming::normalize(naming)?;
    }
    // Always sent, so a client knows this daemon has the cleanup (ADR-267).
    let cleanup = settings.cleanup.unwrap_or_default();
    if cleanup
        .after_days
        .is_some_and(|days| !(1..=MAX_CLEANUP_DAYS).contains(&days))
    {
        return Err(format!(
            "the worktree cleanup must wait 1 to {MAX_CLEANUP_DAYS} days"
        ));
    }
    settings.cleanup = Some(cleanup);
    Ok(settings)
}

/// Refuses a prefix that can only generate a name git will not accept.
///
/// The prefix is normalised exactly as the generator normalises it, then a
/// sample generated name is checked with the same guard the generator uses.
/// This catches the cases a person is likely to type (`.hidden`, `v1..2`) at
/// the point they can fix them; git still checks the final name at creation.
fn validate_prefix(prefix: &str) -> Result<(), String> {
    let cleaned = crate::worktrees::create::branch_prefix(prefix);
    let sample = format!("{cleaned}thread");
    if !crate::worktrees::create::is_valid_branch_name(&sample) {
        return Err(format!(
            "the branch prefix `{}` cannot start a valid git branch name: a name cannot contain `..`, start a part with `.`, or end a part with `.lock`",
            prefix.trim()
        ));
    }
    Ok(())
}

/// Whether `location` is an absolute path or a path rooted at the home folder.
pub fn validate_location(location: &str) -> Result<(), String> {
    if location == "~" || location.starts_with("~/") {
        return Ok(());
    }
    if location.starts_with('~') {
        return Err(format!(
            "the worktree location `{location}` must be an absolute path or start with `~/`"
        ));
    }
    if !Path::new(location).is_absolute() {
        return Err(format!(
            "the worktree location `{location}` must be an absolute path or start with `~/`"
        ));
    }
    Ok(())
}

/// Whether a worktree location resolved to `location` would put checkouts
/// inside the main checkout of `repo`.
///
/// Paths are resolved first, so `~/code/api/inside`, a symlinked location and a
/// relative `..` all compare as the filesystem sees them.
pub fn location_inside_repo(repo: &Path, location: &Path) -> bool {
    crate::worktrees::git::norm(location).starts_with(crate::worktrees::git::norm(repo))
}

/// Expands a validated location into a directory on this machine.
pub fn expand_location(location: &str, home: Option<&Path>) -> Result<PathBuf, String> {
    if location == "~" {
        return home
            .map(Path::to_path_buf)
            .ok_or_else(|| "the home folder could not be found for `~`".to_owned());
    }
    if let Some(rest) = location.strip_prefix("~/") {
        return home
            .map(|home| home.join(rest))
            .ok_or_else(|| "the home folder could not be found for `~`".to_owned());
    }
    Ok(PathBuf::from(location))
}

/// Writes the settings' `bytes` to `path` through a temporary file beside it, so a reader
/// sees either the old file or the new one.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    }
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "worktree-settings.json".to_owned());
    let temporary = path.with_file_name(format!(".{name}.{}.tmp", uuid::Uuid::now_v7().simple()));
    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        crate::server::check_effect().map_err(|e| std::io::Error::other(e.message))?;
        std::fs::rename(&temporary, path)?;
        Ok::<(), std::io::Error>(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result.map_err(|error| format!("could not save {}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use rein_protocol::WorktreeCleanup;

    use super::*;

    #[test]
    fn a_save_without_naming_keeps_the_stored_naming() {
        use rein_protocol::{BranchNaming, BranchPrefixStyle};
        let dir = tempfile::tempdir().expect("tempdir");
        let store = WorktreeSettingsStore::open(dir.path()).expect("open");
        let naming = BranchNaming {
            style: BranchPrefixStyle::Semantic,
            instructions: Some(" ticket first ".into()),
        };
        store
            .set(WorktreeSettings {
                naming: Some(naming),
                ..WorktreeSettings::default()
            })
            .expect("save");
        // What an older app sends.
        let saved = store
            .set(WorktreeSettings {
                branch_prefix: "team/".into(),
                ..WorktreeSettings::default()
            })
            .expect("save");
        let kept = saved.naming.expect("naming kept");
        assert_eq!(kept.style, BranchPrefixStyle::Semantic);
        assert_eq!(kept.instructions.as_deref(), Some("ticket first"));
        let reopened = WorktreeSettingsStore::open(dir.path()).expect("open");
        assert_eq!(reopened.get().naming, Some(kept));
        // The person turns it off.
        let cleared = store
            .set(WorktreeSettings {
                naming: Some(BranchNaming::default()),
                ..WorktreeSettings::default()
            })
            .expect("save");
        assert_eq!(cleared.naming, Some(BranchNaming::default()));
    }

    #[test]
    fn saves_checked_out_of_order_still_end_as_the_last_one_asked_for() {
        let store = WorktreeSettingsStore::in_memory();
        let prefix = |prefix: &str| WorktreeSettings {
            branch_prefix: prefix.into(),
            ..WorktreeSettings::default()
        };
        let first = store.ticket();
        let second = store.ticket();
        // The second save finishes its checks first and applies.
        assert_eq!(
            store
                .set_in_order(second, prefix("second/"))
                .expect("save")
                .branch_prefix,
            "second/"
        );
        // The first one, finishing later, does not undo it.
        assert_eq!(
            store
                .set_in_order(first, prefix("first/"))
                .expect("stale save")
                .branch_prefix,
            "second/"
        );
        assert_eq!(store.get().branch_prefix, "second/");
        // A refused later save leaves an earlier valid one free to apply.
        let valid = store.ticket();
        let refused = store.ticket();
        assert!(store.set_in_order(refused, prefix("bad..prefix")).is_err());
        store.set_in_order(valid, prefix("valid/")).expect("save");
        assert_eq!(store.get().branch_prefix, "valid/");

        // A save that is writing never holds up the next ticket, which the
        // connection's receive loop takes.
        let writing = store.writing.lock().unwrap();
        let next = store.ticket();
        drop(writing);
        assert!(next > refused);
    }

    #[test]
    fn defaults_are_a_rein_prefix_and_the_data_directory() {
        let settings = normalize(WorktreeSettings::default()).expect("defaults");
        assert_eq!(settings.branch_prefix, "rein/");
        assert_eq!(settings.location, None);
    }

    #[test]
    fn a_relative_location_is_refused() {
        let settings = WorktreeSettings {
            location: Some("worktrees".into()),
            ..WorktreeSettings::default()
        };
        let error = normalize(settings).expect_err("relative");
        assert!(error.contains("absolute path"));
    }

    #[test]
    fn a_tilde_location_expands_against_the_home_folder() {
        let home = Path::new("/home/tester");
        assert_eq!(
            expand_location("~/wt", Some(home)).expect("expand"),
            home.join("wt")
        );
        assert_eq!(expand_location("~", Some(home)).expect("expand"), home);
        assert_eq!(
            expand_location("/mnt/wt", Some(home)).expect("expand"),
            PathBuf::from("/mnt/wt")
        );
        assert!(expand_location("~/wt", None).is_err());
    }

    #[test]
    fn an_explicit_empty_prefix_is_kept_and_settings_round_trip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = WorktreeSettingsStore::open(dir.path()).expect("open");
        assert_eq!(store.get().branch_prefix, "rein/");
        let saved = store
            .set(WorktreeSettings {
                location: Some("~/worktrees".into()),
                branch_prefix: String::new(),
                ..WorktreeSettings::default()
            })
            .expect("set");
        assert_eq!(saved.location.as_deref(), Some("~/worktrees"));
        assert_eq!(saved.branch_prefix, "");

        let reopened = WorktreeSettingsStore::open(dir.path()).expect("reopen");
        assert_eq!(reopened.get(), saved);
    }

    #[test]
    fn the_cleanup_is_off_until_chosen_and_an_older_app_does_not_change_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            dir.path().join("worktree-settings.json"),
            r#"{"location":null,"branch_prefix":"rein/"}"#,
        )
        .expect("write");
        let store = WorktreeSettingsStore::open(dir.path()).expect("open");
        assert_eq!(store.get().cleanup, Some(WorktreeCleanup::default()));
        assert_eq!(WorktreeCleanup::default().after_days, None);

        let on = Some(WorktreeCleanup {
            after_days: Some(14),
        });
        let days = |after_days| WorktreeSettings {
            cleanup: Some(WorktreeCleanup {
                after_days: Some(after_days),
            }),
            ..WorktreeSettings::default()
        };
        store.set(days(14)).expect("on");
        for refused in [0, MAX_CLEANUP_DAYS + 1] {
            assert!(store.set(days(refused)).is_err(), "{refused}");
        }
        let old: WorktreeSettings =
            serde_json::from_str(r#"{"location":null,"branch_prefix":"team/"}"#).expect("old app");
        assert_eq!(store.set(old).expect("save").cleanup, on);
        let reopened = WorktreeSettingsStore::open(dir.path()).expect("reopen");
        assert_eq!(reopened.get().cleanup, on);
        assert_eq!(reopened.get().branch_prefix, "team/");
    }

    #[test]
    fn a_prefix_that_cannot_start_a_branch_is_refused_when_saved() {
        for prefix in [".hidden", "v1..2"] {
            let settings = WorktreeSettings {
                branch_prefix: prefix.into(),
                ..WorktreeSettings::default()
            };
            let error = normalize(settings).expect_err(prefix);
            assert!(
                error.contains("branch prefix") && error.contains("valid git branch name"),
                "{prefix}: {error}"
            );
        }

        // The store refuses it too, and keeps the previous value.
        let dir = tempfile::tempdir().expect("tempdir");
        let store = WorktreeSettingsStore::open(dir.path()).expect("open");
        assert!(
            store
                .set(WorktreeSettings {
                    branch_prefix: ".hidden".into(),
                    ..WorktreeSettings::default()
                })
                .is_err()
        );
        assert_eq!(store.get().branch_prefix, "rein/");
    }

    #[test]
    fn a_prefix_that_sanitises_to_a_valid_name_is_kept() {
        // The colon never reaches a branch name; it becomes a hyphen.
        let settings = WorktreeSettings {
            branch_prefix: "feat:".into(),
            ..WorktreeSettings::default()
        };
        assert_eq!(
            normalize(settings)
                .expect("valid after normalising")
                .branch_prefix,
            "feat:"
        );
    }

    #[test]
    fn a_missing_prefix_in_the_file_gets_the_default() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            dir.path().join("worktree-settings.json"),
            r#"{"location":null}"#,
        )
        .expect("write");
        let store = WorktreeSettingsStore::open(dir.path()).expect("open");
        assert_eq!(store.get().branch_prefix, "rein/");
    }

    /// A file edited by hand (or saved before a check existed) must never stop
    /// the daemon from starting; `set` still refuses the value.
    #[test]
    fn an_invalid_saved_file_uses_the_defaults_instead_of_failing_open() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            dir.path().join("worktree-settings.json"),
            r#"{"branch_prefix":".hidden"}"#,
        )
        .expect("write");
        let store = WorktreeSettingsStore::open(dir.path()).expect("a bad value never fails open");
        assert_eq!(store.get(), WorktreeSettings::default());
        assert!(
            store
                .set(WorktreeSettings {
                    branch_prefix: ".hidden".into(),
                    ..WorktreeSettings::default()
                })
                .is_err(),
            "saving the same bad value is still refused"
        );
    }

    /// A location inside a repository's main checkout is refused at creation.
    #[test]
    fn a_location_inside_a_checkout_is_detected_through_resolution() {
        let repo = tempfile::tempdir().expect("repo");
        std::fs::create_dir_all(repo.path().join("inside")).expect("inside");
        assert!(location_inside_repo(
            repo.path(),
            &repo.path().join("inside")
        ));
        assert!(location_inside_repo(repo.path(), repo.path()));
        // A sibling whose name only starts with the same letters is outside.
        let sibling = repo.path().with_file_name(format!(
            "{}-two",
            repo.path().file_name().unwrap().to_string_lossy()
        ));
        assert!(!location_inside_repo(repo.path(), &sibling));
        assert!(!location_inside_repo(
            repo.path(),
            repo.path().parent().unwrap()
        ));
    }
}
