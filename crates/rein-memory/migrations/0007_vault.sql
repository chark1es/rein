-- Vault sync (ADR-249, WP10): memory notes, project records and instruction
-- layers synced between the account's computers as end-to-end-encrypted
-- records (ADR-248). Additive only. Never edit a shipped migration; add a
-- new numbered file instead.

-- Sync state per row. `sync_rev` is the relay revision this row was last
-- synced at (0: never), `sync_state` is local | synced | held_secret |
-- quarantined, the base is the canonical record JSON of that revision (the
-- 3-way merge's base; memories reuse P1's `sync_json`), and `vault_account`
-- is the (relay, user) the row was synced with.
ALTER TABLE memories ADD COLUMN sync_rev INTEGER NOT NULL DEFAULT 0;
ALTER TABLE memories ADD COLUMN sync_state TEXT NOT NULL DEFAULT 'local';
ALTER TABLE memories ADD COLUMN vault_account TEXT;

ALTER TABLE prompt_layers ADD COLUMN sync_rev INTEGER NOT NULL DEFAULT 0;
ALTER TABLE prompt_layers ADD COLUMN sync_state TEXT NOT NULL DEFAULT 'local';
ALTER TABLE prompt_layers ADD COLUMN sync_base_json TEXT;
ALTER TABLE prompt_layers ADD COLUMN vault_account TEXT;

ALTER TABLE memory_project_registry ADD COLUMN sync_rev INTEGER NOT NULL DEFAULT 0;
ALTER TABLE memory_project_registry ADD COLUMN sync_state TEXT NOT NULL DEFAULT 'local';
ALTER TABLE memory_project_registry ADD COLUMN sync_base_json TEXT;
ALTER TABLE memory_project_registry ADD COLUMN vault_account TEXT;

-- A deleted note keeps its record's sync state (DL-59): the `rev <= sync_rev`
-- replay guard and a later undelete's base revision still work once the row
-- is gone.
ALTER TABLE memory_tombstones ADD COLUMN rid TEXT;
ALTER TABLE memory_tombstones ADD COLUMN sync_rev INTEGER NOT NULL DEFAULT 0;
ALTER TABLE memory_tombstones ADD COLUMN vault_account TEXT;
ALTER TABLE memory_tombstones ADD COLUMN sync_base_json TEXT;
-- 1 for a delete of a note that syncs (written by the triggers below or a
-- pull); a phase-1 tombstone, or one of a note kept on this computer, is 0
-- and is never pushed.
ALTER TABLE memory_tombstones ADD COLUMN syncs INTEGER NOT NULL DEFAULT 0;
CREATE INDEX memory_tombstones_id ON memory_tombstones (id);

-- The transactional outbox: one row per record changed since it was last
-- pushed, written in the same transaction as the change (the triggers
-- below), coalesced per record. Keyed by the logical id because the record
-- id is an HMAC under the vault key, which a new computer may not hold yet;
-- the base revision is read from the row when it is pushed. `gen` moves on
-- with every change, so a push answered after a newer change leaves the row.
CREATE TABLE vault_outbox (
    kind TEXT NOT NULL CHECK (kind IN ('memory', 'project', 'prompt')),
    logical_id TEXT NOT NULL,
    gen INTEGER NOT NULL DEFAULT 1,
    PRIMARY KEY (kind, logical_id)
);

-- How far this computer has pulled, per account.
CREATE TABLE vault_cursor (
    account TEXT PRIMARY KEY,
    last_seq INTEGER NOT NULL DEFAULT 0,
    max_seen_seq INTEGER NOT NULL DEFAULT 0
);

-- Pulled records that did not open (another key, changed, unreadable): the
-- cursor moves past them, and they are tried again after a key arrives.
CREATE TABLE vault_bad (
    rid TEXT NOT NULL,
    rev INTEGER NOT NULL,
    kind TEXT NOT NULL,
    reason TEXT NOT NULL,
    at TEXT NOT NULL,
    PRIMARY KEY (rid, rev)
);

-- Records held back from the push (a secret, or too large to send), each
-- with why. Shown in Settings -> Sync; never sealed.
CREATE TABLE vault_held (
    kind TEXT NOT NULL,
    logical_id TEXT NOT NULL,
    reason TEXT NOT NULL,
    at TEXT NOT NULL,
    PRIMARY KEY (kind, logical_id)
);

