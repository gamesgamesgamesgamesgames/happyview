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
    if schedule::delete(&state, &id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(AppError::NotFound("job schedule not found".into()))
    }
}
