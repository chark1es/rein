-- A synced note that stops syncing (made local only, or moved onto a path:
-- project) is enqueued too (ADR-249): the push sends its delete on the
-- synced revision, so the other computers drop it, and this computer keeps
-- the row and from then on only learns revisions. Additive only. Never edit
-- a shipped migration; add a new numbered file instead.

CREATE TRIGGER vault_memory_unsync AFTER UPDATE OF local_only, scope_kind, scope_id ON memories
WHEN NOT EXISTS (SELECT 1 FROM vault_applying)
 AND old.sync_rev > 0 AND old.sync_state <> 'local'
 AND old.local_only = 0 AND old.proposal_json IS NULL AND old.kind IS NOT NULL
 AND (old.scope_kind = 'global' OR (old.scope_kind = 'project' AND old.scope_id GLOB 'git:*'))
 AND NOT (new.local_only = 0 AND new.proposal_json IS NULL AND new.kind IS NOT NULL
      AND (new.scope_kind = 'global' OR (new.scope_kind = 'project' AND new.scope_id GLOB 'git:*')))
BEGIN
    INSERT INTO vault_outbox (kind, logical_id) VALUES ('memory', new.id)
    ON CONFLICT (kind, logical_id) DO UPDATE SET gen = gen + 1;
END;
