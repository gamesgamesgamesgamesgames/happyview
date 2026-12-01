-- Whether an API client is rate limited at all (HAP-460). 1 limits it: by its
-- own rate_limit_capacity and rate_limit_refill_rate when both are set, and by
-- the instance default otherwise. 0 means no limit. Every existing client
-- gets 1, so it keeps the limit it has today, including one whose limit was
-- turned "off" in the dashboard before this column existed (that saved NULLs,
-- which meant the instance default).
ALTER TABLE happyview_api_clients ADD COLUMN rate_limit_enabled INTEGER NOT NULL DEFAULT 1;
