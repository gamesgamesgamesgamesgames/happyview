//! Recurring job schedules (HAP-187).
//!
//! A schedule enqueues a job of its type each time it comes due, on a cron
//! expression or a fixed interval. Every instance runs [`spawn_scheduler`];
//! they coordinate through the database alone:
//!
//! - An instance that finds a schedule due moves its `next_run_at` on with a
//!   compare-and-set on the value it read. Only the instance whose update
//!   lands enqueues, so a run is enqueued once however many instances share
//!   the database.
//! - The run is enqueued with the schedule's id as its dedupe key, so a run
//!   that is still going when the next one comes due is not joined by a
//!   second copy: the new run is dropped, and the schedule moves on.

use std::time::Duration;

use chrono::{DateTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use std::collections::BTreeMap;

use sqlx::AnyPool;

use crate::AppState;
use crate::config::project::JobScheduleEntry;
use crate::db::{DatabaseBackend, adapt_sql, now_rfc3339};
use crate::error::AppError;

use super::db::{CreatedOnce, RetryPolicy};

/// How often each instance looks for due schedules. A run starts up to this
/// long after it comes due, plus however long a worker takes to claim it.
pub const TICK_EVERY: Duration = Duration::from_secs(15);

/// The shortest interval a schedule may have. Shorter than the scheduler's
/// own tick would only queue runs that can't start on time.
pub const MIN_INTERVAL_SECS: i64 = 60;

/// How late a run may be noticed and still count as on time for a `skip`
/// schedule: a few ticks, so one slow tick doesn't skip a run.
const ON_TIME_GRACE_MS: i64 = 4 * TICK_EVERY.as_millis() as i64;

/// When a schedule comes due.
#[derive(Debug, Clone)]
pub enum Cadence {
    /// A five-field cron expression, read in UTC.
    Cron(Box<croner::Cron>),
    /// Every so many seconds, from when the schedule was saved.
    Every(i64),
}

impl Cadence {
    /// Parse a schedule's cadence from exactly one of a cron expression and
    /// an interval in seconds.
    pub fn parse(cron: Option<&str>, interval_secs: Option<i64>) -> Result<Self, String> {
        match (cron.map(str::trim), interval_secs) {
            (Some(_), Some(_)) => Err("give either cron or interval_secs, not both".into()),
            (None, None) => Err("give a cron expression or interval_secs".into()),
            (Some(""), None) => Err("cron must not be empty".into()),
            (Some(expr), None) => {
                if expr.split_whitespace().count() != 5 {
                    return Err(format!(
                        "invalid cron expression '{expr}': it must have five fields (minute hour day-of-month month day-of-week)"
                    ));
                }
                // `Cron::from_str` leaves the pattern unparsed, so its every
                // search runs out; `parse` is what fills it in.
                croner::Cron::new(expr)
                    .parse()
                    .map(|c| Self::Cron(Box::new(c)))
                    .map_err(|e| format!("invalid cron expression '{expr}': {e}"))
            }
            (None, Some(secs)) if secs < MIN_INTERVAL_SECS => Err(format!(
                "interval_secs must be at least {MIN_INTERVAL_SECS}"
            )),
            (None, Some(secs)) => Ok(Self::Every(secs)),
        }
    }

    /// The first time strictly after `after_ms` (epoch milliseconds) this
    /// cadence comes due.
    pub fn next_after(&self, after_ms: i64) -> Result<i64, String> {
        match self {
            Self::Every(secs) => Ok(after_ms + secs * 1000),
            Self::Cron(cron) => {
                let after: DateTime<Utc> = Utc
                    .timestamp_millis_opt(after_ms)
                    .single()
                    .ok_or_else(|| format!("{after_ms} is not a time"))?;
                cron.find_next_occurrence(&after, false)
                    .map(|at| at.timestamp_millis())
                    .map_err(|e| format!("the cron expression never comes due again: {e}"))
            }
        }
    }
}

/// What a schedule does about runs that came due while nothing was running.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Missed {
    /// Enqueue one run for everything missed, then carry on.
    #[default]
    RunOnce,
    /// Enqueue nothing for missed runs; wait for the next one.
    Skip,
}

impl Missed {
    fn as_str(self) -> &'static str {
        match self {
            Self::RunOnce => "run_once",
            Self::Skip => "skip",
        }
    }

    fn from_db(text: &str) -> Self {
        match text {
            "skip" => Self::Skip,
            _ => Self::RunOnce,
        }
    }
}

/// A saved schedule.
#[derive(Debug, Clone, Serialize)]
pub struct Schedule {
    pub id: String,
    pub job_type: String,
    pub cron: Option<String>,
    pub interval_secs: Option<i64>,
    pub input: Value,
    pub enabled: bool,
    pub missed: Missed,
    pub max_retries: i64,
    pub backoff_ms: Option<i64>,
    /// Epoch milliseconds.
    pub next_run_at: i64,
    pub last_job_id: Option<String>,
    /// Epoch milliseconds: when the schedule last enqueued a run.
    pub last_run_at: Option<i64>,
    pub created_by: String,
    #[serde(serialize_with = "crate::db::serialize_timestamp")]
    pub created_at: String,
    #[serde(serialize_with = "crate::db::serialize_timestamp")]
    pub updated_at: String,
    /// Where it was declared: the admin API, or happyview.toml's `[jobs]`.
    pub source: Source,
    /// The `[jobs]` entry a project schedule was last synced from.
    #[serde(skip)]
    pub project_spec: Option<String>,
}

