-- Same-account devices reach the account's computers (ADR-097).
--
-- A link now has an origin. `pairing` links came from a claimed QR or typed
-- code and keep the scopes the owner chose. `account` links are written by
-- rein-connect itself: every signed-in phone, desktop app or browser that has
-- a Noise key is linked to every computer of the same account, with the
-- default scopes (never `admin`). Links that predate this migration were all
-- made by pairings.
ALTER TABLE machine_devices
    ADD COLUMN origin TEXT NOT NULL DEFAULT 'pairing'
        CHECK (origin IN ('pairing', 'account'));

-- Backfill: link every signed-in client device to every computer of its
-- account. "Signed in" means a session that is neither revoked nor expired,
-- so the keys of long-gone browsers and signed-out phones are not handed to
-- the daemons. An existing link (a pairing) is left exactly as it is.
INSERT INTO machine_devices (machine_id, device_id, scopes, origin)
SELECT m.id, d.id, '{view,approve,terminal,files}', 'account'
FROM machines m
JOIN devices d ON d.user_id = m.user_id
WHERE d.kind IN ('desktop', 'mobile', 'web')
  AND d.revoked_at IS NULL
  AND d.noise_static_public_key IS NOT NULL
  AND EXISTS (
      SELECT 1 FROM sessions s
      WHERE s.device_id = d.id AND s.revoked_at IS NULL AND s.expires_at > now()
  )
ON CONFLICT (machine_id, device_id) DO NOTHING;
