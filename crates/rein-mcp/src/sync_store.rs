//! MCP sync's own state in `mcp.db` (ADR-136).
//!
//! Beside the registry (what this machine runs) sync keeps, per server:
//!
//! - `mcp_sync_meta`: the revision, version and edit this machine holds as
//!   synced, the machine that wrote it, whether the person changed it here
//!   since (`changed`, a counter every local change bumps, and the edit id
//!   that change goes out as), whether it is held back by a name conflict
//!   (`held`), whether it came from another machine (`downloaded`) and
//!   whether it gives way to a synced server (`yield_to`). A removed server
//!   keeps its row as a tombstone.
//! - `mcp_sync_pending`: another machine's definition or removal this
//!   machine has not applied yet, because its packet has not arrived, a
//!   local change is still out, or its name is still taken here.
//! - `mcp_sync_conflicts`: what waits for the person, per account.
//! - `mcp_sync_trust`: the machines the person confirmed or declined here,
//!   per account, and whether rein-connect took this machine's "I confirmed
//!   you" for each confirmed one (`told`).
//! - `mcp_sync_confirmers`: the machines that said they confirmed this one
//!   (a direct statement, opened with their key), per account, and which of
//!   them is its first confirmer (`bootstrap`).
//! - `mcp_sync_loose`: secret references a sync write in progress may leave
//!   behind; the ones no registry row references are deleted at start.
//! - `mcp_sync_state`: the Connect session and account all of it belongs
//!   to, and the pull cursor.
//!
//! No secret value is ever written here: a conflict that keeps this
//! machine's values stores them in the secret store under its own ids.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use rein_protocol::{McpSyncConflictKind, McpSyncEntry};
use sqlx::{Row, SqlitePool};

use crate::registry::{RegistryError, ServerRecord};

/// What sync holds of one server.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Meta {
    /// Server id.
    pub server_id: String,
    /// The revision this machine holds as synced; 0 when never synced.
    pub revision: i64,
    /// The version at that revision.
    pub version: String,
    /// The edit that revision is (ADR-136 rule 2); empty when never synced.
    pub edit_id: String,
    /// Removed (a tombstone).
    pub deleted: bool,
    /// Bumped by every change the person makes here; 0 when nothing is
    /// waiting to go out.
    pub changed: i64,
    /// The edit id the unsent change goes out as: a new one for every
    /// change, so a retried push of the same change is the same edit and a
    /// later change is another.
    pub local_edit: Option<String>,
    /// Kept back from sync by a name conflict until the person settles it.
    pub held: bool,
    /// The connect device that wrote the revision held.
    pub from_device: Option<String>,
    /// The person chose the synced server with this id over this one (a
    /// name conflict settled with "Use the synced one"): this one keeps
    /// running until that one can, then gives way to it.
    pub yield_to: Option<String>,
    /// The definition or values here came from another machine of the
    /// account the rows belong to (ADR-136 rule 1). It stays set through
    /// later edits here: a token that arrived from the account is the
    /// account's. Signing in to another account removes such a server
    /// rather than sending it there.
    pub downloaded: bool,
    /// The edit id of a push that went out and whose answer has not come
    /// back (ADR-136 rule 5): until a push answer or a pull settles it, a
    /// removal of a server never synced is still sent, not dropped, since
    /// rein-connect may hold that push.
    pub pushed_edit: Option<String>,
    /// The machine whose packet authorised the revision held here, when it
    /// came from another machine (review round 6).
    pub source: Option<String>,
    /// That machine was trusted here only as this machine's first confirmer
    /// when the revision was applied: the revision is never sealed again for
    /// anyone, never meets another machine's need, and a change of it here
    /// never goes out as this machine's own, until the person confirms that
    /// machine here (ADR-136, the first confirmer).
    pub bootstrap_only: bool,
}

/// What [`SyncStore::commit_record`] writes with a registry row.
#[derive(Clone, Debug, Default)]
pub struct Commit {
    /// The server the row takes the place of (its grants move to it).
    pub replaces: Option<String>,
    /// Sync rows written.
    pub metas: Vec<Meta>,
    /// Sync rows dropped (before `metas` are written).
    pub remove_metas: Vec<String>,
    /// Pending entries applied.
    pub remove_pending: Vec<String>,
    /// Conflicts settled.
    pub remove_conflicts: Vec<String>,
}

