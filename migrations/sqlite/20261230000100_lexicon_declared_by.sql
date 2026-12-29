-- The plugin whose network_lexicons declaration first tracked this network
-- row, so its record script for it stays a shipped one.
ALTER TABLE happyview_lexicons ADD COLUMN declared_by TEXT;