-- Pulled records that matched the secret check: kept for convergence (their
-- revision guards later pulls), never injected, never returned by tools,
-- listed for review.
CREATE TABLE vault_quarantine (
    kind TEXT NOT NULL,
    logical_id TEXT NOT NULL,
    rid TEXT NOT NULL,
    rev INTEGER NOT NULL,
    reason TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    at TEXT NOT NULL,
    PRIMARY KEY (kind, logical_id)
);

-- Things the person should hear about once (a note restored because it was
-- edited on another computer). Kept short; the oldest go first.
CREATE TABLE vault_notices (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL,
    title TEXT NOT NULL,
    computer TEXT NOT NULL,
    at TEXT NOT NULL
);

-- A prompt layer edited on two computers at once: the other computer's text
-- is in use and this computer's is kept here, for "Use mine" (DESIGN §4.4).
CREATE TABLE prompt_layer_drafts (
    layer_id TEXT PRIMARY KEY,
    body TEXT NOT NULL,
    inherit_global INTEGER NOT NULL,
    base_rev INTEGER NOT NULL,
    from_device TEXT NOT NULL,
    at TEXT NOT NULL
);

-- A deleted note's sync state between its DELETE and its tombstone INSERT
-- (the tombstone trigger moves it over).
CREATE TABLE vault_gone (
    id TEXT PRIMARY KEY,
    content_hash TEXT NOT NULL,
    scope_kind TEXT NOT NULL,
    scope_id TEXT NOT NULL,
    sync_rev INTEGER NOT NULL,
    sync_base_json TEXT,
    vault_account TEXT
);

-- Present only inside a pull's apply transaction: what a pull writes is
-- already synced, so the outbox triggers stay quiet. Never committed.
CREATE TABLE vault_applying (one INTEGER PRIMARY KEY CHECK (one = 1));

