-- Phone alerts survive a push-provider blip, reach each phone in order, and
-- dead tokens stop being tried (ADR-219).
--
-- Every alert is written here, one row per phone, before it is sent, so an
-- alert APNs or FCM did not take (a 429, a 5xx, a connection that never
-- opened) waits for its next attempt instead of being lost, and a relay that
-- stops between deciding and sending loses nothing. A row is deleted as soon
-- as the provider takes it or gives up on it, when a newer state of its
-- thread replaces it, or once it expires (minutes later; the next claim pass
-- deletes it). The alert's fields are sealed with the relay's KEK, so the
-- thread title and project name are never stored readable.
CREATE TABLE push_outbox (
    id             UUID PRIMARY KEY,
    -- Insertion order. One phone's alerts are sent one at a time in this
    -- order, by whichever relay claims them, so an older alert can never
    -- land after a newer one.
    seq            BIGINT GENERATED ALWAYS AS IDENTITY,
    user_id        UUID NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    push_device_id UUID NOT NULL REFERENCES push_devices (id) ON DELETE CASCADE,
    -- The APNs collapse id: the alert's thread (a hash of computer and thread
    -- id), or '' for an alert that names no single thread.
    thread_key     TEXT NOT NULL DEFAULT '',
    kind           TEXT NOT NULL
                   CHECK (kind IN ('attention', 'finished', 'working', 'device')),
    -- The transitions the alert announces, one entry per thread (several for
    -- a grouped alert, none for a sign-in): thread id, transition id and the
    -- computer it came from (NULL for none). The row is sent only while one of
    -- them is still the thread's latest state for its kind and its computer is
    -- still switched on.
    thread_ids     TEXT[] NOT NULL DEFAULT '{}',
    transitions    TEXT[] NOT NULL DEFAULT '{}',
    machine_ids    UUID[] NOT NULL DEFAULT '{}',
    -- The alert's fields, sealed like every other secret row.
    dek_nonce      BYTEA NOT NULL,
    wrapped_dek    BYTEA NOT NULL,
    nonce          BYTEA NOT NULL,
    ciphertext     BYTEA NOT NULL,
    attempts       INTEGER NOT NULL DEFAULT 0,
    next_attempt_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- Set while one relay is sending the row. A row whose send never answered
    -- (the relay stopped mid-send) may have reached the phone, so it is
    -- dropped rather than sent again once this passes.
    sending_until  TIMESTAMPTZ,
    expires_at     TIMESTAMPTZ NOT NULL,
    created_at     TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX push_outbox_device_idx ON push_outbox (push_device_id, seq);
CREATE INDEX push_outbox_user_idx ON push_outbox (user_id);

-- Strikes against a registration whose token the provider refused for this
-- app (APNs BadDeviceToken / DeviceTokenNotForTopic, FCM SENDER_ID_MISMATCH).
-- One answer is not enough: a relay pointed at the wrong APNs host answers it
-- for a live token. Several across a day mark the row dead; a dead row gets
-- no alerts and the retention sweep deletes it. Registering again, or any
-- alert the provider takes, clears it.
ALTER TABLE push_devices
    ADD COLUMN token_strikes INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN first_strike_at TIMESTAMPTZ,
    ADD COLUMN dead_at TIMESTAMPTZ;

-- The baseline remembers whether its transition's alerts were written to the
-- outbox, separately from having seen the transition: a replay of a
-- transition whose alerts were never written is delivered again, while a
-- replay of one already written stays dropped. Rows from before this
-- migration were delivered. `finished_transition` is the thread's latest
-- finish, which only a later finish replaces.
ALTER TABLE push_thread_states
    ADD COLUMN delivered BOOLEAN NOT NULL DEFAULT TRUE,
    ADD COLUMN finished_transition TEXT;
