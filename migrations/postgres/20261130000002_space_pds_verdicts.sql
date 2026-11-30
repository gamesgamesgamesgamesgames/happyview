-- Whether a PDS serves spaces, as the polyfill path needs to know it
-- (HAP-547): absent, present or unknown. Only a conclusive absent opens the
-- path, so an unreachable or ambiguous PDS is recorded as unknown. Kept apart
-- from happyview_space_pds_support, whose "unsupported" also covers a PDS
-- that couldn't be reached.
--
-- did is '' for what an anonymous probe found, which holds for everyone on
-- the PDS, and an account's DID for what that account was told signed in,
-- which holds for that account only.
--
-- checked_at is when the probe started, so a slower, older probe never
-- replaces a newer answer.
CREATE TABLE happyview_space_pds_verdicts (
    pds_endpoint TEXT NOT NULL,
    did TEXT NOT NULL DEFAULT '',
    verdict TEXT NOT NULL,
    checked_at TEXT NOT NULL,
    PRIMARY KEY (pds_endpoint, did)
);
