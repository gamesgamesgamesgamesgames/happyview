//! Admin routes for a space DID's identity: its rotation keys and PLC
//! operations. See [`crate::spaces::identity`].
//!
//! What admins may do here is set in three settings, each off until a super
//! admin turns it on through [`put_setting`] (see [`Mode`]). Every action
//! that signs or exports needs the dashboard session, a reauth token
//! ([`crate::auth::reauth`]) and the space's DID typed into the request as
//! `confirmDid`. Everything that can be checked is checked before the token
//! is spent.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::IntoResponse;
use axum_extra::extract::cookie::Key;
use serde::Deserialize;

use crate::AppState;
use crate::error::AppError;
use crate::event_log::{EventLog, Severity};
use crate::spaces::identity::{self, Changes, Confirmations, Edit, IdentityView, Summary};
use crate::spaces::types::Space;

use super::auth::UserAuth;
use super::permissions::Permission;

/// Who may add a rotation key to a space's DID.
pub const ROTATION_KEYS_SETTING: &str = "space_handoff.rotation_keys";
/// Who may sign any other PLC operation for a space's DID.
pub const PLC_OPERATIONS_SETTING: &str = "space_handoff.plc_operations";
/// Who may export HappyView's rotation key for a space's DID.
pub const KEY_EXPORT_SETTING: &str = "space_handoff.key_export";

/// Who may move a space to another PDS, and bring it back.
pub const MIGRATE_SETTING: &str = "space_handoff.migrate";

/// The settings above, which only [`put_setting`] changes.
pub const SETTINGS: &[&str] = &[
    ROTATION_KEYS_SETTING,
    PLC_OPERATIONS_SETTING,
    KEY_EXPORT_SETTING,
    MIGRATE_SETTING,
    crate::spaces::handoff::legacy::SETTING,
    crate::spaces::owner_key::SETTING,
];

/// The protected audit event a change to one of [`SETTINGS`] writes.
pub const EVENT_SETTING: &str = "space_handoff.setting_changed";

/// Who a hand-off setting lets act. Owners acting on their own spaces come
/// with the owner-facing methods; until then `owner` is refused as a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Mode {
    /// No one. The default, and how an unreadable value is read.
    Off,
    /// Admins holding `spaces:manage-identity`.
    Admin,
}

impl Mode {
    fn parse(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some("admin") => Self::Admin,
            _ => Self::Off,
        }
    }
}

