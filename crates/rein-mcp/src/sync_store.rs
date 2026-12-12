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
//! - `mcp_sync_trust` and `mcp_sync_heard`: the machines the person
//!   confirmed or declined here, and the newest confirmation statement (or
//!   withdrawal) this machine opened from each sender about each subject,
//!   per account; whom it trusts is derived from both.
//! - `mcp_sync_said`: what this machine said (or is about to say) to each
//!   machine about each other, recorded before the push, and whether
//!   rein-connect took it.
//! - `mcp_sync_replace`: replaces in progress, finished or undone at start.
//! - `mcp_sync_state`: the Connect session and account all of it belongs
//!   to, and the pull cursor.
//!
//! No secret value is ever written here: a conflict that keeps this
//! machine's values stores them in the secret store under its own ids.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use rein_protocol::{McpSyncConflictKind, McpSyncEntry};
use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};

use crate::registry::{RegistryError, ServerRecord};

/// What sync holds of one server.
#[derive(Clone, Debug, PartialEq, Eq)]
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

/// How far this machine trusts another machine's key (ADR-136).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TrustLevel {
    /// The person declined to send secrets to it here: neither sent to
    /// nor heard from, and not asked again for this key.
    Declined,
    /// Vouched for by a machine this one only receives from: heard from,
    /// never sent to.
    VouchedReceive,
    /// This machine's bootstrap identity: the first machine whose direct
    /// statement (no chain) named this machine's own key while this machine had no root at all
    /// ([`SyncStore::put_bootstrap`]). Heard from, never sent to: this
    /// machine did nothing to check its key, so it gets nothing of this
    /// machine's.
    Confirmer,
    /// Vouched for by a machine this one sends to (whom the person
    /// confirmed here, or one vouched by such a machine): sent to and heard
    /// from.
    Vouched,
    /// The person confirmed it here, comparing its fingerprint.
    Confirmed,
}

impl TrustLevel {
    fn as_str(self) -> &'static str {
        match self {
            Self::Declined => "declined",
            Self::VouchedReceive => "vouched_receive",
            Self::Confirmer => "confirmer",
            Self::Vouched => "vouched",
            Self::Confirmed => "confirmed",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "declined" => Self::Declined,
            "vouched_receive" => Self::VouchedReceive,
            "confirmer" => Self::Confirmer,
            "vouched" => Self::Vouched,
            "confirmed" => Self::Confirmed,
            _ => return None,
        })
    }

    /// Secrets may be sealed to it.
    pub fn sends(self) -> bool {
        matches!(self, Self::Vouched | Self::Confirmed)
    }

    /// Its packets and statements are opened.
    pub fn receives(self) -> bool {
        !matches!(self, Self::Declined)
    }
}

/// "`sender` confirmed `subject`'s key `key`" (or, `receive_only`, "`sender`
/// hears from it"), as this machine opened it with `sender`'s key
/// `sender_key`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Heard {
    /// The machine that sealed it.
    pub sender: String,
    /// The key it opened with, base64url.
    pub sender_key: String,
    /// The machine vouched for (this one, when it confirmed this machine).
    pub subject: String,
    /// The key vouched for, base64url.
    pub key: String,
    /// The sender only hears from the subject (it is the sender's first
    /// confirmer, or vouched for by one): the subject is at most heard from
    /// here, never sent to, whoever the sender is.
    pub receive_only: bool,
    /// The machines between the sender's own decision and the subject, as
    /// the sender trusts them (empty when the sender decided about the
    /// subject itself): every one must still be live here for the
    /// statement to count (review round 3).
    pub chain: Vec<Link>,
}

/// One machine a vouch passed through, with the key it was trusted with.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Link {
    /// Its connect device id.
    pub device: String,
    /// Its X25519 key, base64url.
    pub key: String,
}

