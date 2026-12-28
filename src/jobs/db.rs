use std::time::Duration;

use serde_json::Value;
use uuid::Uuid;

use crate::AppState;
use crate::db::{DatabaseBackend, adapt_sql, now_rfc3339};
use crate::error::AppError;

use super::Job;

const JOB_COLUMNS: &str = "id, job_type, status, input, progress, result, error, created_by, started_at, completed_at, created_at, CAST(inherit_auth AS INTEGER) AS inherit_auth, api_client_id, dpop_key_id, CAST(attempt AS BIGINT) AS attempt, CAST(retries AS BIGINT) AS retries, CAST(max_retries AS BIGINT) AS max_retries, not_before, schedule_id";

/// How long a claim holds a job without being renewed. A worker renews it
/// every [`RENEW_EVERY`] for as long as the job runs, so only a worker that
/// stopped (its process died, or it hangs) lets it run out.
pub const LEASE: Duration = Duration::from_secs(60);
/// How often a running job's worker renews its lease.
pub const RENEW_EVERY: Duration = Duration::from_secs(20);
/// How many times a job may lose its worker before it is failed rather than
/// queued again: a job that takes its process down with it would otherwise
/// do so forever. Counted in `lost_leases`, not `attempt`: a job paused and
/// resumed is claimed again without having lost anything.
pub const MAX_LOST_LEASES: i64 = 3;

/// The claim a worker holds on a job: who it is, and which run of the job
/// this is. Writes a worker makes about a job's outcome are fenced on both,
/// so a worker whose lease ran out, and whose job was queued again or
/// claimed by another worker, changes nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lease {
    pub owner: String,
    pub attempt: i64,
}

/// Milliseconds since the epoch: the unit of `lease_until`. Not an RFC 3339
/// string, whose fractional seconds vary in width and so do not sort.
fn now_millis() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn lease_until() -> i64 {
    now_millis() + LEASE.as_millis() as i64
}

/// A row of [`JOB_COLUMNS`]. A struct rather than a tuple: sqlx reads tuples
/// of at most 16 columns.
#[derive(sqlx::FromRow)]
struct JobRow {
    id: String,
    job_type: String,
    status: String,
    input: String,
    progress: String,
    result: Option<String>,
    error: Option<String>,
    created_by: String,
    started_at: Option<String>,
    completed_at: Option<String>,
    created_at: String,
    inherit_auth: i64,
    api_client_id: Option<String>,
    dpop_key_id: Option<String>,
    attempt: i64,
    retries: i64,
    max_retries: i64,
    not_before: Option<i64>,
    schedule_id: Option<String>,
}

fn row_to_job(row: JobRow) -> Job {
    Job {
        id: row.id,
        job_type: row.job_type,
        status: row.status,
        input: serde_json::from_str(&row.input).unwrap_or(Value::Null),
        progress: serde_json::from_str(&row.progress).unwrap_or(Value::Null),
        result: row.result.and_then(|r| serde_json::from_str(&r).ok()),
        error: row.error,
        created_by: row.created_by,
        started_at: row.started_at,
        completed_at: row.completed_at,
        created_at: row.created_at,
        inherit_auth: row.inherit_auth != 0,
        api_client_id: row.api_client_id,
        dpop_key_id: row.dpop_key_id,
        attempt: row.attempt,
        retries: row.retries,
        max_retries: row.max_retries,
        not_before: row.not_before,
        schedule_id: row.schedule_id,
    }
}

/// How a job is retried when a run fails: up to `max_retries` more runs, the
/// first [`backoff_ms`](Self::backoff_ms) after the failure and each later
/// one twice as long after its failure as the last, capped at
/// [`MAX_BACKOFF_MS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    pub max_retries: i64,
    pub backoff_ms: i64,
}

/// The most retries a job may ask for.
pub const MAX_RETRIES: i64 = 25;
/// The first retry's delay when a policy names none.
pub const DEFAULT_BACKOFF_MS: i64 = 30_000;
/// The longest any one retry waits.
pub const MAX_BACKOFF_MS: i64 = 6 * 60 * 60 * 1000;

impl RetryPolicy {
    /// A policy for `max_retries` retries starting at `backoff_ms`, or
    /// `None` for no retries. Refuses negative or out-of-range values.
    pub fn new(max_retries: i64, backoff_ms: Option<i64>) -> Result<Option<Self>, String> {
        if !(0..=MAX_RETRIES).contains(&max_retries) {
            return Err(format!("max_retries must be between 0 and {MAX_RETRIES}"));
        }
        let backoff_ms = backoff_ms.unwrap_or(DEFAULT_BACKOFF_MS);
        if !(1_000..=MAX_BACKOFF_MS).contains(&backoff_ms) {
            return Err(format!(
                "backoff_ms must be between 1000 and {MAX_BACKOFF_MS}"
            ));
        }
        Ok((max_retries > 0).then_some(Self {
            max_retries,
            backoff_ms,
        }))
    }

    /// How long to wait before retry number `retry` (1 for the first).
    pub fn delay_ms(backoff_ms: i64, retry: i64) -> i64 {
        let doublings = (retry - 1).clamp(0, 30) as u32;
        backoff_ms
            .saturating_mul(1_i64 << doublings)
            .min(MAX_BACKOFF_MS)
    }
}

/// When and how a new job runs, beyond what every job has.
#[derive(Debug, Clone, Copy, Default)]
pub struct JobOptions<'a> {
    /// Not claimed before this time (epoch milliseconds).
    pub not_before_ms: Option<i64>,
    pub retry: Option<RetryPolicy>,
    /// The schedule that enqueued it.
    pub schedule_id: Option<&'a str>,
}

/// [`create_job_once`] with [`JobOptions`]. The options are written in the
/// same insert, so a run that's due at once can't be claimed without them.
pub async fn create_job_once_with(
    state: &AppState,
    job_type: &str,
    dedupe_key: &str,
    input: &Value,
    created_by: &str,
    options: JobOptions<'_>,
) -> Result<CreatedOnce, AppError> {
    let input_str = serde_json::to_string(input)
        .map_err(|e| AppError::Internal(format!("failed to serialize job input: {e}")))?;
    let insert = adapt_sql(
        "INSERT INTO happyview_jobs (id, job_type, status, input, created_by, created_at, inherit_auth, dedupe_key, not_before, max_retries, backoff_ms, schedule_id) \
         VALUES (?, ?, 'pending', ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT DO NOTHING",
        state.db_backend,
    );
    let active = adapt_sql(
        "SELECT id FROM happyview_jobs WHERE job_type = ? AND dedupe_key = ? \
         AND status IN ('pending', 'running', 'pausing', 'paused', 'cancelling')",
        state.db_backend,
    );
    for _ in 0..3 {
        let id = Uuid::new_v4().to_string();
        let inserted = crate::db::query(&insert)
            .bind(&id)
            .bind(job_type)
            .bind(&input_str)
            .bind(created_by)
            .bind(now_rfc3339())
            .bind(false)
            .bind(dedupe_key)
            .bind(options.not_before_ms)
            .bind(options.retry.map_or(0, |r| r.max_retries))
            .bind(options.retry.map(|r| r.backoff_ms))
            .bind(options.schedule_id)
            .execute(&state.db)
            .await
            .map_err(|e| AppError::Internal(format!("failed to create job: {e}")))?
            .rows_affected();
        if inserted == 1 {
            return Ok(CreatedOnce::Created(id));
        }
        let existing: Option<(String,)> = crate::db::query_as(&active)
            .bind(job_type)
            .bind(dedupe_key)
            .fetch_optional(&state.db)
            .await
            .map_err(|e| AppError::Internal(format!("failed to read active job: {e}")))?;
        if let Some((id,)) = existing {
            return Ok(CreatedOnce::AlreadyActive(id));
        }
    }
    Err(AppError::Internal(format!(
        "could not create or find an active {job_type} job for {dedupe_key}"
    )))
}

pub async fn create_job(
    state: &AppState,
    job_type: &str,
    input: &Value,
    created_by: &str,
    inherit_auth: bool,
    api_client_id: Option<&str>,
    dpop_key_id: Option<&str>,
) -> Result<String, AppError> {
    create_job_with(
        state,
        job_type,
        input,
        created_by,
        inherit_auth,
        api_client_id,
        dpop_key_id,
        JobOptions::default(),
    )
    .await
}

