-- Names people gave their devices before ADR-100 stay theirs.
--
-- `name_set_by_person` (0013) starts false everywhere, and a refresh replaces
-- a name that is not a person's with the one the app reports. Before 0013 a
-- rename left no mark, so every app device whose name is not one an app made
-- up (`rein · Edge`, 1.x's `h4rn · Chrome`) is counted as named by a person.
-- A daemon's name is its machine's and is never replaced by a refresh.
-- Idempotent: it only ever sets the mark.
UPDATE devices
SET name_set_by_person = true
WHERE kind <> 'daemon'
  AND name_set_by_person = false
  AND name NOT LIKE 'rein · %'
  AND name NOT LIKE 'h4rn · %';
