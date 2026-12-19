-- The person's own instruction layers (ADR-242): one row for all projects
-- ('global') and one per project ('project:<project_id>'). They live in
-- memory.db but are not memories: the daemon opens this file whether or not
-- the memory Labs switch is on, and nothing here is ranked or injected as
-- memory. Additive only, so a database that applied this before 0003/0004
-- still converges when those arrive.
CREATE TABLE IF NOT EXISTS prompt_layers (
  layer_id TEXT PRIMARY KEY,
  scope TEXT NOT NULL CHECK (scope IN ('global', 'project')),
  project_id TEXT,
  body TEXT NOT NULL DEFAULT '',
  inherit_global INTEGER NOT NULL DEFAULT 1,
  local_only INTEGER NOT NULL DEFAULT 0,
  revision INTEGER NOT NULL DEFAULT 1,
  content_hash TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  updated_by TEXT NOT NULL,
  CHECK ((scope = 'global') = (project_id IS NULL))
);

-- Every saved version, for the editor's history.
CREATE TABLE IF NOT EXISTS prompt_layer_revisions (
  layer_id TEXT NOT NULL,
  revision INTEGER NOT NULL,
  body TEXT NOT NULL,
  inherit_global INTEGER NOT NULL,
  actor TEXT NOT NULL,
  at TEXT NOT NULL,
  PRIMARY KEY (layer_id, revision)
);

-- The composed instruction text a session was given, by fingerprint, for
-- "View instructions sent". `created_at` is refreshed on every use and rows
-- unused for 30 days are pruned.
CREATE TABLE IF NOT EXISTS instruction_snapshots (
  fp TEXT PRIMARY KEY,
  text TEXT NOT NULL,
  created_at TEXT NOT NULL
);
