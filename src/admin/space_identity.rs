//! Admin routes for a space DID's identity: its rotation keys and PLC
//! operations. See [`crate::spaces::identity`].
//!
//! What an operator lets admins do here is set in three settings, each off
//! until changed (see [`Mode`]). Every action that signs or exports needs a
//! reauth token ([`crate::auth::reauth`]) and the space's DID typed into the
//! request as `confirmDid`.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::IntoResponse;
use serde::Deserialize;

use crate::AppState;
use crate::error::AppError;
use crate::spaces::identity::{self, Changes, IdentityView, Summary};
use crate::spaces::types::Space;

use super::auth::UserAuth;
use super::permissions::Permission;

/// Who may add a rotation key to a space's DID.
pub const ROTATION_KEYS_SETTING: &str = "space_handoff.rotation_keys";
/// Who may sign any other PLC operation for a space's DID.
pub const PLC_OPERATIONS_SETTING: &str = "space_handoff.plc_operations";
/// Who may export HappyView's rotation key for a space's DID.
pub const KEY_EXPORT_SETTING: &str = "space_handoff.key_export";

/// Who a hand-off setting lets act.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Mode {
    /// No one. The default, and how an unreadable value is read.
    Off,
    /// Admins holding `spaces:manage-identity`.
    Admin,
    /// Admins, and each space's creator for their own space.
    Owner,
}

impl Mode {
    fn parse(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some("admin") => Self::Admin,
            Some("owner") => Self::Owner,
            _ => Self::Off,
        }
    }
}

/// The mode `key` is set to. Key export never reaches owners, whatever the
/// setting says.
pub async fn mode(state: &AppState, key: &str) -> Mode {
    let mode = Mode::parse(
        super::settings::get_setting(&state.db, key, state.db_backend)
            .await
            .as_deref(),
    );
    if key == KEY_EXPORT_SETTING {
        mode.min(Mode::Admin)
    } else {
        mode
    }
}

async fn require_mode(state: &AppState, key: &str) -> Result<(), AppError> {
    if mode(state, key).await >= Mode::Admin {
        Ok(())
    } else {
        Err(AppError::Forbidden(format!(
            "this instance's operator hasn't enabled this ({key})"
        )))
    }
}

async fn load_space(state: &AppState, id: &str) -> Result<Space, AppError> {
    crate::spaces::db::get_space(&state.db, state.db_backend, id)
        .await?
        .ok_or_else(|| AppError::NotFound("Space not found".into()))
}

/// The checks every signing or exporting action makes, in order: the
/// permission, the operator's setting, the typed DID, then the reauth token,
/// which is spent last so a request refused for another reason keeps it.
async fn authorize_sensitive(
    state: &AppState,
    auth: &UserAuth,
    headers: &HeaderMap,
    setting: &str,
    space: &Space,
    confirm_did: Option<&str>,
) -> Result<(), AppError> {
    auth.require(Permission::SpacesManageIdentity).await?;
    if auth.is_platform {
        return Err(AppError::Forbidden(
            "the hosting platform can't act on a space's identity".into(),
        ));
    }
    require_mode(state, setting).await?;
    if confirm_did != Some(space.did.as_str()) {
        return Err(AppError::BadRequest(
            "confirmDid must be the space's DID".into(),
        ));
    }
    crate::auth::reauth::consume(state, &auth.did, headers).await
}

/// GET /admin/spaces/{id}/identity
pub(super) async fn get_identity(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(id): Path<String>,
) -> Result<Json<IdentityView>, AppError> {
    auth.require(Permission::SpacesRead).await?;
    let space = load_space(&state, &id).await?;
    Ok(Json(identity::view(&state, &space.did).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AddRotationKeyBody {
    key: String,
    /// 0 is the highest authority, and the default.
    position: Option<usize>,
    confirm_did: Option<String>,
}

/// POST /admin/spaces/{id}/identity/rotation-keys
pub(super) async fn add_rotation_key(
    State(state): State<AppState>,
    auth: UserAuth,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<AddRotationKeyBody>,
) -> Result<Json<Summary>, AppError> {
    let space = load_space(&state, &id).await?;
    authorize_sensitive(
        &state,
        &auth,
        &headers,
        ROTATION_KEYS_SETTING,
        &space,
        body.confirm_did.as_deref(),
    )
    .await?;
    let changes =
        identity::with_rotation_key(&state, &space.did, body.key.trim(), body.position).await?;
    Ok(Json(
        identity::submit(&state, &space.did, &auth.did, &changes, false).await?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct OperationBody {
    changes: Changes,
    /// Return what the update would change, without signing it for
    /// submission or needing a reauth token.
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    confirm_relinquish: bool,
    confirm_did: Option<String>,
}

/// POST /admin/spaces/{id}/identity/operations
pub(super) async fn submit_operation(
    State(state): State<AppState>,
    auth: UserAuth,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<OperationBody>,
) -> Result<Json<Summary>, AppError> {
    let space = load_space(&state, &id).await?;
    if body.dry_run {
        auth.require(Permission::SpacesManageIdentity).await?;
        require_mode(&state, PLC_OPERATIONS_SETTING).await?;
        let prepared = identity::prepare(&state, &space.did, &body.changes).await?;
        return Ok(Json(prepared.summary));
    }
    authorize_sensitive(
        &state,
        &auth,
        &headers,
        PLC_OPERATIONS_SETTING,
        &space,
        body.confirm_did.as_deref(),
    )
    .await?;
    Ok(Json(
        identity::submit(
            &state,
            &space.did,
            &auth.did,
            &body.changes,
            body.confirm_relinquish,
        )
        .await?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ExportBody {
    confirm_did: Option<String>,
}

/// POST /admin/spaces/{id}/identity/export-rotation-key
///
/// Super admins only, on top of `spaces:manage-identity`.
pub(super) async fn export_rotation_key(
    State(state): State<AppState>,
    auth: UserAuth,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<ExportBody>,
) -> Result<impl IntoResponse, AppError> {
    let space = load_space(&state, &id).await?;
    if !auth.is_super {
        return Err(AppError::Forbidden(
            "only a super admin can export a rotation key".into(),
        ));
    }
    authorize_sensitive(
        &state,
        &auth,
        &headers,
        KEY_EXPORT_SETTING,
        &space,
        body.confirm_did.as_deref(),
    )
    .await?;
    let exported = identity::export_rotation_key(&state, &space.did, &auth.did).await?;
    Ok((
        [(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(exported),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anything_but_admin_or_owner_is_off() {
        assert_eq!(Mode::parse(None), Mode::Off);
        assert_eq!(Mode::parse(Some("")), Mode::Off);
        assert_eq!(Mode::parse(Some("on")), Mode::Off);
        assert_eq!(Mode::parse(Some("admin")), Mode::Admin);
        assert_eq!(Mode::parse(Some(" owner ")), Mode::Owner);
    }

    #[tokio::test]
    async fn key_export_never_reaches_owners() {
        let state = crate::test_support::test_state_with_pool(
            crate::test_support::migrated_memory_pool().await,
        );
        super::super::settings::put_setting(
            &state.db,
            KEY_EXPORT_SETTING,
            "owner",
            state.db_backend,
        )
        .await
        .unwrap();
        assert_eq!(mode(&state, KEY_EXPORT_SETTING).await, Mode::Admin);
        super::super::settings::put_setting(
            &state.db,
            ROTATION_KEYS_SETTING,
            "owner",
            state.db_backend,
        )
        .await
        .unwrap();
        assert_eq!(mode(&state, ROTATION_KEYS_SETTING).await, Mode::Owner);
    }
}
