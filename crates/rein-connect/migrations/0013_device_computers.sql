-- One computer is one entry, and devices keep the names people give them
-- (ADR-100).
--
-- `host_machine_id` is the computer a client app runs on. rein-connect sets it
-- when a desktop app approves its own computer's sign-in (ADR-096): that
-- approval only ever comes from the app on the same computer, so the app and
-- the daemon it enrolled are one computer. Device lists group them, and
-- removing the computer removes the app's credential with it. It is not a
-- link: it grants nothing and no access check reads it.
ALTER TABLE devices
    ADD COLUMN host_machine_id UUID REFERENCES machines (id) ON DELETE SET NULL;

CREATE INDEX devices_host_machine_idx ON devices (host_machine_id)
    WHERE host_machine_id IS NOT NULL;

-- Whether a person renamed the device. Until then, the name is the one the
-- app reports (the computer's host name, the phone's model, "Chrome on
-- Windows"), and a sign-in or token refresh that reports a new one replaces
-- it. After a rename it is theirs, and only another rename changes it.
ALTER TABLE devices
    ADD COLUMN name_set_by_person BOOLEAN NOT NULL DEFAULT false;
