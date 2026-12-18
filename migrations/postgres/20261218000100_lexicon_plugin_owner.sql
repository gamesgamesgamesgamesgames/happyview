-- The plugin that installed a lexicon whose source is 'plugin'.
ALTER TABLE happyview_lexicons ADD COLUMN IF NOT EXISTS plugin_id TEXT;
