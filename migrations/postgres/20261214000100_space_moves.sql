-- Where a space is hosted, kept per space: a user DID can author many
-- spaces, and each moves on its own. Carried over from the authority rows
-- that held it until now, which keep their column unread.
ALTER TABLE happyview_spaces ADD COLUMN hosting TEXT NOT NULL DEFAULT 'hosted'
    CHECK (hosting IN ('hosted', 'handing_off', 'delegated'));
UPDATE happyview_spaces SET hosting = (
    SELECT a.hosting FROM happyview_space_authorities a WHERE a.did = happyview_spaces.authority_did
) WHERE EXISTS (
    SELECT 1 FROM happyview_space_authorities a WHERE a.did = happyview_spaces.authority_did
);

-- A space on its creator's own DID moves onto that creator's PDS, without an
-- account or a PLC operation (kind = user_authority).
ALTER TABLE happyview_space_handoffs ADD COLUMN kind TEXT NOT NULL DEFAULT 'space_did'
    CHECK (kind IN ('space_did', 'user_authority'));
-- Set before importSpaceMeta is sent and once it answered, so a resume
-- knows a space it finds there is ours.
ALTER TABLE happyview_space_handoffs ADD COLUMN import_started_at TEXT;
ALTER TABLE happyview_space_handoffs ADD COLUMN imported_at TEXT;
-- The writers the import named, as a JSON array of DIDs: a space found
-- there later is ours only if it lists the same ones.
ALTER TABLE happyview_space_handoffs ADD COLUMN writers_sent TEXT;
-- The creator's repo on their PDS isn't the one sent: the move waits for an
-- admin to finish or abandon it.
ALTER TABLE happyview_space_handoffs ADD COLUMN held_at TEXT;
-- The creator's app session the move runs with.
ALTER TABLE happyview_space_handoffs ADD COLUMN api_client_id TEXT;
ALTER TABLE happyview_space_handoffs ADD COLUMN dpop_key_id TEXT;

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

-- A space named by its creator's DID, as the forward middleware and the
-- move routes look it up.
CREATE INDEX IF NOT EXISTS idx_happyview_spaces_creator_address ON happyview_spaces (creator_did, type_nsid, skey);
