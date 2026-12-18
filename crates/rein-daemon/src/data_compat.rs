//! Data a newer rein wrote (ADR-220).
//!
//! Each SQLite store records the migrations applied to it. An older `reind`
//! that meets one it does not know (the person reinstalled an older rein, or
//! rolled `reind` back past a migration) cannot open that store, and starting
//! it again cannot help. It exits with [`INCOMPATIBLE_DATA_EXIT_CODE`] so the
//! desktop app stops restarting it and says why, instead of showing a generic
//! "unreachable" (t3code #54691).

use std::path::Path;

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

/// The exit code `reind` ends with for `error`, when it is one of these.
pub fn exit_code(error: &anyhow::Error) -> Option<i32> {
    error
        .chain()
        .any(|cause| cause.is::<NewerData>())
        .then_some(INCOMPATIBLE_DATA_EXIT_CODE)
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

        let error = crate::journal::SqliteJournal::connect(&path)
            .await
            .err()
            .expect("an older reind cannot open it");
        assert_eq!(missing_migration(&error), Some(9_000));
        let error = open_journal_error(error);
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

    fn open_journal_error(error: crate::journal::JournalError) -> anyhow::Error {
        crate::daemon::journal_open_error(error)
    }
}
