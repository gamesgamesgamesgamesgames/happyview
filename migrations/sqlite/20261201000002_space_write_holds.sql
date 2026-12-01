-- A short hold on one repo's writes, taken by a migration for its last
-- catch-up round: writes to the repo answer 503 with Retry-After until
-- `until_ms` (epoch milliseconds), or until the hand-off removes the row.
-- A hold whose migration died just runs out.
CREATE TABLE happyview_space_write_holds (
    space_id   TEXT NOT NULL,
    author_did TEXT NOT NULL,
    until_ms   INTEGER NOT NULL,
    PRIMARY KEY (space_id, author_did)
);