/// Where a schedule was declared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// Saved through the admin API, which may edit and delete it.
    Admin,
    /// Declared in happyview.toml's `[jobs]`. The file owns it: the admin
    /// API may only pause and resume it.
    Project,
    /// Refreshes a warm XRPC cache, which owns it: the admin API may only
    /// pause and resume it.
    Cache,
}

/// What a schedule is saved from: the admin API's body, and project mode's
/// `[jobs]` entries.
#[derive(Debug, Clone, Deserialize)]
pub struct ScheduleSpec {
    pub job_type: String,
    #[serde(default)]
    pub cron: Option<String>,
    #[serde(default)]
    pub interval_secs: Option<i64>,
    #[serde(default)]
    pub input: Option<Value>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub missed: Option<Missed>,
    #[serde(default)]
    pub max_retries: Option<i64>,
    #[serde(default)]
    pub backoff_ms: Option<i64>,
}

impl ScheduleSpec {
    /// Check everything a save needs, and return the parsed cadence.
    pub fn validate(&self) -> Result<Cadence, String> {
        super::validate_job_type(&self.job_type)?;
        self.validate_timing()
    }

    fn validate_timing(&self) -> Result<Cadence, String> {
        let cadence = Cadence::parse(self.cron.as_deref(), self.interval_secs)?;
        if let Some(input) = &self.input
            && !input.is_object()
        {
            return Err("input must be a JSON object".into());
        }
        RetryPolicy::new(self.max_retries.unwrap_or(0), self.backoff_ms)?;
        Ok(cadence)
    }
}

const COLUMNS: &str = "id, job_type, cron, interval_secs, input, enabled, missed, max_retries, backoff_ms, next_run_at, last_job_id, last_run_at, created_by, created_at, updated_at, project_spec";

type Row = (
    String,
    String,
    Option<String>,
    Option<i64>,
    String,
    i64,
    String,
    i64,
    Option<i64>,
    i64,
    Option<String>,
    Option<i64>,
    String,
    String,
    String,
    Option<String>,
);

fn from_row(
    (
        id,
        job_type,
        cron,
        interval_secs,
        input,
        enabled,
        missed,
        max_retries,
        backoff_ms,
        next_run_at,
        last_job_id,
        last_run_at,
        created_by,
        created_at,
        updated_at,
        project_spec,
    ): Row,
) -> Schedule {
    let source = if job_type == crate::xrpc_cache::refresh::JOB_TYPE {
        Source::Cache
    } else if project_spec.is_some() {
        Source::Project
    } else {
        Source::Admin
    };
    Schedule {
        id,
        job_type,
        cron,
        interval_secs,
        input: serde_json::from_str(&input).unwrap_or_else(|_| Value::Object(Default::default())),
        enabled: enabled != 0,
        missed: Missed::from_db(&missed),
        max_retries,
        backoff_ms,
        next_run_at,
        last_job_id,
        last_run_at,
        created_by,
        created_at,
        updated_at,
        source,
        project_spec,
    }
}

fn now_millis() -> i64 {
    Utc::now().timestamp_millis()
}

fn db_err(what: &str) -> impl Fn(sqlx::Error) -> AppError + '_ {
    move |e| AppError::Internal(format!("failed to {what}: {e}"))
}

pub async fn list(state: &AppState) -> Result<Vec<Schedule>, AppError> {
    list_in(&state.db, state.db_backend).await
}

async fn list_in(db: &AnyPool, backend: DatabaseBackend) -> Result<Vec<Schedule>, AppError> {
    let sql = adapt_sql(
        &format!("SELECT {COLUMNS} FROM happyview_job_schedules ORDER BY job_type, id"),
        backend,
    );
    let rows: Vec<Row> = crate::db::query_as(&sql)
        .fetch_all(db)
        .await
        .map_err(db_err("list job schedules"))?;
    Ok(rows.into_iter().map(from_row).collect())
}

pub async fn get(state: &AppState, id: &str) -> Result<Option<Schedule>, AppError> {
    get_in(&state.db, state.db_backend, id).await
}

async fn get_in(
    db: &AnyPool,
    backend: DatabaseBackend,
    id: &str,
) -> Result<Option<Schedule>, AppError> {
    let sql = adapt_sql(
        &format!("SELECT {COLUMNS} FROM happyview_job_schedules WHERE id = ?"),
        backend,
    );
    let row: Option<Row> = crate::db::query_as(&sql)
        .bind(id)
        .fetch_optional(db)
        .await
        .map_err(db_err("read job schedule"))?;
    Ok(row.map(from_row))
}

/// Create schedule `id`, or replace it. Its next run is worked out afresh
/// from now, so changing a cadence takes effect at once.
pub async fn put(
    state: &AppState,
    id: &str,
    spec: &ScheduleSpec,
    created_by: &str,
) -> Result<Schedule, AppError> {
    let cadence = spec.validate().map_err(AppError::BadRequest)?;
    save(
        &state.db,
        state.db_backend,
        id,
        spec,
        cadence,
        created_by,
        None,
        None,
    )
    .await
}

