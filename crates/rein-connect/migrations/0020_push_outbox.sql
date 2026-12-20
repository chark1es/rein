-- Phone alerts survive a push-provider blip, and dead tokens stop being tried
-- (ADR-219).
--
-- An alert APNs or FCM did not take (a 429, a 5xx, a connection that never
-- opened) waits here for its next attempt instead of being lost after a few
-- hundred milliseconds. A row is one alert for one registration, deleted as
-- soon as the provider takes it, gives up on it, or a newer alert for the
-- same thread replaces it; an alert nobody could deliver goes when it
-- expires, minutes later. The alert's fields are sealed with the relay's KEK,
-- so the thread title and project name are never stored readable.
CREATE TABLE push_outbox (
    id             UUID PRIMARY KEY,
    user_id        UUID NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    push_device_id UUID NOT NULL REFERENCES push_devices (id) ON DELETE CASCADE,
    -- The alert's thread (a hash of computer and thread id), or '' for an
    -- alert that names no single thread. A newer alert for the thread
    -- replaces a waiting one.
    thread_key     TEXT NOT NULL DEFAULT '',
    kind           TEXT NOT NULL
                   CHECK (kind IN ('attention', 'finished', 'working', 'device')),
    -- The alert's fields, sealed like every other secret row.
    dek_nonce      BYTEA NOT NULL,
    wrapped_dek    BYTEA NOT NULL,
    nonce          BYTEA NOT NULL,
    ciphertext     BYTEA NOT NULL,
    attempts       INTEGER NOT NULL DEFAULT 1,
    next_attempt_at TIMESTAMPTZ NOT NULL,
    -- Set while one relay is sending the row. A row whose send never answered
    -- (the relay stopped mid-send) may have reached the phone, so it is
    -- dropped rather than sent again once this passes.
    sending_until  TIMESTAMPTZ,
    expires_at     TIMESTAMPTZ NOT NULL,
    created_at     TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX push_outbox_due_idx ON push_outbox (next_attempt_at)
    WHERE sending_until IS NULL;
CREATE INDEX push_outbox_thread_idx ON push_outbox (user_id, thread_key);
CREATE INDEX push_outbox_device_idx ON push_outbox (push_device_id);

-- Strikes against a registration whose token the provider refused for this
-- app (APNs BadDeviceToken / DeviceTokenNotForTopic, FCM SENDER_ID_MISMATCH).
-- One answer is not enough: a relay pointed at the wrong APNs host answers it
-- for a live token. Several across a day mark the row dead; a dead row gets
-- no alerts and the retention sweep deletes it. Registering again clears it.
ALTER TABLE push_devices
    ADD COLUMN token_strikes INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN first_strike_at TIMESTAMPTZ,
    ADD COLUMN dead_at TIMESTAMPTZ;
