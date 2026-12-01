-- Whether an API client is rate limited at all (HAP-460). 1, every existing
-- client's value, limits it: by its own rate_limit_capacity and
-- rate_limit_refill_rate when both are set, and by the instance default
-- otherwise. 0 means no limit.
ALTER TABLE happyview_api_clients ADD COLUMN rate_limit_enabled INTEGER NOT NULL DEFAULT 1;
