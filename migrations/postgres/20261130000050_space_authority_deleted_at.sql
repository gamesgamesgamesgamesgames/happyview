-- When the space a space DID was created for was deleted. deleteSpace keeps the
-- DID's row (creating that space again reuses its DID), so this tells a
-- deleted space from one never created: authorizeSpaceSync answers a verified
-- request for a deleted one with SpaceDeleted. Creating the space again
-- clears it.
ALTER TABLE happyview_space_authorities ADD COLUMN deleted_at TEXT;

-- Spaces deleted before this column existed: a DID whose genesis was
-- submitted and that names no space.
UPDATE happyview_space_authorities SET deleted_at = updated_at
WHERE plc_state IN ('published', 'local')
  AND NOT EXISTS (
    SELECT 1 FROM happyview_spaces s
    WHERE s.did = happyview_space_authorities.did
      AND s.type_nsid = happyview_space_authorities.space_type
      AND s.skey = happyview_space_authorities.skey
  );
