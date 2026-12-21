//! The person's instruction layers (ADR-242).
//!
//! Two kinds of row: one for all projects (`global`) and one per project
//! (`project:<project_id>`). Each save is a new revision, guarded by the
//! revision the editor started from, so two editors never overwrite each
//! other silently. The rows live in `memory.db` beside memory but are not
//! memories: nothing here is ranked, injected as memory or gated by the
//! memory Labs switch, and a layer write never moves the memory content
//! generation.
//!
//! This module only stores. Cleaning, size and secret checks, and composing
//! the text a harness receives are the daemon's (`instructions`).

use chrono::{DateTime, Utc};
use sqlx::Row;

use crate::MemoryError;
use crate::store::{MemoryStore, ts};

/// How many past versions a layer keeps for its history.
pub const LAYER_HISTORY_KEEP: i64 = 50;

/// Which layer a row is.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum LayerId {
    /// The instructions for every project.
    Global,
    /// One project's instructions, by its project key (`git:…`, `path:…`).
    Project(String),
}

impl LayerId {
    /// The stored id: `global` or `project:<project_id>`.
    pub fn as_key(&self) -> String {
        match self {
            Self::Global => "global".to_owned(),
            Self::Project(project) => format!("project:{project}"),
        }
    }

    /// Parses a stored id.
    pub fn parse(key: &str) -> Option<Self> {
        if key == "global" {
            return Some(Self::Global);
        }
        key.strip_prefix("project:")
            .filter(|project| !project.trim().is_empty())
            .map(|project| Self::Project(project.to_owned()))
    }

    /// The project key, for a project layer.
    pub fn project(&self) -> Option<&str> {
        match self {
            Self::Global => None,
            Self::Project(project) => Some(project),
        }
    }
}

/// One stored layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerRow {
    /// Which layer.
    pub id: LayerId,
    /// The text as saved (already cleaned by the daemon). Empty means the
    /// layer is absent.
    pub body: String,
    /// Project layers only: `false` drops the all-projects layer for this
    /// project.
    pub inherit_global: bool,
    /// Never leaves this computer (sync, later).
    pub local_only: bool,
    /// Moves on with every save, from 1.
    pub revision: u64,
    /// blake3 of the body and the inherit flag.
    pub content_hash: String,
    /// When it was last saved.
    pub updated_at: DateTime<Utc>,
    /// Who saved it.
    pub updated_by: String,
}

/// One saved version of a layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerRevision {
    /// The revision number.
    pub revision: u64,
    /// The text of that version.
    pub body: String,
    /// The inherit flag of that version.
    pub inherit_global: bool,
    /// Who saved it.
    pub actor: String,
    /// When.
    pub at: DateTime<Utc>,
}

/// What a save did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PutOutcome {
    /// Stored as this row.
    Saved(LayerRow),
    /// The layer moved on since the editor read it; nothing was written.
    /// `None` when the editor expected a row that is gone.
    Stale(Option<LayerRow>),
    /// "Use mine" on a draft whose stored text the secret check flags now
    /// (a value registered after it was kept): nothing was written and the
    /// draft is kept (final council round 3, N2).
    Held(rein_core::secrets::SecretKind),
}

/// The layer store, over a [`MemoryStore`]'s database.
#[derive(Clone)]
pub struct LayerStore {
    store: MemoryStore,
}

fn store_error(error: sqlx::Error) -> MemoryError {
    MemoryError::Store(error.to_string())
}

fn parse_time(value: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(value)
        .map(|at| at.with_timezone(&Utc))
        .unwrap_or_default()
}

/// The content hash of a layer version.
pub fn content_hash(body: &str, inherit_global: bool) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(body.as_bytes());
    hasher.update(if inherit_global { b"\x001" } else { b"\x000" });
    hasher.finalize().to_hex()[..32].to_owned()
}

/// One stored row, or `None` for a row this build cannot read: an unknown
/// scope a newer rein added, or a column of the wrong type (a synced or
/// hand-edited row). Decoding never panics; a bad row is skipped and the
/// healthy ones still apply (F25).
fn row_to_layer(row: &sqlx::sqlite::SqliteRow) -> Option<LayerRow> {
    let key: String = row.try_get("layer_id").ok()?;
    let revision: i64 = row.try_get("revision").ok()?;
    let updated_at: String = row.try_get("updated_at").ok()?;
    Some(LayerRow {
        id: LayerId::parse(&key)?,
        body: row.try_get("body").ok()?,
        inherit_global: row.try_get::<i64, _>("inherit_global").ok()? != 0,
        local_only: row.try_get::<i64, _>("local_only").ok()? != 0,
        revision: u64::try_from(revision).unwrap_or(0),
        content_hash: row.try_get("content_hash").ok()?,
        updated_at: parse_time(&updated_at),
        updated_by: row.try_get("updated_by").ok()?,
    })
}

