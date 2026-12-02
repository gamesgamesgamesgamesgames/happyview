-- Moving a space whose DID this instance created to another PDS (HAP-588).
-- One row per attempt. The account's password, its email, the invite code,
-- and the sync credential and its key are sealed with TOKEN_ENCRYPTION_KEY.
-- A space on its creator's own DID moves the same way, onto that creator's
-- PDS, without an account or a PLC operation (kind = user_authority).
CREATE TABLE happyview_space_handoffs (
    id                     TEXT PRIMARY KEY,
    space_id               TEXT NOT NULL REFERENCES happyview_spaces(id) ON DELETE CASCADE,
    did                    TEXT NOT NULL,
    target_pds             TEXT NOT NULL,
    target_did             TEXT NOT NULL,
    handle                 TEXT NOT NULL,
    -- How the legacy #atproto_space / #atproto_space_host entries are carried:
    -- repoint (the target serves the older spaces methods) or drop.
    legacy_entries         TEXT NOT NULL,
    password_enc           BYTEA NOT NULL,
    email_enc              BYTEA,
    invite_code_enc        BYTEA,
    step                   TEXT NOT NULL,
    state                  TEXT NOT NULL,
    plc_op_id              TEXT,
    error                  TEXT,
    started_by             TEXT NOT NULL,
    switched_at            TEXT,
    sync_credential_enc    BYTEA,
    sync_key_enc           BYTEA,
    sync_expires_at        TEXT,
    sync_checked_at        TEXT,
    sync_space_rev         TEXT,
    watch_until            TEXT,
    watched_at             TEXT,
    watched_head           TEXT,
    -- space_did: a space on a did:plc this instance created, moved with its
    -- DID to a new account. user_authority: a space on its creator's own
    -- DID, moved onto that creator's PDS with their app session.
    kind                   TEXT NOT NULL DEFAULT 'space_did',
    -- user_authority: set before importSpaceMeta is called, and once it
    -- answered, so a resume knows a space it finds there is ours.
    import_started_at      TEXT,
    imported_at            TEXT,
    -- user_authority: the creator's app session the move runs with.
    -- user_authority: the creator's repo on their PDS isn't the one sent;
    -- the move waits for an admin to finish or abandon it.
    held_at                TEXT,
    api_client_id          TEXT,
    dpop_key_id            TEXT,
    created_at             TEXT NOT NULL,
    updated_at             TEXT NOT NULL
);
-- One attempt at a time per space.
CREATE UNIQUE INDEX idx_space_handoffs_active ON happyview_space_handoffs (space_id) WHERE state = 'active';
CREATE INDEX idx_space_handoffs_space ON happyview_space_handoffs (space_id, created_at);

-- Records a space's creator held here that a finished move didn't carry to
-- their PDS (an admin finished it over a repo already there). Kept for
-- recovery.
CREATE TABLE happyview_space_stranded_records (
    uri         TEXT NOT NULL,
    space_id    TEXT NOT NULL REFERENCES happyview_spaces(id) ON DELETE CASCADE,
    author_did  TEXT NOT NULL,
    collection  TEXT NOT NULL,
    rkey        TEXT NOT NULL,
    record      TEXT NOT NULL,
    cid         TEXT NOT NULL,
    handoff_id  TEXT NOT NULL,
    stranded_at TEXT NOT NULL,
    PRIMARY KEY (handoff_id, uri)
);
