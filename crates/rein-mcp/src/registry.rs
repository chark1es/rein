//! Durable MCP server configuration.
//!
//! The registry is the daemon's SQLite cache of which servers the user has
//! configured, which harness/machine may see them, where they were imported
//! from, and which machines they are shared with. It contains **no secret
//! values**: environment variables and headers are stored as
//! [`StoredSecret`] references into a [`SecretStore`](crate::secrets::SecretStore).
//!
//! A separate SQLite file (`mcp.db`) is used rather than the event journal so
//! MCP configuration can be deleted or rebuilt without touching thread
//! history. Both live in the daemon data directory and both are caches under
//! ADR-012, so this is a storage-layout choice rather than a second system of
//! record.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Mutex;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use rein_protocol::{HostId, McpEnabledMatrix, McpSharePolicy};
use serde::{Deserialize, Serialize};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{Row, SqlitePool};
use uuid::Uuid;

/// One secret-valued variable stored by reference.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredSecret {
    /// Environment variable or header name.
    pub name: String,
    /// Reference into the secret store.
    pub secret_id: String,
}

/// A transport as persisted: values are references, never plaintext.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StoredTransport {
    /// A child process.
    Stdio {
        /// Executable.
        command: String,
        /// Arguments.
        #[serde(default)]
        args: Vec<String>,
        /// Working directory.
        #[serde(default)]
        cwd: Option<String>,
        /// Environment variables by reference.
        #[serde(default)]
        env: Vec<StoredSecret>,
    },
    /// A streamable-HTTP endpoint.
    Http {
        /// Endpoint.
        url: String,
        /// Headers by reference.
        #[serde(default)]
        headers: Vec<StoredSecret>,
    },
    /// A legacy SSE endpoint.
    Sse {
        /// Endpoint.
        url: String,
        /// Headers by reference.
        #[serde(default)]
        headers: Vec<StoredSecret>,
    },
}

impl StoredTransport {
    /// Every secret reference in the transport.
    pub fn secrets(&self) -> Vec<&StoredSecret> {
        match self {
            Self::Stdio { env, .. } => env.iter().collect(),
            Self::Http { headers, .. } | Self::Sse { headers, .. } => headers.iter().collect(),
        }
    }

    /// Whether `other` reaches the same endpoint: everything but where the
    /// secret values are stored (ADR-149).
    pub fn same_endpoint(&self, other: &Self) -> bool {
        fn names(secrets: &[StoredSecret]) -> BTreeSet<&str> {
            secrets.iter().map(|secret| secret.name.as_str()).collect()
        }
        match (self, other) {
            (
                Self::Stdio {
                    command,
                    args,
                    cwd,
                    env,
                },
                Self::Stdio {
                    command: other_command,
                    args: other_args,
                    cwd: other_cwd,
                    env: other_env,
                },
            ) => {
                command == other_command
                    && args == other_args
                    && cwd == other_cwd
                    && names(env) == names(other_env)
            }
            (
                Self::Http { url, headers },
                Self::Http {
                    url: other_url,
                    headers: other_headers,
                },
            )
            | (
                Self::Sse { url, headers },
                Self::Sse {
                    url: other_url,
                    headers: other_headers,
                },
            ) => url == other_url && names(headers) == names(other_headers),
            _ => false,
        }
    }

    /// The transport kind (`stdio`, `http`, `sse`).
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Stdio { .. } => "stdio",
            Self::Http { .. } => "http",
            Self::Sse { .. } => "sse",
        }
    }
}

/// One configured server.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ServerRecord {
    /// Stable id (`srv_` + UUID v7).
    pub id: String,
    /// Unique lowercased name; the tool namespace.
    pub name: String,
    /// Persisted transport.
    pub transport: StoredTransport,
    /// Free-form tags.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Harness/machine enable matrix.
    #[serde(default)]
    pub enabled: McpEnabledMatrix,
    /// Where the configuration came from.
    #[serde(default)]
    pub imported_from: Option<String>,
    /// Creation time.
    pub created_at: DateTime<Utc>,
    /// Last update time.
    pub updated_at: DateTime<Utc>,
    /// Which upstream this is (ADR-149): an opaque id, new whenever the
    /// endpoint changes (command, arguments, directory, URL, which variables
    /// or headers it sends, or one of their values) and kept by a rename or a
    /// move of its secrets to other storage keys. MCP Apps are bound to it,
    /// and the computer that runs the server refuses an app whose revision is
    /// no longer the one it runs. Never derived from a secret value.
    #[serde(default)]
    pub revision: String,
}

