//! `/admin/job-schedules`: recurring job schedules (HAP-187). See
//! [`crate::jobs::schedule`] for how they run.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;

use crate::AppState;
use crate::error::AppError;
use crate::jobs::schedule::{self, ScheduleSpec};

use super::auth::UserAuth;
use super::permissions::Permission;

/// A schedule's id: what an operator names it, and what project mode keys
/// its `[jobs]` entries by. The same grammar as a job type.
fn check_id(id: &str) -> Result<(), AppError> {
    crate::jobs::validate_job_type(id)
        .map_err(|e| AppError::BadRequest(e.replace("job type", "schedule id")))
}

/// `GET /admin/job-schedules`
pub async fn list_schedules(
    State(state): State<AppState>,
    auth: UserAuth,
) -> Result<Json<serde_json::Value>, AppError> {
    auth.require(Permission::JobsRead).await?;
    let schedules = schedule::list(&state).await?;
    Ok(Json(serde_json::json!({ "schedules": schedules })))
}

/// `GET /admin/job-schedules/{id}`
pub async fn get_schedule(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(id): Path<String>,
) -> Result<Json<schedule::Schedule>, AppError> {
    auth.require(Permission::JobsRead).await?;
    schedule::get(&state, &id)
        .await?
        .map(Json)
        .ok_or_else(|| AppError::NotFound("job schedule not found".into()))
}

/// `PUT /admin/job-schedules/{id}`: create or replace a schedule. It enqueues
/// jobs on its own from then on, so it needs both `jobs:create` and
/// `jobs:manage`.
pub async fn put_schedule(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(id): Path<String>,
    Json(spec): Json<ScheduleSpec>,
) -> Result<Json<schedule::Schedule>, AppError> {
    auth.require(Permission::JobsCreate).await?;
    auth.require(Permission::JobsManage).await?;
    check_id(&id)?;
    refuse_project(&state, &id).await?;
    let saved = schedule::put(&state, &id, &spec, &auth.did).await?;
    Ok(Json(saved))
}

/// `DELETE /admin/job-schedules/{id}`. Jobs it already enqueued are left
/// alone.
pub async fn delete_schedule(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(id): Path<String>,
) -> Result<StatusCode, AppError> {
    auth.require(Permission::JobsManage).await?;
    refuse_project(&state, &id).await?;
    if schedule::delete(&state, &id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(AppError::NotFound("job schedule not found".into()))
    }
}

/// happyview.toml owns a project schedule, and its next deploy would undo an
/// edit made here, so the admin API only pauses and resumes one.
async fn refuse_project(state: &AppState, id: &str) -> Result<(), AppError> {
    match schedule::get(state, id).await? {
        Some(s) if s.source == schedule::Source::Project => Err(AppError::Conflict(format!(
            "job schedule {id} is declared in happyview.toml; change it there, or pause it"
        ))),
        Some(s) if s.source == schedule::Source::Cache => Err(AppError::Conflict(format!(
            "job schedule {id} refreshes a warm XRPC cache; change the cache, or pause it"
        ))),
        _ => Ok(()),
    }
}

/// `POST /admin/job-schedules/{id}/pause`: stop enqueuing runs until resumed.
/// Works on any schedule, a project one included.
pub async fn pause_schedule(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(id): Path<String>,
) -> Result<Json<schedule::Schedule>, AppError> {
    auth.require(Permission::JobsManage).await?;
    schedule::set_enabled(&state, &id, false)
        .await?
        .map(Json)
        .ok_or_else(|| AppError::NotFound("job schedule not found".into()))
}

/// `POST /admin/job-schedules/{id}/resume`: start enqueuing runs again, from
/// the next time the schedule comes due.
pub async fn resume_schedule(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(id): Path<String>,
) -> Result<Json<schedule::Schedule>, AppError> {
    auth.require(Permission::JobsManage).await?;
    schedule::set_enabled(&state, &id, true)
        .await?
        .map(Json)
        .ok_or_else(|| AppError::NotFound("job schedule not found".into()))
}
