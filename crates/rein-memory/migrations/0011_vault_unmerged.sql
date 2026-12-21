-- A layer edit held back for a secret when another computer's edit of the
-- layer arrived (final council round 3, N4 / opus P2-3). The held edit stays
-- in place and its row learns the other computer's revision as its base, so
-- the base it was made on would be lost: it is kept here. Once the edit is
-- clean it is merged with the other computer's edit on that base, as any
-- pending edit is (a conflict keeps this computer's text as the draft and
-- the other computer's in use), instead of going out over it.
-- One row per account and layer; the earliest base is kept.
-- Additive only. Never edit a shipped migration; add a new numbered file.
CREATE TABLE vault_unmerged (
    account TEXT NOT NULL,
    layer_id TEXT NOT NULL,
    base_json TEXT,
    peer_device TEXT NOT NULL,
    PRIMARY KEY (account, layer_id)
);
