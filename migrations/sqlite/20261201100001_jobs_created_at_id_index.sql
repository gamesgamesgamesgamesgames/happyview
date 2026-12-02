-- The jobs listing pages newest first by (created_at, id) (HAP-550).
CREATE INDEX IF NOT EXISTS idx_happyview_jobs_created_at_id ON happyview_jobs (created_at, id);
