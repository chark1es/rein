-- Conflicted layer drafts and parked layers belong to an account, and a
-- draft has an identity of its own (final council round 2: A4, C12, opus
-- C P1-2, C15). Additive only. Never edit a shipped migration; add a new
-- numbered file.
--
-- * `draft_id` names one kept draft and is never reused (AUTOINCREMENT):
--   "Use mine" and "Keep theirs" act only on the draft the person saw. The
--   relay revision a draft was kept at (`peer_rev`) is not an identity: a
--   vault reset or another account reuses it.
-- * `account` is the (relay, user) the draft was kept under; another
--   account's pull never replaces it and only the signed-in account's draft
--   is shown.
-- A held edit (a secret) is never copied into a draft; a draft's text
-- passes the secret check (mask_all) before it is stored.
CREATE TABLE prompt_layer_drafts_owned (
    draft_id INTEGER PRIMARY KEY AUTOINCREMENT,
    layer_id TEXT NOT NULL,
    account TEXT NOT NULL,
    body TEXT NOT NULL,
    inherit_global INTEGER NOT NULL,
    peer_rev INTEGER NOT NULL,
    from_device TEXT NOT NULL,
    at TEXT NOT NULL,
    UNIQUE (layer_id, account)
);

INSERT INTO prompt_layer_drafts_owned (layer_id, account, body, inherit_global, peer_rev,
    from_device, at)
SELECT layer_id, COALESCE((SELECT value FROM memory_meta WHERE key = 'vault_account'), ''),
    body, inherit_global, base_rev, from_device, at
FROM prompt_layer_drafts;

DROP TABLE prompt_layer_drafts;
ALTER TABLE prompt_layer_drafts_owned RENAME TO prompt_layer_drafts;

-- A parked layer keeps its whole pending row, not only its key: a pull for
-- another account may replace the row (every account has a `global` layer),
-- and signing in again puts this account's text, base and state back.
-- `payload_json` is {"body", "inherit_global", "updated_at"}; NULL for the
-- other kinds (their rows are never written by another account's pull).
ALTER TABLE vault_parked ADD COLUMN payload_json TEXT;
ALTER TABLE vault_parked ADD COLUMN sync_rev INTEGER NOT NULL DEFAULT 0;
ALTER TABLE vault_parked ADD COLUMN sync_base_json TEXT;
ALTER TABLE vault_parked ADD COLUMN sync_state TEXT NOT NULL DEFAULT 'local';
