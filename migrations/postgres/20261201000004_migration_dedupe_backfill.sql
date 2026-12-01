-- Migration jobs' dedupe keys join space_id and author_did with the unit
-- separator rather than a space.
UPDATE happyview_jobs SET dedupe_key = replace(dedupe_key, ' ', chr(31))
WHERE job_type = 'happyview.migrate-space-repo' AND dedupe_key IS NOT NULL;

-- Migration jobs from before dedupe keys existed get theirs: every finished
-- one, so the backoff after failed runs counts them, and, of the active ones,
-- the oldest per repo with none keyed yet (the others stay unkeyed, as before).
UPDATE happyview_jobs
SET dedupe_key = (input::json->>'space_id') || chr(31) || (input::json->>'author_did')
WHERE job_type = 'happyview.migrate-space-repo' AND dedupe_key IS NULL
  AND status NOT IN ('pending', 'running', 'pausing', 'paused', 'cancelling');

UPDATE happyview_jobs j
SET dedupe_key = k.key
FROM (
    SELECT DISTINCT ON (key) id, key
    FROM (
        SELECT id, created_at,
               (input::json->>'space_id') || chr(31) || (input::json->>'author_did') AS key
        FROM happyview_jobs
        WHERE job_type = 'happyview.migrate-space-repo' AND dedupe_key IS NULL
          AND status IN ('pending', 'running', 'pausing', 'paused', 'cancelling')
    ) t
    WHERE NOT EXISTS (
        SELECT 1 FROM happyview_jobs o
        WHERE o.job_type = 'happyview.migrate-space-repo' AND o.dedupe_key = t.key
          AND o.status IN ('pending', 'running', 'pausing', 'paused', 'cancelling')
    )
    ORDER BY key, created_at, id
) k
WHERE j.id = k.id;

-- The backoff reads a repo's finished migration jobs, newest first.
CREATE INDEX IF NOT EXISTS idx_happyview_jobs_dedupe_completed
    ON happyview_jobs (job_type, dedupe_key, completed_at);