/// A fresh upstream revision (ADR-149).
pub fn new_revision() -> String {
    format!("rev_{}", Uuid::now_v7().simple())
}

/// The revision a server written with `transport` gets (ADR-149).
///
/// It keeps `previous`'s when the server is the same one (same id) and its
/// endpoint is the same: the same command, arguments, directory or URL and
/// the same variable or header names, wherever their values are stored, and
/// `values_changed` says no value changed. Anything else is a new upstream.
pub fn next_revision(
    previous: Option<&ServerRecord>,
    id: &str,
    transport: &StoredTransport,
    values_changed: bool,
) -> String {
    match previous {
        Some(previous)
            if previous.id == id
                && !values_changed
                && !previous.revision.is_empty()
                && previous.transport.same_endpoint(transport) =>
        {
            previous.revision.clone()
        }
        _ => new_revision(),
    }
}

impl ServerRecord {
    /// Creates a new record with a fresh id and timestamps.
    pub fn new(
        name: impl Into<String>,
        transport: StoredTransport,
        tags: Vec<String>,
        enabled: McpEnabledMatrix,
        imported_from: Option<String>,
    ) -> Self {
        let now = Utc::now();
        Self {
            id: format!("srv_{}", Uuid::now_v7()),
            name: name.into(),
            transport,
            tags,
            enabled,
            imported_from,
            created_at: now,
            updated_at: now,
            revision: new_revision(),
        }
    }
}

/// One `server -> machine` share grant.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ShareRecord {
    /// Server id.
    pub server_id: String,
    /// Machine allowed to proxy it.
    pub machine: HostId,
    /// Policy enforced on this machine.
    pub policy: McpSharePolicy,
    /// Creation time.
    pub created_at: DateTime<Utc>,
}

/// Durable registry operations.
#[async_trait]
pub trait RegistryStore: Send + Sync {
    /// Every server, ordered by name.
    async fn list(&self) -> Result<Vec<ServerRecord>, RegistryError>;

    /// One server by name (lowercased by the caller).
    async fn get(&self, name: &str) -> Result<Option<ServerRecord>, RegistryError>;

    /// Inserts or replaces a record by id.
    async fn put(&self, record: &ServerRecord) -> Result<(), RegistryError>;

    /// Deletes one server by id.
    async fn remove(&self, id: &str) -> Result<(), RegistryError>;

    /// Puts `record` in place of the server `old_id` in one step: the old
    /// row goes, the new one is written (it may take the old one's name),
    /// and the old server's share grants and MCP Apps switch (ADR-149) move
    /// to it. Either all of it happens or none (ADR-136 rule 4).
    async fn replace(&self, old_id: &str, record: &ServerRecord) -> Result<(), RegistryError>;

    /// Every share grant.
    async fn list_shares(&self) -> Result<Vec<ShareRecord>, RegistryError>;

    /// Inserts or replaces one grant.
    async fn put_share(&self, share: &ShareRecord) -> Result<(), RegistryError>;

    /// Removes one grant.
    async fn remove_share(&self, server_id: &str, machine: &HostId) -> Result<(), RegistryError>;

    /// Removes every grant for a server.
    async fn remove_shares_for(&self, server_id: &str) -> Result<(), RegistryError>;

    /// The switch keys of the servers whose MCP Apps are off on this
    /// computer (ADR-149): `local:<server id>` for a server configured here,
    /// `remote:<computer>/<name there>` for another computer's share, never
    /// a name or alias here. Kept apart from the synced definition: it is a
    /// choice about this computer's threads.
    async fn apps_off(&self) -> Result<BTreeSet<String>, RegistryError>;

    /// Turns the MCP Apps of the server with switch key `key` on or off on
    /// this computer.
    async fn set_apps_off(&self, key: &str, off: bool) -> Result<(), RegistryError>;
}

/// The key the MCP Apps switch of the server configured here with id `id`
/// is saved under (ADR-149).
pub(crate) fn local_apps_key(id: &str) -> String {
    format!("local:{id}")
}

