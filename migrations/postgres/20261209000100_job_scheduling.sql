-- Scheduled jobs (HAP-187).
--
-- A job may carry a retry policy: when a run fails, it goes back to pending
-- with `not_before` pushed out by a backoff, until it has been retried
-- `max_retries` times. `retries` counts the retries so far; `error` keeps
-- the last failure. `backoff_ms` is the first delay, doubled for each retry
-- after it. A job with `max_retries = 0`, which every existing row is,
-- fails on its first failure as before.
--
-- `schedule_id` names the schedule that enqueued a job, if one did.
ALTER TABLE happyview_jobs ADD COLUMN max_retries INTEGER NOT NULL DEFAULT 0;
ALTER TABLE happyview_jobs ADD COLUMN retries INTEGER NOT NULL DEFAULT 0;
ALTER TABLE happyview_jobs ADD COLUMN backoff_ms BIGINT;
ALTER TABLE happyview_jobs ADD COLUMN schedule_id TEXT;

-- A recurring schedule enqueues a job of `job_type` with `input` each time
-- it comes due. Exactly one of `cron` (a five-field cron expression, in UTC)
-- and `interval_secs` is set.
--
-- `next_run_at` (epoch milliseconds) is when it next comes due. An instance
-- that finds it due moves it on with a compare-and-set on its old value, and
-- only the instance whose update lands enqueues, so instances sharing a
-- database enqueue each run once.
--
-- `missed` says what happens to a run that came due while no instance was
-- running: `run_once` enqueues one run for everything missed, `skip`
-- enqueues nothing until the next time it comes due.
CREATE TABLE happyview_job_schedules (
    id             TEXT PRIMARY KEY,
    job_type       TEXT NOT NULL,
    cron           TEXT,
    interval_secs  BIGINT,
    input          TEXT NOT NULL DEFAULT '{}',
    enabled        INTEGER NOT NULL DEFAULT 1,
    missed         TEXT NOT NULL DEFAULT 'run_once',
    max_retries    INTEGER NOT NULL DEFAULT 0,
    backoff_ms     BIGINT,
    next_run_at    BIGINT NOT NULL,
    last_job_id    TEXT,
    last_run_at    BIGINT,
    created_by     TEXT NOT NULL,
    created_at     TEXT NOT NULL,
    updated_at     TEXT NOT NULL
);

CREATE INDEX idx_happyview_job_schedules_due
    ON happyview_job_schedules (next_run_at)
    WHERE enabled = 1;
