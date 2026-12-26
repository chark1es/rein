-- A phone can mute "finished" alerts and keep the others (ADR-269).
--
-- FALSE means this phone is told of approvals, questions, failures and limits
-- but not of turns that completed. Rows from before this migration, and phones
-- whose app does not send the choice, get every alert. Old relays neither set
-- nor read the column.
ALTER TABLE push_devices
    ADD COLUMN finished BOOLEAN NOT NULL DEFAULT TRUE;