/// A registry failure.
#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    /// SQLite failed.
    #[error("mcp registry database error: {0}")]
    Database(#[from] sqlx::Error),
    /// Stored JSON could not be decoded.
    #[error("mcp registry contains invalid JSON: {0}")]
    Serde(#[from] serde_json::Error),
    /// A record was not found.
    #[error("no MCP server named \"{0}\" is configured")]
    NotFound(String),
    /// A name is already taken.
    #[error("an MCP server named \"{0}\" already exists")]
    Conflict(String),
}

/// In-memory registry used by tests and by embedded callers.
#[derive(Default)]
pub struct MemoryRegistry {
    servers: Mutex<BTreeMap<String, ServerRecord>>,
    shares: Mutex<Vec<ShareRecord>>,
    apps_off: Mutex<BTreeSet<String>>,
}

impl MemoryRegistry {
    /// Creates an empty registry.
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl RegistryStore for MemoryRegistry {
    async fn list(&self) -> Result<Vec<ServerRecord>, RegistryError> {
        let servers = self
            .servers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut records: Vec<ServerRecord> = servers.values().cloned().collect();
        records.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(records)
    }

    async fn get(&self, name: &str) -> Result<Option<ServerRecord>, RegistryError> {
        Ok(self
            .servers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(name)
            .cloned())
    }

    async fn put(&self, record: &ServerRecord) -> Result<(), RegistryError> {
        let mut servers = self
            .servers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(existing) = servers.get(&record.name)
            && existing.id != record.id
        {
            return Err(RegistryError::Conflict(record.name.clone()));
        }
        // A rename: the row under the old name goes.
        servers.retain(|_, other| other.id != record.id);
        let record = ServerRecord {
            revision: revision_of(record),
            ..record.clone()
        };
        servers.insert(record.name.clone(), record);
        Ok(())
    }

    async fn remove(&self, id: &str) -> Result<(), RegistryError> {
        self.servers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|_, record| record.id != id);
        Ok(())
    }

    async fn replace(&self, old_id: &str, record: &ServerRecord) -> Result<(), RegistryError> {
        let mut servers = self
            .servers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if servers
            .values()
            .any(|other| other.name == record.name && other.id != record.id && other.id != old_id)
        {
            return Err(RegistryError::Conflict(record.name.clone()));
        }
        servers.retain(|_, other| other.id != old_id && other.id != record.id);
        servers.insert(
            record.name.clone(),
            ServerRecord {
                revision: revision_of(record),
                ..record.clone()
            },
        );
        drop(servers);
        for share in self
            .shares
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter_mut()
        {
            if share.server_id == old_id {
                share.server_id = record.id.clone();
            }
        }
        if old_id != record.id {
            let mut off = self
                .apps_off
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if off.remove(&local_apps_key(old_id)) {
                off.insert(local_apps_key(&record.id));
            }
        }
        Ok(())
    }

    async fn list_shares(&self) -> Result<Vec<ShareRecord>, RegistryError> {
        Ok(self
            .shares
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone())
    }

    async fn put_share(&self, share: &ShareRecord) -> Result<(), RegistryError> {
        let mut shares = self
            .shares
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        shares.retain(|existing| {
            !(existing.server_id == share.server_id && existing.machine == share.machine)
        });
        shares.push(share.clone());
        Ok(())
    }

    async fn remove_share(&self, server_id: &str, machine: &HostId) -> Result<(), RegistryError> {
        self.shares
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|share| !(share.server_id == server_id && &share.machine == machine));
        Ok(())
    }

    async fn remove_shares_for(&self, server_id: &str) -> Result<(), RegistryError> {
        self.shares
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|share| share.server_id != server_id);
        Ok(())
    }

    async fn apps_off(&self) -> Result<BTreeSet<String>, RegistryError> {
        Ok(self
            .apps_off
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone())
    }

    async fn set_apps_off(&self, key: &str, off: bool) -> Result<(), RegistryError> {
        let mut set = self
            .apps_off
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if off {
            set.insert(key.to_owned());
        } else {
            set.remove(key);
        }
        Ok(())
    }
}

/// The revision written with `record`: its own, or a fresh one for a record
/// built without one, so no row is ever stored without a revision.
fn revision_of(record: &ServerRecord) -> String {
    if record.revision.is_empty() {
        new_revision()
    } else {
        record.revision.clone()
    }
}

