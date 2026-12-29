-- A network update to a lexicon that installed plugins rely on, held until
-- they can use it or the operator decides, as JSON.
ALTER TABLE happyview_lexicons ADD COLUMN IF NOT EXISTS pending_update TEXT;