/// Create or replace schedule `id` for one of HappyView's own job types,
/// which the admin API and `[jobs]` refuse. A schedule whose cadence is
/// unchanged keeps its next run.
pub(crate) async fn put_builtin(
    db: &AnyPool,
    backend: DatabaseBackend,
    id: &str,
    spec: &ScheduleSpec,
    created_by: &str,
) -> Result<Schedule, AppError> {
    if !super::native::is_native(&spec.job_type) {
        return Err(AppError::Internal(format!(
            "{} is not a built-in job type",
            spec.job_type
        )));
    }
    let cadence = spec.validate_timing().map_err(AppError::BadRequest)?;
    let keep = get_in(db, backend, id).await?.and_then(|current| {
        (current.cron.as_deref() == spec.cron.as_deref()
            && current.interval_secs == spec.interval_secs)
            .then_some(current.next_run_at)
    });
    save(db, backend, id, spec, cadence, created_by, None, keep).await
}

/// Save schedule `id`. `project_spec` marks it as declared in
/// happyview.toml; `keep_next_run_at` keeps a next run already worked out
/// rather than starting the cadence again from now.
#[allow(clippy::too_many_arguments)]
async fn save(
    db: &AnyPool,
    backend: DatabaseBackend,
    id: &str,
    spec: &ScheduleSpec,
    cadence: Cadence,
    created_by: &str,
    project_spec: Option<&str>,
    keep_next_run_at: Option<i64>,
) -> Result<Schedule, AppError> {
    let next_run_at = match keep_next_run_at {
        Some(at) => at,
        None => cadence
            .next_after(now_millis())
            .map_err(AppError::BadRequest)?,
    };
    let input = serde_json::to_string(
        spec.input
            .as_ref()
            .unwrap_or(&Value::Object(Default::default())),
    )
    .map_err(|e| AppError::Internal(format!("failed to serialize schedule input: {e}")))?;
    let now = now_rfc3339();
    let sql = adapt_sql(
        "INSERT INTO happyview_job_schedules \
           (id, job_type, cron, interval_secs, input, enabled, missed, max_retries, backoff_ms, next_run_at, created_by, created_at, updated_at, project_spec) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT (id) DO UPDATE SET job_type = excluded.job_type, cron = excluded.cron, \
           interval_secs = excluded.interval_secs, input = excluded.input, enabled = excluded.enabled, \
           missed = excluded.missed, max_retries = excluded.max_retries, backoff_ms = excluded.backoff_ms, \
           next_run_at = excluded.next_run_at, updated_at = excluded.updated_at, \
           project_spec = excluded.project_spec",
        backend,
    );
    crate::db::query(&sql)
        .bind(id)
        .bind(&spec.job_type)
        .bind(spec.cron.as_deref().map(str::trim))
        .bind(spec.interval_secs)
        .bind(input)
        .bind(i64::from(spec.enabled.unwrap_or(true)))
        .bind(spec.missed.unwrap_or_default().as_str())
        .bind(spec.max_retries.unwrap_or(0))
        .bind(spec.backoff_ms)
        .bind(next_run_at)
        .bind(created_by)
        .bind(&now)
        .bind(&now)
        .bind(project_spec)
        .execute(db)
        .await
        .map_err(db_err("save job schedule"))?;
    get_in(db, backend, id)
        .await?
        .ok_or_else(|| AppError::Internal("a saved job schedule could not be read back".into()))
}

/// Pause or resume schedule `id`, whichever declared it. `None` when there
/// is none. Resuming works its next run out afresh from now, so a schedule
/// paused for a while doesn't fire at once for the runs it missed.
pub async fn set_enabled(
    state: &AppState,
    id: &str,
    enabled: bool,
) -> Result<Option<Schedule>, AppError> {
    let Some(schedule) = get(state, id).await? else {
        return Ok(None);
    };
    if schedule.enabled == enabled {
        return Ok(Some(schedule));
    }
    let next_run_at = if enabled {
        Cadence::parse(schedule.cron.as_deref(), schedule.interval_secs)
            .and_then(|c| c.next_after(now_millis()))
            .map_err(AppError::Internal)?
    } else {
        schedule.next_run_at
    };
    let sql = adapt_sql(
        "UPDATE happyview_job_schedules SET enabled = ?, next_run_at = ?, updated_at = ? WHERE id = ?",
        state.db_backend,
    );
    crate::db::query(&sql)
        .bind(i64::from(enabled))
        .bind(next_run_at)
        .bind(now_rfc3339())
        .bind(id)
        .execute(&state.db)
        .await
        .map_err(db_err("pause or resume job schedule"))?;
    get(state, id).await
}

/// What syncing happyview.toml's `[jobs]` did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Synced {
    pub created: Vec<String>,
    pub updated: Vec<String>,
    pub deleted: Vec<String>,
    /// Entries whose id an admin schedule already holds; left alone.
    pub taken: Vec<String>,
}

/// Who a project schedule is saved as.
pub const PROJECT_CREATOR: &str = "happyview.toml";

