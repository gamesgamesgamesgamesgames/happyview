-- Whether an API client's users must consent, at their authorization server,
-- before it reaches the spaces HappyView holds for them while their PDS can't
-- grant space: scopes (HAP-547). 0 is an operator's own app, which counts as
-- consented, as the instance's own dashboard does; every existing client is
-- one. 1 is any other app, which needs the dev.happyview.polyfillSpaces
-- permission set granted.
ALTER TABLE happyview_api_clients ADD COLUMN require_space_consent INTEGER NOT NULL DEFAULT 0;
