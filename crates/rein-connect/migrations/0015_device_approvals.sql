-- New devices may wait for approval from an existing one (ADR-121).
--
-- `require_device_approval` is the account's setting, off by default. While it
-- is on, a device that signs in to an account that already has devices gets a
-- row here: it holds a session but may only read its own account until an
-- existing device approves it, and it is never linked to the account's
-- computers. The code is shown on both screens so the person can tell the
-- devices apart; it is not a secret. A row past `expires_at` is a refusal:
-- the device is removed.
ALTER TABLE users
    ADD COLUMN IF NOT EXISTS require_device_approval BOOLEAN NOT NULL DEFAULT false;

CREATE TABLE IF NOT EXISTS device_approvals (
    device_id  UUID PRIMARY KEY REFERENCES devices (id) ON DELETE CASCADE,
    user_id    UUID NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    code       TEXT NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS device_approvals_user_idx ON device_approvals (user_id);