/// Make the project schedules match happyview.toml's `[jobs]`: create the
/// new entries, update the changed ones, and delete project schedules the
/// file no longer declares. Schedules made through the admin API are never
/// touched. An unchanged entry keeps its next run, and its pause if an
/// operator paused it; a changed one takes the file's `enabled` and, if its
/// cadence changed, starts the cadence again from now.
pub async fn sync_project(
    db: &AnyPool,
    backend: DatabaseBackend,
    entries: &BTreeMap<String, JobScheduleEntry>,
) -> Result<Synced, AppError> {
    let existing: BTreeMap<String, Schedule> = list_in(db, backend)
        .await?
        .into_iter()
        .map(|s| (s.id.clone(), s))
        .collect();
    let mut synced = Synced::default();
    for (id, entry) in entries {
        let spec = entry.spec(id);
        let declared = serde_json::to_string(entry)
            .map_err(|e| AppError::Internal(format!("failed to serialize [jobs.{id}]: {e}")))?;
        match existing.get(id) {
            None => {
                let cadence = spec.validate().map_err(AppError::BadRequest)?;
                save(
                    db,
                    backend,
                    id,
                    &spec,
                    cadence,
                    PROJECT_CREATOR,
                    Some(&declared),
                    None,
                )
                .await?;
                synced.created.push(id.clone());
            }
            Some(current) if current.source != Source::Project => synced.taken.push(id.clone()),
            Some(current) if current.project_spec.as_deref() == Some(declared.as_str()) => {}
            Some(current) => {
                let same_cadence = current.cron.as_deref() == spec.cron.as_deref().map(str::trim)
                    && current.interval_secs == spec.interval_secs;
                let keep = same_cadence.then_some(current.next_run_at);
                let cadence = spec.validate().map_err(AppError::BadRequest)?;
                save(
                    db,
                    backend,
                    id,
                    &spec,
                    cadence,
                    PROJECT_CREATOR,
                    Some(&declared),
                    keep,
                )
                .await?;
                synced.updated.push(id.clone());
            }
        }
    }
    for (id, current) in &existing {
        if current.source == Source::Project && !entries.contains_key(id) {
            delete_in(db, backend, id).await?;
            synced.deleted.push(id.clone());
        }
    }
    Ok(synced)
}

/// Problems with happyview.toml's `[jobs]` that `happyview check` and a
/// deploy report: an entry the admin API would refuse, and one whose job
/// type no `job.run:` script in the project handles.
pub fn project_diagnostics(
    entries: &BTreeMap<String, JobScheduleEntry>,
    handled: &std::collections::BTreeSet<String>,
) -> Vec<crate::project::diagnostic::Diagnostic> {
    use crate::config::project::PROJECT_FILE;
    use crate::project::diagnostic::Diagnostic;
    let mut out = Vec::new();
    for (id, entry) in entries {
        let spec = entry.spec(id);
        if let Err(e) = spec.validate() {
            out.push(Diagnostic::error(
                PROJECT_FILE,
                format!("[jobs.\"{id}\"]: {e}"),
            ));
            continue;
        }
        let trigger = format!("job.run:{}", spec.job_type);
        if !handled.contains(&trigger) {
            out.push(Diagnostic::error(
                PROJECT_FILE,
                format!(
                    "[jobs.\"{id}\"] runs job type '{}', but no {trigger} script under src/ handles it",
                    spec.job_type
                ),
            ));
        }
    }
    out
}

/// Delete schedule `id`. `false` when there was none. Jobs it already
/// enqueued are left alone.
pub async fn delete(state: &AppState, id: &str) -> Result<bool, AppError> {
    delete_in(&state.db, state.db_backend, id).await
}

pub(crate) async fn delete_in(
    db: &AnyPool,
    backend: DatabaseBackend,
    id: &str,
) -> Result<bool, AppError> {
    let sql = adapt_sql("DELETE FROM happyview_job_schedules WHERE id = ?", backend);
    let deleted = crate::db::query(&sql)
        .bind(id)
        .execute(db)
        .await
        .map_err(db_err("delete job schedule"))?;
    Ok(deleted.rows_affected() > 0)
}

/// What one look at a due schedule did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fired {
    /// This instance enqueued job `id`.
    Enqueued(String),
    /// The schedule's previous run is still active, so no second copy was
    /// enqueued.
    StillRunning(String),
    /// The run came due while nothing was running, and the schedule skips
    /// missed runs.
    SkippedMissed,
    /// Another instance moved the schedule on first; it enqueued the run.
    TakenElsewhere,
}

