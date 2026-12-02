-- A space's creator adding their own rotation key from HappyView's page.
-- One row per sign-in the page starts: started, then signed_in (with the
-- DID that signed in), then used. Expired rows are swept as new ones start.
CREATE TABLE happyview_owner_key_intents (
    id          TEXT PRIMARY KEY,
    space_id    TEXT NOT NULL REFERENCES happyview_spaces(id) ON DELETE CASCADE,
    did         TEXT,
    state       TEXT NOT NULL,
    address     TEXT NOT NULL,
    -- Key checks (curve and fingerprint echoes) made under this intent.
    checks      INTEGER NOT NULL DEFAULT 0,
    created_at  TEXT NOT NULL,
    expires_at  TEXT NOT NULL
);
CREATE INDEX idx_owner_key_intents_created ON happyview_owner_key_intents (created_at);

-- The one key a creator may add this way, claimed per space DID in the
-- transaction that reserves its operation, and released if that operation
-- fails.
CREATE TABLE happyview_owner_key_adds (
    did          TEXT PRIMARY KEY,
    -- The operation the add was reserved as. The claim goes if it fails.
    op_id        TEXT NOT NULL,
    intent_id    TEXT NOT NULL,
    rotation_key TEXT NOT NULL,
    actor_did    TEXT NOT NULL,
    created_at   TEXT NOT NULL
);