/// The columns a server is read from. Reads name them rather than `*`:
/// SQLite re-prepares a statement whose table changed after the connection
/// read the schema (a column added on another connection), and a `*` that
/// grew then has more columns than sqlx counted when it prepared it. Its
/// worker thread panicked and the read came back short, with no error
/// (WP66).
const SERVER_COLUMNS: &str =
    "id, name, transport, tags, enabled, imported_from, created_at, updated_at, revision";

/// SQLite-backed registry.
pub struct SqliteRegistry {
    pool: SqlitePool,
}

impl SqliteRegistry {
    /// Opens (or creates) the registry at `path` and applies the schema.
    pub async fn open(path: impl AsRef<Path>) -> Result<Self, RegistryError> {
        let options = rein_core::wal_store_options(
            SqliteConnectOptions::new()
                .filename(path.as_ref())
                .create_if_missing(true)
                .busy_timeout(std::time::Duration::from_secs(5)),
        );
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(options)
            .await?;
        let registry = Self { pool };
        registry.migrate().await?;
        // Refresh the planner's statistics once per open (ADR-209).
        rein_core::optimize_sqlite_on_open(&registry.pool).await;
        Ok(registry)
    }

    /// Opens an in-memory registry (tests that want SQL semantics).
    pub async fn open_memory() -> Result<Self, RegistryError> {
        let options = SqliteConnectOptions::new()
            .filename(":memory:")
            .create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await?;
        let registry = Self { pool };
        registry.migrate().await?;
        Ok(registry)
    }

