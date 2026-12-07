-- Same-account devices reach the account's computers (ADR-097).
--
-- A link now has an origin. `pairing` links came from a claimed QR or typed
-- code and keep the scopes the owner chose. `account` links are written by
-- rein-connect itself: every signed-in phone, desktop app or browser that has
-- a Noise key is linked to every computer of the same account whose daemon
-- admits such devices, with the default scopes (never `admin`). Links that
-- predate this migration were all made by pairings.
ALTER TABLE machine_devices
    ADD COLUMN origin TEXT NOT NULL DEFAULT 'pairing'
        CHECK (origin IN ('pairing', 'account'));

-- Whether the machine's daemon said, on its relay hello, that it admits a
-- device the account vouches for (the `account_links` feature). It is kept
-- while the machine is offline. Until a daemon says so, its machine gets no
-- account links and keeps the pairing and its code comparison, so nothing is
-- backfilled here: each computer's links appear when its daemon first says
-- hello after an upgrade.
ALTER TABLE machines
    ADD COLUMN account_links BOOLEAN NOT NULL DEFAULT false;
