-- HappyView's own copies of space blobs, for the repos it holds (HAP-541).
--
-- Proposal 0016 stores a space blob on the authoring repo's host. For a
-- polyfill repo that host is HappyView: the author's PDS receives the upload
-- but no record there references it, so it never serves it. uploadBlob keeps
-- a copy here, under the uploader's DID, and space records hold it through
-- happyview_space_blob_refs. A copy no record holds is swept after an hour.
--
-- Keyed by (did, cid) rather than by CID alone, unlike happyview_blobs: a
-- copy belongs to the repo that uploaded it, and is removed when that repo's
-- records stop referencing it. happyview_blobs never deletes, so the two
-- can't share a table.
--
-- created_at is TEXT written by now_rfc3339(), as in happyview_blobs, so it
-- compares as text.
CREATE TABLE happyview_space_blobs (
    did TEXT NOT NULL,
    cid TEXT NOT NULL,
    bytes BYTEA NOT NULL,
    mime_type TEXT NOT NULL,
    size BIGINT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (did, cid)
);

CREATE INDEX idx_space_blobs_created_at ON happyview_space_blobs (created_at);

-- Which blobs each space record references. Deleting a record, or the space
-- it is in, drops its rows by cascade, which is what lets the sweep find a
-- copy nothing holds any more.
CREATE TABLE happyview_space_blob_refs (
    record_uri TEXT NOT NULL REFERENCES happyview_space_records (uri) ON DELETE CASCADE,
    did TEXT NOT NULL,
    cid TEXT NOT NULL,
    PRIMARY KEY (record_uri, cid)
);

CREATE INDEX idx_space_blob_refs_did_cid ON happyview_space_blob_refs (did, cid);
