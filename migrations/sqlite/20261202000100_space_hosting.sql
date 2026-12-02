-- Where a space is hosted. 'hosted' as before; 'handing_off' while it moves
-- to another PDS (this instance still hosts it, but takes no writes);
-- 'delegated' once the other PDS hosts it, with this instance as its
-- managing app. Kept per space: a user DID can author many spaces, and each
-- moves on its own.
ALTER TABLE happyview_spaces ADD COLUMN hosting TEXT NOT NULL DEFAULT 'hosted';
