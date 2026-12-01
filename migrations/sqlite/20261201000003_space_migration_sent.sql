-- A job that must wait, such as a migration a PDS rate-limited, goes back to
-- pending with `not_before` (epoch milliseconds): no worker claims it
-- earlier. NULL for every other job.
ALTER TABLE happyview_jobs ADD COLUMN not_before INTEGER;

-- What migrations may have written to a user's PDS for one repo: a row per
-- record and CID. A version is listed before it is sent; once the PDS accepts
-- a write, the record's other versions are unlisted, and a delete unlists the
-- record. A retry compares the PDS against HappyView's copy, and deletes from
-- the PDS only records listed here, so it never removes a record HappyView
-- did not write. A failed or stopped migration reads it to find the copy it
-- left behind. The hand-off clears a repo's rows: the PDS copy is the repo.
CREATE TABLE happyview_space_migration_sent (
    space_id   TEXT NOT NULL REFERENCES happyview_spaces(id) ON DELETE CASCADE,
    author_did TEXT NOT NULL,
    collection TEXT NOT NULL,
    rkey       TEXT NOT NULL,
    cid        TEXT NOT NULL,
    PRIMARY KEY (space_id, author_did, collection, rkey, cid)
);
