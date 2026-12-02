-- Whether this instance still hosts a space whose DID it created.
-- 'hosted' as before; 'handing_off' while the space moves to another PDS
-- (this instance still hosts it, but takes no writes); 'delegated' once its
-- DID names the other PDS, which now hosts it, with this instance as its
-- managing app.
ALTER TABLE happyview_space_authorities ADD COLUMN hosting TEXT NOT NULL DEFAULT 'hosted';
