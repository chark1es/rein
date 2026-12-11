-- Instant skills sync, on/off included, behind one account switch (ADR-135).
--
-- `library_sync` is the account's "Sync skills and MCP servers" switch, on
-- by default: every machine and the phone read the same value. While it is
-- off, connect refuses skill pushes and pulls and tells no machine anything
-- changed; what each machine already has stays.
ALTER TABLE users
    ADD COLUMN IF NOT EXISTS library_sync BOOLEAN NOT NULL DEFAULT true;

-- The skill's shared on/off choice, kept beside the content and decided on
-- its own: the latest choice wins (`enablement_at`), and an entry pushed
-- without one (an older daemon) leaves it as it is. Plaintext like the name:
-- harness ids and booleans, no skill content.
ALTER TABLE skill_sync_entries
    ADD COLUMN IF NOT EXISTS enablement_json TEXT,
    ADD COLUMN IF NOT EXISTS enablement_at TIMESTAMPTZ;
