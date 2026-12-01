-- PLC operations HappyView signs for a space's own DID after its genesis:
-- added rotation keys, and any other change an operator makes. The signed
-- operation is stored before it is submitted, so an answer from the
-- directory that is lost can be checked against its log, and a run of them
-- can be counted for this instance's own rate limit. `summary` describes the
-- change for the audit log; it never holds key material.
CREATE TABLE happyview_space_plc_ops (
    id         TEXT PRIMARY KEY,
    did        TEXT NOT NULL,
    prev       TEXT NOT NULL,
    signed_op  TEXT NOT NULL,
    summary    TEXT NOT NULL,
    state      TEXT NOT NULL,
    actor_did  TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX idx_space_plc_ops_did_created ON happyview_space_plc_ops (did, created_at);

-- Proof that a dashboard user signed in again moments ago. Minted when a
-- sign-in started with `reauth` completes, handed to the dashboard once, and
-- spent by the first sensitive action it authorizes. Only its SHA-256 is
-- stored.
CREATE TABLE happyview_reauth_tokens (
    token_hash TEXT PRIMARY KEY,
    did        TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    created_at TEXT NOT NULL
);

-- A sign-in started to re-authenticate, which mints a reauth token when it
-- completes.
ALTER TABLE happyview_auth_login_redirects ADD COLUMN reauth INTEGER NOT NULL DEFAULT 0;
