-- The client id this instance attests as when it syncs a space it handed to
-- another PDS. Pinned when the space is handed off, so checkAccess grants it
-- read even if PUBLIC_URL changes later.
ALTER TABLE happyview_space_delegations ADD COLUMN client_id TEXT;
