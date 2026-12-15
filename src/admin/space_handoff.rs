//! Admin routes that move a space to another PDS and bring it back. See
//! [`crate::spaces::handoff`].
//!
//! Gated as the identity routes are ([`super::space_identity`]): a dashboard
//! user holding `spaces:manage-identity`, the `space_handoff.migrate`
//! setting, a reauth token for the action, and the space's DID typed in.
//! Everything that can be checked is checked before the token is spent.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum_extra::extract::cookie::Key;
use serde::Deserialize;

use crate::AppState;
use crate::error::AppError;
use crate::spaces::handoff::{control, store};

use super::auth::UserAuth;
use super::space_identity::{
    MIGRATE_SETTING, action, authorize_caller, authorize_recovery, load_space,
};

/// POST /admin/spaces/{id}/handoff
pub(super) async fn start(
    State(state): State<AppState>,
    State(key): State<Key>,
    auth: UserAuth,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<control::StartRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), AppError> {
    authorize_caller(&state, &auth, &headers, MIGRATE_SETTING).await?;
    let space = load_space(&state, &id).await?;
    let checked = control::check_start(&state, &space, &body).await?;
    crate::auth::reauth::consume(
        &state,
        &key,
        &auth.did,
        &action("handoff", &space.id),
        &headers,
    )
    .await?;
    let handoff = control::start(&state, &auth.did, &space, &body, checked).await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(serde_json::json!({ "id": handoff })),
    ))
}