/// One conflict row.
#[derive(Clone, Debug, PartialEq)]
pub struct ConflictRow {
    /// Id.
    pub id: String,
    /// The server it is about.
    pub server_id: String,
    /// What happened.
    pub kind: McpSyncConflictKind,
    /// This computer's version (its secret ids point at where its values
    /// are kept).
    pub record: ServerRecord,
    /// The synced server with the same name, for a name conflict.
    pub other_server_id: Option<String>,
    /// When it was found.
    pub created_at: DateTime<Utc>,
    /// The kept version came from another machine of the account (its
    /// server's provenance when it was kept, ADR-136 rule 1): a copy or a
    /// restore of it is the account's too.
    pub downloaded: bool,
}

/// A fresh edit id (ADR-136 rule 2): opaque, unique, made by the machine
/// whose change it is.
pub fn new_edit() -> String {
    uuid::Uuid::now_v7().simple().to_string()
}

/// What the person decided here about another machine's key (ADR-136).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrustLevel {
    /// The person declined to exchange secrets with it here: neither sent
    /// to nor heard from, and not asked again, whatever key it shows.
    Declined,
    /// The person confirmed it here, comparing its fingerprint: sent to and
    /// heard from while it shows that key.
    Confirmed,
}

impl TrustLevel {
    fn as_str(self) -> &'static str {
        match self {
            Self::Declined => "declined",
            Self::Confirmed => "confirmed",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "declined" => Self::Declined,
            "confirmed" => Self::Confirmed,
            _ => return None,
        })
    }
}

/// What the person decided here about one machine's key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trust {
    /// Its connect device id.
    pub device_id: String,
    /// The X25519 key decided about, base64url.
    pub key: String,
    /// The decision.
    pub level: TrustLevel,
    /// rein-connect took this machine's "I confirmed you" for this key.
    pub told: bool,
}

/// A machine that said it confirmed this one, in a statement this machine
/// opened with that machine's key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Confirmer {
    /// Its connect device id.
    pub device_id: String,
    /// The key its statement opened with, base64url.
    pub key: String,
    /// This machine's key it named, base64url.
    pub named: String,
    /// It is this machine's first confirmer ([`SyncStore::put_confirmer`]).
    pub bootstrap: bool,
}

/// What following a new Connect session does ([`SyncStore::follow_plan`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FollowPlan {
    /// Servers that came from another account: removed, with their secret
    /// values, before the new account syncs.
    pub remove: Vec<String>,
    /// The account stays the same (or this machine signed out).
    pub same_account: bool,
}

/// MCP sync's tables.
#[derive(Clone)]
pub struct SyncStore {
    pool: SqlitePool,
}

const OWNER: &str = "owner";
const SCHEMA: &str = "schema";
/// The shape of the tables below. State from another shape (a build of
/// this feature before it was released) is dropped, never adopted.
const SCHEMA_VERSION: &str = "13";
const ACCOUNT: &str = "account";
/// Every table sync has had, current or not: all are dropped when the
/// shape changes.
const TABLES: [&str; 10] = [
    "mcp_sync_meta",
    "mcp_sync_pending",
    "mcp_sync_conflicts",
    "mcp_sync_state",
    "mcp_sync_loose",
    "mcp_sync_replace",
    "mcp_sync_trust",
    "mcp_sync_confirmers",
    "mcp_sync_said",
    "mcp_sync_heard",
];
const CURSOR: &str = "cursor";

