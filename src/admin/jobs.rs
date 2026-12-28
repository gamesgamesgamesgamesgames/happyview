use axum::Json;
use axum::extract::{Path, Query, State};
use serde::Deserialize;

use crate::AppState;
use crate::error::AppError;
use crate::event_log::{EventLog, Severity, log_event};
use crate::jobs;
use happyview_provider::JobHookStats;

use super::auth::UserAuth;
use super::list_params::{self, Dir};
use super::permissions::Permission;

/// `GET /admin/jobs`'s filters, search, order and page. See
/// [`super::list_params`] for the parameters every list shares.
#[derive(Deserialize)]
pub struct ListJobsQuery {
    pub status: Option<String>,
    pub limit: Option<i64>,
    pub cursor: Option<String>,
    /// Only jobs of this type, such as `happyview.delete-collection`, or
    /// `happyview.backfill` for backfills.
    #[serde(rename = "type")]
    pub job_type: Option<String>,
    /// Matched, ignoring case, against the id, the type and the error.
    pub q: Option<String>,
    /// `created_at`, the only order jobs are listed in.
    pub sort: Option<String>,
    /// `desc` (newest first, the default) or `asc`.
    pub dir: Option<Dir>,
    /// `backfills` lists the record source's backfills among the jobs.
    /// Needs `backfill:read`.
    pub include: Option<String>,
    /// `progress` answers each job with only its id, type, status and
    /// progress summary: what a page polling running jobs needs.
    pub fields: Option<String>,
}

/// The `job_type` a backfill is listed under.
const BACKFILL_TYPE: &str = "happyview.backfill";

pub async fn list_jobs(
    State(state): State<AppState>,
    auth: UserAuth,
    Query(query): Query<ListJobsQuery>,
) -> Result<Json<serde_json::Value>, AppError> {
    auth.require(Permission::JobsRead).await?;
    list_params::sort_key(query.sort.as_deref(), &["created_at"])?;
    let with_backfills = match query.include.as_deref() {
        None => false,
        Some("backfills") => true,
        Some(_) => return Err(AppError::BadRequest("include must be backfills".into())),
    };
    if with_backfills {
        auth.require(Permission::BackfillRead).await?;
    }
    let progress_only = match query.fields.as_deref() {
        None => false,
        Some("progress") => true,
        Some(_) => return Err(AppError::BadRequest("fields must be progress".into())),
    };
    let q = query.q.as_deref().map(str::trim).filter(|q| !q.is_empty());
    let filter = jobs::db::JobListFilter {
        status: query.status.as_deref(),
        job_type: query.job_type.as_deref(),
        q,
        oldest_first: query.dir == Some(Dir::Asc),
    };

    let limit = query.limit.unwrap_or(50).clamp(1, 100);
    let (jobs_list, cursor) =
        jobs::db::list_jobs_filtered(&state, &filter, limit, query.cursor.as_deref()).await?;
    let mut rows: Vec<(String, String, serde_json::Value)> = jobs_list
        .into_iter()
        .map(|job| {
            let key = (job.created_at.clone(), job.id.clone());
            (key.0, key.1, job_row(&state, job))
        })
        .collect();

    let cursor = if with_backfills && filter.job_type.is_none_or(|t| t == BACKFILL_TYPE) {
        // A page of jobs and the backfills that fall in the same stretch,
        // merged by `(created_at, id)`; the cursor works across both.
        let after = query.cursor.as_deref().map(jobs::db::parse_jobs_cursor);
        let backfills = state
            .source
            .backfill_jobs()
            .await
            .map_err(|e| AppError::Internal(format!("failed to list backfills: {e}")))?;
        let jobs_had_more = cursor.is_some();
        for backfill in backfills {
            let Some(row) = backfill_row(backfill, &filter, state.db_backend) else {
                continue;
            };
            if let Some((at, id)) = after {
                let beyond = if filter.oldest_first {
                    (row.0.as_str(), row.1.as_str()) > (at, id.unwrap_or("\u{10FFFF}"))
                } else {
                    (row.0.as_str(), row.1.as_str()) < (at, id.unwrap_or(""))
                };
                if !beyond {
                    continue;
                }
            }
            rows.push(row);
        }
        rows.sort_by(|a, b| {
            let by = (a.0.as_str(), a.1.as_str()).cmp(&(b.0.as_str(), b.1.as_str()));
            if filter.oldest_first {
                by
            } else {
                by.reverse()
            }
        });
        // When the jobs' own page is full it holds exactly `limit` jobs, so
        // the first `limit` merged rows end at or before the last of them,
        // and no job not yet fetched falls inside this page.
        let more = rows.len() > limit as usize || jobs_had_more;
        rows.truncate(limit as usize);
        if more {
            rows.last().map(|(at, id, _)| jobs::db::jobs_cursor(at, id))
        } else {
            None
        }
    } else {
        cursor
    };

    let jobs: Vec<serde_json::Value> = rows
        .into_iter()
        .map(|(_, _, row)| {
            if progress_only {
                serde_json::json!({
                    "id": row["id"],
                    "job_type": row["job_type"],
                    "status": row["status"],
                    "progress_summary": row["progress_summary"],
                })
            } else {
                row
            }
        })
        .collect();
    Ok(Json(serde_json::json!({
        "jobs": jobs,
        "cursor": cursor,
    })))
}