/// [`create_job`], delayed or with a retry policy: see [`JobOptions`].
#[allow(clippy::too_many_arguments)]
pub async fn create_job_with(
    state: &AppState,
    job_type: &str,
    input: &Value,
    created_by: &str,
    inherit_auth: bool,
    api_client_id: Option<&str>,
    dpop_key_id: Option<&str>,
    options: JobOptions<'_>,
) -> Result<String, AppError> {
    // A job that inherits auth runs with its creator's stored session. A
    // management ticket authenticates a user without one of their own, so
    // nothing handling a ticket request may create such a job.
    if inherit_auth && let Some(ticket) = crate::auth::ticket::current() {
        tracing::error!(
            job_type,
            ticket_jti = %ticket.ticket_jti,
            "refused to create a job inheriting auth during a management-ticket request"
        );
        return Err(AppError::Forbidden(
            "a management ticket cannot create a job that acts with a stored session".into(),
        ));
    }
    let id = Uuid::new_v4().to_string();
    let now = now_rfc3339();
    let input_str = serde_json::to_string(input)
        .map_err(|e| AppError::Internal(format!("failed to serialize job input: {e}")))?;

    let sql = adapt_sql(
        "INSERT INTO happyview_jobs (id, job_type, status, input, created_by, created_at, inherit_auth, api_client_id, dpop_key_id, not_before, max_retries, backoff_ms, schedule_id) VALUES (?, ?, 'pending', ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        state.db_backend,
    );
    crate::db::query(&sql)
        .bind(&id)
        .bind(job_type)
        .bind(&input_str)
        .bind(created_by)
        .bind(&now)
        .bind(inherit_auth)
        .bind(api_client_id)
        .bind(dpop_key_id)
        .bind(options.not_before_ms)
        .bind(options.retry.map_or(0, |r| r.max_retries))
        .bind(options.retry.map(|r| r.backoff_ms))
        .bind(options.schedule_id)
        .execute(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to create job: {e}")))?;

    Ok(id)
}

/// What [`create_job_once`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreatedOnce {
    /// A new pending job, with its id.
    Created(String),
    /// A job with the same type and key was already pending, running,
    /// pausing, paused or cancelling, so none was created. Carries its id.
    AlreadyActive(String),
}

/// Create a job unless one with the same `job_type` and `dedupe_key` is
/// active (pending, running, pausing, paused or cancelling).
///
/// The guard is a unique partial index, so two instances enqueueing at once
/// still create one job. The insert is `ON CONFLICT DO NOTHING`; when it
/// inserts nothing, the active job's id is read back. If that job finished
/// in between, the insert is tried again.
pub async fn create_job_once(
    state: &AppState,
    job_type: &str,
    dedupe_key: &str,
    input: &Value,
    created_by: &str,
    api_client_id: Option<&str>,
    dpop_key_id: Option<&str>,
) -> Result<CreatedOnce, AppError> {
    let input_str = serde_json::to_string(input)
        .map_err(|e| AppError::Internal(format!("failed to serialize job input: {e}")))?;
    let insert = adapt_sql(
        "INSERT INTO happyview_jobs (id, job_type, status, input, created_by, created_at, inherit_auth, api_client_id, dpop_key_id, dedupe_key) \
         VALUES (?, ?, 'pending', ?, ?, ?, ?, ?, ?, ?) ON CONFLICT DO NOTHING",
        state.db_backend,
    );
    let active = adapt_sql(
        "SELECT id FROM happyview_jobs WHERE job_type = ? AND dedupe_key = ? \
         AND status IN ('pending', 'running', 'pausing', 'paused', 'cancelling')",
        state.db_backend,
    );

    for _ in 0..3 {
        let id = Uuid::new_v4().to_string();
        let inserted = crate::db::query(&insert)
            .bind(&id)
            .bind(job_type)
            .bind(&input_str)
            .bind(created_by)
            .bind(now_rfc3339())
            .bind(false)
            .bind(api_client_id)
            .bind(dpop_key_id)
            .bind(dedupe_key)
            .execute(&state.db)
            .await
            .map_err(|e| AppError::Internal(format!("failed to create job: {e}")))?
            .rows_affected();
        if inserted == 1 {
            return Ok(CreatedOnce::Created(id));
        }
        let existing: Option<(String,)> = crate::db::query_as(&active)
            .bind(job_type)
            .bind(dedupe_key)
            .fetch_optional(&state.db)
            .await
            .map_err(|e| AppError::Internal(format!("failed to read active job: {e}")))?;
        if let Some((id,)) = existing {
            return Ok(CreatedOnce::AlreadyActive(id));
        }
    }
    Err(AppError::Internal(format!(
        "could not create or find an active {job_type} job for {dedupe_key}"
    )))
}