const LAYER_COLUMNS: &str = "layer_id, body, inherit_global, local_only, revision, content_hash, \
     updated_at, updated_by";

impl LayerStore {
    /// The layers kept in `store`'s database. The store opens (and migrates)
    /// `memory.db` whether or not memory is switched on.
    pub fn new(store: MemoryStore) -> Self {
        Self { store }
    }

    /// The live secret values the store holds now (ADR-243): a layer save
    /// refuses one, and composition leaves a layer holding one out.
    pub fn live_secrets(&self) -> std::sync::Arc<dyn rein_core::secrets::LiveSecrets> {
        self.store.live_secrets()
    }

    /// The store the layers live in (its project registry names their
    /// projects, ADR-247).
    pub fn store(&self) -> &MemoryStore {
        &self.store
    }

    /// Every stored layer. There are only a handful, so the daemon keeps
    /// them all in memory and reads this once at start.
    pub async fn all(&self) -> Result<Vec<LayerRow>, MemoryError> {
        let mut tx = self.store.begin_write().await?;
        let rows = sqlx::query(&format!(
            "SELECT {LAYER_COLUMNS} FROM prompt_layers ORDER BY layer_id"
        ))
        .fetch_all(&mut **tx)
        .await
        .map_err(store_error)?;
        tx.commit_bookkeeping().await?;
        // A row this build cannot read (a scope a newer rein added) is
        // skipped, never an error: a layer never fails a turn.
        Ok(rows.iter().filter_map(row_to_layer).collect())
    }

    /// One layer, if it was ever saved.
    pub async fn get(&self, id: &LayerId) -> Result<Option<LayerRow>, MemoryError> {
        let mut tx = self.store.begin_write().await?;
        let row = Self::read_in(&mut tx, id).await?;
        tx.commit_bookkeeping().await?;
        Ok(row)
    }

    async fn read_in(
        tx: &mut sqlx::Transaction<'static, sqlx::Sqlite>,
        id: &LayerId,
    ) -> Result<Option<LayerRow>, MemoryError> {
        let row = sqlx::query(&format!(
            "SELECT {LAYER_COLUMNS} FROM prompt_layers WHERE layer_id = ?"
        ))
        .bind(id.as_key())
        .fetch_optional(&mut **tx)
        .await
        .map_err(store_error)?;
        Ok(row.as_ref().and_then(row_to_layer))
    }

    /// Saves a new version of a layer when `base_revision` is the revision
    /// stored now (0 for a layer never saved). Otherwise nothing is written
    /// and the current row comes back as [`PutOutcome::Stale`].
    ///
    /// An unchanged save (same body and flag) still answers `Saved` with the
    /// stored row and writes nothing.
    pub async fn put(
        &self,
        id: &LayerId,
        body: &str,
        inherit_global: bool,
        base_revision: u64,
        actor: &str,
        now: DateTime<Utc>,
    ) -> Result<PutOutcome, MemoryError> {
        self.put_guarded(id, body, inherit_global, base_revision, actor, now, None)
            .await
    }