/// Enqueue the run of `schedule` that came due, if this instance is the one
/// to: see the module docs. `now_ms` is passed in so tests can step time.
pub async fn fire(state: &AppState, schedule: &Schedule, now_ms: i64) -> Result<Fired, AppError> {
    let cadence = Cadence::parse(schedule.cron.as_deref(), schedule.interval_secs)
        .map_err(|e| AppError::Internal(format!("schedule {}: {e}", schedule.id)))?;
    let next = cadence
        .next_after(now_ms)
        .map_err(|e| AppError::Internal(format!("schedule {}: {e}", schedule.id)))?;

    let claim = adapt_sql(
        "UPDATE happyview_job_schedules SET next_run_at = ? \
          WHERE id = ? AND next_run_at = ? AND enabled = 1",
        state.db_backend,
    );
    let won = crate::db::query(&claim)
        .bind(next)
        .bind(&schedule.id)
        .bind(schedule.next_run_at)
        .execute(&state.db)
        .await
        .map_err(db_err("claim a job schedule's run"))?
        .rows_affected()
        == 1;
    if !won {
        return Ok(Fired::TakenElsewhere);
    }

    if schedule.missed == Missed::Skip && now_ms - schedule.next_run_at > ON_TIME_GRACE_MS {
        tracing::info!(schedule = %schedule.id, job_type = %schedule.job_type, "job schedule: skipped a run missed while nothing was running");
        return Ok(Fired::SkippedMissed);
    }

    let retry = RetryPolicy::new(schedule.max_retries, schedule.backoff_ms)
        .map_err(|e| AppError::Internal(format!("schedule {}: {e}", schedule.id)))?;
    let created = super::db::create_job_once_with(
        state,
        &schedule.job_type,
        &format!("schedule:{}", schedule.id),
        &schedule.input,
        &schedule.created_by,
        super::db::JobOptions {
            not_before_ms: None,
            retry,
            schedule_id: Some(&schedule.id),
        },
    )
    .await?;
    match created {
        CreatedOnce::Created(job_id) => {
            let record = adapt_sql(
                "UPDATE happyview_job_schedules SET last_job_id = ?, last_run_at = ? WHERE id = ?",
                state.db_backend,
            );
            crate::db::query(&record)
                .bind(&job_id)
                .bind(now_ms)
                .bind(&schedule.id)
                .execute(&state.db)
                .await
                .map_err(db_err("record a job schedule's run"))?;
            tracing::info!(schedule = %schedule.id, job_type = %schedule.job_type, job_id = %job_id, "job schedule: enqueued a run");
            Ok(Fired::Enqueued(job_id))
        }
        CreatedOnce::AlreadyActive(job_id) => {
            tracing::warn!(schedule = %schedule.id, job_type = %schedule.job_type, active = %job_id, "job schedule: the previous run is still active; not enqueueing another");
            Ok(Fired::StillRunning(job_id))
        }
    }
}

/// Fire every enabled schedule due at `now_ms`. Errors on one schedule are
/// logged and don't stop the others.
pub async fn tick_at(state: &AppState, now_ms: i64) -> Result<Vec<(String, Fired)>, AppError> {
    let sql = adapt_sql(
        &format!(
            "SELECT {COLUMNS} FROM happyview_job_schedules WHERE enabled = 1 AND next_run_at <= ? ORDER BY next_run_at"
        ),
        state.db_backend,
    );
    let due: Vec<Row> = crate::db::query_as(&sql)
        .bind(now_ms)
        .fetch_all(&state.db)
        .await
        .map_err(db_err("read due job schedules"))?;
    let mut fired = Vec::with_capacity(due.len());
    for schedule in due.into_iter().map(from_row) {
        match fire(state, &schedule, now_ms).await {
            Ok(outcome) => fired.push((schedule.id, outcome)),
            Err(e) => {
                tracing::error!(schedule = %schedule.id, error = %e, "job schedule: failed to fire")
            }
        }
    }
    Ok(fired)
}

/// Look for due schedules every [`TICK_EVERY`], on a task of its own.
pub fn spawn_scheduler(state: AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            if let Err(e) = tick_at(&state, now_millis()).await {
                tracing::error!(error = %e, "job scheduler: failed to look for due schedules");
            }
            tokio::time::sleep(TICK_EVERY).await;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: i64 = 60_000;

    fn at(rfc3339: &str) -> i64 {
        DateTime::parse_from_rfc3339(rfc3339)
            .unwrap()
            .timestamp_millis()
    }

    #[test]
    fn cadence_needs_exactly_one_of_cron_and_interval() {
        assert!(Cadence::parse(None, None).is_err());
        assert!(Cadence::parse(Some("* * * * *"), Some(60)).is_err());
        assert!(Cadence::parse(Some("  "), None).is_err());
    }

    #[test]
    fn cadence_refuses_short_intervals_and_bad_cron() {
        let err = Cadence::parse(None, Some(5)).unwrap_err();
        assert!(err.contains("at least 60"), "{err}");
        assert!(Cadence::parse(Some("not a cron"), None).is_err());
        let err = Cadence::parse(Some("0 0 * * * *"), None).unwrap_err();
        assert!(err.contains("five fields"), "{err}");
    }

    #[test]
    fn cron_next_is_strictly_after_and_in_utc() {
        let daily = Cadence::parse(Some("0 3 * * *"), None).unwrap();
        assert_eq!(
            daily.next_after(at("2026-12-09T02:59:00Z")).unwrap(),
            at("2026-12-09T03:00:00Z")
        );
        // Exactly on a due time, the next one is a day later.
        assert_eq!(
            daily.next_after(at("2026-12-09T03:00:00Z")).unwrap(),
            at("2026-12-10T03:00:00Z")
        );
    }

    #[test]
    fn interval_next_is_that_far_on() {
        let hourly = Cadence::parse(None, Some(3600)).unwrap();
        assert_eq!(hourly.next_after(1_000).unwrap(), 1_000 + 60 * MIN);
    }

    #[test]
    fn spec_validates_type_input_and_retry() {
        let ok = ScheduleSpec {
            job_type: "caches.refresh".into(),
            cron: Some("0 3 * * *".into()),
            interval_secs: None,
            input: Some(serde_json::json!({ "full": true })),
            enabled: None,
            missed: None,
            max_retries: Some(3),
            backoff_ms: Some(30_000),
        };
        assert!(ok.validate().is_ok());

        let reserved = ScheduleSpec {
            job_type: "happyview.reseal".into(),
            ..ok.clone()
        };
        assert!(reserved.validate().unwrap_err().contains("reserved"));

        let not_object = ScheduleSpec {
            input: Some(serde_json::json!([1])),
            ..ok.clone()
        };
        assert!(not_object.validate().unwrap_err().contains("object"));

        let negative = ScheduleSpec {
            max_retries: Some(-1),
            ..ok
        };
        assert!(negative.validate().is_err());
    }
}

