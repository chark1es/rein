//! The project list and journal live in different files. Keep the canonical
//! root until registration succeeds or the folder is known to be gone.
//! A completed registration must not undo a later removal from the sidebar.

use std::path::Path;
use std::sync::Arc;

use sqlx::{SqliteConnection, SqlitePool};

use super::{Journal, checkout, is_under_downloads};
use crate::fs::startup::StartupPaths;
use crate::journal::ThreadMeta;
use crate::projects::{Project, ProjectService};
use crate::service::strip_verbatim_prefix;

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

enum Checked {
    Ready(Project),
    Gone,
}

#[derive(Default)]
pub(crate) struct Pending(Vec<(String, tokio::sync::oneshot::Receiver<Checked>)>);

/// Share startup's one deadline and bounded workers. Workers can only
/// return facts, never grant access or change the registry after timeout.
pub(crate) async fn queue(
    journal: &dyn Journal,
    projects: &Arc<ProjectService>,
    startup: &mut StartupPaths,
) -> Pending {
    let mut pending = Pending::default();
    let Some(pool) = journal.sql_pool() else {
        return pending;
    };
    let roots = sqlx::query_scalar::<_, String>("SELECT root FROM daemon_pending_import_projects")
        .fetch_all(pool)
        .await;
    let roots = match roots {
        Ok(roots) => roots,
        Err(error) => {
            tracing::warn!(%error, "could not read pending import registrations");
            return pending;
        }
    };
    for root in roots {
        let (send, receive) = tokio::sync::oneshot::channel();
        pending.0.push((root.clone(), receive));
        let projects = Arc::clone(projects);
        let path = strip_verbatim_prefix(root.into());
        startup.also_check(
            path.display().to_string(),
            Box::new(move |resolved, deadline| {
                if let Some(result) = inspect(&path, resolved, &projects)
                    && std::time::Instant::now() < deadline
                {
                    let _ = send.send(result);
                }
            }),
        );
    }
    pending
}

fn inspect(path: &Path, resolved: Option<&Path>, projects: &ProjectService) -> Option<Checked> {
    // An absent entry under a reachable parent is distinct from a
    // disconnected drive, a broken link or a permission error.
    let Some(resolved) = resolved else {
        return (path
            .symlink_metadata()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            && path.parent().is_some_and(Path::is_dir))
        .then_some(Checked::Gone);
    };
    if strip_verbatim_prefix(resolved.to_owned()) != path
        || is_under_downloads(path, projects.home())
    {
        return None;
    }
    let checkout = checkout(path).ok()?;
    if checkout.path != resolved {
        return None;
    }
    projects
        .prepare_project(path, Some(checkout.name))
        .ok()
        .map(Checked::Ready)
}

impl Pending {
    /// Drain only answers already in hand. Unfinished probes stay pending
    /// in the journal until another start.
    pub(crate) async fn finish(self, journal: &dyn Journal, projects: &ProjectService) {
        let mut ready = Vec::new();
        let mut completed = Vec::new();
        for (root, mut receive) in self.0 {
            match receive.try_recv() {
                Ok(Checked::Ready(project)) => ready.push(project),
                Ok(Checked::Gone) => {
                    tracing::warn!(%root, "interrupted import's project folder was removed")
                }
                Err(_) => {
                    tracing::warn!(%root, "could not resolve the original project for an interrupted import");
                    continue;
                }
            }
            completed.push(root);
        }
        if !ready.is_empty()
            && let Err(error) = projects.recover_imports(ready).await
        {
            tracing::warn!(error = %error.message, "could not finish interrupted imports");
            return;
        }
        // One journal commit for the batch, just as for the project list.
        if !completed.is_empty()
            && let Some(pool) = journal.sql_pool()
            && let Err(error) = sqlx::query(
                "DELETE FROM daemon_pending_import_projects WHERE root IN (SELECT value FROM json_each(?))",
            )
            .bind(serde_json::to_string(&completed).expect("project paths are strings"))
            .execute(pool)
            .await
        {
            tracing::warn!(%error, "could not clear pending import registrations");
        }
    }
}
