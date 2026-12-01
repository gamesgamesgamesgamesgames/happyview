-- When the session's current grant was registered: set each time an app
-- registers a session after an OAuth sign-in, and left alone by token
-- refreshes. NULL for a session registered before this column existed.
-- Sensitive owner actions ask for a grant made moments ago.
ALTER TABLE happyview_dpop_sessions ADD COLUMN granted_at TEXT;
