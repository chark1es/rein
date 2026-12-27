-- Devices signed in to an account hold every scope on its computers (ADR-289).
--
-- An account link is written by rein-connect, never chosen by a person, so the
-- links made before this take the new default at once: each daemon reads them
-- in the list it gets when it reconnects after the upgrade. A `pairing` link
-- carries scopes the owner chose, or was shown, and is left as it is.
UPDATE machine_devices
SET scopes = '{view,approve,terminal,files,admin}'
WHERE origin = 'account';
