-- What a project key was derived from (ADR-086): a re-key from a path key to
-- a repository key is allowed only for a repository that had no commit yet,
-- and only when the repository that got its first commit is the same one.
ALTER TABLE memory_projects ADD COLUMN identity_kind TEXT;
ALTER TABLE memory_projects ADD COLUMN anchor TEXT;
