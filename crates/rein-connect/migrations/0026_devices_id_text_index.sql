-- Alerts join `push_devices.device_id`, which is text, to `devices` by
-- `id::text`. The cast hides the primary key, so every alert read the whole
-- table, several times over.
--
-- Built in the migration's transaction, not CONCURRENTLY, for the reason in
-- 0016: writes to `devices` wait for it, for well under a second at the sizes a
-- relay has when it gets this.
CREATE INDEX IF NOT EXISTS devices_id_text_idx ON devices ((id::text));