/// The mode `key` is set to.
pub async fn mode(state: &AppState, key: &str) -> Mode {
    Mode::parse(
        super::settings::get_setting(&state.db, key, state.db_backend)
            .await
            .as_deref(),
    )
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

pub(super) async fn load_space(state: &AppState, id: &str) -> Result<Space, AppError> {
    crate::spaces::db::get_space(&state.db, state.db_backend, id)
        .await?
        .ok_or_else(|| AppError::NotFound("Space not found".into()))
}

/// Who may sign or export, before anything about the space is looked up:
/// a dashboard user (not the hosting platform, an API key, or another
/// token) holding `spaces:manage-identity`, where the operator allows it.
pub(super) async fn authorize_caller(
    state: &AppState,
    auth: &UserAuth,
    headers: &HeaderMap,
    setting: &str,
) -> Result<(), AppError> {
    authorize_recovery(auth, headers).await?;
    require_mode(state, setting).await
}

/// [`authorize_caller`] without the setting, for routes that let an admin
/// settle a move already under way even after its setting is turned off.
pub(super) async fn authorize_recovery(
    auth: &UserAuth,
    headers: &HeaderMap,
) -> Result<(), AppError> {
    auth.require(Permission::SpacesManageIdentity).await?;
    if auth.is_platform {
        return Err(AppError::Forbidden(
            "the hosting platform can't act on a space's identity".into(),
        ));
    }
    if !crate::auth::reauth::by_session(headers) {
        return Err(AppError::Forbidden(
            "this action needs the dashboard session; an API key or token can't take it".into(),
        ));
    }
    Ok(())
}

/// The action a reauth sign-in confirms for `kind` on `target`, as the
/// dashboard names it in `reauth_for`: `rotation-keys:<space id>`,
/// `operations:<space id>`, `export:<space id>` or `setting:<key>`.
pub fn action(kind: &str, target: &str) -> String {
    format!("{kind}:{target}")
}

fn confirm_did(space: &Space, confirm_did: Option<&str>) -> Result<(), AppError> {
    if confirm_did == Some(space.did.as_str()) {
        Ok(())
    } else {
        Err(AppError::BadRequest(
            "confirmDid must be the space's DID".into(),
        ))
    }
}

/// GET /admin/spaces/{id}/identity
pub(super) async fn get_identity(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(id): Path<String>,
) -> Result<Json<IdentityView>, AppError> {
    auth.require(Permission::SpacesRead).await?;
    identity::charge_read(&auth.did)?;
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
    State(key): State<Key>,
    auth: UserAuth,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<AddRotationKeyBody>,
) -> Result<Json<Summary>, AppError> {
    authorize_caller(&state, &auth, &headers, ROTATION_KEYS_SETTING).await?;
    let space = load_space(&state, &id).await?;
    confirm_did(&space, body.confirm_did.as_deref())?;
    let edit = Edit::AddRotationKey {
        key: body.key.trim().to_string(),
        position: body.position,
    };
    // Settled first, so the update is built on the head as it will be.
    identity::check_limit(&state, &space.did).await?;
    let prepared = identity::prepare(&state, &space.did, &edit, Confirmations::default()).await?;
    crate::auth::reauth::consume(
        &state,
        &key,
        &auth.did,
        &action("rotation-keys", &space.id),
        &headers,
    )
    .await?;
    Ok(Json(identity::commit(&state, &auth.did, prepared).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct OperationBody {
    changes: Changes,
    /// Return what the update would change, without submitting it or
    /// needing a reauth token.
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    confirm_relinquish: bool,
    #[serde(default)]
    acknowledge_warnings: bool,
    confirm_did: Option<String>,
}

/// POST /admin/spaces/{id}/identity/operations
pub(super) async fn submit_operation(
    State(state): State<AppState>,
    State(key): State<Key>,
    auth: UserAuth,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<OperationBody>,
) -> Result<Json<Summary>, AppError> {
    authorize_caller(&state, &auth, &headers, PLC_OPERATIONS_SETTING).await?;
    let space = load_space(&state, &id).await?;
    let edit = Edit::Replace(body.changes);
    if body.dry_run {
        // A dry run reports what would be refused for want of confirmation
        // in the summary, rather than refusing.
        let confirm = Confirmations {
            relinquish: true,
            warnings: true,
        };
        identity::charge_read(&auth.did)?;
        let prepared = identity::dry_run(&state, &space.did, &edit, confirm).await?;
        return Ok(Json(prepared.summary));
    }
    confirm_did(&space, body.confirm_did.as_deref())?;
    let confirm = Confirmations {
        relinquish: body.confirm_relinquish,
        warnings: body.acknowledge_warnings,
    };
    identity::check_limit(&state, &space.did).await?;
    let prepared = identity::prepare(&state, &space.did, &edit, confirm).await?;
    crate::auth::reauth::consume(
        &state,
        &key,
        &auth.did,
        &action("operations", &space.id),
        &headers,
    )
    .await?;
    Ok(Json(identity::commit(&state, &auth.did, prepared).await?))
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
    State(key): State<Key>,
    auth: UserAuth,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<ExportBody>,
) -> Result<impl IntoResponse, AppError> {
    authorize_caller(&state, &auth, &headers, KEY_EXPORT_SETTING).await?;
    if !auth.is_super {
        return Err(AppError::Forbidden(
            "only a super admin can export a rotation key".into(),
        ));
    }
    let space = load_space(&state, &id).await?;
    confirm_did(&space, body.confirm_did.as_deref())?;
    identity::check_export(&state, &space.did).await?;
    crate::auth::reauth::consume(
        &state,
        &key,
        &auth.did,
        &action("export", &space.id),
        &headers,
    )
    .await?;
    let exported = identity::export_rotation_key(&state, &space.did, &auth.did).await?;
    Ok((
        [(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(exported),
    ))
}

#[derive(Deserialize)]
pub(super) struct SettingBody {
    value: String,
}

/// PUT /admin/spaces/identity-settings/{key}
///
/// The only way to change one of [`SETTINGS`]: a super admin, in the
/// dashboard session, with a reauth token. Each change is a protected audit
/// event.
pub(super) async fn put_setting(
    State(state): State<AppState>,
    State(cookie_key): State<Key>,
    auth: UserAuth,
    headers: HeaderMap,
    Path(key): Path<String>,
    Json(body): Json<SettingBody>,
) -> Result<StatusCode, AppError> {
    if !auth.is_super || auth.is_platform || auth.ticket.is_some() {
        return Err(AppError::Forbidden(
            "only a super admin can change this".into(),
        ));
    }
    if !crate::auth::reauth::by_session(&headers) {
        return Err(AppError::Forbidden(
            "this change needs the dashboard session; an API key or token can't make it".into(),
        ));
    }
    if !SETTINGS.contains(&key.as_str()) {
        return Err(AppError::NotFound(format!("no hand-off setting '{key}'")));
    }
    super::settings::refuse_if_locked(&key)?;
    let value = body.value.trim();
    // Creators' own settings are `off` or `on`; they never take `admin`,
    // and the admin settings never take `on`.
    let creators =
        key == crate::spaces::handoff::legacy::SETTING || key == crate::spaces::owner_key::SETTING;
    let allowed: &[&str] = if creators {
        &["off", "on"]
    } else {
        &["off", "admin"]
    };
    if !allowed.contains(&value) {
        return Err(AppError::BadRequest(format!(
            "the value must be '{}' or '{}'",
            allowed[0], allowed[1]
        )));
    }
    let previous = if creators {
        match super::settings::get_setting(&state.db, &key, state.db_backend)
            .await
            .as_deref()
            .map(str::trim)
        {
            Some("on") => "on",
            _ => "off",
        }
        .to_string()
    } else {
        format!("{:?}", mode(&state, &key).await).to_lowercase()
    };
    crate::auth::reauth::consume(
        &state,
        &cookie_key,
        &auth.did,
        &action("setting", &key),
        &headers,
    )
    .await?;

    let mut tx = crate::db::begin_write(&state.db, state.db_backend)
        .await
        .map_err(|e| AppError::Internal(format!("failed to start a transaction: {e}")))?;
    super::settings::put_setting(&mut *tx, &key, value, state.db_backend)
        .await
        .map_err(|e| AppError::Internal(format!("failed to store a setting: {e}")))?;
    crate::event_log::write_event(
        &mut *tx,
        &EventLog {
            event_type: EVENT_SETTING.into(),
            severity: Severity::Warn,
            actor_did: Some(auth.did.clone()),
            subject: Some(key.clone()),
            detail: serde_json::json!({
                "from": previous,
                "to": value,
            }),
        },
        state.db_backend,
    )
    .await
    .map_err(|e| AppError::Internal(format!("failed to record a setting change: {e}")))?;
    tx.commit()
        .await
        .map_err(|e| AppError::Internal(format!("failed to store a setting: {e}")))?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests;
