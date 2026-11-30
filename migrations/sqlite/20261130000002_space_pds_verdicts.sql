-- Whether a PDS serves spaces, as the polyfill path needs to know it
-- (HAP-547): absent, present or unknown. Only a conclusive absent opens the
-- path, so an unreachable or ambiguous PDS is recorded as unknown. Kept apart
-- from happyview_space_pds_support, whose "unsupported" also covers a PDS
-- that couldn't be reached.
CREATE TABLE happyview_space_pds_verdicts (
    pds_endpoint TEXT PRIMARY KEY,
    verdict TEXT NOT NULL,
    checked_at TEXT NOT NULL
);
