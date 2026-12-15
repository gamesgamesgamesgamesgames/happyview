-- Who an API client's rate budget is for. 'client': one budget for every call
-- made through the client. 'user': each signed-in user calling through it gets
-- a budget of that size of their own, and calls with no user share the
-- client's. Every existing client keeps 'client'.
ALTER TABLE happyview_api_clients ADD COLUMN rate_limit_scope TEXT NOT NULL DEFAULT 'client';
