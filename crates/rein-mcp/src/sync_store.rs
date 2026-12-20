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
//!   per account, each for one key, and the key of this machine's own that
//!   rein-connect took its "I confirmed you" under (`told`).
//! - `mcp_sync_confirmers`: the machines that said they confirmed this one
//!   (a direct statement, opened with their key), per account. A statement
//!   grants nothing: it only makes this machine ask the person about its
//!   sender (ADR-136, review round 7).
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
    /// This machine's own key under which rein-connect took its "I confirmed
    /// you" for this key; `None` until then. A machine whose own key changed
    /// tells again.
    pub told: Option<String>,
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
}

/// A confirmation statement this machine could not open yet (review round
/// 8): its sender is not listed, or is listed with a key the statement was
/// not sealed with (this machine read the device list before that machine's
/// key changed). rein-connect serves a statement once, so it is kept here,
/// the newest per sender, and opened again once the sender's listed key is
/// another than the one it was last tried with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unopened {
    /// The machine rein-connect says sealed it.
    pub sender_device_id: String,
    /// The sealed statement, base64url, as rein-connect served it.
    pub sealed: String,
    /// The sender's listed key it was last tried with, base64url; `None`
    /// when the sender was not listed then.
    pub tried_key: Option<String>,
}

/// How many unopened statements are kept, the newest first: more senders
/// than an account has machines are rein-connect's invention.
const MAX_UNOPENED: i64 = 64;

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
const SCHEMA_VERSION: &str = "15";
const ACCOUNT: &str = "account";
/// Every table sync has had, current or not: all are dropped when the
/// shape changes.
const TABLES: [&str; 11] = [
    "mcp_sync_meta",
    "mcp_sync_pending",
    "mcp_sync_conflicts",
    "mcp_sync_state",
    "mcp_sync_loose",
    "mcp_sync_replace",
    "mcp_sync_trust",
    "mcp_sync_confirmers",
    "mcp_sync_unopened",
    "mcp_sync_said",
    "mcp_sync_heard",
];
const CURSOR: &str = "cursor";
/// The columns a sync row is read from. Reads name them rather than `*`, so
/// a column added on another connection cannot make SQLite re-prepare a read
/// wider than sqlx counted (WP66; see the registry's `SERVER_COLUMNS`).
const META_COLUMNS: &str = "server_id, revision, version, edit_id, deleted, changed, \
    local_edit, held, from_device, downloaded, yield_to, pushed_edit";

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
                told TEXT,\
                at TEXT NOT NULL,\
                PRIMARY KEY (account, device_id)\
            )",
            "CREATE TABLE IF NOT EXISTS mcp_sync_confirmers (\
                account TEXT NOT NULL,\
                device_id TEXT NOT NULL,\
                key TEXT NOT NULL,\
                named TEXT NOT NULL,\
                PRIMARY KEY (account, device_id)\
            )",
            "CREATE TABLE IF NOT EXISTS mcp_sync_unopened (\
                account TEXT NOT NULL,\
                sender_device_id TEXT NOT NULL,\
                sealed TEXT NOT NULL,\
                tried_key TEXT,\
                at INTEGER NOT NULL,\
                PRIMARY KEY (account, sender_device_id)\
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
        sqlx::query("UPDATE mcp_sync_trust SET told = NULL")
            .execute(&mut *tx)
            .await?;
        // A new session pulls every statement again.
        sqlx::query("DELETE FROM mcp_sync_unopened")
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
                told: row.try_get("told")?,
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
             SELECT value, ?, ?, ?, NULL, ? FROM mcp_sync_state WHERE key = 'account' \
             ON CONFLICT(account, device_id) DO UPDATE SET key = excluded.key, \
                level = excluded.level, told = NULL, at = excluded.at",
        )
        .bind(&trust.device_id)
        .bind(&trust.key)
        .bind(trust.level.as_str())
        .bind(Utc::now())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// rein-connect took this machine's "I confirmed you", sealed with its
    /// own key `mine`, for these (device, key) pairs; one decided again
    /// since, or a key of this machine's that changed since, is told again.
    pub async fn told(&self, mine: &str, told: &[(String, String)]) -> Result<(), RegistryError> {
        for (device_id, key) in told {
            sqlx::query(
                "UPDATE mcp_sync_trust SET told = ? \
                  WHERE device_id = ? AND key = ? AND level = 'confirmed' \
                    AND account IS (SELECT value FROM mcp_sync_state WHERE key = 'account')",
            )
            .bind(mine)
            .bind(device_id)
            .bind(key)
            .execute(&self.pool)
            .await?;
        }
        Ok(())
    }

    /// Records that `device_id`, with key `key`, said it confirmed this
    /// machine's key `named`, for the signed-in account; the newest statement
    /// from a machine takes the place of the one before. It grants nothing
    /// (review round 7: there is no first confirmer): this machine trusts
    /// only what the person confirmed here, and a statement only makes it ask
    /// the person about its sender ("Accept MCP secrets from …?").
    pub async fn put_confirmer(
        &self,
        device_id: &str,
        key: &str,
        named: &str,
    ) -> Result<(), RegistryError> {
        sqlx::query(
            "INSERT INTO mcp_sync_confirmers (account, device_id, key, named) \
             SELECT value, ?, ?, ? FROM mcp_sync_state WHERE key = 'account' \
             ON CONFLICT(account, device_id) DO UPDATE SET \
                key = excluded.key, named = excluded.named",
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
            "SELECT device_id, key, named FROM mcp_sync_confirmers \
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
                })
            })
            .collect()
    }

    /// The statements kept unopened in the signed-in account (review round
    /// 8), oldest first.
    pub async fn unopened(&self) -> Result<Vec<Unopened>, RegistryError> {
        let rows = sqlx::query(
            "SELECT sender_device_id, sealed, tried_key FROM mcp_sync_unopened \
              WHERE account IS (SELECT value FROM mcp_sync_state WHERE key = 'account') \
              ORDER BY at, rowid",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| {
                Ok(Unopened {
                    sender_device_id: row.try_get("sender_device_id")?,
                    sealed: row.try_get("sealed")?,
                    tried_key: row.try_get("tried_key")?,
                })
            })
            .collect()
    }

    /// Keeps `unopened` as its sender's newest statement not opened yet, in
    /// place of any kept before; at most [`MAX_UNOPENED`] are kept.
    pub async fn keep_unopened(&self, unopened: &Unopened) -> Result<(), RegistryError> {
        let mut tx = self.pool.begin().await?;
        let at: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(at), 0) + 1 FROM mcp_sync_unopened")
            .fetch_one(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO mcp_sync_unopened (account, sender_device_id, sealed, tried_key, at) \
             SELECT value, ?, ?, ?, ? FROM mcp_sync_state WHERE key = 'account' \
             ON CONFLICT(account, sender_device_id) DO UPDATE SET \
                sealed = excluded.sealed, tried_key = excluded.tried_key, at = excluded.at",
        )
        .bind(&unopened.sender_device_id)
        .bind(&unopened.sealed)
        .bind(&unopened.tried_key)
        .bind(at)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "DELETE FROM mcp_sync_unopened WHERE rowid NOT IN \
                (SELECT rowid FROM mcp_sync_unopened ORDER BY at DESC LIMIT ?)",
        )
        .bind(MAX_UNOPENED)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Records that `device_id` (with `key`) confirmed this machine's key
    /// `named`, and forgets the statement kept from it, in one transaction
    /// (review round 9): a restart between the two never loses the
    /// confirmation once the statement is gone.
    pub async fn confirm_opened(
        &self,
        device_id: &str,
        key: &str,
        named: &str,
    ) -> Result<(), RegistryError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO mcp_sync_confirmers (account, device_id, key, named) \
             SELECT value, ?, ?, ? FROM mcp_sync_state WHERE key = 'account' \
             ON CONFLICT(account, device_id) DO UPDATE SET \
                key = excluded.key, named = excluded.named",
        )
        .bind(device_id)
        .bind(key)
        .bind(named)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "DELETE FROM mcp_sync_unopened WHERE sender_device_id = ? \
                AND account IS (SELECT value FROM mcp_sync_state WHERE key = 'account')",
        )
        .bind(device_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Forgets the statement kept from `sender_device_id`: it opened, or a
    /// newer one did, or it can never mean anything.
    pub async fn drop_unopened(&self, sender_device_id: &str) -> Result<(), RegistryError> {
        sqlx::query(
            "DELETE FROM mcp_sync_unopened WHERE sender_device_id = ? \
                AND account IS (SELECT value FROM mcp_sync_state WHERE key = 'account')",
        )
        .bind(sender_device_id)
        .execute(&self.pool)
        .await?;
        Ok(())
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
        })
    }

    /// Every server's sync row, by id.
    pub async fn metas(&self) -> Result<BTreeMap<String, Meta>, RegistryError> {
        let rows = sqlx::query(&format!("SELECT {META_COLUMNS} FROM mcp_sync_meta"))
            .fetch_all(&self.pool)
            .await?;
        rows.iter()
            .map(|row| Self::meta_of(row).map(|meta| (meta.server_id.clone(), meta)))
            .collect()
    }

    /// One server's sync row.
    pub async fn meta(&self, server_id: &str) -> Result<Option<Meta>, RegistryError> {
        let row = sqlx::query(&format!(
            "SELECT {META_COLUMNS} FROM mcp_sync_meta WHERE server_id = ?"
        ))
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
                 from_device, downloaded, yield_to, pushed_edit, account) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, \
                (SELECT value FROM mcp_sync_state WHERE key = 'account')) \
             ON CONFLICT(server_id) DO UPDATE SET revision = excluded.revision, \
                version = excluded.version, edit_id = excluded.edit_id, \
                deleted = excluded.deleted, changed = excluded.changed, \
                local_edit = excluded.local_edit, held = excluded.held, \
                from_device = excluded.from_device, downloaded = excluded.downloaded, \
                yield_to = excluded.yield_to, pushed_edit = excluded.pushed_edit, \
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
            "SELECT id, server_id, kind, record, other_server_id, created_at, downloaded \
               FROM mcp_sync_conflicts \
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

    /// WP66: a column added to sync's tables on another connection (another
    /// build on the same file) leaves every read working; `SELECT *` made
    /// the sqlx worker thread panic once SQLite re-prepared it wider.
    #[tokio::test]
    async fn a_column_added_on_another_connection_leaves_sync_reads_working() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp.db");
        let registry = SqliteRegistry::open(&path).await.unwrap();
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
        let record = ServerRecord::new(
            "github",
            crate::registry::StoredTransport::Stdio {
                command: "npx".into(),
                args: Vec::new(),
                cwd: None,
                env: Vec::new(),
            },
            Vec::new(),
            rein_protocol::McpEnabledMatrix::default(),
            None,
        );
        let meta = Meta {
            server_id: record.id.clone(),
            revision: 1,
            ..Meta::default()
        };
        store
            .put_meta_with_conflict(
                &meta,
                &ConflictRow {
                    id: "conflict".into(),
                    server_id: record.id.clone(),
                    kind: McpSyncConflictKind::SameName,
                    record: record.clone(),
                    other_server_id: None,
                    created_at: Utc::now(),
                    downloaded: false,
                },
            )
            .await
            .unwrap();
        crate::registry::tests::stale_schema_on_every_connection(
            &registry.pool(),
            &path,
            "SELECT 1 FROM mcp_sync_meta, mcp_sync_conflicts LIMIT 1",
            &[
                "ALTER TABLE mcp_sync_meta ADD COLUMN later TEXT",
                "ALTER TABLE mcp_sync_conflicts ADD COLUMN later TEXT",
            ],
        )
        .await;

        assert_eq!(store.metas().await.unwrap().len(), 1);
        assert_eq!(store.meta(&record.id).await.unwrap(), Some(meta));
        assert_eq!(store.conflicts().await.unwrap().len(), 1);
    }

    /// Review round 7: a statement grants nothing and has no first-comer
    /// mark; the newest one from a machine is what is recorded, whatever
    /// this machine synced or decided before.
    #[tokio::test]
    async fn a_statement_is_recorded_as_said_and_nothing_more() {
        let (_registry, store) = fresh().await;
        store.put_confirmer("a", "key-a", "me").await.unwrap();
        store.put_confirmer("b", "key-b", "me").await.unwrap();
        // A again, with another key (it changed): the newest counts.
        store.put_confirmer("a", "key-a2", "me").await.unwrap();
        let confirmers = store.confirmers().await.unwrap();
        assert_eq!(
            confirmers,
            vec![
                Confirmer {
                    device_id: "a".into(),
                    key: "key-a2".into(),
                    named: "me".into(),
                },
                Confirmer {
                    device_id: "b".into(),
                    key: "key-b".into(),
                    named: "me".into(),
                },
            ]
        );
        assert!(store.trusts().await.unwrap().is_empty(), "nobody trusted");
    }

    /// Review round 9: recording a confirmation and forgetting the statement
    /// it came from are one step. When recording fails, the statement stays
    /// kept to be opened again; it is never gone while the confirmation is
    /// missing.
    #[tokio::test]
    async fn a_confirmation_and_its_kept_statement_change_together() {
        let (registry, store) = fresh().await;
        store
            .keep_unopened(&Unopened {
                sender_device_id: "a".into(),
                sealed: "sealed".into(),
                tried_key: None,
            })
            .await
            .unwrap();
        sqlx::query(
            "CREATE TRIGGER refuse BEFORE INSERT ON mcp_sync_confirmers \
             BEGIN SELECT RAISE(ABORT, 'refused'); END",
        )
        .execute(&registry.pool())
        .await
        .unwrap();
        assert!(store.confirm_opened("a", "key-a", "me").await.is_err());
        assert_eq!(store.unopened().await.unwrap().len(), 1, "still kept");
        assert!(store.confirmers().await.unwrap().is_empty());
        sqlx::query("DROP TRIGGER refuse")
            .execute(&registry.pool())
            .await
            .unwrap();
        store.confirm_opened("a", "key-a", "me").await.unwrap();
        assert!(store.unopened().await.unwrap().is_empty(), "forgotten");
        assert_eq!(store.confirmers().await.unwrap().len(), 1, "recorded");
    }

    /// Review round 8: an unopened statement is kept, the newest per sender,
    /// at most [`MAX_UNOPENED`] of them, until a new session pulls every
    /// statement again.
    #[tokio::test]
    async fn an_unopened_statement_is_kept_newest_per_sender() {
        let (_registry, store) = fresh().await;
        let kept = |sender: &str, sealed: &str| Unopened {
            sender_device_id: sender.into(),
            sealed: sealed.into(),
            tried_key: Some("old".into()),
        };
        store.keep_unopened(&kept("a", "one")).await.unwrap();
        store.keep_unopened(&kept("b", "two")).await.unwrap();
        store.keep_unopened(&kept("a", "three")).await.unwrap();
        assert_eq!(
            store.unopened().await.unwrap(),
            vec![kept("b", "two"), kept("a", "three")]
        );
        store.drop_unopened("b").await.unwrap();
        assert_eq!(store.unopened().await.unwrap(), vec![kept("a", "three")]);
        for n in 0..MAX_UNOPENED + 5 {
            store
                .keep_unopened(&kept(&format!("x{n}"), "s"))
                .await
                .unwrap();
        }
        let all = store.unopened().await.unwrap();
        assert_eq!(all.len() as i64, MAX_UNOPENED);
        assert!(all.iter().all(|kept| kept.sender_device_id != "a"));
        let plan = store
            .follow_plan(Some("session 2"), Some("user"))
            .await
            .unwrap()
            .unwrap();
        store
            .follow(Some("session 2"), Some("user"), &plan)
            .await
            .unwrap();
        assert!(store.unopened().await.unwrap().is_empty());
    }

    /// A confirmation is told under this machine's own key: a key of its own
    /// that changed since tells it again.
    #[tokio::test]
    async fn a_confirmation_is_told_under_this_machines_own_key() {
        let (_registry, store) = fresh().await;
        store
            .put_trust(&Trust {
                device_id: "c".into(),
                key: "key-c".into(),
                level: TrustLevel::Confirmed,
                told: None,
            })
            .await
            .unwrap();
        store
            .told("mine-1", &[("c".into(), "key-c".into())])
            .await
            .unwrap();
        assert_eq!(
            store.trusts().await.unwrap()["c"].told.as_deref(),
            Some("mine-1")
        );
        // Decided again: told again.
        store
            .put_trust(&Trust {
                device_id: "c".into(),
                key: "key-c".into(),
                level: TrustLevel::Confirmed,
                told: None,
            })
            .await
            .unwrap();
        assert_eq!(store.trusts().await.unwrap()["c"].told, None);
    }
}
