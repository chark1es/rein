//! Data this `reind` cannot open: a newer rein wrote it (ADR-220), or the file
//! is damaged (ADR-263).
//!
//! Each SQLite store records the migrations applied to it. An older `reind`
//! that meets one it does not know (the person reinstalled an older rein, or
//! rolled `reind` back past a migration) cannot open that store, and starting
//! it again cannot help. It exits with [`INCOMPATIBLE_DATA_EXIT_CODE`] so the
//! desktop app stops restarting it and says why, instead of showing a generic
//! "unreachable" (t3code #54691).
//!
//! A damaged store is the same kind of failure with its own code
//! ([`DAMAGED_DATA_EXIT_CODE`], t3code #35057). The file may be the only copy
//! of someone's threads, so rein never moves, replaces or repairs it: it says
//! which file it is and what the person can do.

use std::path::{Path, PathBuf};

/// `reind`'s exit code when its data was written by a newer rein
/// (`EX_CONFIG`). The desktop app's `lifecycle::INCOMPATIBLE_DATA_EXIT_CODE`
/// is the same number. [`crate::service::RESTART_EXIT_CODE`] is another.
pub const INCOMPATIBLE_DATA_EXIT_CODE: i32 = 78;

/// A store holds a migration this `reind` does not know.
#[derive(Debug, thiserror::Error)]
#[error(
    "{store} was written by a newer rein (it has migration {version}, which this reind does \
     not know). Install that version of rein or a newer one, or use the rein that last \
     wrote it"
)]
pub struct NewerData {
    /// Which store, in words.
    pub store: &'static str,
    /// The unknown migration's version.
    pub version: i64,
}

/// `reind`'s exit code when the event journal is damaged (`EX_DATAERR`): the
/// desktop app then names that file. The app's `lifecycle::DAMAGED_DATA_EXIT_CODE` is the same number, and the
/// systemd unit lists both codes as ones not to restart after.
pub const DAMAGED_DATA_EXIT_CODE: i32 = 65;

/// SQLite cannot read the file of one of the daemon's databases.
#[derive(Debug, thiserror::Error)]
#[error(
    "{store} is damaged and cannot be read: {}. rein left the file as it is. Restore it from a \
     backup, or move it, and any -wal and -shm file beside it, to another folder to start with \
     an empty one",
    .path.display()
)]
pub struct DamagedData {
    /// Which store, in words.
    pub store: &'static str,
    /// The file.
    pub path: PathBuf,
}

/// The exit code `reind` ends with for `error`, when it is one of these.
pub fn exit_code(error: &anyhow::Error) -> Option<i32> {
    error.chain().find_map(|cause| {
        if cause.is::<NewerData>() {
            Some(INCOMPATIBLE_DATA_EXIT_CODE)
        } else if cause.is::<DamagedData>() {
            Some(DAMAGED_DATA_EXIT_CODE)
        } else {
            None
        }
    })
}

/// Whether SQLite refused the file itself: `SQLITE_CORRUPT` (11) or
/// `SQLITE_NOTADB` (26), in the low byte of its extended code. A locked, full
/// or unreadable disk is another code, and starting again may help there.
pub fn is_damaged(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut cause = Some(error);
    while let Some(current) = cause {
        if let Some(sqlx::Error::Database(database)) = current.downcast_ref::<sqlx::Error>() {
            return database
                .code()
                .and_then(|code| code.parse::<i64>().ok())
                .is_some_and(|code| matches!(code & 0xff, 11 | 26));
        }
        cause = current.source();
    }
    false
}

/// [`is_damaged`] for an error that reached the daemon's start as text only:
/// SQLite's own words for the same two codes.
pub fn says_damaged(message: &str) -> bool {
    message.contains("database disk image is malformed")
        || message.contains("file is not a database")
}