    /// [`Self::put`] for "Use mine" (final council round 2, A4): saves only
    /// while the signed-in account's draft kept now is `draft_id` and the
    /// layer is at `base_revision`, and forgets that draft, all in one write
    /// transaction. A draft replaced or discarded since answers
    /// [`PutOutcome::Stale`] and nothing is written.
    #[allow(clippy::too_many_arguments)]
    pub async fn put_draft(
        &self,
        id: &LayerId,
        body: &str,
        inherit_global: bool,
        base_revision: u64,
        actor: &str,
        now: DateTime<Utc>,
        draft_id: u64,
    ) -> Result<PutOutcome, MemoryError> {
        self.put_guarded(
            id,
            body,
            inherit_global,
            base_revision,
            actor,
            now,
            Some(draft_id),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn put_guarded(
        &self,
        id: &LayerId,
        body: &str,
        inherit_global: bool,
        base_revision: u64,
        actor: &str,
        now: DateTime<Utc>,
        draft: Option<u64>,
    ) -> Result<PutOutcome, MemoryError> {
        // The all-projects layer has no inherit switch.
        let inherit_global = inherit_global || matches!(id, LayerId::Global);
        let mut tx = self.store.begin_write().await?;
        let current = Self::read_in(&mut tx, id).await?;
        let stored_revision = current.as_ref().map_or(0, |row| row.revision);
        if stored_revision != base_revision {
            tx.commit_bookkeeping().await?;
            return Ok(PutOutcome::Stale(current));
        }
        if let Some(draft) = draft {
            // The draft the person chose, as stored, while it and the layer
            // it competes with are the signed-in account's (round 3, N1).
            let kept = crate::vault::attached_draft(&mut tx, &id.as_key(), Some(draft)).await?;
            let Some(kept) = kept else {
                tx.commit_bookkeeping().await?;
                return Ok(PutOutcome::Stale(current));
            };
            // The stored text passes the secret check in this transaction
            // (round 3, N2): a value registered after the draft was shown
            // masked the text the caller sends, and saving that would drop
            // the real draft for a text the person never chose. Refused,
            // nothing written, the draft kept.
            let live = tx.live.clone();
            if let Some(kind) = rein_core::secrets::check(&kept.body, live.as_ref()) {
                tx.commit_bookkeeping().await?;
                return Ok(PutOutcome::Held(kind));
            }
            crate::vault::drop_draft_in(&mut tx, &id.as_key(), draft).await?;
        }
        let hash = content_hash(body, inherit_global);
        if let Some(row) = current.as_ref()
            && row.content_hash == hash
        {
            tx.commit_bookkeeping().await?;
            return Ok(PutOutcome::Saved(row.clone()));
        }
        let revision = stored_revision + 1;
        let revision_i64 = i64::try_from(revision).unwrap_or(i64::MAX);
        let at = ts(now);
        let (scope, project) = match id {
            LayerId::Global => ("global", None),
            LayerId::Project(project) => ("project", Some(project.as_str())),
        };
        sqlx::query(
            "INSERT INTO prompt_layers (layer_id, scope, project_id, body, inherit_global, \
             local_only, revision, content_hash, updated_at, updated_by) \
             VALUES (?, ?, ?, ?, ?, 0, ?, ?, ?, ?) \
             ON CONFLICT (layer_id) DO UPDATE SET body = excluded.body, \
             inherit_global = excluded.inherit_global, revision = excluded.revision, \
             content_hash = excluded.content_hash, updated_at = excluded.updated_at, \
             updated_by = excluded.updated_by",
        )
        .bind(id.as_key())
        .bind(scope)
        .bind(project)
        .bind(body)
        .bind(i64::from(inherit_global))
        .bind(revision_i64)
        .bind(&hash)
        .bind(&at)
        .bind(actor)
        .execute(&mut **tx)
        .await
        .map_err(store_error)?;
        sqlx::query(
            "INSERT OR REPLACE INTO prompt_layer_revisions \
             (layer_id, revision, body, inherit_global, actor, at) VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(id.as_key())
        .bind(revision_i64)
        .bind(body)
        .bind(i64::from(inherit_global))
        .bind(actor)
        .bind(&at)
        .execute(&mut **tx)
        .await
        .map_err(store_error)?;
        sqlx::query("DELETE FROM prompt_layer_revisions WHERE layer_id = ? AND revision <= ?")
            .bind(id.as_key())
            .bind(revision_i64 - LAYER_HISTORY_KEEP)
            .execute(&mut **tx)
            .await
            .map_err(store_error)?;
        let saved = Self::read_in(&mut tx, id)
            .await?
            .ok_or_else(|| MemoryError::Store("the saved layer could not be read back".into()))?;
        tx.commit_bookkeeping().await?;
        Ok(PutOutcome::Saved(saved))
    }

    /// A layer's saved versions, newest first.
    pub async fn history(&self, id: &LayerId) -> Result<Vec<LayerRevision>, MemoryError> {
        let mut tx = self.store.begin_write().await?;
        let rows = sqlx::query(
            "SELECT revision, body, inherit_global, actor, at FROM prompt_layer_revisions \
             WHERE layer_id = ? ORDER BY revision DESC LIMIT ?",
        )
        .bind(id.as_key())
        .bind(LAYER_HISTORY_KEEP)
        .fetch_all(&mut **tx)
        .await
        .map_err(store_error)?;
        tx.commit_bookkeeping().await?;
        // A version this build cannot read is left out of the history.
        Ok(rows
            .iter()
            .filter_map(|row| {
                Some(LayerRevision {
                    revision: u64::try_from(row.try_get::<i64, _>("revision").ok()?).unwrap_or(0),
                    body: row.try_get("body").ok()?,
                    inherit_global: row.try_get::<i64, _>("inherit_global").ok()? != 0,
                    actor: row.try_get("actor").ok()?,
                    at: parse_time(&row.try_get::<String, _>("at").ok()?),
                })
            })
            .collect())
    }

    /// Keeps the composed text a session was given under its fingerprint,
    /// refreshing its age when it is already there.
    pub async fn put_snapshot(
        &self,
        fp: &str,
        text: &str,
        now: DateTime<Utc>,
    ) -> Result<(), MemoryError> {
        let mut tx = self.store.begin_write().await?;
        sqlx::query(
            "INSERT INTO instruction_snapshots (fp, text, created_at) VALUES (?, ?, ?) \
             ON CONFLICT (fp) DO UPDATE SET created_at = excluded.created_at",
        )
        .bind(fp)
        .bind(text)
        .bind(ts(now))
        .execute(&mut **tx)
        .await
        .map_err(store_error)?;
        tx.commit_bookkeeping().await
    }

    /// The text kept under a fingerprint, while it is kept.
    pub async fn snapshot(&self, fp: &str) -> Result<Option<String>, MemoryError> {
        let mut tx = self.store.begin_write().await?;
        let text =
            sqlx::query_scalar::<_, String>("SELECT text FROM instruction_snapshots WHERE fp = ?")
                .bind(fp)
                .fetch_optional(&mut **tx)
                .await
                .map_err(store_error)?;
        tx.commit_bookkeeping().await?;
        Ok(text)
    }

    /// Removes snapshots not used since `before`; answers how many.
    pub async fn prune_snapshots(&self, before: DateTime<Utc>) -> Result<u64, MemoryError> {
        let mut tx = self.store.begin_write().await?;
        let done = sqlx::query("DELETE FROM instruction_snapshots WHERE created_at < ?")
            .bind(ts(before))
            .execute(&mut **tx)
            .await
            .map_err(store_error)?;
        tx.commit_bookkeeping().await?;
        Ok(done.rows_affected())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn store() -> LayerStore {
        LayerStore::new(MemoryStore::in_memory().await.unwrap())
    }

    #[test]
    fn layer_ids_round_trip() {
        assert_eq!(LayerId::parse("global"), Some(LayerId::Global));
        let project = LayerId::Project("git:abc".into());
        assert_eq!(LayerId::parse(&project.as_key()), Some(project));
        assert_eq!(LayerId::parse("project:"), None);
        assert_eq!(LayerId::parse("computer:x"), None);
    }

    #[tokio::test]
    async fn a_save_needs_the_revision_it_started_from() {
        let layers = store().await;
        let now = Utc::now();
        let PutOutcome::Saved(first) = layers
            .put(&LayerId::Global, "Use pnpm.", true, 0, "person", now)
            .await
            .unwrap()
        else {
            panic!("first save");
        };
        assert_eq!(first.revision, 1);
        // An editor still on "never saved" is stale and gets the row back.
        match layers
            .put(&LayerId::Global, "Use npm.", true, 0, "person", now)
            .await
            .unwrap()
        {
            PutOutcome::Stale(Some(current)) => assert_eq!(current.body, "Use pnpm."),
            other => panic!("{other:?}"),
        }
        let PutOutcome::Saved(second) = layers
            .put(&LayerId::Global, "Use npm.", true, 1, "person", now)
            .await
            .unwrap()
        else {
            panic!("second save");
        };
        assert_eq!(second.revision, 2);
        // The same text again writes nothing new.
        let PutOutcome::Saved(same) = layers
            .put(&LayerId::Global, "Use npm.", true, 2, "person", now)
            .await
            .unwrap()
        else {
            panic!("unchanged save");
        };
        assert_eq!(same.revision, 2);
        let history = layers.history(&LayerId::Global).await.unwrap();
        assert_eq!(
            history
                .iter()
                .map(|row| row.body.as_str())
                .collect::<Vec<_>>(),
            ["Use npm.", "Use pnpm."]
        );
        assert_eq!(layers.all().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_project_layer_keeps_its_inherit_switch_and_global_has_none() {
        let layers = store().await;
        let project = LayerId::Project("git:abc".into());
        let now = Utc::now();
        layers
            .put(&project, "Rust only.", false, 0, "p", now)
            .await
            .unwrap();
        let row = layers.get(&project).await.unwrap().unwrap();
        assert!(!row.inherit_global);
        assert_eq!(row.id.project(), Some("git:abc"));
        layers
            .put(&LayerId::Global, "x", false, 0, "p", now)
            .await
            .unwrap();
        assert!(
            layers
                .get(&LayerId::Global)
                .await
                .unwrap()
                .unwrap()
                .inherit_global
        );
    }

    /// F25: a row with a column of the wrong type (a synced or hand-edited
    /// row) is skipped, never a panic, and the healthy rows still read.
    #[tokio::test]
    async fn an_unreadable_row_is_skipped_and_the_others_still_read() {
        let layers = store().await;
        layers
            .put(&LayerId::Global, "Use pnpm.", true, 0, "p", Utc::now())
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO prompt_layers (layer_id, scope, project_id, body, inherit_global, \
             local_only, revision, content_hash, updated_at, updated_by) \
             VALUES ('project:git:bad', 'project', 'git:bad', 'x', 1, 0, 'not a number', 'h', \
             '2026-12-21T00:00:00Z', 'p')",
        )
        .execute(layers.store.pool())
        .await
        .unwrap();
        let rows = layers.all().await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, LayerId::Global);
        assert_eq!(
            layers
                .get(&LayerId::Project("git:bad".into()))
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn a_layer_write_does_not_move_the_memory_generation() {
        let memory = MemoryStore::in_memory().await.unwrap();
        let layers = LayerStore::new(memory.clone());
        let before = memory.generation();
        layers
            .put(&LayerId::Global, "x", true, 0, "p", Utc::now())
            .await
            .unwrap();
        assert_eq!(memory.generation(), before);
    }

    #[tokio::test]
    async fn snapshots_are_kept_by_fingerprint_and_pruned_when_unused() {
        let layers = store().await;
        let old = Utc::now() - chrono::TimeDelta::days(40);
        layers.put_snapshot("fp1", "text one", old).await.unwrap();
        layers
            .put_snapshot("fp2", "text two", Utc::now())
            .await
            .unwrap();
        assert_eq!(
            layers.snapshot("fp1").await.unwrap().as_deref(),
            Some("text one")
        );
        let pruned = layers
            .prune_snapshots(Utc::now() - chrono::TimeDelta::days(30))
            .await
            .unwrap();
        assert_eq!(pruned, 1);
        assert_eq!(layers.snapshot("fp1").await.unwrap(), None);
        assert!(layers.snapshot("fp2").await.unwrap().is_some());
    }

    /// F29: a dev database that applied 0005 before 0003/0004 existed still
    /// opens and converges once they arrive, because sqlx applies any version
    /// it has not applied yet.
    #[tokio::test]
    async fn a_database_that_applied_0005_first_converges_when_earlier_ones_arrive() {
        use std::path::Path;
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
        let early = tempfile::tempdir().unwrap();
        for name in [
            "0001_memory.sql",
            "0002_project_identity.sql",
            "0005_prompt_layers.sql",
        ] {
            std::fs::copy(source.join(name), early.path().join(name)).unwrap();
        }
        let late = tempfile::tempdir().unwrap();
        for entry in std::fs::read_dir(early.path()).unwrap() {
            let entry = entry.unwrap();
            std::fs::copy(entry.path(), late.path().join(entry.file_name())).unwrap();
        }
        // Stand-ins for the migrations a later build adds below 0005.
        std::fs::write(
            late.path().join("0003_model_v2.sql"),
            "CREATE TABLE IF NOT EXISTS later_three (x INTEGER);",
        )
        .unwrap();
        std::fs::write(
            late.path().join("0004_retrieval.sql"),
            "CREATE TABLE IF NOT EXISTS later_four (x INTEGER);",
        )
        .unwrap();

        let db = tempfile::tempdir().unwrap();
        let url = format!(
            "sqlite://{}?mode=rwc",
            db.path().join("memory.db").display()
        );
        let pool = sqlx::SqlitePool::connect(&url).await.unwrap();
        sqlx::migrate::Migrator::new(early.path())
            .await
            .unwrap()
            .run(&pool)
            .await
            .unwrap();
        sqlx::migrate::Migrator::new(late.path())
            .await
            .unwrap()
            .run(&pool)
            .await
            .expect("the earlier versions apply after 0005");
        let versions: Vec<i64> =
            sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(versions, [1, 2, 3, 4, 5]);
        let layers: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM prompt_layers")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(layers, 0);
        pool.close().await;
    }
}