    async fn migrate(&self) -> Result<(), RegistryError> {
        // A new database gets its final shape here, so opening one changes
        // no table's columns while the pool's other connections hold the
        // schema they read (WP66).
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS mcp_servers (\
                id TEXT PRIMARY KEY NOT NULL,\
                name TEXT NOT NULL UNIQUE,\
                transport TEXT NOT NULL,\
                tags TEXT NOT NULL DEFAULT '[]',\
                enabled TEXT NOT NULL DEFAULT '{}',\
                imported_from TEXT,\
                created_at TEXT NOT NULL,\
                updated_at TEXT NOT NULL,\
                revision TEXT NOT NULL DEFAULT ''\
            )",
        )
        .execute(&self.pool)
        .await?;
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS mcp_shares (\
                server_id TEXT NOT NULL,\
                machine TEXT NOT NULL,\
                policy TEXT NOT NULL,\
                created_at TEXT NOT NULL,\
                PRIMARY KEY (server_id, machine)\
            )",
        )
        .execute(&self.pool)
        .await?;
        // Each server's upstream revision (ADR-149). A database from before
        // it gets the column, and each of its rows one now, once, and keeps
        // it.
        let columns = sqlx::query("PRAGMA table_info(mcp_servers)")
            .fetch_all(&self.pool)
            .await?;
        if !columns.iter().any(|column| {
            column
                .try_get::<String, _>("name")
                .is_ok_and(|name| name == "revision")
        }) {
            sqlx::query("ALTER TABLE mcp_servers ADD COLUMN revision TEXT NOT NULL DEFAULT ''")
                .execute(&self.pool)
                .await?;
        }
        for row in sqlx::query("SELECT id FROM mcp_servers WHERE revision = ''")
            .fetch_all(&self.pool)
            .await?
        {
            sqlx::query("UPDATE mcp_servers SET revision = ? WHERE id = ? AND revision = ''")
                .bind(new_revision())
                .bind(row.try_get::<String, _>("id")?)
                .execute(&self.pool)
                .await?;
        }
        // Servers whose MCP Apps are off on this computer (ADR-149), by
        // switch key. Unreleased builds kept them by name, which a share's
        // alias here could pass to another server; those rows are dropped
        // (every switch starts on again) rather than guessed at.
        sqlx::query("DROP TABLE IF EXISTS mcp_apps_disabled")
            .execute(&self.pool)
            .await?;
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS mcp_apps_off (server_key TEXT PRIMARY KEY NOT NULL)",
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The connection pool, for MCP sync's own tables in the same file
    /// (ADR-136).
    pub fn pool(&self) -> SqlitePool {
        self.pool.clone()
    }

    /// Closes the connection pool (tests).
    pub async fn close(self) {
        self.pool.close().await;
    }

    /// Writes `record` on `conn` (inside the caller's transaction): by its
    /// own id, or in place of `old_id`, which goes, its share grants (a
    /// grant the new id already has wins) and MCP Apps switch moving to
    /// `record`. Refused when
    /// another server has the name. MCP sync uses it to write a server and
    /// its sync row in one transaction (ADR-136 rule 1).
    pub(crate) async fn write_record(
        conn: &mut sqlx::SqliteConnection,
        old_id: Option<&str>,
        record: &ServerRecord,
    ) -> Result<(), RegistryError> {
        let old_id = old_id.filter(|old_id| *old_id != record.id);
        let conflict =
            sqlx::query("SELECT id FROM mcp_servers WHERE name = ? AND id != ? AND id != ?")
                .bind(&record.name)
                .bind(&record.id)
                .bind(old_id.unwrap_or(&record.id))
                .fetch_optional(&mut *conn)
                .await?;
        if conflict.is_some() {
            return Err(RegistryError::Conflict(record.name.clone()));
        }
        if let Some(old_id) = old_id {
            sqlx::query("DELETE FROM mcp_servers WHERE id = ?")
                .bind(old_id)
                .execute(&mut *conn)
                .await?;
        }
        sqlx::query(
            "INSERT INTO mcp_servers (id, name, transport, tags, enabled, imported_from, created_at, updated_at, revision)\
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)\
             ON CONFLICT(id) DO UPDATE SET name = excluded.name, transport = excluded.transport,\
             tags = excluded.tags, enabled = excluded.enabled, imported_from = excluded.imported_from,\
             updated_at = excluded.updated_at, revision = excluded.revision",
        )
        .bind(&record.id)
        .bind(&record.name)
        .bind(serde_json::to_string(&record.transport)?)
        .bind(serde_json::to_string(&record.tags)?)
        .bind(serde_json::to_string(&record.enabled)?)
        .bind(&record.imported_from)
        .bind(record.created_at)
        .bind(record.updated_at)
        .bind(revision_of(record))
        .execute(&mut *conn)
        .await?;
        if let Some(old_id) = old_id {
            sqlx::query("UPDATE OR IGNORE mcp_shares SET server_id = ? WHERE server_id = ?")
                .bind(&record.id)
                .bind(old_id)
                .execute(&mut *conn)
                .await?;
            sqlx::query("DELETE FROM mcp_shares WHERE server_id = ?")
                .bind(old_id)
                .execute(&mut *conn)
                .await?;
            // Its MCP Apps switch (ADR-149) moves with it too: the switch
            // belongs to the server this computer keeps running, whatever
            // id it now goes by. Off wins if both ids had a row.
            sqlx::query("UPDATE OR IGNORE mcp_apps_off SET server_key = ? WHERE server_key = ?")
                .bind(local_apps_key(&record.id))
                .bind(local_apps_key(old_id))
                .execute(&mut *conn)
                .await?;
            sqlx::query("DELETE FROM mcp_apps_off WHERE server_key = ?")
                .bind(local_apps_key(old_id))
                .execute(&mut *conn)
                .await?;
        }
        Ok(())
    }

    fn row_to_record(row: &sqlx::sqlite::SqliteRow) -> Result<ServerRecord, RegistryError> {
        Ok(ServerRecord {
            id: row.try_get("id")?,
            name: row.try_get("name")?,
            transport: serde_json::from_str(&row.try_get::<String, _>("transport")?)?,
            tags: serde_json::from_str(&row.try_get::<String, _>("tags")?)?,
            enabled: serde_json::from_str(&row.try_get::<String, _>("enabled")?)?,
            imported_from: row.try_get("imported_from")?,
            created_at: row.try_get::<DateTime<Utc>, _>("created_at")?,
            updated_at: row.try_get::<DateTime<Utc>, _>("updated_at")?,
            revision: row.try_get("revision")?,
        })
    }
}

#[async_trait]
impl RegistryStore for SqliteRegistry {
    async fn list(&self) -> Result<Vec<ServerRecord>, RegistryError> {
        let rows = sqlx::query(&format!(
            "SELECT {SERVER_COLUMNS} FROM mcp_servers ORDER BY name ASC"
        ))
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(Self::row_to_record).collect()
    }