#[cfg(test)]
mod db_tests {
    use super::*;
    use crate::jobs::db;
    use crate::test_support::{isolated_pools, test_state_with_pool_on};

    const MIN: i64 = 60_000;

    fn spec(job_type: &str) -> ScheduleSpec {
        ScheduleSpec {
            job_type: job_type.into(),
            cron: None,
            interval_secs: Some(3600),
            input: Some(serde_json::json!({ "from": "schedule" })),
            enabled: None,
            missed: None,
            max_retries: Some(2),
            backoff_ms: Some(10_000),
        }
    }

    /// Make schedule `id` due at `at_ms`, as if that much time had passed.
    async fn due_at(state: &AppState, id: &str, at_ms: i64) {
        let sql = adapt_sql(
            "UPDATE happyview_job_schedules SET next_run_at = ? WHERE id = ?",
            state.db_backend,
        );
        crate::db::query(&sql)
            .bind(at_ms)
            .bind(id)
            .execute(&state.db)
            .await
            .unwrap();
    }

    async fn job_count(state: &AppState, job_type: &str) -> i64 {
        let sql = adapt_sql(
            "SELECT COUNT(*) FROM happyview_jobs WHERE job_type = ?",
            state.db_backend,
        );
        let (n,): (i64,) = crate::db::query_as(&sql)
            .bind(job_type)
            .fetch_one(&state.db)
            .await
            .unwrap();
        n
    }

    fn entries(toml: &str) -> BTreeMap<String, JobScheduleEntry> {
        crate::config::project::parse_project_config(toml, std::path::Path::new("happyview.toml"))
            .unwrap()
            .jobs
    }

    /// happyview.toml's `[jobs]` creates its schedules, leaves an unchanged
    /// one (and an operator's pause) alone, updates a changed one, deletes a
    /// removed one, and never touches an admin schedule.
    #[tokio::test]
    async fn project_sync_owns_only_its_own_schedules() {
        for db in isolated_pools().await {
            let state = test_state_with_pool_on(db.pool.clone(), db.backend);
            put(&state, "admin.owned", &spec("caches.refresh"), "did:plc:op")
                .await
                .unwrap();

            let first = entries(
                "[jobs.\"wikidata.sync\"]\ncron = \"0 3 * * *\"\n\
                 [jobs.sweep]\njob_type = \"contribution.auto-accept\"\ninterval_secs = 3600\n\
                 [jobs.\"admin.owned\"]\ninterval_secs = 600\n",
            );
            let synced = sync_project(&state.db, state.db_backend, &first)
                .await
                .unwrap();
            assert_eq!(synced.created, vec!["sweep", "wikidata.sync"]);
            assert_eq!(synced.taken, vec!["admin.owned"]);

            let wikidata = get(&state, "wikidata.sync").await.unwrap().unwrap();
            assert_eq!(wikidata.job_type, "wikidata.sync");
            assert_eq!(wikidata.source, Source::Project);
            assert_eq!(wikidata.created_by, PROJECT_CREATOR);
            let sweep = get(&state, "sweep").await.unwrap().unwrap();
            assert_eq!(sweep.job_type, "contribution.auto-accept");
            let admin = get(&state, "admin.owned").await.unwrap().unwrap();
            assert_eq!(admin.source, Source::Admin);
            assert_eq!(admin.interval_secs, Some(3600));

            // An operator pauses the sweep; the next sync leaves it paused,
            // with its next run where it was.
            set_enabled(&state, "sweep", false).await.unwrap();
            due_at(&state, "wikidata.sync", 42).await;
            let again = sync_project(&state.db, state.db_backend, &first)
                .await
                .unwrap();
            assert_eq!(
                again,
                Synced {
                    taken: vec!["admin.owned".into()],
                    ..Synced::default()
                }
            );
            assert!(!get(&state, "sweep").await.unwrap().unwrap().enabled);
            assert_eq!(
                get(&state, "wikidata.sync")
                    .await
                    .unwrap()
                    .unwrap()
                    .next_run_at,
                42
            );

            // Changing an entry's input keeps its cadence's next run; dropping
            // an entry deletes its schedule.
            let second = entries(
                "[jobs.\"wikidata.sync\"]\ncron = \"0 3 * * *\"\ninput = { force = true }\n",
            );
            let synced = sync_project(&state.db, state.db_backend, &second)
                .await
                .unwrap();
            assert_eq!(synced.updated, vec!["wikidata.sync"]);
            assert_eq!(synced.deleted, vec!["sweep"]);
            let wikidata = get(&state, "wikidata.sync").await.unwrap().unwrap();
            assert_eq!(wikidata.input["force"], true);
            assert_eq!(wikidata.next_run_at, 42);
            assert!(get(&state, "sweep").await.unwrap().is_none());
            assert!(get(&state, "admin.owned").await.unwrap().is_some());

            // A new cadence starts again from now.
            let third = entries("[jobs.\"wikidata.sync\"]\ncron = \"0 4 * * *\"\n");
            sync_project(&state.db, state.db_backend, &third)
                .await
                .unwrap();
            assert!(
                get(&state, "wikidata.sync")
                    .await
                    .unwrap()
                    .unwrap()
                    .next_run_at
                    > now_millis()
            );
        }
    }

