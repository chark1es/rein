-- The vault: end-to-end-encrypted memory, project and instruction records
-- synced between the account's daemons (ADR-248).
--
-- Connect stores only ciphertext sealed under the account vault key (AVK),
-- which only the account's daemons hold. It orders writes per record by
-- compare-and-swap on opaque metadata: the kind, an HMAC record id, the
-- revision, the edit id, the epoch, the author device and whether the record
-- is a delete. It never sees content, scopes, project ids, remotes or roots.

-- The account's "Sync memory, projects and instructions" switch, off by
-- default, with the revision pattern of `library_sync` (0017): a push carries
-- the revision its daemon read as on and is refused once it moved.
ALTER TABLE users
    ADD COLUMN IF NOT EXISTS vault_sync BOOLEAN NOT NULL DEFAULT false,
    ADD COLUMN IF NOT EXISTS vault_sync_revision BIGINT NOT NULL DEFAULT 0;

-- One row per AVK epoch. Epoch 1 is the genesis: the first key id stored for
-- the account wins and every other daemon discards its candidate before
-- sealing anything. A new epoch is claimed by compare-and-swap on the current
-- one (`from`), so two daemons rotating at once leave one winner. Old epochs
-- stay: records sealed under them are never re-encrypted.
CREATE TABLE IF NOT EXISTS vault_keys (
    user_id    UUID NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    epoch      INTEGER NOT NULL CHECK (epoch >= 1),
    key_id     BYTEA NOT NULL,
    created_by UUID REFERENCES devices (id) ON DELETE SET NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (user_id, epoch)
);

-- One epoch's key sealed by one daemon (`sender`) to another (`recipient`),
-- with `rein-mcp`'s seal under the vault wrap labels. Connect has no key that
-- opens it. Each row records both machines' X25519 keys it was sealed with and
-- counts only while both still have them. Wraps to or from a revoked device
-- are deleted in the transaction that revokes it.
CREATE TABLE IF NOT EXISTS vault_key_wraps (
    user_id             UUID NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    epoch               INTEGER NOT NULL,
    recipient_device_id UUID NOT NULL REFERENCES devices (id) ON DELETE CASCADE,
    sender_device_id    UUID NOT NULL REFERENCES devices (id) ON DELETE CASCADE,
    recipient_key       BYTEA NOT NULL,
    sender_key          BYTEA NOT NULL,
    packet              BYTEA NOT NULL,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (user_id, epoch, recipient_device_id, sender_device_id),
    FOREIGN KEY (user_id, epoch) REFERENCES vault_keys (user_id, epoch) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS vault_key_wraps_recipient_idx
    ON vault_key_wraps (recipient_device_id);
CREATE INDEX IF NOT EXISTS vault_key_wraps_sender_idx
    ON vault_key_wraps (sender_device_id);

-- The account's write order: every accepted record takes the next sequence,
-- and a vault reset keeps it, so a sequence is never reused. The live and
-- deleted counts and the remembered edits back the per-account limits
-- without a count on every push. Only rein-connect writes these; a manual
-- change to `vault_records` must fix the counts too.
CREATE TABLE IF NOT EXISTS vault_clock (
    user_id         UUID PRIMARY KEY REFERENCES users (id) ON DELETE CASCADE,
    last_seq        BIGINT NOT NULL DEFAULT 0,
    live_records    BIGINT NOT NULL DEFAULT 0,
    deleted_records BIGINT NOT NULL DEFAULT 0,
    edit_decisions  BIGINT NOT NULL DEFAULT 0,
    -- Set in the transaction that revokes a daemon: the epoch current then.
    -- Until a daemon moves the account past it, every write sealed under an
    -- epoch up to it is refused as an old epoch, and the wraps listing tells
    -- each daemon to rotate. Durable, so a revoke while every other daemon
    -- was offline still forces the rotation (final council C P1-8).
    rekey_from      INTEGER
);

-- The latest revision of every record. A delete is the same row (same kind
-- and rid) with `deleted = true`: it stays as the synced tombstone, and a
-- delete and an edit of one note compete for the same compare-and-swap.
CREATE TABLE IF NOT EXISTS vault_records (
    user_id       UUID NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    kind          TEXT NOT NULL CHECK (kind IN ('memory', 'project', 'prompt')),
    rid           TEXT NOT NULL,
    rev           BIGINT NOT NULL CHECK (rev >= 1),
    seq           BIGINT NOT NULL,
    epoch         INTEGER NOT NULL,
    edit_id       UUID NOT NULL,
    -- Bound into the record's associated data, so it is kept as sent: no
    -- foreign key, or the retention sweep deleting a revoked device's row
    -- would null it and every record that device last wrote would stop
    -- opening on a new computer (final council C P1-1, opus).
    author_device UUID NOT NULL,
    deleted       BOOLEAN NOT NULL,
    nonce         BYTEA NOT NULL,
    ciphertext    BYTEA NOT NULL,
    updated_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (user_id, kind, rid)
);
CREATE INDEX IF NOT EXISTS vault_records_seq_idx ON vault_records (user_id, seq);

-- Each accepted edit, by its id and the revision it was based on: a push
-- sent again (its answer lost) gets the same answer. A stale edit is not
-- recorded: revisions only grow, so it stays stale, and the merged record may
-- reuse its edit id on the new base. Kept 30 days (the retention sweep), and
-- at most `VAULT_MAX_EDIT_DECISIONS` per account (`vault_clock`).
CREATE TABLE IF NOT EXISTS vault_edits (
    user_id    UUID NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    kind       TEXT NOT NULL,
    rid        TEXT NOT NULL,
    edit_id    UUID NOT NULL,
    base_rev   BIGINT NOT NULL,
    rev        BIGINT NOT NULL,
    seq        BIGINT NOT NULL,
    decided_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (user_id, kind, rid, edit_id, base_rev)
);
CREATE INDEX IF NOT EXISTS vault_edits_decided_idx ON vault_edits (decided_at);
