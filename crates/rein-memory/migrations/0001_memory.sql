-- Phase 1 of cross-harness memory (ADR-082). Never edit a shipped migration;
-- add a new numbered file instead.

CREATE TABLE memories (
    -- An alias for the rowid, so the FTS external content keeps a stable key
    -- even across VACUUM.
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    id TEXT NOT NULL UNIQUE,
    category TEXT NOT NULL,
    scope_kind TEXT NOT NULL,
    scope_id TEXT NOT NULL,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    details_json TEXT,
    tags_json TEXT NOT NULL DEFAULT '[]',
    -- The tags as one space-separated string, for full-text search.
    tags_text TEXT NOT NULL DEFAULT '',
    origin TEXT NOT NULL,
    status TEXT NOT NULL,
    verification TEXT NOT NULL,
    confidence REAL NOT NULL DEFAULT 1.0,
    importance INTEGER NOT NULL DEFAULT 3,
    priority INTEGER NOT NULL DEFAULT 0,
    pinned INTEGER NOT NULL DEFAULT 0,
    local_only INTEGER NOT NULL DEFAULT 0,
    expires_at TEXT,
    superseded_by TEXT,
    proposal_json TEXT,
    source_harness TEXT,
    source_thread_id TEXT,
    source_turn_id TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    last_accessed_at TEXT,
    injected_count INTEGER NOT NULL DEFAULT 0,
    useful_count INTEGER NOT NULL DEFAULT 0,
    not_useful_count INTEGER NOT NULL DEFAULT 0,
    revision INTEGER NOT NULL DEFAULT 1,
    content_hash TEXT NOT NULL,
    sync_json TEXT
);

CREATE INDEX memories_scope ON memories (scope_kind, scope_id, status);
CREATE INDEX memories_category ON memories (category);
CREATE INDEX memories_updated ON memories (updated_at);
CREATE INDEX memories_hash ON memories (content_hash);
CREATE INDEX memories_source_thread ON memories (source_thread_id);

CREATE VIRTUAL TABLE memory_fts USING fts5 (
    title,
    body,
    tags_text,
    content = 'memories',
    content_rowid = 'seq',
    tokenize = 'porter unicode61 remove_diacritics 2'
);

CREATE TRIGGER memories_fts_insert AFTER INSERT ON memories BEGIN
    INSERT INTO memory_fts (rowid, title, body, tags_text)
    VALUES (new.seq, new.title, new.body, new.tags_text);
END;

CREATE TRIGGER memories_fts_delete AFTER DELETE ON memories BEGIN
    INSERT INTO memory_fts (memory_fts, rowid, title, body, tags_text)
    VALUES ('delete', old.seq, old.title, old.body, old.tags_text);
END;

CREATE TRIGGER memories_fts_update AFTER UPDATE OF title, body, tags_text ON memories BEGIN
    INSERT INTO memory_fts (memory_fts, rowid, title, body, tags_text)
    VALUES ('delete', old.seq, old.title, old.body, old.tags_text);
    INSERT INTO memory_fts (rowid, title, body, tags_text)
    VALUES (new.seq, new.title, new.body, new.tags_text);
END;

CREATE TABLE memory_revisions (
    memory_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    snapshot_json TEXT NOT NULL,
    actor TEXT NOT NULL,
    actor_thread_id TEXT,
    reason TEXT NOT NULL DEFAULT '',
    at TEXT NOT NULL,
    PRIMARY KEY (memory_id, revision)
);

CREATE INDEX memory_revisions_thread ON memory_revisions (actor_thread_id);

CREATE TABLE memory_evidence (
    memory_id TEXT NOT NULL,
    thread_id TEXT,
    turn_id TEXT,
    event_seq INTEGER,
    harness TEXT,
    role TEXT,
    excerpt TEXT NOT NULL DEFAULT '',
    at TEXT NOT NULL
);

CREATE INDEX memory_evidence_memory ON memory_evidence (memory_id);

CREATE TABLE memory_tombstones (
    id TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    scope_kind TEXT NOT NULL,
    scope_id TEXT NOT NULL,
    deleted_at TEXT NOT NULL,
    actor TEXT NOT NULL
);

CREATE INDEX memory_tombstones_hash ON memory_tombstones (content_hash, scope_kind, scope_id);

CREATE TABLE memory_injections (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    thread_id TEXT NOT NULL,
    session_key TEXT NOT NULL,
    memory_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    tier TEXT NOT NULL,
    delivery TEXT NOT NULL,
    tokens INTEGER NOT NULL,
    reason_json TEXT NOT NULL DEFAULT '[]',
    turn_id TEXT,
    at TEXT NOT NULL
);

CREATE INDEX memory_injections_thread ON memory_injections (thread_id, session_key);

CREATE TABLE memory_thread_settings (
    thread_id TEXT PRIMARY KEY,
    disabled INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE memory_projects (
    project_key TEXT PRIMARY KEY,
    display_name TEXT NOT NULL,
    last_path TEXT NOT NULL,
    root_commit TEXT,
    host TEXT NOT NULL,
    excluded INTEGER NOT NULL DEFAULT 0,
    sync_enabled INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL
);

CREATE INDEX memory_projects_path ON memory_projects (last_path);
