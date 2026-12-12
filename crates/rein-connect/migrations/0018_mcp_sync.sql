-- MCP servers synced between the account's machines (ADR-136).
--
-- A definition (name, transport, the names of its secret variables, tags,
-- on/off matrix) is stored sealed with the relay's key, like a skill bundle;
-- the name, revision and version stay plaintext so connect can decide a
-- push. Secret values never reach this database in the clear: each
-- `mcp_sync_packets` row is sealed by one of the account's machines to one
-- other machine's X25519 key, and connect holds no key that opens it.
--
-- Revisions grow by one with every change: connect stores a push only when
-- it is newer than what it has, and each revision names the edit it is. One
-- live name per account, so two machines that both had a server called
-- `github` meet as a name conflict instead of two servers fighting over one
-- tool namespace.

CREATE TABLE IF NOT EXISTS mcp_sync_clock (
    user_id  UUID PRIMARY KEY REFERENCES users (id) ON DELETE CASCADE,
    last_seq BIGINT NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS mcp_sync_entries (
    user_id           UUID NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    server_id         TEXT NOT NULL,
    name              TEXT NOT NULL,
    revision          BIGINT NOT NULL,
    version           TEXT NOT NULL,
    -- The edit this revision is (ADR-136 rule 2): two machines that make
    -- the same definition (rotating one token) are still two edits.
    edit_id           TEXT NOT NULL,
    deleted           BOOLEAN NOT NULL DEFAULT false,
    dek_nonce         BYTEA NOT NULL,
    wrapped_dek       BYTEA NOT NULL,
    nonce             BYTEA NOT NULL,
    ciphertext        BYTEA NOT NULL,
    updated_at        TIMESTAMPTZ NOT NULL,
    updated_by_device UUID REFERENCES devices (id) ON DELETE SET NULL,
    sync_seq          BIGINT NOT NULL,
    server_updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (user_id, server_id)
);
CREATE UNIQUE INDEX IF NOT EXISTS mcp_sync_entries_live_name_idx
    ON mcp_sync_entries (user_id, name) WHERE NOT deleted;
CREATE INDEX IF NOT EXISTS mcp_sync_entries_seq_idx
    ON mcp_sync_entries (user_id, sync_seq);

-- One sealed packet per server and recipient machine: the values of the
-- server's current revision (a removal has packets too, with no values, so
-- only a machine of the account can remove a server). Packets sealed to or by
-- a revoked machine are deleted in the transaction that revokes it; a new
-- revision deletes the older packets.
CREATE TABLE IF NOT EXISTS mcp_sync_packets (
    user_id             UUID NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    server_id           TEXT NOT NULL,
    recipient_device_id UUID NOT NULL REFERENCES devices (id) ON DELETE CASCADE,
    sender_device_id    UUID NOT NULL REFERENCES devices (id) ON DELETE CASCADE,
    revision            BIGINT NOT NULL,
    version             TEXT NOT NULL,
    edit_id             TEXT NOT NULL,
    sealed              BYTEA NOT NULL,
    sync_seq            BIGINT NOT NULL,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (user_id, server_id, recipient_device_id),
    FOREIGN KEY (user_id, server_id)
        REFERENCES mcp_sync_entries (user_id, server_id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS mcp_sync_packets_recipient_idx
    ON mcp_sync_packets (recipient_device_id, sync_seq);

-- "I confirmed your key": a statement one machine seals to another of the
-- account's machines that the person confirmed on it, about that machine
-- alone; a brand-new machine takes the first one as the machine it hears
-- from (ADR-136). One per (sender, recipient), never passed on. Connect
-- cannot read or forge one; it deletes those to or from a revoked machine
-- in the revocation's transaction.
CREATE TABLE IF NOT EXISTS mcp_sync_confirmations (
    user_id             UUID NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    sender_device_id    UUID NOT NULL REFERENCES devices (id) ON DELETE CASCADE,
    recipient_device_id UUID NOT NULL REFERENCES devices (id) ON DELETE CASCADE,
    sealed              BYTEA NOT NULL,
    sync_seq            BIGINT NOT NULL,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (user_id, sender_device_id, recipient_device_id)
);
CREATE INDEX IF NOT EXISTS mcp_sync_confirmations_recipient_idx
    ON mcp_sync_confirmations (recipient_device_id, sync_seq);

-- Whose packets each machine opens, as its last pull said (the machines the
-- person confirmed on it, and its first confirmer). A packet for a machine
-- is stored only from one of them, and a machine lacks a server's values
-- until one of them sealed them, so a packet it cannot open never stands in
-- for one it can. A machine that named none takes packets from any. Only
-- whom packets are kept from depends on it: a machine decides itself what
-- it opens.
CREATE TABLE IF NOT EXISTS mcp_sync_opens (
    user_id          UUID NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    device_id        UUID NOT NULL REFERENCES devices (id) ON DELETE CASCADE,
    sender_device_id UUID NOT NULL REFERENCES devices (id) ON DELETE CASCADE,
    PRIMARY KEY (user_id, device_id, sender_device_id)
);

-- What connect decided for each pushed edit (ADR-136 rule 5): accepted as a
-- revision, or refused. Every edit is decided once. A pull may ask what
-- became of an edit whose answer its machine never got; one with no
-- decision yet is refused there and then (under the account's push lock),
-- so a push of it still on its way is refused too. Kept for 30 days. A
-- refusal keeps its reason: refused because another server had the name
-- (taken_*: that server's id, revision and version), or else stale; a retry
-- of the edit gets the same answer (review round 4).
CREATE TABLE IF NOT EXISTS mcp_sync_edits (
    user_id         UUID NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    server_id       TEXT NOT NULL,
    edit_id         TEXT NOT NULL,
    accepted        BOOLEAN NOT NULL,
    revision        BIGINT,
    version         TEXT,
    taken_server_id TEXT,
    taken_revision  BIGINT,
    taken_version   TEXT,
    decided_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (user_id, server_id, edit_id)
);
CREATE INDEX IF NOT EXISTS mcp_sync_edits_decided_idx
    ON mcp_sync_edits (user_id, decided_at);
