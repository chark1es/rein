//! The project list and journal live in different files. Keep the canonical
//! root in the import transaction until its project is durably registered.
//! A completed registration must not undo a later removal from the sidebar.

use std::path::Path;
use std::time::Duration;

use sqlx::{SqliteConnection, SqlitePool};

use super::{ImportService, Journal, add_project, checkout, is_under_downloads};
use crate::journal::ThreadMeta;

/// How long the start waits for one project's folder.
const LOOK: Duration = Duration::from_secs(3);

pub(crate) async fn ensure(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS daemon_pending_import_projects (root TEXT PRIMARY KEY)",
    )
    .execute(pool)
    .await?;
    Ok(())
}

pub(crate) async fn remember(
    conn: &mut SqliteConnection,
    meta: &ThreadMeta,
) -> Result<(), sqlx::Error> {
    if let Some(origin) = &meta.imported {
        let root = origin
            .project_path
            .as_deref()
            .unwrap_or(&meta.workspace_path);
        sqlx::query(
            "INSERT INTO daemon_pending_import_projects (root) VALUES (?) ON CONFLICT DO NOTHING",
        )
        .bind(root)
        .execute(conn)
        .await?;
    }
    Ok(())
}

pub(super) async fn finished(journal: &dyn Journal, root: &str) {
    if let Some(pool) = journal.sql_pool()
        && let Err(error) = sqlx::query("DELETE FROM daemon_pending_import_projects WHERE root = ?")
            .bind(root)
            .execute(pool)
            .await
    {
        tracing::warn!(%error, "could not clear a pending import registration");
    }
}

impl ImportService {
    /// Finish interrupted imports before the daemon accepts new requests.
    /// No transcript is reopened and no historical claims are backfilled.
    pub(crate) async fn recover_projects(&self) {
        let Some(pool) = self.journal.sql_pool() else {
            return;
        };
        let pending =
            sqlx::query_scalar::<_, String>("SELECT root FROM daemon_pending_import_projects")
                .fetch_all(pool)
                .await;
        let roots = match pending {
            Ok(roots) => roots,
            Err(error) => {
                tracing::warn!(%error, "could not read pending import registrations");
                return;
            }
        };
        for root in roots {
            // A folder can disappear or become a symlink while the daemon
            // is down. Never register a different checkout in its place.
            let path = root.clone();
            let home = self.home.clone();
            let found = tokio::task::spawn_blocking(move || {
                let path = Path::new(&path);
                let project = checkout(path).ok()?;
                (project.path == path && !is_under_downloads(path, &home)).then_some(project.name)
            });
            // A disconnected mount can block for ever, and requests wait for
            // this. The registration stays for the next start.
            let Ok(Ok(Some(name))) = tokio::time::timeout(LOOK, found).await else {
                tracing::warn!(%root, "could not resolve the original project for an interrupted import");
                continue;
            };
            if let Some(warning) = add_project(&self.projects, root.clone(), &name).await {
                tracing::warn!(%warning, "could not finish an interrupted import");
                continue;
            }
            finished(self.journal.as_ref(), &root).await;
        }
    }
}