    /// Resuming starts the cadence again from now, so a schedule paused for
    /// a while doesn't fire at once.
    #[tokio::test]
    async fn resuming_moves_the_next_run_past_now() {
        for db in isolated_pools().await {
            let state = test_state_with_pool_on(db.pool.clone(), db.backend);
            put(
                &state,
                "caches.nightly",
                &spec("caches.refresh"),
                "did:plc:op",
            )
            .await
            .unwrap();
            let paused = set_enabled(&state, "caches.nightly", false)
                .await
                .unwrap()
                .unwrap();
            assert!(!paused.enabled);
            due_at(&state, "caches.nightly", 1).await;
            let resumed = set_enabled(&state, "caches.nightly", true)
                .await
                .unwrap()
                .unwrap();
            assert!(resumed.enabled);
            assert!(resumed.next_run_at > now_millis());
            assert!(
                set_enabled(&state, "missing", true)
                    .await
                    .unwrap()
                    .is_none()
            );
        }
    }

    #[test]
    fn project_diagnostics_name_bad_entries_and_missing_scripts() {
        let declared = entries(
            "[jobs.\"a.job\"]\ninterval_secs = 3600\n\
             [jobs.\"b.job\"]\ncron = \"0 3 * * *\"\n\
             [jobs.\"c.job\"]\ninterval_secs = 5\n",
        );
        let handled: std::collections::BTreeSet<String> =
            ["job.run:a.job".to_string(), "job.run:c.job".to_string()].into();
        let found: Vec<String> = project_diagnostics(&declared, &handled)
            .into_iter()
            .map(|d| d.to_string())
            .collect();
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(
            found
                .iter()
                .any(|d| d.contains("[jobs.\"b.job\"]") && d.contains("job.run:b.job")),
            "{found:?}"
        );
        assert!(
            found
                .iter()
                .any(|d| d.contains("[jobs.\"c.job\"]") && d.contains("at least 60")),
            "{found:?}"
        );
    }

    /// Two instances on one database tick at the same moment: the run is
    /// enqueued once, by whichever moved the schedule on first.
    #[tokio::test]
    async fn two_instances_enqueue_a_due_run_once() {
        for db in isolated_pools().await {
            let a = test_state_with_pool_on(db.pool.clone(), db.backend);
            let b = test_state_with_pool_on(db.pool.clone(), db.backend);
            let saved = put(&a, "caches.nightly", &spec("caches.refresh"), "did:plc:op")
                .await
                .unwrap();
            let now = now_millis();
            due_at(&a, &saved.id, now - 1_000).await;

            let (fa, fb) = tokio::join!(tick_at(&a, now), tick_at(&b, now));
            let fired: Vec<Fired> = fa
                .unwrap()
                .into_iter()
                .chain(fb.unwrap())
                .map(|(_, f)| f)
                .collect();
            let enqueued = fired
                .iter()
                .filter(|f| matches!(f, Fired::Enqueued(_)))
                .count();
            assert_eq!(enqueued, 1, "{:?} on {:?}", fired, db.backend);
            assert_eq!(job_count(&a, "caches.refresh").await, 1);

            // The job carries the schedule's input, policy and id.
            let after = get(&a, &saved.id).await.unwrap().unwrap();
            let job = db::get_job(&a, after.last_job_id.as_deref().unwrap())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(job.input["from"], "schedule");
            assert_eq!(job.max_retries, 2);
            assert_eq!(job.schedule_id.as_deref(), Some("caches.nightly"));
            // And the schedule moved on by its interval.
            assert_eq!(after.next_run_at, now + 60 * MIN);
            db.finish().await;
        }
    }

    /// A run still going when the next comes due isn't joined by a second.
    #[tokio::test]
    async fn a_run_still_active_is_not_doubled() {
        for db in isolated_pools().await {
            let state = test_state_with_pool_on(db.pool.clone(), db.backend);
            let saved = put(&state, "sync", &spec("sync.run"), "did:plc:op")
                .await
                .unwrap();
            let now = now_millis();
            due_at(&state, &saved.id, now - 1_000).await;
            let first = tick_at(&state, now).await.unwrap();
            assert!(matches!(first[0].1, Fired::Enqueued(_)), "{first:?}");

            due_at(&state, &saved.id, now).await;
            let second = tick_at(&state, now + 1).await.unwrap();
            assert!(matches!(second[0].1, Fired::StillRunning(_)), "{second:?}");
            assert_eq!(job_count(&state, "sync.run").await, 1);
            db.finish().await;
        }
    }