/// The unknown migration a failed `sqlx` migration run reported, if that is
/// why it failed.
pub fn missing_migration(error: &(dyn std::error::Error + 'static)) -> Option<i64> {
    let mut cause = Some(error);
    while let Some(current) = cause {
        if let Some(sqlx::migrate::MigrateError::VersionMissing(version)) =
            current.downcast_ref::<sqlx::migrate::MigrateError>()
        {
            return Some(*version);
        }
        cause = current.source();
    }
    None
}

/// The first migration applied to the SQLite file at `path` that `known` does
/// not list. Opened read-only, and only after the store failed to open: a
/// store whose error says nothing typed still gets a typed reason.
pub async fn newer_applied(path: &Path, known: &[i64]) -> Option<i64> {
    use sqlx::ConnectOptions as _;
    if !path.exists() {
        return None;
    }
    let mut connection = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(path)
        .read_only(true)
        .connect()
        .await
        .ok()?;
    let applied: Vec<(i64,)> =
        sqlx::query_as("SELECT version FROM _sqlx_migrations WHERE success = 1")
            .fetch_all(&mut connection)
            .await
            .ok()?;
    let _ = sqlx::Connection::close(connection).await;
    applied
        .into_iter()
        .map(|(version,)| version)
        .find(|version| !known.contains(version))
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn stamp_unknown_migration(path: &Path, version: i64) {
        use sqlx::ConnectOptions as _;
        let mut connection = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(path)
            .connect()
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO _sqlx_migrations \
             (version, description, installed_on, success, checksum, execution_time) \
             VALUES (?, 'from a newer rein', CURRENT_TIMESTAMP, 1, x'00', 0)",
        )
        .bind(version)
        .execute(&mut connection)
        .await
        .unwrap();
        let _ = sqlx::Connection::close(connection).await;
    }

    #[tokio::test]
    async fn a_journal_from_a_newer_rein_is_a_typed_permanent_failure() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.db");
        let journal = crate::journal::SqliteJournal::connect(&path).await.unwrap();
        drop(journal);
        stamp_unknown_migration(&path, 9_000).await;

        let Err(error) = crate::journal::SqliteJournal::connect(&path).await else {
            panic!("an older reind cannot open it");
        };
        assert_eq!(missing_migration(&error), Some(9_000));
        let error = crate::daemon::journal_open_error(error, &path);
        assert_eq!(exit_code(&error), Some(INCOMPATIBLE_DATA_EXIT_CODE));
        assert!(error.to_string().contains("newer rein"), "{error}");
    }

    #[tokio::test]
    async fn memory_from_a_newer_rein_is_a_typed_permanent_failure() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("memory.db");
        let store = rein_memory::MemoryStore::open(&path).await.unwrap();
        store.close().await;
        stamp_unknown_migration(&path, 9_001).await;

        assert!(rein_memory::MemoryStore::open(&path).await.is_err());
        assert_eq!(
            newer_applied(&path, &rein_memory::store::migration_versions()).await,
            Some(9_001)
        );
    }

    #[tokio::test]
    async fn a_store_with_only_known_migrations_is_not_newer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("memory.db");
        let store = rein_memory::MemoryStore::open(&path).await.unwrap();
        store.close().await;
        assert_eq!(
            newer_applied(&path, &rein_memory::store::migration_versions()).await,
            None
        );
        assert_eq!(
            newer_applied(&dir.path().join("missing.db"), &[]).await,
            None
        );
    }

    #[test]
    fn other_errors_keep_the_ordinary_exit() {
        assert_eq!(exit_code(&anyhow::anyhow!("could not bind")), None);
        let wrapped = anyhow::Error::new(NewerData {
            store: "memory",
            version: 3,
        })
        .context("build the daemon");
        assert_eq!(exit_code(&wrapped), Some(78));
        assert_ne!(
            INCOMPATIBLE_DATA_EXIT_CODE,
            crate::service::RESTART_EXIT_CODE
        );
    }

    /// What `reind` says and ends with for the journal at `path`, which must
    /// not open; the file has to be exactly as it was afterwards.
    async fn refusal(path: &Path) -> String {
        let before = std::fs::read(path).unwrap();
        let Err(error) = crate::journal::SqliteJournal::connect(path).await else {
            panic!("a damaged journal opened");
        };
        assert!(is_damaged(&error), "{error}");
        assert!(says_damaged(&error.to_string()), "{error}");
        assert_eq!(missing_migration(&error), None);
        let error = crate::daemon::journal_open_error(error, path).context("build the daemon");
        assert_eq!(exit_code(&error), Some(DAMAGED_DATA_EXIT_CODE));
        assert_eq!(std::fs::read(path).unwrap(), before, "the file is kept");
        format!("{error:#}")
    }

    #[tokio::test]
    async fn a_damaged_journal_is_kept_and_named() {
        let dir = tempfile::tempdir().unwrap();
        // Not a database at all.
        let noise = dir.path().join("noise.db");
        let bytes: Vec<u8> = (0..20_000_u32).map(|at| (at * 31 % 251) as u8).collect();
        std::fs::write(&noise, bytes).unwrap();
        let said = refusal(&noise).await;
        assert!(said.contains(&noise.display().to_string()), "{said}");
        assert!(said.contains("-wal"), "{said}");

        // A journal whose first page lost everything after its header.
        // Written beside the original: a `-wal` still there would hold the
        // page, and SQLite would rightly recover it.
        let whole = dir.path().join("whole.db");
        let store = rein_core::SqliteEventStore::connect(&whole).await.unwrap();
        store.reader().close().await;
        store.pool().close().await;
        let garbled = dir.path().join("events.db");
        let mut bytes = std::fs::read(&whole).unwrap();
        bytes.resize(bytes.len().max(4096), 0xff);
        bytes[100..4096].fill(0xff);
        std::fs::write(&garbled, bytes).unwrap();
        let said = refusal(&garbled).await;
        assert!(said.contains(&garbled.display().to_string()), "{said}");
    }

    #[tokio::test]
    async fn a_file_that_cannot_be_opened_is_not_called_damaged() {
        let dir = tempfile::tempdir().unwrap();
        // A folder where the file should be: SQLITE_CANTOPEN.
        let Err(error) = crate::journal::SqliteJournal::connect(dir.path()).await else {
            panic!("a folder is not a journal");
        };
        assert!(!is_damaged(&error), "{error}");
        let error = crate::daemon::journal_open_error(error, dir.path());
        assert_eq!(exit_code(&error), None);
    }

    #[test]
    fn the_exit_codes_are_told_apart() {
        let codes = [
            INCOMPATIBLE_DATA_EXIT_CODE,
            DAMAGED_DATA_EXIT_CODE,
            crate::service::RESTART_EXIT_CODE,
        ];
        assert_eq!(codes, [78, 65, 75]);
    }
}
