-- A job that must not run twice at once carries a dedupe key: one pending,
-- running, pausing, paused or cancelling job per (job_type, dedupe_key). A
-- second enqueue while one is active inserts nothing. Jobs without a key are
-- unaffected. Existing rows have no key, so this adds no constraint on them.
ALTER TABLE happyview_jobs ADD COLUMN dedupe_key TEXT;

CREATE UNIQUE INDEX idx_happyview_jobs_active_dedupe
    ON happyview_jobs (job_type, dedupe_key)
    WHERE dedupe_key IS NOT NULL
      AND status IN ('pending', 'running', 'pausing', 'paused', 'cancelling');
