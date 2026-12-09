-- ADR-127: indexes the retention sweep and device deletes lean on.
--
-- Built in the migration's transaction rather than CONCURRENTLY: a relay that
-- starts several migrators at once (the test suite, two replicas) deadlocks a
-- concurrent build, which waits on the other migrators' open transactions.
-- Each build holds a SHARE lock, so writes to that table wait for it; at the
-- sizes a relay reaches (tens of thousands of session and audit rows) that is
-- well under a second, and reads are never blocked.

-- `DELETE FROM sessions WHERE expires_at < $1` scanned the whole table.
CREATE INDEX IF NOT EXISTS sessions_expires_idx ON sessions (expires_at);
-- `replaced_by` is a self-reference with ON DELETE SET NULL: every deleted
-- session row looked up its predecessor with a full scan.
CREATE INDEX IF NOT EXISTS sessions_replaced_by_idx ON sessions (replaced_by)
    WHERE replaced_by IS NOT NULL;
-- Rotated rows are trimmed by age (see `Store::sweep_rotated_sessions`).
CREATE INDEX IF NOT EXISTS sessions_rotated_idx ON sessions (rotated_at)
    WHERE rotated_at IS NOT NULL;
-- Deleting a device sets its audit rows' actor to NULL.
CREATE INDEX IF NOT EXISTS audit_log_actor_device_idx ON audit_log (actor_device_id)
    WHERE actor_device_id IS NOT NULL;
-- Push de-duplication rows are swept by age.
CREATE INDEX IF NOT EXISTS push_thread_states_updated_idx ON push_thread_states (updated_at);