-- ----- outbox triggers ------------------------------------------------------
-- Every write path enqueues by construction, a hard delete and a conflict
-- link included (WP01 links a pair without a revision bump, so both rows'
-- `conflicts_with` UPDATEs enqueue both). A row that becomes syncable
-- (local_only cleared, moved onto a git: project) enqueues the same way.
-- A note syncs when it is global or in a git: project, not local only, not a
-- proposal row (proposals are this computer's review items) and not a legacy
-- thread note (no kind).

CREATE TRIGGER vault_memory_insert AFTER INSERT ON memories
WHEN NOT EXISTS (SELECT 1 FROM vault_applying)
 AND new.local_only = 0 AND new.proposal_json IS NULL AND new.kind IS NOT NULL
 AND (new.scope_kind = 'global' OR (new.scope_kind = 'project' AND new.scope_id GLOB 'git:*'))
BEGIN
    INSERT INTO vault_outbox (kind, logical_id) VALUES ('memory', new.id)
    ON CONFLICT (kind, logical_id) DO UPDATE SET gen = gen + 1;
END;

CREATE TRIGGER vault_memory_update AFTER UPDATE OF title, body, kind, tags_json, status, pinned,
    accepted, superseded_by, conflicts_with, valid_to, last_used_at, scope_kind, scope_id,
    local_only, origin, proposal_json ON memories
WHEN NOT EXISTS (SELECT 1 FROM vault_applying)
 AND new.local_only = 0 AND new.proposal_json IS NULL AND new.kind IS NOT NULL
 AND (new.scope_kind = 'global' OR (new.scope_kind = 'project' AND new.scope_id GLOB 'git:*'))
 AND (old.title IS NOT new.title OR old.body IS NOT new.body OR old.kind IS NOT new.kind
      OR old.tags_json IS NOT new.tags_json OR old.status IS NOT new.status
      OR old.pinned IS NOT new.pinned OR old.accepted IS NOT new.accepted
      OR old.superseded_by IS NOT new.superseded_by OR old.conflicts_with IS NOT new.conflicts_with
      OR old.valid_to IS NOT new.valid_to OR old.last_used_at IS NOT new.last_used_at
      OR old.scope_kind IS NOT new.scope_kind OR old.scope_id IS NOT new.scope_id
      OR old.local_only IS NOT new.local_only OR old.origin IS NOT new.origin
      OR old.proposal_json IS NOT new.proposal_json)
BEGIN
    INSERT INTO vault_outbox (kind, logical_id) VALUES ('memory', new.id)
    ON CONFLICT (kind, logical_id) DO UPDATE SET gen = gen + 1;
END;

CREATE TRIGGER vault_memory_delete AFTER DELETE ON memories
WHEN NOT EXISTS (SELECT 1 FROM vault_applying)
 AND old.local_only = 0 AND old.proposal_json IS NULL AND old.kind IS NOT NULL
 AND (old.scope_kind = 'global' OR (old.scope_kind = 'project' AND old.scope_id GLOB 'git:*'))
BEGIN
    INSERT OR REPLACE INTO vault_gone (id, content_hash, scope_kind, scope_id, sync_rev,
        sync_base_json, vault_account)
    VALUES (old.id, old.content_hash, old.scope_kind, old.scope_id, old.sync_rev, old.sync_json,
        old.vault_account);
    INSERT INTO vault_outbox (kind, logical_id) VALUES ('memory', old.id)
    ON CONFLICT (kind, logical_id) DO UPDATE SET gen = gen + 1;
END;

CREATE TRIGGER vault_tombstone_state AFTER INSERT ON memory_tombstones
WHEN EXISTS (SELECT 1 FROM vault_gone WHERE id = new.id)
BEGIN
    UPDATE memory_tombstones SET
        sync_rev = (SELECT sync_rev FROM vault_gone WHERE id = new.id),
        sync_base_json = (SELECT sync_base_json FROM vault_gone WHERE id = new.id),
        vault_account = (SELECT vault_account FROM vault_gone WHERE id = new.id),
        syncs = 1
    WHERE rowid = new.rowid;
    DELETE FROM vault_gone WHERE id = new.id;
END;

-- A layer syncs unless it is local only or belongs to a path: project.
CREATE TRIGGER vault_layer_insert AFTER INSERT ON prompt_layers
WHEN NOT EXISTS (SELECT 1 FROM vault_applying)
 AND new.local_only = 0 AND (new.scope = 'global' OR new.project_id GLOB 'git:*')
BEGIN
    INSERT INTO vault_outbox (kind, logical_id) VALUES ('prompt', new.layer_id)
    ON CONFLICT (kind, logical_id) DO UPDATE SET gen = gen + 1;
END;

CREATE TRIGGER vault_layer_update AFTER UPDATE OF body, inherit_global, local_only ON prompt_layers
WHEN NOT EXISTS (SELECT 1 FROM vault_applying)
 AND new.local_only = 0 AND (new.scope = 'global' OR new.project_id GLOB 'git:*')
 AND (old.body IS NOT new.body OR old.inherit_global IS NOT new.inherit_global
      OR old.local_only IS NOT new.local_only)
BEGIN
    INSERT INTO vault_outbox (kind, logical_id) VALUES ('prompt', new.layer_id)
    ON CONFLICT (kind, logical_id) DO UPDATE SET gen = gen + 1;
END;

-- Every project record change, a revision bump included (WP08 bumps it on
-- every edit, with or without another column changing).
CREATE TRIGGER vault_project_insert AFTER INSERT ON memory_project_registry
WHEN NOT EXISTS (SELECT 1 FROM vault_applying) AND new.project_id GLOB 'git:*'
BEGIN
    INSERT INTO vault_outbox (kind, logical_id) VALUES ('project', new.project_id)
    ON CONFLICT (kind, logical_id) DO UPDATE SET gen = gen + 1;
END;

CREATE TRIGGER vault_project_update AFTER UPDATE OF display_name, remotes_json, merged_into,
    split_by_remote, created_at, revision ON memory_project_registry
WHEN NOT EXISTS (SELECT 1 FROM vault_applying) AND new.project_id GLOB 'git:*'
BEGIN
    INSERT INTO vault_outbox (kind, logical_id) VALUES ('project', new.project_id)
    ON CONFLICT (kind, logical_id) DO UPDATE SET gen = gen + 1;
END;

CREATE TRIGGER vault_project_root_insert AFTER INSERT ON memory_project_roots
WHEN NOT EXISTS (SELECT 1 FROM vault_applying) AND new.project_id GLOB 'git:*'
BEGIN
    INSERT INTO vault_outbox (kind, logical_id) VALUES ('project', new.project_id)
    ON CONFLICT (kind, logical_id) DO UPDATE SET gen = gen + 1;
END;
