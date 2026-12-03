-- What a backfill's processed and total count, as its executor declared it
-- (NULL: repos), and whether that total is an estimate.
ALTER TABLE happyview_backfill_jobs ADD COLUMN progress_unit TEXT;
ALTER TABLE happyview_backfill_jobs ADD COLUMN total_is_estimate INTEGER NOT NULL DEFAULT 0;