    /// A `skip` schedule found long overdue enqueues nothing and moves on; a
    /// `run_once` one enqueues one run.
    #[tokio::test]
    async fn missed_runs_follow_the_schedule() {
        for db in isolated_pools().await {
            let state = test_state_with_pool_on(db.pool.clone(), db.backend);
            let now = now_millis();

            let skip = ScheduleSpec {
                missed: Some(Missed::Skip),
                ..spec("prune.skip")
            };
            put(&state, "skip", &skip, "did:plc:op").await.unwrap();
            due_at(&state, "skip", now - 6 * 60 * MIN).await;

            put(&state, "once", &spec("prune.once"), "did:plc:op")
                .await
                .unwrap();
            due_at(&state, "once", now - 6 * 60 * MIN).await;

            let fired = tick_at(&state, now).await.unwrap();
            let of = |id: &str| fired.iter().find(|(s, _)| s == id).unwrap().1.clone();
            assert_eq!(of("skip"), Fired::SkippedMissed);
            assert!(matches!(of("once"), Fired::Enqueued(_)));
            assert_eq!(job_count(&state, "prune.skip").await, 0);
            assert_eq!(job_count(&state, "prune.once").await, 1);
            // Both are due again an interval from now, not from when missed.
            for id in ["skip", "once"] {
                assert_eq!(
                    get(&state, id).await.unwrap().unwrap().next_run_at,
                    now + 60 * MIN
                );
            }
            db.finish().await;
        }
    }

    /// A disabled schedule never fires, and deleting one stops it.
    #[tokio::test]
    async fn disabled_and_deleted_schedules_do_not_fire() {
        for db in isolated_pools().await {
            let state = test_state_with_pool_on(db.pool.clone(), db.backend);
            let now = now_millis();
            let off = ScheduleSpec {
                enabled: Some(false),
                ..spec("off.run")
            };
            put(&state, "off", &off, "did:plc:op").await.unwrap();
            due_at(&state, "off", now - 1_000).await;
            put(&state, "gone", &spec("gone.run"), "did:plc:op")
                .await
                .unwrap();
            due_at(&state, "gone", now - 1_000).await;
            assert!(delete(&state, "gone").await.unwrap());
            assert!(!delete(&state, "gone").await.unwrap());

            assert!(tick_at(&state, now).await.unwrap().is_empty());
            assert_eq!(job_count(&state, "off.run").await, 0);
            db.finish().await;
        }
    }

    /// A delayed job isn't claimed before its time.
    #[tokio::test]
    async fn a_delayed_job_waits_for_its_time() {
        for db in isolated_pools().await {
            let state = test_state_with_pool_on(db.pool.clone(), db.backend);
            let id = db::create_job_with(
                &state,
                "later.run",
                &serde_json::json!({}),
                "did:plc:op",
                false,
                None,
                None,
                db::JobOptions {
                    not_before_ms: Some(now_millis() + 60 * MIN),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            assert!(db::claim_next_job(&state, "w").await.unwrap().is_none());

            let sql = adapt_sql(
                "UPDATE happyview_jobs SET not_before = ? WHERE id = ?",
                state.db_backend,
            );
            crate::db::query(&sql)
                .bind(now_millis() - 1)
                .bind(&id)
                .execute(&state.db)
                .await
                .unwrap();
            let claimed = db::claim_next_job(&state, "w").await.unwrap().unwrap();
            assert_eq!(claimed.id, id);
            db.finish().await;
        }
    }

    /// A failing job with retries left goes back to pending behind a growing
    /// backoff, keeping its error, and fails once they're used up.
    #[tokio::test]
    async fn a_failing_job_retries_then_fails() {
        for db in isolated_pools().await {
            let state = test_state_with_pool_on(db.pool.clone(), db.backend);
            // No script answers this type, so every run fails.
            let id = db::create_job_with(
                &state,
                "missing.script",
                &serde_json::json!({}),
                "did:plc:op",
                false,
                None,
                None,
                db::JobOptions {
                    retry: db::RetryPolicy::new(2, Some(10_000)).unwrap(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            let make_due = adapt_sql(
                "UPDATE happyview_jobs SET not_before = NULL WHERE id = ?",
                state.db_backend,
            );

            let mut waits = Vec::new();
            for retry in 1..=2 {
                let before = now_millis();
                assert!(crate::jobs::worker::run_now(&state, &id).await.unwrap());
                let job = db::get_job(&state, &id).await.unwrap().unwrap();
                assert_eq!(job.status, "pending", "retry {retry}");
                assert_eq!(job.retries, retry);
                assert!(job.error.as_deref().unwrap().contains("no script"));
                waits.push(job.not_before.unwrap() - before);
                crate::db::query(&make_due)
                    .bind(&id)
                    .execute(&state.db)
                    .await
                    .unwrap();
            }
            // 10 s, then 20 s (give or take the run's own time).
            assert!((10_000..12_000).contains(&waits[0]), "{waits:?}");
            assert!((20_000..22_000).contains(&waits[1]), "{waits:?}");

            assert!(crate::jobs::worker::run_now(&state, &id).await.unwrap());
            let job = db::get_job(&state, &id).await.unwrap().unwrap();
            assert_eq!(job.status, "failed");
            assert_eq!(job.retries, 2);
            db.finish().await;
        }
    }

    #[test]
    fn backoff_doubles_and_caps() {
        assert_eq!(db::RetryPolicy::delay_ms(1_000, 1), 1_000);
        assert_eq!(db::RetryPolicy::delay_ms(1_000, 3), 4_000);
        assert_eq!(db::RetryPolicy::delay_ms(1_000, 40), db::MAX_BACKOFF_MS);
        assert!(db::RetryPolicy::new(0, None).unwrap().is_none());
        assert!(db::RetryPolicy::new(26, None).is_err());
        assert!(db::RetryPolicy::new(1, Some(10)).is_err());
    }
}
