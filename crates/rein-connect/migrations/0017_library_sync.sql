-- Instant skills sync, on/off included, behind one account switch (ADR-135).
--
-- `library_sync` is the account's "Sync skills and MCP servers" switch, on
-- by default: every machine and the phone read the same value. While it is
-- off, connect refuses skill pushes and pulls and tells no machine anything
-- changed; what each machine already has stays.
--
-- `library_sync_revision` grows with every write of the switch. Notices
-- carry it, so one that arrives after a newer one is ignored; a daemon's
-- push carries the revision it read as on, and connect stores nothing from
-- a push once the revision moved.
ALTER TABLE users
    ADD COLUMN IF NOT EXISTS library_sync BOOLEAN NOT NULL DEFAULT true,
    ADD COLUMN IF NOT EXISTS library_sync_revision BIGINT NOT NULL DEFAULT 0;

-- The skill's shared on/off choice, kept beside the content and decided on
-- its own, harness by harness: `enablement_json` maps each harness slug to
-- `{on, updated_at}`, and for each harness the latest choice wins.
-- `enablement_at` is the latest of those times. An entry pushed without a
-- choice (an older daemon) leaves it as it is. Plaintext like the name:
-- harness ids, booleans and times, no skill content.
ALTER TABLE skill_sync_entries
    ADD COLUMN IF NOT EXISTS enablement_json TEXT,
    ADD COLUMN IF NOT EXISTS enablement_at TIMESTAMPTZ;
