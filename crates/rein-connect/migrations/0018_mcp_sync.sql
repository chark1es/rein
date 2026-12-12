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
-- revision deletes the older packets. Each records the recipient's and the
-- sender's key it was sealed with (the sender's key the daemon names, which
-- must be the pusher's key when it is stored; review round 7): a packet
-- counts, and is served, only while both machines still have those keys, so
-- one sealed with or to a key its machine no longer has never stands in for
-- one the recipient can open (review round 6).
CREATE TABLE IF NOT EXISTS mcp_sync_packets (
    user_id             UUID NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    server_id           TEXT NOT NULL,
    recipient_device_id UUID NOT NULL REFERENCES devices (id) ON DELETE CASCADE,
    sender_device_id    UUID NOT NULL REFERENCES devices (id) ON DELETE CASCADE,
    revision            BIGINT NOT NULL,
    version             TEXT NOT NULL,
    edit_id             TEXT NOT NULL,
    recipient_key       BYTEA NOT NULL,
    sender_key          BYTEA NOT NULL,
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
-- alone. It grants nothing: its recipient only asks the person whether to
-- accept the sender too (ADR-136, review round 7: confirmation on both
-- sides). One per (sender, recipient), never passed on. Connect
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
-- person confirmed on it). A packet for a machine
-- is stored only from one of them, and a machine lacks a server's values
-- until one of them sealed them, so a packet it cannot open never stands in
-- for one it can. Only whom packets are kept from depends on it: a machine
-- decides itself what it opens.
--
-- `mcp_sync_receivers` records that a machine said it, and under which of its
-- keys; `mcp_sync_opens` holds the machines it named, each with the key it had
-- then. Both count only while those keys are current (review round 6): a list
-- said under a key the machine no longer has, or naming a machine that has
-- changed its key since, says nothing.
CREATE TABLE IF NOT EXISTS mcp_sync_receivers (
    user_id    UUID NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    device_id  UUID NOT NULL REFERENCES devices (id) ON DELETE CASCADE,
    device_key BYTEA NOT NULL,
    PRIMARY KEY (user_id, device_id)
);
CREATE TABLE IF NOT EXISTS mcp_sync_opens (
    user_id          UUID NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    device_id        UUID NOT NULL REFERENCES devices (id) ON DELETE CASCADE,
    sender_device_id UUID NOT NULL REFERENCES devices (id) ON DELETE CASCADE,
    sender_key       BYTEA NOT NULL,
    PRIMARY KEY (user_id, device_id, sender_device_id)
);

-- Whether `recipient` opens packets `sender` seals, with both machines' keys
-- as they are now. Exact (review round 6): a machine that said its list opens
-- only from the machines on it, and one that said none opens from nobody; a
-- list said under a key the machine no longer has opens from nobody until it
-- says it again. Only a machine that never said one (an older daemon) takes
-- packets from any machine of the account.
CREATE OR REPLACE FUNCTION mcp_sync_opens_from(p_user UUID, p_recipient UUID, p_sender UUID)
RETURNS BOOLEAN LANGUAGE sql STABLE AS $$
    SELECT CASE WHEN NOT EXISTS (
                SELECT 1 FROM mcp_sync_receivers r
                 WHERE r.user_id = p_user AND r.device_id = p_recipient)
           THEN true
           ELSE EXISTS (
                SELECT 1 FROM mcp_sync_receivers r
                  JOIN devices d ON d.id = r.device_id
                  JOIN mcp_sync_opens o ON o.user_id = r.user_id AND o.device_id = r.device_id
                  JOIN devices s ON s.id = o.sender_device_id
                 WHERE r.user_id = p_user AND r.device_id = p_recipient
                   AND r.device_key = d.noise_static_public_key
                   AND o.sender_device_id = p_sender
                   AND o.sender_key = s.noise_static_public_key)
           END
$$;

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
