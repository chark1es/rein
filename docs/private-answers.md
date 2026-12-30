# Removing old private answers

Older versions of Rein recorded a typed Codex answer without saying whether it was private.
Rein hides these answers, including ordinary answers stored in the same form. To remove the
original answers from Rein’s journal, stop the daemon on the computer that ran the thread.
Open its data directory’s `events.db` with SQLite. Keep any backup as private as the answers.

List candidate rows without printing their answers. This includes unmarked answers from other
agents and copies in parent threads. Identify the rows by time, thread and approval.

```sql
SELECT seq, recorded_at, thread_id, json_extract(event_json, '$.approval_id')
FROM daemon_wire_events
WHERE json_valid(event_json)
  AND json_extract(event_json, '$.type') = 'approval_resolved'
  AND json_extract(event_json, '$.public_answer') IS NULL
  AND json_extract(event_json, '$.option_id') IS NOT NULL;
```

Replace `NULL` in `seq IN (NULL)` with the chosen sequence numbers separated by commas.
Leaving it unchanged removes nothing. The update clears only those answers and keeps the events, marked as answered.

```sql
PRAGMA secure_delete = ON;
BEGIN IMMEDIATE;
UPDATE daemon_wire_events
SET event_json = json_set(event_json, '$.option_id', NULL, '$.public_answer', json('false'))
WHERE seq IN (NULL)
  AND json_extract(event_json, '$.type') = 'approval_resolved'
  AND json_extract(event_json, '$.public_answer') IS NULL
  AND json_extract(event_json, '$.option_id') IS NOT NULL;
COMMIT;
PRAGMA wal_checkpoint(TRUNCATE);
```

Repeat the first query to verify removal, then restart Rein. The change does not erase
copies in Codex’s own transcript, agent output, older device caches or backups. Replace any
exposed credential. Use an updated app on every device before opening the thread.
