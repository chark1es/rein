-- Memory model v2 (ADR-240, WP01). Additive: P1 columns stay, and the old
-- category is still written (from kind) for P1 code paths. Never edit a
-- shipped migration; add a new numbered file instead.

ALTER TABLE memories ADD COLUMN kind TEXT;                 -- preference|convention|fact|lesson; NULL only for legacy thread rows
ALTER TABLE memories ADD COLUMN accepted INTEGER NOT NULL DEFAULT 0;   -- a person accepted or edited an agent note
ALTER TABLE memories ADD COLUMN conflicts_with TEXT;       -- id of the other side of an open conflict pair
ALTER TABLE memories ADD COLUMN valid_to TEXT;             -- set by supersede / forget
ALTER TABLE memories ADD COLUMN last_used_at TEXT;         -- synced, day granularity; touched by cite, get, duplicate-confirm
ALTER TABLE memories ADD COLUMN external_ctx INTEGER NOT NULL DEFAULT 0; -- written in a turn that saw external content
ALTER TABLE memories ADD COLUMN origin_device TEXT;
ALTER TABLE memories ADD COLUMN origin_model TEXT;
ALTER TABLE memories ADD COLUMN files_missing_at TEXT;     -- local only: the inject guard found a named path gone (WP02)

CREATE INDEX memories_conflicts ON memories (conflicts_with);

UPDATE memories SET kind = CASE category WHEN 'personal' THEN 'preference' WHEN 'project' THEN 'fact'
                                         WHEN 'experiential' THEN 'lesson' ELSE NULL END;
UPDATE memories SET accepted = 1 WHERE origin = 'user_authored' OR verification IN ('user_stated', 'verified');

-- Machine scope becomes a flag on a global note: P1's global scope id is
-- the literal 'global'. Tombstones move the same way, so a note deleted in
-- machine scope stays deleted.
UPDATE memories SET scope_kind = 'global', scope_id = 'global', local_only = 1 WHERE scope_kind = 'machine';
UPDATE memory_tombstones SET scope_kind = 'global', scope_id = 'global' WHERE scope_kind = 'machine';

-- importance / priority / confidence / verification are kept and written at
-- defaults; WP02 stops reading them in rank.rs.