    async fn get(&self, name: &str) -> Result<Option<ServerRecord>, RegistryError> {
        let row = sqlx::query(&format!(
            "SELECT {SERVER_COLUMNS} FROM mcp_servers WHERE name = ?"
        ))
        .bind(name)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(Self::row_to_record).transpose()
    }

    async fn put(&self, record: &ServerRecord) -> Result<(), RegistryError> {
        let mut tx = self.pool.begin().await?;
        Self::write_record(&mut tx, None, record).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn remove(&self, id: &str) -> Result<(), RegistryError> {
        sqlx::query("DELETE FROM mcp_servers WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        sqlx::query("DELETE FROM mcp_shares WHERE server_id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn replace(&self, old_id: &str, record: &ServerRecord) -> Result<(), RegistryError> {
        let mut tx = self.pool.begin().await?;
        Self::write_record(&mut tx, Some(old_id), record).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn list_shares(&self) -> Result<Vec<ShareRecord>, RegistryError> {
        let rows = sqlx::query(
            "SELECT server_id, machine, policy, created_at FROM mcp_shares \
             ORDER BY created_at ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| {
                Ok(ShareRecord {
                    server_id: row.try_get("server_id")?,
                    machine: HostId::new(row.try_get::<String, _>("machine")?),
                    policy: serde_json::from_str(&row.try_get::<String, _>("policy")?)?,
                    created_at: row.try_get("created_at")?,
                })
            })
            .collect()
    }

    async fn put_share(&self, share: &ShareRecord) -> Result<(), RegistryError> {
        sqlx::query(
            "INSERT INTO mcp_shares (server_id, machine, policy, created_at) VALUES (?, ?, ?, ?)\
             ON CONFLICT(server_id, machine) DO UPDATE SET policy = excluded.policy",
        )
        .bind(&share.server_id)
        .bind(share.machine.as_str())
        .bind(serde_json::to_string(&share.policy)?)
        .bind(share.created_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn remove_share(&self, server_id: &str, machine: &HostId) -> Result<(), RegistryError> {
        sqlx::query("DELETE FROM mcp_shares WHERE server_id = ? AND machine = ?")
            .bind(server_id)
            .bind(machine.as_str())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn remove_shares_for(&self, server_id: &str) -> Result<(), RegistryError> {
        sqlx::query("DELETE FROM mcp_shares WHERE server_id = ?")
            .bind(server_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn apps_off(&self) -> Result<BTreeSet<String>, RegistryError> {
        let rows = sqlx::query("SELECT server_key FROM mcp_apps_off")
            .fetch_all(&self.pool)
            .await?;
        rows.iter()
            .map(|row| {
                row.try_get::<String, _>("server_key")
                    .map_err(RegistryError::from)
            })
            .collect()
    }

    async fn set_apps_off(&self, key: &str, off: bool) -> Result<(), RegistryError> {
        let query = if off {
            "INSERT OR IGNORE INTO mcp_apps_off (server_key) VALUES (?)"
        } else {
            "DELETE FROM mcp_apps_off WHERE server_key = ?"
        };
        sqlx::query(query).bind(key).execute(&self.pool).await?;
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[tokio::test]
    async fn the_file_store_bounds_its_log_and_syncs_checkpoints_fully() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteRegistry::open(dir.path().join("mcp.db"))
            .await
            .unwrap();
        for (name, value) in rein_core::WAL_STORE_PRAGMAS {
            let found = rein_core::read_pragma(&store.pool, name).await.unwrap();
            assert_eq!(
                found, value,
                "{name}: WAL, NORMAL, full checkpoint syncs, a capped log"
            );
        }
    }
    use rein_protocol::McpServerStatusKind;

    /// Leaves every connection in `pool` holding the schema it read before
    /// `alter` ran on another connection to the database at `path` (a
    /// migration on another connection, or another build on the same file).
    pub(crate) async fn stale_schema_on_every_connection(
        pool: &SqlitePool,
        path: &Path,
        read: &str,
        alter: &[&str],
    ) {
        let max = pool.options().get_max_connections() as usize;
        let mut held = Vec::new();
        for _ in 0..max {
            let mut conn = pool.acquire().await.unwrap();
            sqlx::query(read).fetch_all(&mut *conn).await.unwrap();
            held.push(conn);
        }
        let other = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(SqliteConnectOptions::new().filename(path))
            .await
            .unwrap();
        for statement in alter {
            sqlx::query(statement).execute(&other).await.unwrap();
        }
        other.close().await;
        drop(held);
        // A dropped connection goes back to the pool on a task of its own.
        for _ in 0..200 {
            if pool.num_idle() == max {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("the connections never went back to the pool");
    }

    /// WP66: SQLite re-prepares a statement whose table changed since the
    /// connection read the schema, and `SELECT *` then has more columns than
    /// sqlx counted when it prepared it: the sqlx worker thread panicked
    /// ("index out of bounds: the len is 8 but the index is 8") and the read
    /// failed. Reads name their columns, so a column added elsewhere changes
    /// nothing.
    #[tokio::test]
    async fn a_column_added_on_another_connection_leaves_reads_working() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp.db");
        let registry = SqliteRegistry::open(&path).await.unwrap();
        registry.put(&record("github")).await.unwrap();
        registry
            .put_share(&ShareRecord {
                server_id: registry.get("github").await.unwrap().unwrap().id,
                machine: HostId::new("host_b"),
                policy: McpSharePolicy::default(),
                created_at: Utc::now(),
            })
            .await
            .unwrap();
        stale_schema_on_every_connection(
            &registry.pool,
            &path,
            "SELECT 1 FROM mcp_servers, mcp_shares LIMIT 1",
            &[
                "ALTER TABLE mcp_servers ADD COLUMN later TEXT",
                "ALTER TABLE mcp_shares ADD COLUMN later TEXT",
            ],
        )
        .await;

        let listed = registry.list().await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "github");
        assert!(registry.get("github").await.unwrap().is_some());
        assert_eq!(registry.list_shares().await.unwrap().len(), 1);
    }

    /// A registry from before servers had a revision gets one each on open,
    /// and keeps it.
    #[tokio::test]
    async fn a_registry_from_before_revisions_gets_one_per_server() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp.db");
        let old = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(&path)
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE mcp_servers (\
                id TEXT PRIMARY KEY NOT NULL,\
                name TEXT NOT NULL UNIQUE,\
                transport TEXT NOT NULL,\
                tags TEXT NOT NULL DEFAULT '[]',\
                enabled TEXT NOT NULL DEFAULT '{}',\
                imported_from TEXT,\
                created_at TEXT NOT NULL,\
                updated_at TEXT NOT NULL\
            )",
        )
        .execute(&old)
        .await
        .unwrap();
        let before = record("github");
        sqlx::query(
            "INSERT INTO mcp_servers (id, name, transport, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(&before.id)
        .bind(&before.name)
        .bind(serde_json::to_string(&before.transport).unwrap())
        .bind(before.created_at)
        .bind(before.updated_at)
        .execute(&old)
        .await
        .unwrap();
        old.close().await;

        let registry = SqliteRegistry::open(&path).await.unwrap();
        let revision = registry.get("github").await.unwrap().unwrap().revision;
        assert!(!revision.is_empty());
        registry.close().await;
        let registry = SqliteRegistry::open(&path).await.unwrap();
        assert_eq!(
            registry.get("github").await.unwrap().unwrap().revision,
            revision
        );
    }

    fn record(name: &str) -> ServerRecord {
        ServerRecord::new(
            name,
            StoredTransport::Stdio {
                command: "npx".into(),
                args: vec!["-y".into(), "server".into()],
                cwd: None,
                env: vec![StoredSecret {
                    name: "TOKEN".into(),
                    secret_id: "mcp/srv/env/TOKEN".into(),
                }],
            },
            vec!["test".into()],
            McpEnabledMatrix::default(),
            Some("claude".into()),
        )
    }

    #[tokio::test]
    async fn sqlite_round_trips_without_secret_values() {
        let registry = SqliteRegistry::open_memory().await.unwrap();
        let record = record("github");
        registry.put(&record).await.unwrap();
        let loaded = registry.get("github").await.unwrap().unwrap();
        assert_eq!(loaded.id, record.id);
        assert_eq!(loaded.transport.kind(), "stdio");
        let json = serde_json::to_string(&loaded).unwrap();
        assert!(!json.contains("ghp_"));
        assert!(json.contains("mcp/srv/env/TOKEN"));
    }

    #[tokio::test]
    async fn apps_switch_persists_per_key_in_sqlite() {
        let registry = SqliteRegistry::open_memory().await.unwrap();
        assert!(registry.apps_off().await.unwrap().is_empty());
        let key = "remote:host_b/chart";
        registry.set_apps_off(key, true).await.unwrap();
        registry.set_apps_off(key, true).await.unwrap();
        assert_eq!(
            registry.apps_off().await.unwrap(),
            BTreeSet::from([key.to_owned()])
        );
        registry.set_apps_off(key, false).await.unwrap();
        assert!(registry.apps_off().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn names_are_unique() {
        let registry = SqliteRegistry::open_memory().await.unwrap();
        registry.put(&record("github")).await.unwrap();
        let mut other = record("github");
        other.id = "srv_other".into();
        assert!(matches!(
            registry.put(&other).await,
            Err(RegistryError::Conflict(_))
        ));
    }

    #[tokio::test]
    async fn shares_are_scoped_to_server_and_machine() {
        let registry = SqliteRegistry::open_memory().await.unwrap();
        let server = record("github");
        registry.put(&server).await.unwrap();
        let machine = HostId::new("host_b");
        registry
            .put_share(&ShareRecord {
                server_id: server.id.clone(),
                machine: machine.clone(),
                policy: McpSharePolicy::default(),
                created_at: Utc::now(),
            })
            .await
            .unwrap();
        assert_eq!(registry.list_shares().await.unwrap().len(), 1);
        registry.remove_share(&server.id, &machine).await.unwrap();
        assert!(registry.list_shares().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn replace_swaps_rows_and_moves_shares_in_one_step() {
        let registry = SqliteRegistry::open_memory().await.unwrap();
        let old = record("linear");
        registry.put(&old).await.unwrap();
        registry
            .put_share(&ShareRecord {
                server_id: old.id.clone(),
                machine: HostId::new("host_b"),
                policy: McpSharePolicy::default(),
                created_at: Utc::now(),
            })
            .await
            .unwrap();
        let other = record("github");
        registry.put(&other).await.unwrap();

        // A name another server has: nothing changes.
        let mut clash = record("github");
        clash.id = "srv_new".into();
        assert!(registry.replace(&old.id, &clash).await.is_err());
        assert_eq!(registry.get("linear").await.unwrap().unwrap().id, old.id);
        assert_eq!(registry.list_shares().await.unwrap()[0].server_id, old.id);

        // The same name under a new id: the row and its share move.
        let mut new = record("linear");
        new.id = "srv_new".into();
        registry.replace(&old.id, &new).await.unwrap();
        assert_eq!(registry.get("linear").await.unwrap().unwrap().id, "srv_new");
        assert_eq!(registry.list().await.unwrap().len(), 2);
        let shares = registry.list_shares().await.unwrap();
        assert_eq!(shares.len(), 1);
        assert_eq!(shares[0].server_id, "srv_new");
    }

    /// ADR-149: a server sync puts under another id keeps its MCP Apps
    /// switch, in both stores; other servers' switches are untouched.
    #[tokio::test]
    async fn replace_moves_the_apps_switch() {
        let stores: [Box<dyn RegistryStore>; 2] = [
            Box::new(SqliteRegistry::open_memory().await.unwrap()),
            Box::new(MemoryRegistry::new()),
        ];
        for registry in stores {
            let old = record("linear");
            registry.put(&old).await.unwrap();
            registry
                .set_apps_off(&local_apps_key(&old.id), true)
                .await
                .unwrap();
            registry
                .set_apps_off("remote:host_b/chart", true)
                .await
                .unwrap();
            let mut new = record("linear");
            new.id = "srv_new".into();
            registry.replace(&old.id, &new).await.unwrap();
            assert_eq!(
                registry.apps_off().await.unwrap(),
                BTreeSet::from([local_apps_key("srv_new"), "remote:host_b/chart".to_owned()])
            );
        }
    }

    #[test]
    fn status_kind_is_not_persisted() {
        // Runtime status must never leak into the record; this guard fails if a
        // future field is added without thinking about durability.
        let record = record("x");
        let json = serde_json::to_string(&record).unwrap();
        assert!(!json.contains("Status"));
        let _ = McpServerStatusKind::Stopped;
    }
}
