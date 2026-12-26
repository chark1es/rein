-- A muted finish can take a thread's old notification off the phone (ADR-269).
--
-- TRUE means this phone's build handles the quiet frame that removes one
-- thread's notification. An older build would show that frame as an alert, so
-- rows from before this migration, and phones whose app does not say, are
-- never sent it. Old relays neither set nor read the column.
ALTER TABLE push_devices
    ADD COLUMN clears BOOLEAN NOT NULL DEFAULT FALSE;
