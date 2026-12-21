-- Changes waiting for an account that is not signed in (final council C,
-- P1-12 / opus P1-2). Signing in to another account used to clear the
-- outbox, so an unsent edit or delete was lost on A -> B -> A, and an edit
-- made on B to a row A owns was dropped and later overwritten by A's next
-- pull. Now such a change is parked under the account that owns the row and
-- goes back into the outbox when that account is signed in again.
-- Additive only. Never edit a shipped migration; add a new numbered file.

CREATE TABLE vault_parked (
    account TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('memory', 'project', 'prompt')),
    logical_id TEXT NOT NULL,
    PRIMARY KEY (account, kind, logical_id)
);