/// A job as the list and detail answer it: the job as stored, with its
/// progress also as a [`jobs::progress::ProgressSummary`] (or `null`),
/// its rate and ETA from the job's live stats.
fn job_row(state: &AppState, job: jobs::Job) -> serde_json::Value {
    let summary = jobs::progress::summarize(&job.job_type, &job.progress)
        .map(|s| s.with_stats(state.metrics.job_stats(&job.id).as_ref()));
    let mut row = serde_json::to_value(job).unwrap_or_default();
    row["progress_summary"] = serde_json::to_value(summary).unwrap_or_default();
    row
}

/// A backfill as a job-list row keyed for merging, or `None` when `filter`
/// leaves it out. Its `created_at` is written the way jobs' are, so the two
/// sort and page together.
fn backfill_row(
    backfill: happyview_provider::SourceJob,
    filter: &jobs::db::JobListFilter<'_>,
    backend: crate::db::DatabaseBackend,
) -> Option<(String, String, serde_json::Value)> {
    if filter.status.is_some_and(|s| s != backfill.status)
        || filter.job_type.is_some_and(|t| t != backfill.job_type)
    {
        return None;
    }
    if let Some(q) = filter.q {
        let fold = |text: &str| jobs::db::fold_like_the_database(text, backend);
        let q = fold(q);
        let hit = [
            Some(backfill.id.as_str()),
            Some(backfill.job_type.as_str()),
            backfill.error.as_deref(),
            backfill.input.get("collection").and_then(|c| c.as_str()),
        ]
        .into_iter()
        .flatten()
        .any(|field| fold(field).contains(&q));
        if !hit {
            return None;
        }
    }
    let created_at = match crate::db::read_timestamp(&backfill.created_at) {
        Some(at) => at.to_rfc3339(),
        None => {
            tracing::warn!(backfill = %backfill.id, created_at = %backfill.created_at, "a backfill's created_at isn't a time; listing it as written");
            backfill.created_at.clone()
        }
    };
    let job = jobs::Job {
        id: backfill.id.clone(),
        job_type: backfill.job_type,
        status: backfill.status,
        input: backfill.input,
        progress: backfill.progress,
        result: None,
        error: backfill.error,
        created_by: String::new(),
        started_at: backfill.started_at,
        completed_at: backfill.completed_at,
        created_at: created_at.clone(),
        inherit_auth: false,
        api_client_id: None,
        dpop_key_id: None,
        attempt: 1,
        retries: 0,
        max_retries: 0,
        not_before: None,
        schedule_id: None,
    };
    let stats = ["hooks", "hook_stats"]
        .iter()
        .find_map(|key| serde_json::from_value::<JobHookStats>(backfill.detail[key].clone()).ok());
    let summary = jobs::progress::backfill_summary(&job.status, &job.progress, stats.as_ref());
    let mut row = serde_json::to_value(job).ok()?;
    row["progress_summary"] = serde_json::to_value(summary).unwrap_or_default();
    row["backfill"] = backfill.detail;
    Some((created_at, backfill.id, row))
}

pub async fn get_job(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    auth.require(Permission::JobsRead).await?;

    let job = jobs::db::get_job(&state, &id)
        .await?
        .ok_or_else(|| AppError::NotFound("job not found".into()))?;

    Ok(Json(job_row(&state, job)))
}

