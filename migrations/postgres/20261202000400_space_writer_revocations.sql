-- Writers a handed-off space's new host must drop: a member who lost write
-- access here, queued in the same transaction as the change, and sent as
-- removeWriter to the space's host until it takes.
CREATE TABLE happyview_space_writer_revocations (
    space_id TEXT NOT NULL REFERENCES happyview_spaces(id) ON DELETE CASCADE,
    did TEXT NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    created_at TEXT NOT NULL,
    PRIMARY KEY (space_id, did)
);