/// GET /admin/spaces/{id}/handoff: the newest hand-off of the space, and
/// where the space is hosted.
pub(super) async fn status(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    auth.require(super::permissions::Permission::SpacesManageIdentity)
        .await?;
    let space = load_space(&state, &id).await?;
    let hosting =
        crate::spaces::authority::space_hosting(&state.db, state.db_backend, &space).await?;
    let handoff = match store::latest(&state, &space.id).await? {
        Some(h) => Some(store::view(&state, h).await?),
        None => None,
    };
    Ok(Json(serde_json::json!({
        "hosting": hosting.as_str(),
        "handoff": handoff,
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ConfirmBody {
    confirm_did: Option<String>,
}

fn confirm(space: &crate::spaces::types::Space, body: &ConfirmBody) -> Result<(), AppError> {
    if body.confirm_did.as_deref() == Some(space.did.as_str()) {
        Ok(())
    } else {
        Err(AppError::BadRequest(
            "confirmDid must be the space's DID".into(),
        ))
    }
}

/// POST /admin/spaces/{id}/handoff/{handoff}/cancel
pub(super) async fn cancel(
    State(state): State<AppState>,
    State(key): State<Key>,
    auth: UserAuth,
    headers: HeaderMap,
    Path((id, handoff)): Path<(String, String)>,
    Json(body): Json<ConfirmBody>,
) -> Result<StatusCode, AppError> {
    authorize_recovery(&auth, &headers).await?;
    let space = load_space(&state, &id).await?;
    confirm(&space, &body)?;
    control::check_cancel(&state, &space, &handoff).await?;
    // Taken before the token is spent: a step holding it answers try-again.
    let guard = control::try_lock(&space.id).await?;
    crate::auth::reauth::consume(
        &state,
        &key,
        &auth.did,
        &action("handoff-cancel", &handoff),
        &headers,
    )
    .await?;
    control::cancel_locked(&state, &auth.did, &space, &handoff, guard).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// POST /admin/spaces/{id}/undelegate
pub(super) async fn undelegate(
    State(state): State<AppState>,
    State(key): State<Key>,
    auth: UserAuth,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<ConfirmBody>,
) -> Result<StatusCode, AppError> {
    authorize_caller(&state, &auth, &headers, MIGRATE_SETTING).await?;
    let space = load_space(&state, &id).await?;
    confirm(&space, &body)?;
    control::check_undelegate(&state, &space).await?;
    let guard = control::try_lock(&space.id).await?;
    crate::auth::reauth::consume(
        &state,
        &key,
        &auth.did,
        &action("undelegate", &space.id),
        &headers,
    )
    .await?;
    control::undelegate_with(&state, &auth.did, &space, guard).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// POST /admin/spaces/{id}/move/finish: finish a move to the creator's PDS
/// that is held over a repo already there, taking that repo as it is and
/// keeping the creator's records here as stranded.
pub(super) async fn finish_move(
    State(state): State<AppState>,
    State(key): State<Key>,
    auth: UserAuth,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<ConfirmBody>,
) -> Result<StatusCode, AppError> {
    held_move(&state, &key, &auth, &headers, &id, &body, true).await
}

/// POST /admin/spaces/{id}/move/abandon: abandon a move to the creator's PDS
/// that hasn't switched, held or not, deleting the copy it made there (once
/// shown to be its own) and hosting the space here again.
pub(super) async fn abandon_move(
    State(state): State<AppState>,
    State(key): State<Key>,
    auth: UserAuth,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<ConfirmBody>,
) -> Result<StatusCode, AppError> {
    held_move(&state, &key, &auth, &headers, &id, &body, false).await
}

#[allow(clippy::too_many_arguments)]
async fn held_move(
    state: &AppState,
    key: &Key,
    auth: &UserAuth,
    headers: &HeaderMap,
    id: &str,
    body: &ConfirmBody,
    finish: bool,
) -> Result<StatusCode, AppError> {
    use crate::spaces::handoff::legacy;
    authorize_recovery(auth, headers).await?;
    let space = load_space(state, id).await?;
    confirm(&space, body)?;
    if finish {
        legacy::check_held(state, &space).await?;
    } else {
        legacy::check_abandon(state, &space).await?;
    }
    let guard = control::try_lock(&space.id).await?;
    let kind = if finish {
        "move-finish"
    } else {
        "move-abandon"
    };
    crate::auth::reauth::consume(state, key, &auth.did, &action(kind, &space.id), headers).await?;
    if finish {
        legacy::finish_held(state, &auth.did, &space, guard).await?;
    } else {
        legacy::abandon_held(state, &auth.did, &space, guard).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ReleaseBody {
    confirm_did: Option<String>,
    /// What the admin checked to find no space at the move's address on
    /// the creator's PDS, for when only an anonymous check can be made.
    confirm_copy_removed: Option<String>,
}

/// POST /admin/spaces/{id}/move/release: host a held move's space here
/// again, once the creator's PDS answers that no space is at its address.
/// While one is, nothing changes and the answer shows what is there.
pub(super) async fn release_move(
    State(state): State<AppState>,
    State(key): State<Key>,
    auth: UserAuth,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<ReleaseBody>,
) -> Result<axum::response::Response, AppError> {
    use crate::spaces::handoff::legacy;
    use axum::response::IntoResponse;
    authorize_recovery(&auth, &headers).await?;
    let space = load_space(&state, &id).await?;
    confirm(
        &space,
        &ConfirmBody {
            confirm_did: body.confirm_did.clone(),
        },
    )?;
    legacy::check_release(&state, &space).await?;
    // Held from the check through the release, so what was found stands.
    let guard = control::try_lock(&space.id).await?;
    let released =
        legacy::what_remains(&state, &space, body.confirm_copy_removed.as_deref()).await?;
    // Refused before the token is spent, which is left for the next try.
    if let legacy::Release::CopyRemains(found) = released {
        let mut body = found;
        body["error"] = "CopyRemains".into();
        body["message"] =
            "a space is, or may be, still at this address on the creator's PDS".into();
        return Ok((StatusCode::CONFLICT, Json(body)).into_response());
    }
    crate::auth::reauth::consume(
        &state,
        &key,
        &auth.did,
        &action("move-release", &space.id),
        &headers,
    )
    .await?;
    legacy::release_now(&state, &auth.did, &space, &released, &guard).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// POST /admin/spaces/{id}/move/cancel: cancel a move to the creator's PDS
/// before its import is sent.
pub(super) async fn cancel_move(
    State(state): State<AppState>,
    State(key): State<Key>,
    auth: UserAuth,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<ConfirmBody>,
) -> Result<StatusCode, AppError> {
    use crate::spaces::handoff::legacy;
    authorize_recovery(&auth, &headers).await?;
    let space = load_space(&state, &id).await?;
    confirm(&space, &body)?;
    legacy::check_cancel(&state, &space).await?;
    let guard = control::try_lock(&space.id).await?;
    crate::auth::reauth::consume(
        &state,
        &key,
        &auth.did,
        &action("move-cancel", &space.id),
        &headers,
    )
    .await?;
    legacy::cancel(&state, &auth.did, &space, guard).await?;
    Ok(StatusCode::NO_CONTENT)
}