pub async fn cancel_job(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    auth.require(Permission::JobsManage).await?;

    let job = jobs::db::get_job(&state, &id)
        .await?
        .ok_or_else(|| AppError::NotFound("job not found".into()))?;

    refuse_handoff(&job)?;
    // Each write lands only on the status it was read against: a job that
    // finished meanwhile must not be marked as cancelling.
    let to = match job.status.as_str() {
        "running" => "cancelling",
        "pending" | "paused" => "cancelled",
        _ => {
            return Err(AppError::Conflict(format!(
                "cannot cancel job with status: {}",
                job.status
            )));
        }
    };
    if !jobs::db::change_status(&state, &id, &job.status, to).await? {
        return Err(moved_on());
    }
    // A migration cancelled without running again may have left records on
    // the user's PDS from an earlier run (a pause, or a wait the PDS asked
    // for). A run of its own removes them; a running one does so itself.
    if to == "cancelled" && job.job_type == jobs::native::migrate_space_repo::JOB_TYPE {
        jobs::native::migrate_space_repo::clean_up_after_cancel(&state, &job).await;
    }
    Ok(Json(serde_json::json!({ "status": to })))
}

/// A space hand-off is stopped only through its own cancel, which decides
/// from the space's DID whether to unfreeze it or bring the DID back.
/// Stopped here, it would leave the space frozen.
fn refuse_handoff(job: &jobs::Job) -> Result<(), AppError> {
    if job.job_type == crate::spaces::handoff::job::JOB_TYPE {
        return Err(AppError::Conflict(
            "a space hand-off can't be cancelled or paused as a job; cancel it with POST /admin/spaces/{id}/handoff/{handoff}/cancel, or a move to the creator's PDS with POST /admin/spaces/{id}/move/cancel".into(),
        ));
    }
    Ok(())
}

pub async fn pause_job(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    auth.require(Permission::JobsManage).await?;

    let job = jobs::db::get_job(&state, &id)
        .await?
        .ok_or_else(|| AppError::NotFound("job not found".into()))?;

    refuse_handoff(&job)?;
    if job.status != "running" {
        return Err(AppError::Conflict(format!(
            "cannot pause job with status: {}",
            job.status
        )));
    }

    if !jobs::db::change_status(&state, &id, "running", "pausing").await? {
        return Err(moved_on());
    }
    Ok(Json(serde_json::json!({ "status": "pausing" })))
}

pub async fn resume_job(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    auth.require(Permission::JobsManage).await?;

    let job = jobs::db::get_job(&state, &id)
        .await?
        .ok_or_else(|| AppError::NotFound("job not found".into()))?;

    if job.status != "paused" {
        return Err(AppError::Conflict(format!(
            "cannot resume job with status: {}",
            job.status
        )));
    }

    if !jobs::db::change_status(&state, &id, "paused", "pending").await? {
        return Err(moved_on());
    }
    Ok(Json(serde_json::json!({ "status": "pending" })))
}

pub async fn retry_job(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    auth.require(Permission::JobsManage).await?;

    let job = jobs::db::get_job(&state, &id)
        .await?
        .ok_or_else(|| AppError::NotFound("job not found".into()))?;

    if job.job_type == crate::spaces::handoff::job::JOB_TYPE {
        return Err(AppError::Conflict(
            "a space hand-off can't be retried as a job; start the hand-off again".into(),
        ));
    }
    if job.status != "failed" {
        return Err(AppError::Conflict(format!(
            "only a failed job can be retried; this one is {}",
            job.status
        )));
    }

    match jobs::db::retry_failed_job(&state, &id).await? {
        jobs::db::Retried::Queued => {}
        jobs::db::Retried::MovedOn => return Err(moved_on()),
        jobs::db::Retried::AlreadyActive(other) => {
            return Err(AppError::Conflict(format!(
                "job {other} does the same work and is already queued or running"
            )));
        }
    }

    log_event(
        &state.db,
        EventLog {
            event_type: "job.retried".to_string(),
            severity: Severity::Info,
            actor_did: Some(auth.did.clone()),
            subject: Some(job.job_type.clone()),
            detail: serde_json::json!({
                "job_id": job.id,
                "error": job.error,
            }),
        },
        state.db_backend,
    )
    .await;

    Ok(Json(serde_json::json!({ "status": "pending" })))
}

/// The job's status changed between reading it and acting on it.
fn moved_on() -> AppError {
    AppError::Conflict("the job's status changed; reload and try again".into())
}

#[derive(Deserialize)]
pub struct ListJobLogsQuery {
    pub limit: Option<i64>,
    pub cursor: Option<String>,
}

pub async fn list_job_logs(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(id): Path<String>,
    Query(query): Query<ListJobLogsQuery>,
) -> Result<Json<serde_json::Value>, AppError> {
    auth.require(Permission::JobsRead).await?;

    let limit = query.limit.unwrap_or(100).clamp(1, 500);
    let (logs, cursor) = jobs::logs::list_logs(
        &state.db,
        state.db_backend,
        &id,
        limit,
        query.cursor.as_deref(),
    )
    .await?;

    Ok(Json(serde_json::json!({
        "logs": logs,
        "cursor": cursor,
    })))
}
