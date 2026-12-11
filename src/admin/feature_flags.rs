use axum::Json;
use axum::extract::{Path, State};

use crate::AppState;
use crate::error::AppError;
use crate::feature_flags;

use super::auth::UserAuth;
use super::permissions::Permission;
use super::settings::{SettingWrite, refuse_if_locked, write_audited};

pub(super) async fn list(
    State(state): State<AppState>,
    auth: UserAuth,
) -> Result<Json<Vec<feature_flags::FeatureFlagStatus>>, AppError> {
    auth.require(Permission::SettingsManage).await?;
    let flags = feature_flags::list_flags(&state.db, state.db_backend).await;
    Ok(Json(flags))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SetFlagBody {
    enabled: bool,
}

/// PUT /admin/feature-flags/{name}: turn a flag on or off, and answer its
/// status. A change is recorded in the event log, as a change through
/// /admin/settings is.
pub(super) async fn set(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(name): Path<String>,
    Json(body): Json<SetFlagBody>,
) -> Result<Json<feature_flags::FeatureFlagStatus>, AppError> {
    auth.require(Permission::SettingsManage).await?;
    if !feature_flags::is_known(&name) {
        return Err(AppError::NotFound(format!(
            "no feature flag named '{name}'"
        )));
    }
    refuse_if_locked(&name)?;
    let value = if body.enabled { "true" } else { "false" };
    write_audited(
        &state.db,
        state.db_backend,
        &auth.did,
        &name,
        SettingWrite::Put(value),
    )
    .await?;
    feature_flags::flag_status(&state.db, state.db_backend, &name)
        .await
        .map(Json)
        .ok_or_else(|| AppError::Internal(format!("feature flag '{name}' vanished")))
}
