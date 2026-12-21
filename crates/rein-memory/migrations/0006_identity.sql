-- Project identity v2 (ADR-247, WP08): a root-set registry, so a project's
-- key never moves once it is assigned. Additive: no note, layer or P1
-- project row is rewritten. Never edit a shipped migration; add a new
-- numbered file instead.

-- One row per repository project. Synced as vault kind "project" (WP10).
CREATE TABLE memory_project_registry (
    project_id TEXT PRIMARY KEY,              -- 'git:<root at first sighting>' or 'git:<root>#<host/owner/repo>'
    display_name TEXT NOT NULL,
    remotes_json TEXT NOT NULL DEFAULT '[]',  -- ADR-134 normalised host/owner/repo, first seen first
    merged_into TEXT,                         -- read-through alias target
    split_by_remote INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    revision INTEGER NOT NULL DEFAULT 1
);

-- Every root commit a project has been seen with. Synced inside the project
-- record. A root belongs to one project; a pulled record that shares one goes
-- through the duplicate winner first.
CREATE TABLE memory_project_roots (
    root TEXT PRIMARY KEY,
    project_id TEXT NOT NULL
);
CREATE INDEX memory_project_roots_project ON memory_project_roots (project_id);

-- Local only: which projects a checkout was bound to, by the checkout's
-- machine-local key (host, path and the file identity of its folder or
-- common dir, so another checkout put at the same path is another anchor).
-- One row per (anchor, project): a checkout that resolved to an orphan
-- branch's project keeps its binding to the main project, so switching back
-- never moves the key. 'sticky' rows are written by the resolver, 'manual'
-- by a link (one per anchor).
CREATE TABLE memory_bindings (
    anchor TEXT NOT NULL,
    project_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('sticky', 'manual')),
    bound_at TEXT NOT NULL,
    PRIMARY KEY (anchor, project_id)
);

-- Local only: what the Memory page suggests ("These look like one project",
-- "Link to <name>", "Keep this fork's notes separate"). A dismissed hint
-- stays so it is not suggested again.
CREATE TABLE memory_project_hints (
    kind TEXT NOT NULL CHECK (kind IN ('merge', 'link', 'split')),
    subject TEXT NOT NULL,                    -- the project (or path: key) the hint is about
    target TEXT NOT NULL,                     -- the other project, or the remote for 'split'
    dismissed INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    PRIMARY KEY (kind, subject, target)
);

-- Backfill: every git: key P1 knows (a project row, a note, a project layer)
-- becomes a registry row with roots = [root]. The key itself is kept.
WITH keys(k) AS (
    SELECT project_key FROM memory_projects
    UNION SELECT scope_id FROM memories WHERE scope_kind = 'project'
    UNION SELECT project_id FROM prompt_layers WHERE project_id IS NOT NULL
)
INSERT OR IGNORE INTO memory_project_registry (project_id, display_name, created_at, updated_at)
SELECT
    k,
    COALESCE((SELECT display_name FROM memory_projects WHERE project_key = k), k),
    COALESCE(
        (SELECT MIN(created_at) FROM memories WHERE scope_kind = 'project' AND scope_id = k),
        (SELECT updated_at FROM memory_projects WHERE project_key = k),
        strftime('%Y-%m-%dT%H:%M:%f000Z', 'now')
    ),
    strftime('%Y-%m-%dT%H:%M:%f000Z', 'now')
FROM keys
WHERE k GLOB 'git:*'
  AND length(k) IN (44, 68)
  AND substr(k, 5) NOT GLOB '*[^0-9a-f]*';

INSERT OR IGNORE INTO memory_project_roots (root, project_id)
SELECT substr(project_id, 5), project_id FROM memory_project_registry;