/// What this machine decided about one machine's key: the roots of
/// everything it trusts. [`TrustLevel::Confirmed`] or
/// [`TrustLevel::Declined`] are the person's decisions here;
/// [`TrustLevel::Confirmer`] is the one bootstrap identity
/// ([`SyncStore::put_bootstrap`]). The other levels are derived each sync
/// from these and the statements heard, never stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trust {
    /// Its connect device id.
    pub device_id: String,
    /// The X25519 key trusted, base64url.
    pub key: String,
    /// How far.
    pub level: TrustLevel,
    /// The machine whose statement it came from, when vouched.
    pub via: Option<String>,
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
const SCHEMA_VERSION: &str = "10";
const ACCOUNT: &str = "account";
const TABLES: [&str; 8] = [
    "mcp_sync_meta",
    "mcp_sync_pending",
    "mcp_sync_conflicts",
    "mcp_sync_state",
    "mcp_sync_replace",
    "mcp_sync_trust",
    "mcp_sync_said",
    "mcp_sync_heard",
];
const CURSOR: &str = "cursor";
/// The last sequence this machine gave a statement it sealed.
const STATEMENT_SEQ: &str = "statement_seq";

/// What this machine said to one machine about another
/// ([`SyncStore::said`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Said {
    /// What it said: the subject's key, whether only heard from and the
    /// chain, or that it took it back.
    pub said_as: String,
    /// The statement's sequence.
    pub seq: i64,
    /// rein-connect took it (the push answer came back).
    pub landed: bool,
}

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
                via TEXT,\
                at TEXT NOT NULL,\
                PRIMARY KEY (account, device_id)\
            )",
            "CREATE TABLE IF NOT EXISTS mcp_sync_heard (\
                account TEXT NOT NULL,\
                sender TEXT NOT NULL,\
                sender_key TEXT NOT NULL,\
                subject TEXT NOT NULL,\
                key TEXT NOT NULL,\
                receive_only INTEGER NOT NULL DEFAULT 0,\
                chain TEXT NOT NULL DEFAULT '[]',\
                seq INTEGER NOT NULL,\
                withdrawn INTEGER NOT NULL DEFAULT 0,\
                PRIMARY KEY (account, sender, subject)\
            )",
            "CREATE TABLE IF NOT EXISTS mcp_sync_said (\
                recipient TEXT NOT NULL,\
                subject TEXT NOT NULL,\
                key TEXT NOT NULL,\
                seq INTEGER NOT NULL,\
                landed INTEGER NOT NULL DEFAULT 0,\
                PRIMARY KEY (recipient, subject)\
            )",
            "CREATE TABLE IF NOT EXISTS mcp_sync_replace (\
                old_id TEXT PRIMARY KEY NOT NULL,\
                old TEXT NOT NULL,\
                new TEXT NOT NULL\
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
        // What this machine told the others goes out again to the new
        // session's relay, and what it no longer stands behind is still
        // taken back; whom it trusts stays with the account. Another
        // account's machines are told nothing of this one's.
        sqlx::query(if plan.same_account {
            "UPDATE mcp_sync_said SET landed = 0"
        } else {
            "DELETE FROM mcp_sync_said"
        })
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM mcp_sync_conflicts WHERE kind = 'same_name'")
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE mcp_sync_meta SET held = 0")
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "DELETE FROM mcp_sync_state WHERE key NOT IN ('schema', 'account', 'statement_seq')",
        )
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

    /// Whom this machine trusts in the signed-in account, by device id.
    pub async fn trusts(&self) -> Result<BTreeMap<String, Trust>, RegistryError> {
        let rows = sqlx::query(
            "SELECT device_id, key, level, via FROM mcp_sync_trust \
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
                via: row.try_get("via")?,
            };
            out.insert(trust.device_id.clone(), trust);
        }
        Ok(out)
    }

    /// Records whom this machine trusts, for the signed-in account.
    pub async fn put_trust(&self, trust: &Trust) -> Result<(), RegistryError> {
        sqlx::query(
            "INSERT INTO mcp_sync_trust (account, device_id, key, level, via, at) \
             SELECT value, ?, ?, ?, ?, ? FROM mcp_sync_state WHERE key = 'account' \
             ON CONFLICT(account, device_id) DO UPDATE SET key = excluded.key, \
                level = excluded.level, via = excluded.via, at = excluded.at",
        )
        .bind(&trust.device_id)
        .bind(&trust.key)
        .bind(trust.level.as_str())
        .bind(&trust.via)
        .bind(Utc::now())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Records `trust` (a [`TrustLevel::Confirmer`]: the machine whose
    /// statement first named this machine's own key) as this machine's one
    /// bootstrap identity, only while it has no trust row at all in the
    /// signed-in account: no decision of the person's here and no bootstrap
    /// yet. Returns whether it was recorded. From then on the exception is
    /// closed for good (ADR-136, trust rule).
    pub async fn put_bootstrap(&self, trust: &Trust) -> Result<bool, RegistryError> {
        let done = sqlx::query(
            "INSERT INTO mcp_sync_trust (account, device_id, key, level, via, at) \
             SELECT value, ?, ?, 'confirmer', NULL, ? FROM mcp_sync_state \
              WHERE key = 'account' AND NOT EXISTS (\
                SELECT 1 FROM mcp_sync_trust \
                 WHERE account IS (SELECT value FROM mcp_sync_state WHERE key = 'account'))",
        )
        .bind(&trust.device_id)
        .bind(&trust.key)
        .bind(Utc::now())
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected() > 0)
    }

    /// Every confirmation statement this machine opened in the signed-in
    /// account and that its sender has not taken back since.
    pub async fn heard(&self) -> Result<Vec<Heard>, RegistryError> {
        let rows = sqlx::query(
            "SELECT sender, sender_key, subject, key, receive_only, chain FROM mcp_sync_heard \
              WHERE withdrawn = 0 \
                AND account IS (SELECT value FROM mcp_sync_state WHERE key = 'account')",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| {
                Ok(Heard {
                    sender: row.try_get("sender")?,
                    sender_key: row.try_get("sender_key")?,
                    subject: row.try_get("subject")?,
                    key: row.try_get("key")?,
                    receive_only: row.try_get::<i64, _>("receive_only")? != 0,
                    chain: serde_json::from_str(&row.try_get::<String, _>("chain")?)?,
                })
            })
            .collect()
    }

    /// Keeps a statement this machine opened, sequence `seq` of its
    /// sender's about its subject (`withdrawn`: the sender took back what it
    /// said), only when it is newer than the one kept: a statement the relay
    /// serves again after a newer one changes nothing (ADR-136). Returns
    /// whether it was kept.
    pub async fn put_heard(
        &self,
        heard: &Heard,
        seq: i64,
        withdrawn: bool,
    ) -> Result<bool, RegistryError> {
        let done = sqlx::query(
            "INSERT INTO mcp_sync_heard \
                (account, sender, sender_key, subject, key, receive_only, chain, seq, withdrawn) \
             SELECT value, ?, ?, ?, ?, ?, ?, ?, ? FROM mcp_sync_state WHERE key = 'account' \
             ON CONFLICT(account, sender, subject) DO UPDATE SET \
                sender_key = excluded.sender_key, key = excluded.key, \
                receive_only = excluded.receive_only, chain = excluded.chain, \
                seq = excluded.seq, withdrawn = excluded.withdrawn \
              WHERE excluded.seq > mcp_sync_heard.seq",
        )
        .bind(&heard.sender)
        .bind(&heard.sender_key)
        .bind(&heard.subject)
        .bind(&heard.key)
        .bind(i64::from(heard.receive_only))
        .bind(serde_json::to_string(&heard.chain)?)
        .bind(seq)
        .bind(i64::from(withdrawn))
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected() > 0)
    }

    /// The sequence for the next statement this machine seals: above every
    /// one it gave before, and never below the clock in microseconds, so it
    /// keeps rising even after these tables were dropped and made again.
    pub async fn next_statement_seq(&self) -> Result<i64, RegistryError> {
        let last = self
            .state(STATEMENT_SEQ)
            .await?
            .and_then(|last| last.parse::<i64>().ok())
            .unwrap_or(0);
        let seq = (last + 1).max(Utc::now().timestamp_micros());
        self.set_state(STATEMENT_SEQ, &seq.to_string()).await?;
        Ok(seq)
    }

    /// What this machine said, or is about to say, to each machine about
    /// each other: (recipient, subject) to [`Said`].
    pub async fn said(&self) -> Result<BTreeMap<(String, String), Said>, RegistryError> {
        let rows = sqlx::query("SELECT recipient, subject, key, seq, landed FROM mcp_sync_said")
            .fetch_all(&self.pool)
            .await?;
        rows.iter()
            .map(|row| {
                Ok((
                    (row.try_get("recipient")?, row.try_get("subject")?),
                    Said {
                        said_as: row.try_get("key")?,
                        seq: row.try_get("seq")?,
                        landed: row.try_get::<i64, _>("landed")? != 0,
                    },
                ))
            })
            .collect()
    }

    /// Records statements about to go out (recipient, subject, what, seq),
    /// before the push: one whose answer is lost is still known to have
    /// been said, so it can be taken back (ADR-136).
    pub async fn put_said(
        &self,
        said: &[(String, String, String, i64)],
    ) -> Result<(), RegistryError> {
        for (recipient, subject, key, seq) in said {
            sqlx::query(
                "INSERT INTO mcp_sync_said (recipient, subject, key, seq, landed) \
                 VALUES (?, ?, ?, ?, 0) \
                 ON CONFLICT(recipient, subject) DO UPDATE SET key = excluded.key, \
                    seq = excluded.seq, landed = 0",
            )
            .bind(recipient)
            .bind(subject)
            .bind(key)
            .bind(seq)
            .execute(&self.pool)
            .await?;
        }
        Ok(())
    }

    /// rein-connect took these statements (recipient, subject, seq); one said
    /// again since keeps waiting for its own answer.
    pub async fn said_landed(&self, said: &[(String, String, i64)]) -> Result<(), RegistryError> {
        for (recipient, subject, seq) in said {
            sqlx::query(
                "UPDATE mcp_sync_said SET landed = 1 \
                  WHERE recipient = ? AND subject = ? AND seq = ?",
            )
            .bind(recipient)
            .bind(subject)
            .bind(seq)
            .execute(&self.pool)
            .await?;
        }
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

    /// Records a conflict.
    pub async fn put_conflict(&self, conflict: &ConflictRow) -> Result<(), RegistryError> {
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
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Journals a replace before it starts ([`crate::hub::McpHub::replace_synced`]).
    pub async fn put_replace(
        &self,
        old: &ServerRecord,
        new: &ServerRecord,
    ) -> Result<(), RegistryError> {
        sqlx::query(
            "INSERT INTO mcp_sync_replace (old_id, old, new) VALUES (?, ?, ?) \
             ON CONFLICT(old_id) DO UPDATE SET old = excluded.old, new = excluded.new",
        )
        .bind(&old.id)
        .bind(serde_json::to_string(old)?)
        .bind(serde_json::to_string(new)?)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Replaces journalled and not known to have finished: (old, new).
    pub async fn replaces(&self) -> Result<Vec<(ServerRecord, ServerRecord)>, RegistryError> {
        let rows = sqlx::query("SELECT old, new FROM mcp_sync_replace")
            .fetch_all(&self.pool)
            .await?;
        rows.iter()
            .map(|row| {
                Ok((
                    serde_json::from_str(&row.try_get::<String, _>("old")?)?,
                    serde_json::from_str(&row.try_get::<String, _>("new")?)?,
                ))
            })
            .collect()
    }

    /// A journalled replace finished (or was undone).
    pub async fn remove_replace(&self, old_id: &str) -> Result<(), RegistryError> {
        sqlx::query("DELETE FROM mcp_sync_replace WHERE old_id = ?")
            .bind(old_id)
            .execute(&self.pool)
            .await?;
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
