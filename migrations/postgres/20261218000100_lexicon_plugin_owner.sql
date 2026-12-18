-- The plugin that installed a lexicon whose source is 'plugin', and when it
-- stopped shipping it. A plugin's failed record script dead-letters with its id.
ALTER TABLE happyview_lexicons ADD COLUMN IF NOT EXISTS plugin_id TEXT;
ALTER TABLE happyview_lexicons ADD COLUMN IF NOT EXISTS plugin_dropped_at TEXT;
ALTER TABLE happyview_dead_letter_scripts ADD COLUMN IF NOT EXISTS plugin_id TEXT;
