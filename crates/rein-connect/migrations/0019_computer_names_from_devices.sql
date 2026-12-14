-- A computer's name, given in Settings → Devices before ADR-141, names the
-- computer.
--
-- Before ADR-141 renaming a computer's row under Devices changed only its
-- daemon's device row; the machine kept the name its daemon signed in with.
-- Since ADR-141 the two are renamed together and the daemon takes the
-- machine's name. A daemon row a person named (`name_set_by_person`) whose
-- name differs from its machine's was therefore a rename of the computer:
-- the machine takes it, so the computer goes by it on every device once its
-- daemon next reads the machine list.
--
-- Only a name every rein would accept as a computer's is moved: at most 64
-- characters and 120 bytes, without control characters
-- (`normalize_computer_name`). Idempotent: once moved, the names agree.
UPDATE machines m
SET name = btrim(d.name), updated_at = now()
FROM devices d
WHERE m.daemon_device_id = d.id
  AND d.kind = 'daemon'
  AND d.revoked_at IS NULL
  AND d.name_set_by_person
  AND btrim(d.name) <> m.name
  AND btrim(d.name) <> ''
  AND char_length(btrim(d.name)) <= 64
  AND octet_length(btrim(d.name)) <= 120
  AND d.name !~ '[[:cntrl:]]';