pub async fn get_job(state: &AppState, id: &str) -> Result<Option<Job>, AppError> {
    let sql = adapt_sql(
        &format!("SELECT {JOB_COLUMNS} FROM happyview_jobs WHERE id = ?"),
        state.db_backend,
    );
    let row: Option<JobRow> = crate::db::query_as(&sql)
        .bind(id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to fetch job: {e}")))?;

    Ok(row.map(row_to_job))
}

/// Jobs across every user, newest first. Every value is a bound parameter:
/// the `IN` list's placeholders are built from `statuses.len()`, never from
/// the values themselves.
pub async fn list_jobs_any(
    state: &AppState,
    statuses: &[String],
    job_type: Option<&str>,
    limit: u32,
) -> Result<Vec<Job>, AppError> {
    let mut sql = format!("SELECT {JOB_COLUMNS} FROM happyview_jobs WHERE 1 = 1");
    if !statuses.is_empty() {
        let placeholders = vec!["?"; statuses.len()].join(", ");
        sql.push_str(&format!(" AND status IN ({placeholders})"));
    }
    if job_type.is_some() {
        sql.push_str(" AND job_type = ?");
    }
    sql.push_str(" ORDER BY created_at DESC, id DESC LIMIT ?");

    let sql = adapt_sql(&sql, state.db_backend);
    let mut query = crate::db::query_as::<JobRow>(&sql);
    for status in statuses {
        query = query.bind(status.as_str());
    }
    if let Some(job_type) = job_type {
        query = query.bind(job_type);
    }
    let rows: Vec<JobRow> = query
        .bind(i64::from(limit))
        .fetch_all(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to list jobs: {e}")))?;

    Ok(rows.into_iter().map(row_to_job).collect())
}

/// Separates a job's `created_at` from its id in a `list_jobs` cursor: a
/// character neither one contains. The cursor as a whole still needs
/// URL-encoding, since a timestamp's `+00:00` offset has a `+` in it.
const CURSOR_SEPARATOR: char = '~';

/// A `list_jobs` cursor: the last job's `created_at` and id. A cursor with no
/// id is the timestamp-only form older versions issued, still accepted.
pub fn parse_jobs_cursor(cursor: &str) -> (&str, Option<&str>) {
    match cursor.split_once(CURSOR_SEPARATOR) {
        Some((created_at, id)) => (created_at, Some(id)),
        None => (cursor, None),
    }
}

/// Jobs newest first, optionally of one status: [`list_jobs_filtered`]
/// with nothing else asked.
#[cfg(test)]
async fn list_jobs(
    state: &AppState,
    status_filter: Option<&str>,
    limit: i64,
    cursor: Option<&str>,
) -> Result<(Vec<Job>, Option<String>), AppError> {
    let filter = JobListFilter {
        status: status_filter,
        ..Default::default()
    };
    list_jobs_filtered(state, &filter, limit, cursor).await
}

/// What an admin listing of jobs narrows to.
#[derive(Clone, Copy, Debug, Default)]
pub struct JobListFilter<'a> {
    pub status: Option<&'a str>,
    pub job_type: Option<&'a str>,
    /// Matched, ignoring case, against the id, the job type, the error, the
    /// collection a job's input names, and a merged backfill's collection.
    pub q: Option<&'a str>,
    /// Oldest first, instead of newest.
    pub oldest_first: bool,
}

/// `q` as a `LIKE` pattern with its own `%`, `_` and `\` taken literally.
fn like_pattern(q: &str) -> String {
    let escaped = q
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    format!("%{escaped}%")
}

/// Jobs newest first (or oldest, by `filter`), a page at a time, narrowed by
/// `filter`. The cursor names the last job a page returned by
/// `(created_at, id)`, so jobs created in the same instant are neither
/// skipped nor repeated across a page boundary.
pub async fn list_jobs_filtered(
    state: &AppState,
    filter: &JobListFilter<'_>,
    limit: i64,
    cursor: Option<&str>,
) -> Result<(Vec<Job>, Option<String>), AppError> {
    let cursor = cursor.map(parse_jobs_cursor);
    let (beyond, dir) = if filter.oldest_first {
        (">", "ASC")
    } else {
        ("<", "DESC")
    };

    let mut sql = format!("SELECT {JOB_COLUMNS} FROM happyview_jobs WHERE 1 = 1");
    if filter.status.is_some() {
        sql.push_str(" AND status = ?");
    }
    if filter.job_type.is_some() {
        sql.push_str(" AND job_type = ?");
    }
    if filter.q.is_some() {
        let collection = match state.db_backend {
            DatabaseBackend::Sqlite => {
                "CASE WHEN json_valid(input) THEN json_extract(input, '$.collection') END"
            }
            DatabaseBackend::Postgres => "(input::jsonb ->> 'collection')",
        };
        sql.push_str(&format!(
            " AND (LOWER(id) LIKE LOWER(?) ESCAPE '\\' OR LOWER(job_type) LIKE LOWER(?) ESCAPE '\\' \
             OR LOWER(COALESCE(error, '')) LIKE LOWER(?) ESCAPE '\\' \
             OR LOWER(COALESCE(CAST({collection} AS TEXT), '')) LIKE LOWER(?) ESCAPE '\\')"
        ));
    }
    match cursor {
        Some((_, Some(_))) => sql.push_str(&format!(
            " AND (created_at {beyond} ? OR (created_at = ? AND id {beyond} ?))"
        )),
        Some((_, None)) => sql.push_str(&format!(" AND created_at {beyond} ?")),
        None => {}
    }
    sql.push_str(&format!(" ORDER BY created_at {dir}, id {dir} LIMIT ?"));
    let sql = adapt_sql(&sql, state.db_backend);

    let mut query = crate::db::query_as::<JobRow>(&sql);
    if let Some(status) = filter.status {
        query = query.bind(status);
    }
    if let Some(job_type) = filter.job_type {
        query = query.bind(job_type);
    }
    if let Some(q) = filter.q {
        let pattern = like_pattern(q);
        query = query
            .bind(pattern.clone())
            .bind(pattern.clone())
            .bind(pattern.clone())
            .bind(pattern);
    }
    match cursor {
        Some((created_at, Some(id))) => {
            query = query.bind(created_at).bind(created_at).bind(id);
        }
        Some((created_at, None)) => query = query.bind(created_at),
        None => {}
    }
    query = query.bind(limit + 1);

    let rows = query
        .fetch_all(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to list jobs: {e}")))?;

    let has_more = rows.len() as i64 > limit;
    let jobs: Vec<Job> = rows
        .into_iter()
        .take(limit as usize)
        .map(row_to_job)
        .collect();

    let next_cursor = if has_more {
        jobs.last().map(|j| jobs_cursor(&j.created_at, &j.id))
    } else {
        None
    };

    Ok((jobs, next_cursor))
}

/// The cursor naming a job at `created_at` with `id`.
pub fn jobs_cursor(created_at: &str, id: &str) -> String {
    format!("{created_at}{CURSOR_SEPARATOR}{id}")
}

/// Store a running job's progress, while its run still holds the job's
/// lease: a run whose lease was lost, and whose job was queued again or
/// claimed elsewhere (or by another worker here), writes nothing, and the
/// loss is recorded so the run stops. Outside a job's run there is no lease
/// to write under, and nothing is written.
pub async fn update_progress(state: &AppState, id: &str, progress: &Value) -> Result<(), AppError> {
    let progress_str = serde_json::to_string(progress)
        .map_err(|e| AppError::Internal(format!("failed to serialize progress: {e}")))?;
    let Some(held) = super::held::current(id) else {
        tracing::warn!(job_id = %id, "job progress written outside the job's run; ignored");
        return Ok(());
    };
    if held.is_lost() {
        return Ok(());
    }
    let sql = adapt_sql(
        "UPDATE happyview_jobs SET progress = ? \
          WHERE id = ? AND claimed_by = ? AND attempt = ? \
            AND status IN ('running', 'cancelling', 'pausing') \
          RETURNING job_type",
        state.db_backend,
    );
    let written: Option<(String,)> = crate::db::query_as(&sql)
        .bind(&progress_str)
        .bind(id)
        .bind(&held.lease.owner)
        .bind(held.lease.attempt)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to update job progress: {e}")))?;
    match written {
        None => held.mark_lost(),
        // What the job list's rate and ETA are reckoned from, read the way
        // the job's summary reads its progress.
        Some((job_type,)) => {
            if let Some((processed, total)) = super::progress::counts(&job_type, progress) {
                state.metrics.native_job_progress(id, processed, total);
            }
        }
    }
    Ok(())
}

/// Whether a running job should stop: it was asked to pause or cancel, or
/// (asked from the job's run) the run's lease was lost to another claim,
/// which answers `"lost"`. Same cooperative pattern as the backfill system.
pub async fn should_stop(state: &AppState, id: &str) -> Option<&'static str> {
    let held = super::held::current(id);
    if held.as_ref().is_some_and(super::held::Held::is_lost) {
        return Some("lost");
    }
    let sql = adapt_sql(
        "SELECT status, claimed_by, CAST(attempt AS BIGINT) FROM happyview_jobs WHERE id = ?",
        state.db_backend,
    );
    let row = crate::db::query_as::<(String, Option<String>, i64)>(&sql)
        .bind(id)
        .fetch_optional(&state.db)
        .await
        .ok()
        .flatten();
    if let (Some(held), Some((_, owner, attempt))) = (&held, &row)
        && (owner.as_deref() != Some(held.lease.owner.as_str()) || *attempt != held.lease.attempt)
    {
        held.mark_lost();
        return Some("lost");
    }
    match row.as_ref().map(|(status, ..)| status.as_str()) {
        Some("cancelling") => Some("cancelling"),
        Some("pausing") => Some("pausing"),
        _ => None,
    }
}

/// Move job `id` from status `from` to `to`, only if it is still in `from`:
/// for an operator's request read against one status and written later,
/// which must not land on a job that moved on meanwhile (a pause landing on
/// a just-completed job would have recovery settle it as paused, and a
/// resume run it again). `false` when the job had moved on.
pub async fn change_status(
    state: &AppState,
    id: &str,
    from: &str,
    to: &str,
) -> Result<bool, AppError> {
    let completed = if matches!(to, "completed" | "failed" | "cancelled") {
        ", completed_at = ?"
    } else {
        ""
    };
    let sql = adapt_sql(
        &format!("UPDATE happyview_jobs SET status = ?{completed} WHERE id = ? AND status = ?"),
        state.db_backend,
    );
    let mut query = crate::db::query(&sql).bind(to);
    if !completed.is_empty() {
        query = query.bind(now_rfc3339());
    }
    let changed = query
        .bind(id)
        .bind(from)
        .execute(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to update job status: {e}")))?;
    Ok(changed.rows_affected() > 0)
}

/// What [`retry_failed_job`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Retried {
    Queued,
    /// The job was no longer failed.
    MovedOn,
    /// A job with the same type and dedupe key is active, so the failed one
    /// stays failed. Carries its id.
    AlreadyActive(String),
}

/// Queue failed job `id` again with its input and progress, as a fresh run
/// under its retry policy. `attempt` keeps counting, so a lease from an
/// earlier run still can't write to it.
pub async fn retry_failed_job(state: &AppState, id: &str) -> Result<Retried, AppError> {
    let sql = adapt_sql(
        "UPDATE happyview_jobs SET status = 'pending', error = NULL, result = NULL, \
                started_at = NULL, completed_at = NULL, not_before = NULL, retries = 0, \
                lost_leases = 0, claimed_by = NULL, lease_until = NULL \
          WHERE id = ? AND status = 'failed' AND NOT EXISTS ( \
                SELECT 1 FROM happyview_jobs other \
                 WHERE other.job_type = happyview_jobs.job_type \
                   AND other.dedupe_key = happyview_jobs.dedupe_key \
                   AND other.status IN ('pending', 'running', 'pausing', 'paused', 'cancelling'))",
        state.db_backend,
    );
    match crate::db::query(&sql).bind(id).execute(&state.db).await {
        Ok(done) if done.rows_affected() > 0 => return Ok(Retried::Queued),
        Ok(_) => {}
        Err(e)
            if e.as_database_error()
                .is_some_and(|d| d.is_unique_violation()) => {}
        Err(e) => return Err(AppError::Internal(format!("failed to retry job: {e}"))),
    }
    let active = adapt_sql(
        "SELECT other.id FROM happyview_jobs other \
           JOIN happyview_jobs failed ON failed.job_type = other.job_type \
                                     AND failed.dedupe_key = other.dedupe_key \
          WHERE failed.id = ? AND failed.status = 'failed' \
            AND other.status IN ('pending', 'running', 'pausing', 'paused', 'cancelling')",
        state.db_backend,
    );
    let existing: Option<(String,)> = crate::db::query_as(&active)
        .bind(id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to read active job: {e}")))?;
    Ok(existing.map_or(Retried::MovedOn, |(other,)| Retried::AlreadyActive(other)))
}

/// Settle every job whose worker's lease ran out: its worker stopped, by a
/// restart, a crash or a hang. A `cancelling` or `pausing` job is finalised
/// as its request asked. A `running` one is queued again, unless it has now
/// lost its worker [`MAX_LOST_LEASES`] times, when it fails.
///
/// A job with a live lease is left alone whoever holds it, so an instance
/// starting up beside another no longer queues the other's running jobs
/// again. A row with no lease at all was claimed before leases existed, and
/// reads as expired. Returns how many jobs it settled.
pub async fn recover_expired_jobs(state: &AppState) -> Result<u64, AppError> {
    let now = now_millis();
    let at = now_rfc3339();
    let expired = "(lease_until IS NULL OR lease_until < ?)";
    let failure = format!(
        "the job's worker stopped {MAX_LOST_LEASES} times before it finished; it is not run again"
    );
    let mut settled = 0;
    let statements: [(String, Vec<Bind>); 4] = [
        (
            format!(
                "UPDATE happyview_jobs SET status = 'cancelled', completed_at = ?, claimed_by = NULL, lease_until = NULL \
                  WHERE status = 'cancelling' AND {expired}"
            ),
            vec![Bind::Text(at.clone()), Bind::Int(now)],
        ),
        (
            format!(
                "UPDATE happyview_jobs SET status = 'paused', claimed_by = NULL, lease_until = NULL \
                  WHERE status = 'pausing' AND {expired}"
            ),
            vec![Bind::Int(now)],
        ),
        (
            format!(
                "UPDATE happyview_jobs SET status = 'failed', error = ?, completed_at = ?, \
                        lost_leases = lost_leases + 1, claimed_by = NULL, lease_until = NULL \
                  WHERE status = 'running' AND {expired} AND lost_leases + 1 >= ?"
            ),
            vec![
                Bind::Text(failure),
                Bind::Text(at.clone()),
                Bind::Int(now),
                Bind::Int(MAX_LOST_LEASES),
            ],
        ),
        (
            format!(
                "UPDATE happyview_jobs SET status = 'pending', lost_leases = lost_leases + 1, \
                        claimed_by = NULL, lease_until = NULL \
                  WHERE status = 'running' AND {expired}"
            ),
            vec![Bind::Int(now)],
        ),
    ];
    for (sql, binds) in statements {
        let sql = adapt_sql(&sql, state.db_backend);
        let mut query = crate::db::query(&sql);
        for bind in binds {
            query = match bind {
                Bind::Text(text) => query.bind(text),
                Bind::Int(int) => query.bind(int),
            };
        }
        settled += query
            .execute(&state.db)
            .await
            .map_err(|e| AppError::Internal(format!("failed to recover jobs: {e}")))?
            .rows_affected();
    }
    Ok(settled)
}

enum Bind {
    Text(String),
    Int(i64),
}

/// Pick the next pending job and atomically set it to running, held by
/// `owner` under a fresh lease. The job's `attempt` counts this run.
pub async fn claim_next_job(state: &AppState, owner: &str) -> Result<Option<Job>, AppError> {
    let now = now_rfc3339();
    let set = "status = 'running', started_at = ?, attempt = attempt + 1, claimed_by = ?, lease_until = ?";

    let sql = match state.db_backend {
        DatabaseBackend::Postgres => adapt_sql(
            &format!(
                "UPDATE happyview_jobs SET {set} WHERE id = (SELECT id FROM happyview_jobs WHERE status = 'pending' AND (not_before IS NULL OR not_before <= ?) ORDER BY created_at ASC LIMIT 1 FOR UPDATE SKIP LOCKED) RETURNING {JOB_COLUMNS}"
            ),
            state.db_backend,
        ),
        DatabaseBackend::Sqlite => adapt_sql(
            &format!(
                "UPDATE happyview_jobs SET {set} WHERE id = (SELECT id FROM happyview_jobs WHERE status = 'pending' AND (not_before IS NULL OR not_before <= ?) ORDER BY created_at ASC LIMIT 1) AND status = 'pending' RETURNING {JOB_COLUMNS}"
            ),
            state.db_backend,
        ),
    };

    let row: Option<JobRow> = crate::db::query_as(&sql)
        .bind(&now)
        .bind(owner)
        .bind(lease_until())
        .bind(now_millis())
        .fetch_optional(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to claim job: {e}")))?;

    Ok(row.map(row_to_job))
}

/// Claim pending job `id` itself, as [`claim_next_job`] claims the next one:
/// for a job run where it was created rather than by a worker.
pub async fn hold_job(state: &AppState, id: &str, owner: &str) -> Result<Option<Job>, AppError> {
    let sql = adapt_sql(
        &format!(
            "UPDATE happyview_jobs SET status = 'running', started_at = ?, attempt = attempt + 1, claimed_by = ?, lease_until = ? \
              WHERE id = ? AND status = 'pending' RETURNING {JOB_COLUMNS}"
        ),
        state.db_backend,
    );
    let row: Option<JobRow> = crate::db::query_as(&sql)
        .bind(now_rfc3339())
        .bind(owner)
        .bind(lease_until())
        .bind(id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to hold job: {e}")))?;
    Ok(row.map(row_to_job))
}

/// Extend `lease` on job `id`. `false` when it is no longer held: the job was
/// recovered, or claimed again under another lease, after this one ran out.
pub async fn renew_lease(state: &AppState, id: &str, lease: &Lease) -> Result<bool, AppError> {
    let sql = adapt_sql(
        "UPDATE happyview_jobs SET lease_until = ? \
          WHERE id = ? AND claimed_by = ? AND attempt = ? \
            AND status IN ('running', 'cancelling', 'pausing')",
        state.db_backend,
    );
    let renewed = crate::db::query(&sql)
        .bind(lease_until())
        .bind(id)
        .bind(&lease.owner)
        .bind(lease.attempt)
        .execute(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to renew job lease: {e}")))?;
    Ok(renewed.rows_affected() > 0)
}

/// How a worker leaves a job.
#[derive(Clone, Copy)]
pub enum Finish<'a> {
    Completed(&'a Value),
    Failed(&'a str),
    Paused,
    Cancelled,
    /// Back to pending, not to be claimed before `not_before_ms` (epoch
    /// milliseconds), with `progress` recorded. Not a lost lease, so it does
    /// not count toward [`MAX_LOST_LEASES`].
    RetryAt {
        not_before_ms: i64,
        progress: &'a Value,
    },
    /// A failed run of a job with retries left: back to pending, not to be
    /// claimed before `not_before_ms`, with `error` kept and its `retries`
    /// counted.
    RetryAfterFailure {
        not_before_ms: i64,
        error: &'a str,
    },
}

/// When failed job `id` should run again under its retry policy, or `None`
/// when it has no retries left (or none at all).
pub async fn next_retry_at(state: &AppState, id: &str, now_ms: i64) -> Option<i64> {
    let sql = adapt_sql(
        "SELECT CAST(retries AS BIGINT), CAST(max_retries AS BIGINT), backoff_ms FROM happyview_jobs WHERE id = ?",
        state.db_backend,
    );
    let row: Option<(i64, i64, Option<i64>)> = match crate::db::query_as(&sql)
        .bind(id)
        .fetch_optional(&state.db)
        .await
    {
        Ok(row) => row,
        Err(e) => {
            tracing::warn!(job_id = %id, error = %e, "failed to read a job's retry policy; failing it");
            return None;
        }
    };
    let (retries, max_retries, backoff_ms) = row?;
    if retries >= max_retries {
        return None;
    }
    let delay = RetryPolicy::delay_ms(backoff_ms.unwrap_or(DEFAULT_BACKOFF_MS), retries + 1);
    Some(now_ms + delay)
}

/// Record how job `id` ended and release its lease, only while `lease` is
/// still this worker's and the job still running: otherwise it changes
/// nothing, and says so with `false`.
pub async fn finish(
    state: &AppState,
    id: &str,
    lease: &Lease,
    finish: Finish<'_>,
) -> Result<bool, AppError> {
    let now = now_rfc3339();
    let to_json = |v: &Value| {
        serde_json::to_string(v)
            .map_err(|e| AppError::Internal(format!("failed to serialize result: {e}")))
    };
    let (set, binds): (&str, Vec<Bind>) = match finish {
        Finish::Completed(result) => (
            "status = 'completed', result = ?, completed_at = ?",
            vec![Bind::Text(to_json(result)?), Bind::Text(now)],
        ),
        Finish::Failed(error) => (
            "status = 'failed', error = ?, completed_at = ?",
            vec![Bind::Text(error.to_string()), Bind::Text(now)],
        ),
        Finish::Cancelled => (
            "status = 'cancelled', completed_at = ?",
            vec![Bind::Text(now)],
        ),
        Finish::Paused => ("status = 'paused'", vec![]),
        Finish::RetryAt {
            not_before_ms,
            progress,
        } => (
            "status = 'pending', not_before = ?, progress = ?, claimed_by = NULL",
            vec![Bind::Int(not_before_ms), Bind::Text(to_json(progress)?)],
        ),
        Finish::RetryAfterFailure {
            not_before_ms,
            error,
        } => (
            "status = 'pending', not_before = ?, error = ?, retries = retries + 1, claimed_by = NULL",
            vec![Bind::Int(not_before_ms), Bind::Text(error.to_string())],
        ),
    };
    // A deferral lands only on a job still running: a pause or cancel asked
    // since the run last looked is left for recovery to settle as asked,
    // rather than overwritten with pending.
    let still = if matches!(
        finish,
        Finish::RetryAt { .. } | Finish::RetryAfterFailure { .. }
    ) {
        "status = 'running'"
    } else {
        "status IN ('running', 'cancelling', 'pausing')"
    };
    let sql = adapt_sql(
        &format!(
            "UPDATE happyview_jobs SET {set}, lease_until = NULL \
              WHERE id = ? AND claimed_by = ? AND attempt = ? AND {still}"
        ),
        state.db_backend,
    );
    let mut query = crate::db::query(&sql);
    for bind in binds {
        query = match bind {
            Bind::Text(v) => query.bind(v),
            Bind::Int(v) => query.bind(v),
        };
    }
    query = query.bind(id).bind(lease.owner.clone()).bind(lease.attempt);
    let finished = query
        .execute(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to finish job: {e}")))?;
    Ok(finished.rows_affected() > 0)
}

#[cfg(test)]
mod lease_tests {
    use super::*;
    use crate::test_support::{
        PreUpgradePool, pre_upgrade_pools, test_pools, test_state_with_pool_on,
    };

    /// The databases one test runs against, its own: an in-memory SQLite
    /// database, and a scratch database on the `TEST_DATABASE_URL` server when
    /// that is Postgres. Never the shared test database: `expire` makes a job
    /// any recovery's to take, and `recover_expired_jobs` sweeps every
    /// expired job in the database it runs on, so another test's recovery
    /// running between this test's `expire` and its next step would requeue
    /// this test's job.
    struct Databases(Vec<PreUpgradePool>);

    impl Databases {
        async fn open() -> Self {
            Self(pre_upgrade_pools().await)
        }

        /// Two instances on each database: two states over the same pool,
        /// which claim as two owners. Only the database coordinates them, as
        /// in production.
        fn instances(&self) -> Vec<(AppState, AppState)> {
            self.0
                .iter()
                .map(|db| {
                    (
                        test_state_with_pool_on(db.pool.clone(), db.backend),
                        test_state_with_pool_on(db.pool.clone(), db.backend),
                    )
                })
                .collect()
        }

        async fn finish(self) {
            for db in self.0 {
                db.finish().await;
            }
        }
    }

    /// Whatever calls it, job creation while handling a management-ticket
    /// request refuses a job that would inherit auth.
    #[tokio::test]
    async fn a_ticket_request_cannot_create_a_job_that_inherits_auth() {
        let Some(state) = crate::test_support::test_state_from_env().await else {
            return;
        };
        let ticket = crate::auth::ticket::Verified {
            did: "did:plc:ticket".into(),
            jkt: "jkt".into(),
            ticket_jti: "ticket".into(),
            issuer: "https://issuer.example".into(),
            htu_origin: "https://instance.example".into(),
            role: None,
            max_role: None,
        };
        let input = serde_json::json!({});
        let job = |inherit| {
            create_job(
                &state,
                "test.ticket",
                &input,
                "did:plc:ticket",
                inherit,
                None,
                None,
            )
        };
        let (inheriting, plain) =
            crate::auth::ticket::scope(ticket, async { (job(true).await, job(false).await) }).await;
        assert!(matches!(inheriting, Err(AppError::Forbidden(_))));
        assert!(plain.is_ok());
        assert!(job(true).await.is_ok(), "allowed outside a ticket request");
    }

    async fn new_job(state: &AppState) -> String {
        create_job(
            state,
            "test.lease",
            &serde_json::json!({}),
            "did:plc:lease",
            false,
            None,
            None,
        )
        .await
        .unwrap()
    }

    async fn job(state: &AppState, id: &str) -> Job {
        get_job(state, id).await.unwrap().expect("the job")
    }

    async fn owner_of(state: &AppState, id: &str) -> Option<String> {
        crate::db::query_as::<(Option<String>,)>(&adapt_sql(
            "SELECT claimed_by FROM happyview_jobs WHERE id = ?",
            state.db_backend,
        ))
        .bind(id)
        .fetch_one(&state.db)
        .await
        .unwrap()
        .0
    }

    /// What a lease reads as once its worker has stopped renewing it.
    async fn expire(state: &AppState, id: &str) {
        crate::db::query(&adapt_sql(
            "UPDATE happyview_jobs SET lease_until = 0 WHERE id = ?",
            state.db_backend,
        ))
        .bind(id)
        .execute(&state.db)
        .await
        .unwrap();
    }

    fn lease(owner: &str, job: &Job) -> Lease {
        Lease {
            owner: owner.to_string(),
            attempt: job.attempt,
        }
    }

    /// The bug leases fix: an instance starting up recovered every running
    /// job, another instance's live ones included, and they ran twice.
    #[tokio::test]
    async fn another_instances_recovery_leaves_a_live_lease_alone() {
        let dbs = Databases::open().await;
        for (a, b) in dbs.instances() {
            let id = new_job(&a).await;
            hold_job(&a, &id, "a").await.unwrap().expect("a holds it");

            recover_expired_jobs(&b).await.unwrap();

            let held = job(&a, &id).await;
            assert_eq!(held.status, "running", "{:?}", a.db_backend);
            assert_eq!(owner_of(&a, &id).await.as_deref(), Some("a"));
        }
        dbs.finish().await;
    }

    #[tokio::test]
    async fn only_one_instance_holds_a_job() {
        let dbs = Databases::open().await;
        for (a, b) in dbs.instances() {
            let id = new_job(&a).await;
            assert!(hold_job(&a, &id, "a").await.unwrap().is_some());
            assert!(
                hold_job(&b, &id, "b").await.unwrap().is_none(),
                "{:?}",
                a.db_backend
            );
        }
        dbs.finish().await;
    }

    #[tokio::test]
    async fn an_expired_lease_is_queued_again_and_counts_as_an_attempt() {
        let dbs = Databases::open().await;
        for (a, b) in dbs.instances() {
            let id = new_job(&a).await;
            let first = hold_job(&a, &id, "a").await.unwrap().unwrap();
            assert_eq!(first.attempt, 1);
            expire(&a, &id).await;

            recover_expired_jobs(&b).await.unwrap();
            let queued = job(&b, &id).await;
            assert_eq!(queued.status, "pending", "{:?}", a.db_backend);
            assert_eq!(owner_of(&b, &id).await, None);

            let second = hold_job(&b, &id, "b").await.unwrap().unwrap();
            assert_eq!(second.attempt, 2);
        }
        dbs.finish().await;
    }

    /// The worker that lost its lease may still be running the job. Its
    /// outcome must not land over the run that took the job over.
    #[tokio::test]
    async fn a_worker_that_lost_its_lease_cannot_finish_the_job() {
        let dbs = Databases::open().await;
        for (a, b) in dbs.instances() {
            let id = new_job(&a).await;
            let first = hold_job(&a, &id, "a").await.unwrap().unwrap();
            expire(&a, &id).await;
            recover_expired_jobs(&b).await.unwrap();
            let second = hold_job(&b, &id, "b").await.unwrap().unwrap();

            let stale = serde_json::json!({ "from": "a" });
            let fresh = serde_json::json!({ "from": "b" });
            assert!(
                !finish(&a, &id, &lease("a", &first), Finish::Completed(&stale))
                    .await
                    .unwrap()
            );
            assert!(!renew_lease(&a, &id, &lease("a", &first)).await.unwrap());
            assert_eq!(job(&a, &id).await.status, "running");

            assert!(
                finish(&b, &id, &lease("b", &second), Finish::Completed(&fresh))
                    .await
                    .unwrap()
            );
            let done = job(&b, &id).await;
            assert_eq!(done.status, "completed", "{:?}", a.db_backend);
            assert_eq!(done.result, Some(fresh));
        }
        dbs.finish().await;
    }

    /// A job that takes its worker down with it fails after a few tries
    /// rather than doing so forever.
    #[tokio::test]
    async fn a_job_that_keeps_losing_its_worker_fails() {
        let dbs = Databases::open().await;
        for (a, _) in dbs.instances() {
            let id = new_job(&a).await;
            for attempt in 1..=MAX_LOST_LEASES {
                let held = hold_job(&a, &id, "a")
                    .await
                    .unwrap()
                    .expect("pending again");
                assert_eq!(held.attempt, attempt);
                expire(&a, &id).await;
                recover_expired_jobs(&a).await.unwrap();
            }
            let failed = job(&a, &id).await;
            assert_eq!(failed.status, "failed", "{:?}", a.db_backend);
            assert!(
                failed
                    .error
                    .as_deref()
                    .unwrap_or_default()
                    .contains("worker stopped"),
                "{:?}",
                failed.error
            );
        }
        dbs.finish().await;
    }

    #[tokio::test]
    async fn a_held_lease_renews() {
        let dbs = Databases::open().await;
        for (a, _) in dbs.instances() {
            let id = new_job(&a).await;
            let held = hold_job(&a, &id, "a").await.unwrap().unwrap();
            expire(&a, &id).await;
            assert!(renew_lease(&a, &id, &lease("a", &held)).await.unwrap());
            recover_expired_jobs(&a).await.unwrap();
            assert_eq!(job(&a, &id).await.status, "running", "renewed in time");
        }
        dbs.finish().await;
    }

    /// A row claimed before leases existed has none, and its worker went with
    /// the upgrade that added them.
    #[tokio::test]
    async fn a_running_job_from_before_leases_is_queued_again() {
        let dbs = Databases::open().await;
        for (a, _) in dbs.instances() {
            let id = new_job(&a).await;
            crate::db::query(&adapt_sql(
                "UPDATE happyview_jobs SET status = 'running' WHERE id = ?",
                a.db_backend,
            ))
            .bind(&id)
            .execute(&a.db)
            .await
            .unwrap();
            recover_expired_jobs(&a).await.unwrap();
            assert_eq!(job(&a, &id).await.status, "pending", "{:?}", a.db_backend);
        }
        dbs.finish().await;
    }

    #[tokio::test]
    async fn a_stop_request_whose_worker_stopped_is_settled() {
        let dbs = Databases::open().await;
        for (a, _) in dbs.instances() {
            for (asked, settled) in [("cancelling", "cancelled"), ("pausing", "paused")] {
                let id = new_job(&a).await;
                hold_job(&a, &id, "a").await.unwrap().unwrap();
                assert!(change_status(&a, &id, "running", asked).await.unwrap());
                expire(&a, &id).await;
                recover_expired_jobs(&a).await.unwrap();
                assert_eq!(job(&a, &id).await.status, settled, "{:?}", a.db_backend);
            }
        }
        dbs.finish().await;
    }

    async fn progress_of(state: &AppState, id: &str) -> Value {
        job(state, id).await.progress
    }

    /// The other instance took the job over: `a`'s run is stale.
    async fn taken_over(a: &AppState, b: &AppState, id: &str) -> Job {
        expire(a, id).await;
        recover_expired_jobs(b).await.unwrap();
        hold_job(b, id, "b")
            .await
            .unwrap()
            .expect("b takes the job")
    }

    use super::super::held::{Held, run_under};

    /// Progress a run writes feeds the job's rate and ETA, counted the way
    /// its summary counts it, and the job stays out of the backfill view.
    #[tokio::test]
    async fn a_reconciles_progress_feeds_its_eta_by_accounts() {
        let dbs = Databases::open().await;
        for (a, _) in dbs.instances() {
            a.metrics.set_enabled(true);
            let id = create_job(
                &a,
                "happyview.reconcile-collection",
                &serde_json::json!({}),
                "did:plc:lease",
                false,
                None,
                None,
            )
            .await
            .unwrap();
            let first = hold_job(&a, &id, "a").await.unwrap().unwrap();
            let held = Held::new(&id, lease("a", &first));
            run_under(held, async {
                // As a reconcile writes it: `deleted` counts records, and the
                // job counts accounts.
                for done in [2, 5] {
                    update_progress(
                        &a,
                        &id,
                        &serde_json::json!({ "dids_done": done, "dids_total": 8, "missing": 0, "deleted": 400 }),
                    )
                    .await
                    .unwrap();
                    tokio::time::sleep(std::time::Duration::from_millis(1_100)).await;
                }
            })
            .await;
            let stats = a.metrics.job_stats(&id).expect("the job's stats");
            let eta = stats.eta_s.expect("an ETA");
            // Three accounts left at a few a second; counted by `deleted`
            // there would be none left.
            assert!(eta > 0.0 && eta < 60.0, "eta {eta}");
            assert!(a.metrics.live_jobs().iter().all(|j| j.job_id != id));
        }
    }

    /// A stale run's progress lands nowhere, and the loss stops it.
    #[tokio::test]
    async fn a_run_that_lost_its_lease_writes_no_progress_and_is_told_to_stop() {
        let dbs = Databases::open().await;
        for (a, b) in dbs.instances() {
            let id = new_job(&a).await;
            let first = hold_job(&a, &id, "a").await.unwrap().unwrap();
            let held = Held::new(&id, lease("a", &first));
            run_under(held.clone(), async {
                update_progress(&a, &id, &serde_json::json!({ "step": 1 }))
                    .await
                    .unwrap();
            })
            .await;
            assert_eq!(progress_of(&a, &id).await, serde_json::json!({ "step": 1 }));

            taken_over(&a, &b, &id).await;
            let stop = run_under(held.clone(), async {
                update_progress(&a, &id, &serde_json::json!({ "step": "stale" }))
                    .await
                    .unwrap();
                should_stop(&a, &id).await
            })
            .await;
            assert_eq!(
                progress_of(&a, &id).await,
                serde_json::json!({ "step": 1 }),
                "{:?}",
                a.db_backend
            );
            assert!(held.is_lost());
            assert_eq!(stop, Some("lost"));
        }
        dbs.finish().await;
    }

    /// `should_stop` finds the loss itself, before any write has.
    #[tokio::test]
    async fn should_stop_answers_lost_once_the_job_is_taken_over() {
        let dbs = Databases::open().await;
        for (a, b) in dbs.instances() {
            let id = new_job(&a).await;
            let first = hold_job(&a, &id, "a").await.unwrap().unwrap();
            let held = Held::new(&id, lease("a", &first));
            let before = run_under(held.clone(), should_stop(&a, &id)).await;
            assert_eq!(before, None);
            taken_over(&a, &b, &id).await;
            let after = run_under(held.clone(), should_stop(&a, &id)).await;
            assert_eq!(after, Some("lost"), "{:?}", a.db_backend);
            assert!(held.is_lost());
        }
        dbs.finish().await;
    }

    /// Two runs of one job in one process: the lease expired here while its
    /// renewals failed, and another worker of this same process re-claimed
    /// the job, under the same owner. The stale run still finds its own
    /// lease rather than the newer run's, so its writes fail the fence and it
    /// is told to stop, before and after the newer run ends.
    #[tokio::test]
    async fn a_stale_run_is_fenced_when_its_job_is_reclaimed_in_the_same_process() {
        let dbs = Databases::open().await;
        for (a, _) in dbs.instances() {
            let id = new_job(&a).await;
            let first = hold_job(&a, &id, "x").await.unwrap().unwrap();
            let stale = Held::new(&id, lease("x", &first));
            expire(&a, &id).await;
            recover_expired_jobs(&a).await.unwrap();
            let second = hold_job(&a, &id, "x").await.unwrap().unwrap();
            let fresh = Held::new(&id, lease("x", &second));

            run_under(fresh.clone(), async {
                update_progress(&a, &id, &serde_json::json!({ "run": "fresh" }))
                    .await
                    .unwrap();
                assert_eq!(should_stop(&a, &id).await, None);
            })
            .await;
            let stop = run_under(stale.clone(), async {
                update_progress(&a, &id, &serde_json::json!({ "run": "stale" }))
                    .await
                    .unwrap();
                should_stop(&a, &id).await
            })
            .await;
            assert_eq!(
                progress_of(&a, &id).await,
                serde_json::json!({ "run": "fresh" }),
                "{:?}",
                a.db_backend
            );
            assert_eq!(stop, Some("lost"));
            assert!(!fresh.is_lost());

            // The newer run has finished; the stale one writes nothing still.
            assert!(
                finish(
                    &a,
                    &id,
                    &fresh.lease,
                    Finish::Completed(&serde_json::json!({}))
                )
                .await
                .unwrap()
            );
            run_under(stale.clone(), async {
                update_progress(&a, &id, &serde_json::json!({ "run": "late" }))
                    .await
                    .unwrap();
            })
            .await;
            assert_eq!(
                progress_of(&a, &id).await,
                serde_json::json!({ "run": "fresh" })
            );
        }
        dbs.finish().await;
    }

    /// Each half of the progress fence holds on its own.
    #[tokio::test]
    async fn a_progress_write_needs_both_the_owner_and_the_attempt() {
        let dbs = Databases::open().await;
        for (a, _) in dbs.instances() {
            let id = new_job(&a).await;
            let held = hold_job(&a, &id, "a").await.unwrap().unwrap();
            let before = progress_of(&a, &id).await;
            for (case, lease) in [
                (
                    "another owner",
                    Lease {
                        owner: "b".into(),
                        attempt: held.attempt,
                    },
                ),
                (
                    "another attempt",
                    Lease {
                        owner: "a".into(),
                        attempt: held.attempt + 1,
                    },
                ),
            ] {
                let run = Held::new(&id, lease);
                run_under(run.clone(), async {
                    update_progress(&a, &id, &serde_json::json!({ "case": case }))
                        .await
                        .unwrap();
                })
                .await;
                assert_eq!(
                    progress_of(&a, &id).await,
                    before,
                    "{case}: {:?}",
                    a.db_backend
                );
                assert!(run.is_lost(), "{case}");
            }
        }
        dbs.finish().await;
    }

    /// Progress belongs to a job's run: written from anywhere else, it lands
    /// nowhere.
    #[tokio::test]
    async fn progress_written_outside_the_jobs_run_lands_nowhere() {
        let dbs = Databases::open().await;
        for (a, _) in dbs.instances() {
            let id = new_job(&a).await;
            let held = hold_job(&a, &id, "a").await.unwrap().unwrap();
            let before = progress_of(&a, &id).await;
            update_progress(&a, &id, &serde_json::json!({ "from": "nowhere" }))
                .await
                .unwrap();
            // Nor from a run of another job.
            let other = new_job(&a).await;
            run_under(Held::new(&other, lease("a", &held)), async {
                update_progress(&a, &id, &serde_json::json!({ "from": "another job" }))
                    .await
                    .unwrap();
            })
            .await;
            assert_eq!(progress_of(&a, &id).await, before, "{:?}", a.db_backend);
        }
        dbs.finish().await;
    }

    /// The renewal loop is what notices a lease lost while the run makes no
    /// writes at all.
    #[tokio::test]
    async fn renewal_marks_a_lease_lost_once_the_job_is_taken_over() {
        let dbs = Databases::open().await;
        for (a, b) in dbs.instances() {
            let id = new_job(&a).await;
            let first = hold_job(&a, &id, "a").await.unwrap().unwrap();
            let held = Held::new(&id, lease("a", &first));
            let renewal = tokio::spawn(super::super::worker::renew_while_running(
                a.clone(),
                held.clone(),
                Duration::from_millis(20),
            ));
            tokio::time::sleep(Duration::from_millis(80)).await;
            assert!(!held.is_lost(), "a live lease renews");
            assert_eq!(job(&a, &id).await.status, "running");

            // In one statement: expiring the lease and then recovering it
            // would race the renewal running every 20ms.
            crate::db::query(&adapt_sql(
                "UPDATE happyview_jobs SET claimed_by = 'b', attempt = attempt + 1 WHERE id = ?",
                b.db_backend,
            ))
            .bind(&id)
            .execute(&b.db)
            .await
            .unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while !held.is_lost() {
                assert!(
                    std::time::Instant::now() < deadline,
                    "renewal never noticed"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            renewal.abort();
        }
        dbs.finish().await;
    }

    /// Each half of the fence holds on its own: another owner at the same
    /// attempt, and the same owner at another attempt, are both refused.
    #[tokio::test]
    async fn the_fence_needs_both_owner_and_attempt() {
        let dbs = Databases::open().await;
        for (a, _) in dbs.instances() {
            let id = new_job(&a).await;
            let held = hold_job(&a, &id, "a").await.unwrap().unwrap();
            let done = serde_json::json!({ "ok": true });
            let other_owner = Lease {
                owner: "b".into(),
                attempt: held.attempt,
            };
            let other_attempt = Lease {
                owner: "a".into(),
                attempt: held.attempt + 1,
            };
            assert!(
                !finish(&a, &id, &other_owner, Finish::Completed(&done))
                    .await
                    .unwrap()
            );
            assert!(!renew_lease(&a, &id, &other_owner).await.unwrap());
            assert!(
                !finish(&a, &id, &other_attempt, Finish::Completed(&done))
                    .await
                    .unwrap()
            );
            assert!(!renew_lease(&a, &id, &other_attempt).await.unwrap());
            assert_eq!(job(&a, &id).await.status, "running", "{:?}", a.db_backend);
            assert!(
                finish(&a, &id, &lease("a", &held), Finish::Completed(&done))
                    .await
                    .unwrap()
            );
        }
        dbs.finish().await;
    }

    /// Pausing and resuming claims the job again without losing anything,
    /// so it never counts toward the limit on lost workers.
    #[tokio::test]
    async fn pausing_and_resuming_does_not_count_as_a_lost_worker() {
        let dbs = Databases::open().await;
        for (a, _) in dbs.instances() {
            let id = new_job(&a).await;
            for _ in 0..MAX_LOST_LEASES + 1 {
                let held = hold_job(&a, &id, "a").await.unwrap().unwrap();
                assert!(change_status(&a, &id, "running", "pausing").await.unwrap());
                assert!(
                    finish(&a, &id, &lease("a", &held), Finish::Paused)
                        .await
                        .unwrap()
                );
                assert!(change_status(&a, &id, "paused", "pending").await.unwrap());
            }
            hold_job(&a, &id, "a").await.unwrap().unwrap();
            expire(&a, &id).await;
            recover_expired_jobs(&a).await.unwrap();
            assert_eq!(job(&a, &id).await.status, "pending", "{:?}", a.db_backend);
        }
        dbs.finish().await;
    }

    /// An operator's pause read against a running job doesn't land on one
    /// that finished meanwhile.
    #[tokio::test]
    async fn a_status_change_lands_only_on_the_status_it_was_read_against() {
        let dbs = Databases::open().await;
        for (a, _) in dbs.instances() {
            let id = new_job(&a).await;
            let held = hold_job(&a, &id, "a").await.unwrap().unwrap();
            let done = serde_json::json!({});
            assert!(
                finish(&a, &id, &lease("a", &held), Finish::Completed(&done))
                    .await
                    .unwrap()
            );
            assert!(!change_status(&a, &id, "running", "pausing").await.unwrap());
            assert_eq!(job(&a, &id).await.status, "completed", "{:?}", a.db_backend);
        }
        dbs.finish().await;
    }

    /// Two workers claiming at once: one gets the job. On the SQLite pool
    /// alone, which no other test shares.
    #[tokio::test]
    async fn two_workers_racing_for_one_job_claim_it_once() {
        let (pool, backend) = test_pools().await.remove(0);
        let state = test_state_with_pool_on(pool, backend);
        let id = new_job(&state).await;
        let (x, y) = tokio::join!(claim_next_job(&state, "x"), claim_next_job(&state, "y"));
        let claimed: Vec<Job> = [x.unwrap(), y.unwrap()].into_iter().flatten().collect();
        assert_eq!(claimed.len(), 1);
        assert_eq!(claimed[0].id, id);
        assert_eq!(claimed[0].attempt, 1);
    }

    /// A run finished as `RetryAt` goes back to pending with its progress,
    /// and no worker claims it before its time; once due, it is claimed as
    /// any other, and that does not count as a lost lease.
    #[tokio::test]
    async fn a_deferred_job_waits_for_its_time() {
        let dbs = Databases::open().await;
        for (state, _) in dbs.instances() {
            let backend = state.db_backend;
            let id = new_job(&state).await;
            let claimed = claim_next_job(&state, "w").await.unwrap().expect("a job");

            let later = now_millis() + 60_000;
            let progress = serde_json::json!({ "status": "rate_limited" });
            assert!(
                finish(
                    &state,
                    &id,
                    &lease("w", &claimed),
                    Finish::RetryAt {
                        not_before_ms: later,
                        progress: &progress,
                    }
                )
                .await
                .unwrap()
            );
            let waiting = job(&state, &id).await;
            assert_eq!(waiting.status, "pending", "{backend:?}");
            assert_eq!(waiting.progress, progress);
            assert!(waiting.completed_at.is_none());
            assert!(
                claim_next_job(&state, "w").await.unwrap().is_none(),
                "{backend:?}: claimed before its time"
            );

            let sql = adapt_sql(
                "UPDATE happyview_jobs SET not_before = ? WHERE id = ?",
                backend,
            );
            crate::db::query(&sql)
                .bind(now_millis() - 1)
                .bind(&id)
                .execute(&state.db)
                .await
                .unwrap();
            let again = claim_next_job(&state, "w").await.unwrap().expect("due now");
            assert_eq!(again.id, id);
            assert_eq!(again.attempt, 2);
            let (lost,): (i64,) = crate::db::query_as(&adapt_sql(
                "SELECT CAST(lost_leases AS BIGINT) FROM happyview_jobs WHERE id = ?",
                backend,
            ))
            .bind(&id)
            .fetch_one(&state.db)
            .await
            .unwrap();
            assert_eq!(lost, 0);
        }
        dbs.finish().await;
    }

    /// A pause asked after the run last looked is not overwritten by its
    /// deferral.
    #[tokio::test]
    async fn a_deferral_does_not_undo_a_pause() {
        let dbs = Databases::open().await;
        for (state, _) in dbs.instances() {
            let id = new_job(&state).await;
            let claimed = claim_next_job(&state, "w").await.unwrap().expect("a job");
            assert!(
                change_status(&state, &id, "running", "pausing")
                    .await
                    .unwrap()
            );
            let progress = serde_json::json!({});
            assert!(
                !finish(
                    &state,
                    &id,
                    &lease("w", &claimed),
                    Finish::RetryAt {
                        not_before_ms: now_millis() + 60_000,
                        progress: &progress,
                    }
                )
                .await
                .unwrap()
            );
            assert_eq!(job(&state, &id).await.status, "pausing");
        }
        dbs.finish().await;
    }

    /// One instance, as before leases: the worker's claim runs the job and
    /// its outcome is recorded. On the SQLite pool alone, which no other
    /// test shares, since `claim_next_job` takes the oldest pending job.
    #[tokio::test]
    async fn a_single_worker_claims_and_finishes_as_before() {
        let (pool, backend) = test_pools().await.remove(0);
        let state = test_state_with_pool_on(pool, backend);
        let id = new_job(&state).await;

        let claimed = claim_next_job(&state, "solo")
            .await
            .unwrap()
            .expect("a job");
        assert_eq!(claimed.id, id);
        assert_eq!(claimed.status, "running");
        assert_eq!(claimed.attempt, 1);
        assert_eq!(owner_of(&state, &id).await.as_deref(), Some("solo"));
        assert!(claim_next_job(&state, "solo").await.unwrap().is_none());

        let result = serde_json::json!({ "ok": true });
        assert!(
            finish(
                &state,
                &id,
                &lease("solo", &claimed),
                Finish::Completed(&result)
            )
            .await
            .unwrap()
        );
        let done = job(&state, &id).await;
        assert_eq!(done.status, "completed");
        assert_eq!(done.result, Some(result));
        assert!(done.completed_at.is_some());
    }

    async fn fail(state: &AppState, owner: &str, id: &str) -> Lease {
        let run = hold_job(state, id, owner).await.unwrap().unwrap();
        let held = lease(owner, &run);
        assert!(
            finish(state, id, &held, Finish::Failed("boom"))
                .await
                .unwrap()
        );
        held
    }

    #[tokio::test]
    async fn a_retried_job_runs_again_and_its_failed_run_cannot_write_to_it() {
        let dbs = Databases::open().await;
        for (a, _) in dbs.instances() {
            let id = new_job(&a).await;
            let failed_run = fail(&a, "a", &id).await;

            assert_eq!(retry_failed_job(&a, &id).await.unwrap(), Retried::Queued);
            let queued = job(&a, &id).await;
            assert_eq!(queued.status, "pending", "{:?}", a.db_backend);
            assert_eq!(queued.error, None);
            assert_eq!(queued.completed_at, None);
            assert_eq!(queued.retries, 0);
            assert_eq!(queued.attempt, 1);

            let stale = serde_json::json!({ "from": "failed run" });
            assert!(
                !finish(&a, &id, &failed_run, Finish::Completed(&stale))
                    .await
                    .unwrap()
            );
            let rerun = hold_job(&a, &id, "a").await.unwrap().unwrap();
            assert_eq!(rerun.attempt, 2);
        }
        dbs.finish().await;
    }

    #[tokio::test]
    async fn only_a_failed_job_is_retried() {
        let dbs = Databases::open().await;
        for (a, _) in dbs.instances() {
            let id = new_job(&a).await;
            assert_eq!(retry_failed_job(&a, &id).await.unwrap(), Retried::MovedOn);
            assert_eq!(job(&a, &id).await.status, "pending", "{:?}", a.db_backend);
        }
        dbs.finish().await;
    }

    #[tokio::test]
    async fn a_failed_job_stays_failed_while_one_with_its_dedupe_key_is_active() {
        let dbs = Databases::open().await;
        for (a, _) in dbs.instances() {
            let input = serde_json::json!({});
            let once =
                || create_job_once(&a, "test.once", "key", &input, "did:plc:lease", None, None);
            let CreatedOnce::Created(failed) = once().await.unwrap() else {
                panic!("the first job is created");
            };
            fail(&a, "a", &failed).await;
            let CreatedOnce::Created(active) = once().await.unwrap() else {
                panic!("a second job is created once the first failed");
            };

            assert_eq!(
                retry_failed_job(&a, &failed).await.unwrap(),
                Retried::AlreadyActive(active),
                "{:?}",
                a.db_backend
            );
            assert_eq!(job(&a, &failed).await.status, "failed");
        }
        dbs.finish().await;
    }
}

#[cfg(test)]
mod list_tests {
    use super::*;
    use crate::test_support::{pre_upgrade_pools, test_state_with_pool_on};

    async fn insert_job(state: &AppState, id: &str, created_at: &str) {
        crate::db::query(&adapt_sql(
            "INSERT INTO happyview_jobs (id, job_type, status, input, created_by, created_at) \
             VALUES (?, 'test.page', 'pending', '{}', 'did:plc:pager', ?)",
            state.db_backend,
        ))
        .bind(id)
        .bind(created_at)
        .execute(&state.db)
        .await
        .unwrap();
    }

    async fn every_page(state: &AppState, status: Option<&str>) -> Vec<String> {
        let mut seen = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let (jobs, next) = list_jobs(state, status, 2, cursor.as_deref())
                .await
                .unwrap();
            seen.extend(jobs.into_iter().map(|j| j.id));
            match next {
                Some(next) => cursor = Some(next),
                None => return seen,
            }
        }
    }

    /// Jobs created in the same instant straddle page boundaries without
    /// being skipped or repeated, with or without a status filter.
    #[tokio::test]
    async fn paging_returns_every_job_that_shares_a_created_at() {
        // Own scratch databases: the listing reads every job in the table.
        let dbs = pre_upgrade_pools().await;
        for db in &dbs {
            let state = test_state_with_pool_on(db.pool.clone(), db.backend);
            let same = "2026-12-01T12:00:00+00:00";
            for id in ["job-a", "job-b", "job-c", "job-d", "job-e"] {
                insert_job(&state, id, same).await;
            }
            insert_job(&state, "job-new", "2026-12-01T12:00:01+00:00").await;
            insert_job(&state, "job-old", "2026-12-01T11:59:59+00:00").await;

            let want = [
                "job-new", "job-e", "job-d", "job-c", "job-b", "job-a", "job-old",
            ];
            assert_eq!(every_page(&state, None).await, want, "{:?}", db.backend);
            assert_eq!(
                every_page(&state, Some("pending")).await,
                want,
                "{:?}",
                db.backend
            );
        }
        for db in dbs {
            db.finish().await;
        }
    }

    /// A timestamp-only cursor, the form older versions issued, still pages
    /// from before that instant.
    #[tokio::test]
    async fn a_timestamp_only_cursor_is_still_accepted() {
        let dbs = pre_upgrade_pools().await;
        for db in &dbs {
            let state = test_state_with_pool_on(db.pool.clone(), db.backend);
            insert_job(&state, "job-new", "2026-12-01T12:00:01+00:00").await;
            insert_job(&state, "job-old", "2026-12-01T11:59:59+00:00").await;

            let (jobs, next) = list_jobs(&state, None, 10, Some("2026-12-01T12:00:01+00:00"))
                .await
                .unwrap();
            let ids: Vec<_> = jobs.into_iter().map(|j| j.id).collect();
            assert_eq!(ids, ["job-old"], "{:?}", db.backend);
            assert!(next.is_none(), "{:?}", db.backend);
        }
        for db in dbs {
            db.finish().await;
        }
    }
}

/// Lowercase `text` the way this backend's `LOWER` does: every letter on
/// Postgres, ASCII letters only on SQLite. Matches made in memory use it so
/// they agree with the ones made in SQL.
pub fn fold_like_the_database(text: &str, backend: crate::db::DatabaseBackend) -> String {
    match backend {
        crate::db::DatabaseBackend::Sqlite => text.to_ascii_lowercase(),
        crate::db::DatabaseBackend::Postgres => text.to_lowercase(),
    }
}
