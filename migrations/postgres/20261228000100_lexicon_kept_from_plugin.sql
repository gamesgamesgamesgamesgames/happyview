-- The plugin a kept lexicon came from, and the registry publisher it was
-- installed from, so installing that plugin again takes the lexicon back.
ALTER TABLE happyview_lexicons ADD COLUMN IF NOT EXISTS kept_from_plugin TEXT;
ALTER TABLE happyview_lexicons ADD COLUMN IF NOT EXISTS kept_from_publisher TEXT;
