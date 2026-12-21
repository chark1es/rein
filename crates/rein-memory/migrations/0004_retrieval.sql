-- Retrieval v2 (ADR-241, WP02). Additive: every table here is derived from
-- `memories` and can be rebuilt; nothing here syncs. Never edit a shipped
-- migration; add a new numbered file instead.

-- Identifier forms the word tokenizer misses (camel-case parts, joined
-- snake/kebab forms), written by the store from title, body and tags.
ALTER TABLE memories ADD COLUMN search_text TEXT NOT NULL DEFAULT '';

-- The word index gets search_text as a fourth column. It is an external
-- content table, so it is recreated and rebuilt from `memories`.
DROP TRIGGER IF EXISTS memories_fts_insert;
DROP TRIGGER IF EXISTS memories_fts_delete;
DROP TRIGGER IF EXISTS memories_fts_update;
DROP TABLE IF EXISTS memory_fts;

CREATE VIRTUAL TABLE memory_fts USING fts5 (
    title,
    body,
    tags_text,
    search_text,
    content = 'memories',
    content_rowid = 'seq',
    tokenize = 'porter unicode61 remove_diacritics 2'
);

INSERT INTO memory_fts (memory_fts) VALUES ('rebuild');

CREATE TRIGGER memories_fts_insert AFTER INSERT ON memories BEGIN
    INSERT INTO memory_fts (rowid, title, body, tags_text, search_text)
    VALUES (new.seq, new.title, new.body, new.tags_text, new.search_text);
END;

CREATE TRIGGER memories_fts_delete AFTER DELETE ON memories BEGIN
    INSERT INTO memory_fts (memory_fts, rowid, title, body, tags_text, search_text)
    VALUES ('delete', old.seq, old.title, old.body, old.tags_text, old.search_text);
END;

CREATE TRIGGER memories_fts_update AFTER UPDATE OF title, body, tags_text, search_text ON memories BEGIN
    INSERT INTO memory_fts (memory_fts, rowid, title, body, tags_text, search_text)
    VALUES ('delete', old.seq, old.title, old.body, old.tags_text, old.search_text);
    INSERT INTO memory_fts (rowid, title, body, tags_text, search_text)
    VALUES (new.seq, new.title, new.body, new.tags_text, new.search_text);
END;

-- Anchors: paths, symbols, commands, errors and URLs a note names
-- (anchors.rs). Local, derived on every write, never synced, not editable.
CREATE TABLE memory_anchors (
    memory_id TEXT NOT NULL,
    kind TEXT NOT NULL,       -- path|symbol|command|error|url
    value TEXT NOT NULL,
    value_lc TEXT NOT NULL,
    PRIMARY KEY (memory_id, kind, value)
);

CREATE INDEX memory_anchors_lookup ON memory_anchors (kind, value_lc);

-- Substring search over identifiers. Contentless, so the text is not
-- stored twice; contentless_delete (SQLite 3.43+, bundled 3.46) lets an
-- edit, an archive or a delete remove a row. Only live notes (active or
-- suggested) have a row.
CREATE VIRTUAL TABLE memory_fts_tri USING fts5 (
    title,
    search_text,
    anchors_text,
    content = '',
    contentless_delete = 1,
    tokenize = 'trigram'
);

-- The store writes a note's anchors before the note itself, so these
-- triggers see the current set.
CREATE TRIGGER memories_tri_insert AFTER INSERT ON memories
WHEN new.status IN ('active', 'suggested') BEGIN
    INSERT INTO memory_fts_tri (rowid, title, search_text, anchors_text)
    VALUES (new.seq, new.title, new.search_text,
            COALESCE((SELECT group_concat(value, ' ') FROM memory_anchors WHERE memory_id = new.id), ''));
END;

CREATE TRIGGER memories_tri_update AFTER UPDATE OF title, body, tags_text, search_text, status ON memories BEGIN
    DELETE FROM memory_fts_tri WHERE rowid = old.seq;
    INSERT INTO memory_fts_tri (rowid, title, search_text, anchors_text)
    SELECT new.seq, new.title, new.search_text,
           COALESCE((SELECT group_concat(value, ' ') FROM memory_anchors WHERE memory_id = new.id), '')
    WHERE new.status IN ('active', 'suggested');
END;

CREATE TRIGGER memories_tri_delete AFTER DELETE ON memories BEGIN
    DELETE FROM memory_fts_tri WHERE rowid = old.seq;
    DELETE FROM memory_anchors WHERE memory_id = old.id;
END;

-- The word index's vocabulary, for inspection. It counts every row of
-- every scope and status, so IDF comes from the store's per-scope cache,
-- not from here.
CREATE VIRTUAL TABLE memory_fts_vocab USING fts5vocab (memory_fts, 'row');

-- Small key/value state, such as how far the retrieval backfill got.
CREATE TABLE IF NOT EXISTS memory_meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
