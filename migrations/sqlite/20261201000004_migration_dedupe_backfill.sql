-- Migration jobs' dedupe keys join space_id and author_did with the unit
-- separator rather than a space.
UPDATE happyview_jobs SET dedupe_key = replace(dedupe_key, ' ', char(31))
WHERE job_type = 'happyview.migrate-space-repo' AND dedupe_key IS NOT NULL;

-- Migration jobs from before dedupe keys existed get theirs: every finished
-- one, so the backoff after failed runs counts them, and, of the active ones,
-- the oldest per repo with none keyed yet (the others stay unkeyed, as before).
UPDATE happyview_jobs
SET dedupe_key = json_extract(input, '$.space_id') || char(31) || json_extract(input, '$.author_did')
WHERE job_type = 'happyview.migrate-space-repo' AND dedupe_key IS NULL
  AND status NOT IN ('pending', 'running', 'pausing', 'paused', 'cancelling');

UPDATE happyview_jobs
SET dedupe_key = json_extract(input, '$.space_id') || char(31) || json_extract(input, '$.author_did')
WHERE job_type = 'happyview.migrate-space-repo' AND dedupe_key IS NULL
  AND status IN ('pending', 'running', 'pausing', 'paused', 'cancelling')
  AND id = (
      SELECT o.id FROM happyview_jobs o
      WHERE o.job_type = 'happyview.migrate-space-repo' AND o.dedupe_key IS NULL
        AND o.status IN ('pending', 'running', 'pausing', 'paused', 'cancelling')
        AND json_extract(o.input, '$.space_id') = json_extract(happyview_jobs.input, '$.space_id')
        AND json_extract(o.input, '$.author_did') = json_extract(happyview_jobs.input, '$.author_did')
      ORDER BY o.created_at, o.id LIMIT 1
  )
  AND NOT EXISTS (
      SELECT 1 FROM happyview_jobs k
      WHERE k.job_type = 'happyview.migrate-space-repo'
        AND k.dedupe_key = json_extract(happyview_jobs.input, '$.space_id') || char(31) || json_extract(happyview_jobs.input, '$.author_did')
        AND k.status IN ('pending', 'running', 'pausing', 'paused', 'cancelling')
  );

-- The backoff reads a repo's finished migration jobs, newest first.
CREATE INDEX IF NOT EXISTS idx_happyview_jobs_dedupe_completed
    ON happyview_jobs (job_type, dedupe_key, completed_at);