impl SyncStore {
    /// Opens the tables in the registry's database.
    pub async fn open(pool: SqlitePool) -> Result<Self, RegistryError> {
        let schema: Option<String> = sqlx::query_scalar(
            "SELECT value FROM mcp_sync_state WHERE key = 'schema' \
             AND EXISTS (SELECT 1 FROM sqlite_master WHERE name = 'mcp_sync_state')",
        )
        .fetch_optional(&pool)
        .await
        .unwrap_or(None);
        if schema.as_deref() != Some(SCHEMA_VERSION) {
            for table in TABLES {
                sqlx::query(&format!("DROP TABLE IF EXISTS {table}"))
                    .execute(&pool)
                    .await?;
            }
        }
        for statement in [
            "CREATE TABLE IF NOT EXISTS mcp_sync_meta (\
                server_id TEXT PRIMARY KEY NOT NULL,\
                revision INTEGER NOT NULL DEFAULT 0,\
                version TEXT NOT NULL DEFAULT '',\
                edit_id TEXT NOT NULL DEFAULT '',\
                deleted INTEGER NOT NULL DEFAULT 0,\
                changed INTEGER NOT NULL DEFAULT 0,\
                local_edit TEXT,\
                held INTEGER NOT NULL DEFAULT 0,\
                from_device TEXT,\
                downloaded INTEGER NOT NULL DEFAULT 0,\
                yield_to TEXT,\
                pushed_edit TEXT,\
                source TEXT,\
                bootstrap_only INTEGER NOT NULL DEFAULT 0,\
                account TEXT\
            )",
            "CREATE TABLE IF NOT EXISTS mcp_sync_pending (\
                server_id TEXT PRIMARY KEY NOT NULL,\
                entry TEXT NOT NULL\
            )",
            "CREATE TABLE IF NOT EXISTS mcp_sync_conflicts (\
                id TEXT PRIMARY KEY NOT NULL,\
                server_id TEXT NOT NULL,\
                kind TEXT NOT NULL,\
                record TEXT NOT NULL,\
                other_server_id TEXT,\
                created_at TEXT NOT NULL,\
                account TEXT,\
                downloaded INTEGER NOT NULL DEFAULT 0\
            )",
            "CREATE TABLE IF NOT EXISTS mcp_sync_state (\
                key TEXT PRIMARY KEY NOT NULL,\
                value TEXT NOT NULL\
            )",
            "CREATE TABLE IF NOT EXISTS mcp_sync_trust (\
                account TEXT NOT NULL,\
                device_id TEXT NOT NULL,\
                key TEXT NOT NULL,\
                level TEXT NOT NULL,\
                told INTEGER NOT NULL DEFAULT 0,\
                at TEXT NOT NULL,\
                PRIMARY KEY (account, device_id)\
            )",
            "CREATE TABLE IF NOT EXISTS mcp_sync_confirmers (\
                account TEXT NOT NULL,\
                device_id TEXT NOT NULL,\
                key TEXT NOT NULL,\
                named TEXT NOT NULL,\
                bootstrap INTEGER NOT NULL DEFAULT 0,\
                PRIMARY KEY (account, device_id)\
            )",
            "CREATE TABLE IF NOT EXISTS mcp_sync_loose (\
                secret_id TEXT PRIMARY KEY NOT NULL\
            )",
        ] {
            sqlx::query(statement).execute(&pool).await?;
        }
        sqlx::query(
            "INSERT INTO mcp_sync_state (key, value) VALUES (?, ?) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        )
        .bind(SCHEMA)
        .bind(SCHEMA_VERSION)
        .execute(&pool)
        .await?;
        Ok(Self { pool })
    }

    async fn state(&self, key: &str) -> Result<Option<String>, RegistryError> {
        Ok(
            sqlx::query_scalar("SELECT value FROM mcp_sync_state WHERE key = ?")
                .bind(key)
                .fetch_optional(&self.pool)
                .await?,
        )
    }

    async fn set_state(&self, key: &str, value: &str) -> Result<(), RegistryError> {
        sqlx::query(
            "INSERT INTO mcp_sync_state (key, value) VALUES (?, ?) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        )
        .bind(key)
        .bind(value)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The Connect session the state belongs to.
    pub async fn owner(&self) -> Result<Option<String>, RegistryError> {
        self.state(OWNER).await
    }

    /// The account the sync rows belong to.
    pub async fn account(&self) -> Result<Option<String>, RegistryError> {
        self.state(ACCOUNT).await
    }

    /// What following `session` of `account` means for the servers here:
    /// `None` when sync already belongs to it. Otherwise the servers to
    /// remove first, because they came from another account (ADR-136
    /// rule 1), and whether the account stays the same.
    pub async fn follow_plan(
        &self,
        session: Option<&str>,
        account: Option<&str>,
    ) -> Result<Option<FollowPlan>, RegistryError> {
        if session.is_some() && self.owner().await?.as_deref() == session {
            return Ok(None);
        }
        let held = self.account().await?;
        // Signed out, or the same account signed in again: what this machine
        // holds of the account stays the account's.
        let same = account.is_none() || held.as_deref() == account;
        // Every row records the account it was written under: one written
        // under another account than the one signing in is that account's,
        // whatever the store says.
        let rows = sqlx::query(
            "SELECT server_id, account FROM mcp_sync_meta WHERE downloaded = 1 AND deleted = 0",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut remove = Vec::new();
        for row in rows {
            let written: Option<String> = row.try_get("account")?;
            let theirs = match account {
                Some(account) => {
                    !same || written.as_deref().is_some_and(|written| written != account)
                }
                None => false,
            };
            if theirs {
                remove.push(row.try_get("server_id")?);
            }
        }
        Ok(Some(FollowPlan {
            remove,
            same_account: same,
        }))
    }

    /// Makes all sync state belong to `session` of `account`, after the
    /// caller removed the servers `plan` named. Every session starts over:
    /// the cursor, what waited, the name conflicts. Another account (or
    /// none recorded: state from before accounts were) also drops every
    /// sync row: the servers left here are this machine's own and go to the
    /// new account as new. A "changed elsewhere" conflict keeps this
    /// machine's edit for the account it belongs to, and is shown and
    /// settled only while that account is signed in. Signing out keeps the
    /// account, so its servers stay its own.
    pub async fn follow(
        &self,
        session: Option<&str>,
        account: Option<&str>,
        plan: &FollowPlan,
    ) -> Result<(), RegistryError> {
        let mut tx = self.pool.begin().await?;
        if !plan.same_account {
            sqlx::query("DELETE FROM mcp_sync_meta")
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query("DELETE FROM mcp_sync_pending")
            .execute(&mut *tx)
            .await?;
        // Whom this machine trusts stays with the account; its "I confirmed
        // you" goes out again through the new session.
        sqlx::query("UPDATE mcp_sync_trust SET told = 0")
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM mcp_sync_conflicts WHERE kind = 'same_name'")
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE mcp_sync_meta SET held = 0")
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM mcp_sync_state WHERE key NOT IN ('schema', 'account')")
            .execute(&mut *tx)
            .await?;
        if let Some(session) = session {
            sqlx::query("INSERT INTO mcp_sync_state (key, value) VALUES (?, ?)")
                .bind(OWNER)
                .bind(session)
                .execute(&mut *tx)
                .await?;
        }
        if let Some(account) = account {
            sqlx::query(
                "INSERT INTO mcp_sync_state (key, value) VALUES (?, ?) \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            )
            .bind(ACCOUNT)
            .bind(account)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// The pull cursor.
    pub async fn cursor(&self) -> Result<Option<String>, RegistryError> {
        self.state(CURSOR).await
    }

    /// Moves the pull cursor.
    pub async fn set_cursor(&self, cursor: &str) -> Result<(), RegistryError> {
        self.set_state(CURSOR, cursor).await
    }

    /// What the person decided here in the signed-in account, by device id.
    pub async fn trusts(&self) -> Result<BTreeMap<String, Trust>, RegistryError> {
        let rows = sqlx::query(
            "SELECT device_id, key, level, told FROM mcp_sync_trust \
              WHERE account IS (SELECT value FROM mcp_sync_state WHERE key = 'account')",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut out = BTreeMap::new();
        for row in rows {
            let Some(level) = TrustLevel::parse(&row.try_get::<String, _>("level")?) else {
                continue;
            };
            let trust = Trust {
                device_id: row.try_get("device_id")?,
                key: row.try_get("key")?,
                level,
                told: row.try_get::<i64, _>("told")? != 0,
            };
            out.insert(trust.device_id.clone(), trust);
        }
        Ok(out)
    }

    /// Records the person's decision about a machine's key, for the
    /// signed-in account. A confirmation is told to that machine again.
    pub async fn put_trust(&self, trust: &Trust) -> Result<(), RegistryError> {
        sqlx::query(
            "INSERT INTO mcp_sync_trust (account, device_id, key, level, told, at) \
             SELECT value, ?, ?, ?, 0, ? FROM mcp_sync_state WHERE key = 'account' \
             ON CONFLICT(account, device_id) DO UPDATE SET key = excluded.key, \
                level = excluded.level, told = 0, at = excluded.at",
        )
        .bind(&trust.device_id)
        .bind(&trust.key)
        .bind(trust.level.as_str())
        .bind(Utc::now())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// rein-connect took this machine's "I confirmed you" for these
    /// (device, key) pairs; one decided again since is told again.
    pub async fn told(&self, told: &[(String, String)]) -> Result<(), RegistryError> {
        for (device_id, key) in told {
            sqlx::query(
                "UPDATE mcp_sync_trust SET told = 1 \
                  WHERE device_id = ? AND key = ? AND level = 'confirmed' \
                    AND account IS (SELECT value FROM mcp_sync_state WHERE key = 'account')",
            )
            .bind(device_id)
            .bind(key)
            .execute(&self.pool)
            .await?;
        }
        Ok(())
    }

    /// Records that `device_id`, with key `key`, said it confirmed this
    /// machine's key `named`, for the signed-in account. In the same
    /// statement, so a crash can never record one without the other (review
    /// round 5), it becomes this machine's first confirmer when this machine
    /// is new to MCP sync in the account: the one exception to "trust only
    /// what was confirmed here" (ADR-136). New means no first confirmer yet,
    /// no decision of the person's here, and no sync history: nothing this
    /// machine pushed was taken or is out, and nothing it applied (review
    /// round 6: a machine that synced its own servers, alone or not, never
    /// takes one). Once closed, it stays closed. A statement delivered again
    /// changes nothing but can still complete a row an older build left
    /// without the mark. A statement with another key for a machine already
    /// recorded is not taken: what was recorded stays bound to the key it was
    /// made with.
    pub async fn put_confirmer(
        &self,
        device_id: &str,
        key: &str,
        named: &str,
    ) -> Result<(), RegistryError> {
        sqlx::query(
            "INSERT INTO mcp_sync_confirmers (account, device_id, key, named, bootstrap) \
             SELECT s.value, ?1, ?2, ?3, \
                NOT EXISTS (SELECT 1 FROM mcp_sync_trust t WHERE t.account = s.value) \
                AND NOT EXISTS (SELECT 1 FROM mcp_sync_confirmers c \
                                 WHERE c.account = s.value AND c.bootstrap = 1) \
                AND NOT EXISTS (SELECT 1 FROM mcp_sync_meta m \
                                 WHERE m.revision > 0 OR m.pushed_edit IS NOT NULL) \
               FROM mcp_sync_state s WHERE s.key = 'account' \
             ON CONFLICT(account, device_id) DO UPDATE SET \
                named = excluded.named, \
                bootstrap = mcp_sync_confirmers.bootstrap OR excluded.bootstrap \
              WHERE mcp_sync_confirmers.key = excluded.key",
        )
        .bind(device_id)
        .bind(key)
        .bind(named)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Every machine that said it confirmed this one, in the signed-in
    /// account.
    pub async fn confirmers(&self) -> Result<Vec<Confirmer>, RegistryError> {
        let rows = sqlx::query(
            "SELECT device_id, key, named, bootstrap FROM mcp_sync_confirmers \
              WHERE account IS (SELECT value FROM mcp_sync_state WHERE key = 'account')",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| {
                Ok(Confirmer {
                    device_id: row.try_get("device_id")?,
                    key: row.try_get("key")?,
                    named: row.try_get("named")?,
                    bootstrap: row.try_get::<i64, _>("bootstrap")? != 0,
                })
            })
            .collect()
    }

    fn meta_of(row: &sqlx::sqlite::SqliteRow) -> Result<Meta, RegistryError> {
        Ok(Meta {
            server_id: row.try_get("server_id")?,
            revision: row.try_get("revision")?,
            version: row.try_get("version")?,
            edit_id: row.try_get("edit_id")?,
            deleted: row.try_get::<i64, _>("deleted")? != 0,
            changed: row.try_get("changed")?,
            local_edit: row.try_get("local_edit")?,
            held: row.try_get::<i64, _>("held")? != 0,
            from_device: row.try_get("from_device")?,
            downloaded: row.try_get::<i64, _>("downloaded")? != 0,
            yield_to: row.try_get("yield_to")?,
            pushed_edit: row.try_get("pushed_edit")?,
            source: row.try_get("source")?,
            bootstrap_only: row.try_get::<i64, _>("bootstrap_only")? != 0,
        })
    }

    /// Every server's sync row, by id.
    pub async fn metas(&self) -> Result<BTreeMap<String, Meta>, RegistryError> {
        let rows = sqlx::query("SELECT * FROM mcp_sync_meta")
            .fetch_all(&self.pool)
            .await?;
        rows.iter()
            .map(|row| Self::meta_of(row).map(|meta| (meta.server_id.clone(), meta)))
            .collect()
    }

    /// One server's sync row.
    pub async fn meta(&self, server_id: &str) -> Result<Option<Meta>, RegistryError> {
        let row = sqlx::query("SELECT * FROM mcp_sync_meta WHERE server_id = ?")
            .bind(server_id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(Self::meta_of).transpose()
    }

    /// Writes one server's sync row.
    pub async fn put_meta(&self, meta: &Meta) -> Result<(), RegistryError> {
        let mut conn = self.pool.acquire().await?;
        Self::put_meta_on(&mut conn, meta).await
    }

    /// Writes one server's sync row on `conn`, recording the account the
    /// store belongs to with it (ADR-136 rule 1).
    async fn put_meta_on(
        conn: &mut sqlx::SqliteConnection,
        meta: &Meta,
    ) -> Result<(), RegistryError> {
        sqlx::query(
            "INSERT INTO mcp_sync_meta \
                (server_id, revision, version, edit_id, deleted, changed, local_edit, held, \
                 from_device, downloaded, yield_to, pushed_edit, source, bootstrap_only, account) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, \
                (SELECT value FROM mcp_sync_state WHERE key = 'account')) \
             ON CONFLICT(server_id) DO UPDATE SET revision = excluded.revision, \
                version = excluded.version, edit_id = excluded.edit_id, \
                deleted = excluded.deleted, changed = excluded.changed, \
                local_edit = excluded.local_edit, held = excluded.held, \
                from_device = excluded.from_device, downloaded = excluded.downloaded, \
                yield_to = excluded.yield_to, pushed_edit = excluded.pushed_edit, \
                source = excluded.source, bootstrap_only = excluded.bootstrap_only, \
                account = excluded.account",
        )
        .bind(&meta.server_id)
        .bind(meta.revision)
        .bind(&meta.version)
        .bind(&meta.edit_id)
        .bind(i64::from(meta.deleted))
        .bind(meta.changed)
        .bind(&meta.local_edit)
        .bind(i64::from(meta.held))
        .bind(&meta.from_device)
        .bind(i64::from(meta.downloaded))
        .bind(&meta.yield_to)
        .bind(&meta.pushed_edit)
        .bind(&meta.source)
        .bind(i64::from(meta.bootstrap_only))
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    /// Writes `record` to the registry (in place of `commit.replaces` when
    /// set) and, in the same transaction, every sync row change that goes
    /// with it: the server's provenance and revision, the rows and conflicts
    /// it settles, the pending entry it applies. A crash leaves all of it or
    /// none of it (ADR-136 rules 1 and 4), so a server from another machine
    /// is never in the registry without the row that says so.
    pub async fn commit_record(
        &self,
        record: &ServerRecord,
        commit: &Commit,
    ) -> Result<(), RegistryError> {
        let mut tx = self.pool.begin().await?;
        crate::registry::SqliteRegistry::write_record(&mut tx, commit.replaces.as_deref(), record)
            .await?;
        for server_id in &commit.remove_metas {
            sqlx::query("DELETE FROM mcp_sync_meta WHERE server_id = ?")
                .bind(server_id)
                .execute(&mut *tx)
                .await?;
        }
        for meta in &commit.metas {
            Self::put_meta_on(&mut tx, meta).await?;
        }
        for server_id in &commit.remove_pending {
            sqlx::query("DELETE FROM mcp_sync_pending WHERE server_id = ?")
                .bind(server_id)
                .execute(&mut *tx)
                .await?;
        }
        for id in &commit.remove_conflicts {
            sqlx::query("DELETE FROM mcp_sync_conflicts WHERE id = ?")
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Drops one server's sync row.
    pub async fn remove_meta(&self, server_id: &str) -> Result<(), RegistryError> {
        sqlx::query("DELETE FROM mcp_sync_meta WHERE server_id = ?")
            .bind(server_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// The person changed this server here: it goes out with the next
    /// sync. A removal keeps the row, even for a server never synced: its
    /// first push may be out right now, and when rein-connect takes it the
    /// answer must find the removal to send after it (ADR-136 rule 5). A
    /// removed row that never reached rein-connect is dropped by the next
    /// sync's preparing, when no push is out.
    pub async fn mark_changed(&self, server_id: &str, removed: bool) -> Result<(), RegistryError> {
        let meta = self.meta(server_id).await?;
        match meta {
            None if removed => Ok(()),
            None => {
                self.put_meta(&Meta {
                    server_id: server_id.to_owned(),
                    revision: 0,
                    version: String::new(),
                    edit_id: String::new(),
                    deleted: false,
                    changed: 1,
                    local_edit: Some(new_edit()),
                    held: false,
                    from_device: None,
                    downloaded: false,
                    yield_to: None,
                    pushed_edit: None,
                    source: None,
                    bootstrap_only: false,
                })
                .await
            }
            Some(meta) => {
                self.put_meta(&Meta {
                    deleted: removed,
                    changed: meta.changed + 1,
                    local_edit: Some(new_edit()),
                    ..meta
                })
                .await
            }
        }
    }

    /// Every definition waiting to be applied.
    pub async fn pending(&self) -> Result<BTreeMap<String, McpSyncEntry>, RegistryError> {
        let rows = sqlx::query("SELECT entry FROM mcp_sync_pending")
            .fetch_all(&self.pool)
            .await?;
        let mut out = BTreeMap::new();
        for row in rows {
            let entry: McpSyncEntry = serde_json::from_str(&row.try_get::<String, _>("entry")?)?;
            out.insert(entry.server_id.clone(), entry);
        }
        Ok(out)
    }

    /// Keeps another machine's definition until it can be applied.
    pub async fn put_pending(&self, entry: &McpSyncEntry) -> Result<(), RegistryError> {
        sqlx::query(
            "INSERT INTO mcp_sync_pending (server_id, entry) VALUES (?, ?) \
             ON CONFLICT(server_id) DO UPDATE SET entry = excluded.entry",
        )
        .bind(&entry.server_id)
        .bind(serde_json::to_string(entry)?)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Forgets a waiting definition.
    pub async fn remove_pending(&self, server_id: &str) -> Result<(), RegistryError> {
        sqlx::query("DELETE FROM mcp_sync_pending WHERE server_id = ?")
            .bind(server_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Every open conflict, newest first.
    pub async fn conflicts(&self) -> Result<Vec<ConflictRow>, RegistryError> {
        // Only the signed-in account's: another account's kept edit stays
        // here, inert, until that account is signed in again.
        let rows = sqlx::query(
            "SELECT * FROM mcp_sync_conflicts \
              WHERE account IS (SELECT value FROM mcp_sync_state WHERE key = 'account') \
              ORDER BY created_at DESC, id",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| {
                let kind = match row.try_get::<String, _>("kind")?.as_str() {
                    "same_name" => McpSyncConflictKind::SameName,
                    _ => McpSyncConflictKind::ChangedElsewhere,
                };
                Ok(ConflictRow {
                    id: row.try_get("id")?,
                    server_id: row.try_get("server_id")?,
                    kind,
                    record: serde_json::from_str(&row.try_get::<String, _>("record")?)?,
                    other_server_id: row.try_get("other_server_id")?,
                    created_at: row.try_get("created_at")?,
                    downloaded: row.try_get::<i64, _>("downloaded")? != 0,
                })
            })
            .collect()
    }

    /// Writes a server's sync row and records a conflict about it, in one
    /// transaction.
    pub async fn put_meta_with_conflict(
        &self,
        meta: &Meta,
        conflict: &ConflictRow,
    ) -> Result<(), RegistryError> {
        let mut tx = self.pool.begin().await?;
        Self::put_meta_on(&mut tx, meta).await?;
        Self::put_conflict_on(&mut tx, conflict).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn put_conflict_on(
        conn: &mut sqlx::SqliteConnection,
        conflict: &ConflictRow,
    ) -> Result<(), RegistryError> {
        let kind = match conflict.kind {
            McpSyncConflictKind::SameName => "same_name",
            McpSyncConflictKind::ChangedElsewhere => "changed_elsewhere",
        };
        sqlx::query(
            "INSERT INTO mcp_sync_conflicts \
                (id, server_id, kind, record, other_server_id, created_at, account, downloaded) \
             VALUES (?, ?, ?, ?, ?, ?, \
                (SELECT value FROM mcp_sync_state WHERE key = 'account'), ?) \
             ON CONFLICT(id) DO UPDATE SET record = excluded.record, \
                other_server_id = excluded.other_server_id, downloaded = excluded.downloaded",
        )
        .bind(&conflict.id)
        .bind(&conflict.server_id)
        .bind(kind)
        .bind(serde_json::to_string(&conflict.record)?)
        .bind(&conflict.other_server_id)
        .bind(conflict.created_at)
        .bind(i64::from(conflict.downloaded))
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    /// Records secret references a sync write is about to leave behind
    /// either way (the values it writes ahead under new references, and the
    /// ones the server held before), before it writes anything: whichever
    /// the registry does not reference after a crash is deleted at the next
    /// start ([`Self::loose`]).
    pub async fn put_loose(&self, ids: &[String]) -> Result<(), RegistryError> {
        for id in ids {
            sqlx::query("INSERT INTO mcp_sync_loose (secret_id) VALUES (?) ON CONFLICT DO NOTHING")
                .bind(id)
                .execute(&self.pool)
                .await?;
        }
        Ok(())
    }

    /// Secret references recorded by [`Self::put_loose`] and not settled yet.
    pub async fn loose(&self) -> Result<Vec<String>, RegistryError> {
        Ok(sqlx::query_scalar("SELECT secret_id FROM mcp_sync_loose")
            .fetch_all(&self.pool)
            .await?)
    }

    /// The sync write that recorded these references finished.
    pub async fn remove_loose(&self, ids: &[String]) -> Result<(), RegistryError> {
        for id in ids {
            sqlx::query("DELETE FROM mcp_sync_loose WHERE secret_id = ?")
                .bind(id)
                .execute(&self.pool)
                .await?;
        }
        Ok(())
    }

    /// Settles a conflict.
    pub async fn remove_conflict(&self, id: &str) -> Result<(), RegistryError> {
        sqlx::query("DELETE FROM mcp_sync_conflicts WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::SqliteRegistry;

    async fn fresh() -> (SqliteRegistry, SyncStore) {
        let registry = SqliteRegistry::open_memory().await.unwrap();
        let store = SyncStore::open(registry.pool()).await.unwrap();
        let plan = store
            .follow_plan(Some("session"), Some("user"))
            .await
            .unwrap()
            .unwrap();
        store
            .follow(Some("session"), Some("user"), &plan)
            .await
            .unwrap();
        (registry, store)
    }

    fn bootstrap_of(confirmers: &[Confirmer]) -> Vec<&str> {
        confirmers
            .iter()
            .filter(|confirmer| confirmer.bootstrap)
            .map(|confirmer| confirmer.device_id.as_str())
            .collect()
    }

    /// Review round 5: a confirmation and the first-confirmer mark are one
    /// write, so no crash can leave one without the other; and a statement
    /// delivered again still completes a row an older build (or a crash
    /// between two writes) left without the mark.
    #[tokio::test]
    async fn the_first_confirmer_is_recorded_with_its_confirmation_in_one_write() {
        let (_registry, store) = fresh().await;
        store.put_confirmer("a", "key-a", "me").await.unwrap();
        store.put_confirmer("b", "key-b", "me").await.unwrap();
        assert_eq!(bootstrap_of(&store.confirmers().await.unwrap()), vec!["a"]);
        // Delivered again, or with another key for A: nothing changes.
        store.put_confirmer("a", "key-a", "me").await.unwrap();
        store.put_confirmer("a", "key-x", "me").await.unwrap();
        let confirmers = store.confirmers().await.unwrap();
        assert_eq!(bootstrap_of(&confirmers), vec!["a"]);
        assert!(confirmers.iter().all(|confirmer| confirmer.key != "key-x"));

        // A row left without the mark, nothing else recorded: the statement
        // delivered again makes its sender the first confirmer.
        let (_registry, store) = fresh().await;
        sqlx::query(
            "INSERT INTO mcp_sync_confirmers (account, device_id, key, named, bootstrap) \
             VALUES ('user', 'a', 'key-a', 'me', 0)",
        )
        .execute(&store.pool)
        .await
        .unwrap();
        store.put_confirmer("a", "key-a", "me").await.unwrap();
        assert_eq!(bootstrap_of(&store.confirmers().await.unwrap()), vec!["a"]);
    }

    /// Review round 6 (DeepSeek reproduced it): a machine with sync history
    /// in the account (a push taken or out, a revision applied) never takes
    /// a first confirmer, even with no decision of the person's here: one
    /// that synced its own servers alone is not new.
    #[tokio::test]
    async fn a_machine_with_sync_history_never_takes_a_first_confirmer() {
        for (revision, pushed_edit) in [(1, None), (0, Some("edit".to_owned()))] {
            let (_registry, store) = fresh().await;
            store
                .put_meta(&Meta {
                    server_id: "srv".into(),
                    revision,
                    pushed_edit,
                    ..Meta::default()
                })
                .await
                .unwrap();
            store.put_confirmer("x", "key-x", "me").await.unwrap();
            let confirmers = store.confirmers().await.unwrap();
            assert_eq!(confirmers.len(), 1, "recorded");
            assert!(bootstrap_of(&confirmers).is_empty(), "{revision}");
        }
        // A server here that never went out is no history.
        let (_registry, store) = fresh().await;
        store.mark_changed("srv", false).await.unwrap();
        store.put_confirmer("a", "key-a", "me").await.unwrap();
        assert_eq!(bootstrap_of(&store.confirmers().await.unwrap()), vec!["a"]);
    }

    /// A decision of the person's here closes the first-confirmer exception.
    #[tokio::test]
    async fn after_a_decision_here_no_machine_becomes_the_first_confirmer() {
        let (_registry, store) = fresh().await;
        store
            .put_trust(&Trust {
                device_id: "c".into(),
                key: "key-c".into(),
                level: TrustLevel::Declined,
                told: false,
            })
            .await
            .unwrap();
        store.put_confirmer("a", "key-a", "me").await.unwrap();
        let confirmers = store.confirmers().await.unwrap();
        assert_eq!(confirmers.len(), 1);
        assert!(bootstrap_of(&confirmers).is_empty());
    }
}
