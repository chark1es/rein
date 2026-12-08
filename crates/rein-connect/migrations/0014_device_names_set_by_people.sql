-- Names people gave their devices before ADR-100 stay theirs.
--
-- `name_set_by_person` (0013) starts false everywhere, and a refresh or a
-- sign-in replaces a name that is not a person's with the one the device
-- reports. Before 0013 a rename left no mark, so:
--
-- * every app device whose name is not one an app made up (`rein · Edge`,
--   1.x's `h4rn · Chrome`) is counted as named by a person;
-- * a computer's daemon whose name differs from its machine's was renamed by
--   a person (a daemon registers under its machine's name), so the next
--   `reind login` keeps that name.
--
-- Idempotent: it only ever sets the mark.
UPDATE devices
SET name_set_by_person = true
WHERE kind <> 'daemon'
  AND name_set_by_person = false
  AND name NOT LIKE 'rein · %'
  AND name NOT LIKE 'h4rn · %';

UPDATE devices d
SET name_set_by_person = true
FROM machines m
WHERE m.daemon_device_id = d.id
  AND d.kind = 'daemon'
  AND d.name_set_by_person = false
  AND d.name <> m.name;
