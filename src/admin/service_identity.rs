use axum::{Json, extract::State, http::StatusCode};

use crate::AppState;
use crate::error::AppError;
use crate::event_log::{EventLog, Severity, log_event};
use crate::service_identity::{IdentityMode, get_identity, upsert_identity};

use super::auth::UserAuth;
use super::permissions::Permission;

/// GET /admin/service-identity — return current identity config (or null).
pub(super) async fn get(
    State(state): State<AppState>,
    auth: UserAuth,
) -> Result<Json<serde_json::Value>, AppError> {
    auth.require(Permission::SettingsManage).await?;

    let identity = get_identity(&state.db, state.db_backend).await?;

    Ok(Json(match identity {
        Some(id) => serde_json::to_value(id)
            .map_err(|e| AppError::Internal(format!("failed to serialize identity: {e}")))?,
        None => serde_json::Value::Null,
    }))
}

async fn stored_rotation_key(state: &AppState) -> Result<Option<String>, AppError> {
    let sql = crate::db::adapt_sql(
        "SELECT rotation_key_enc FROM happyview_service_identity WHERE id = 1",
        state.db_backend,
    );
    let row: Option<(Option<String>,)> = crate::db::query_as(&sql)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to read service identity: {e}")))?;
    Ok(row.and_then(|(key,)| key))
}

#[derive(Debug, serde::Deserialize)]
pub(super) struct UpdateIdentityBody {
    pub mode: String,
    pub did: Option<String>,
    pub signing_key_enc: Option<String>,
    pub rotation_key_enc: Option<String>,
    pub attached_account_did: Option<String>,
}

/// PUT /admin/service-identity — update identity config.
pub(super) async fn update(
    State(state): State<AppState>,
    auth: UserAuth,
    Json(body): Json<UpdateIdentityBody>,
) -> Result<StatusCode, AppError> {
    auth.require(Permission::SettingsManage).await?;

    let mode = IdentityMode::parse(&body.mode)
        .ok_or_else(|| AppError::BadRequest(format!("invalid identity mode: {}", body.mode)))?;
    super::identity_setup::require_mode_allowed(&state, &mode).await?;

    // Keys aren't returned by GET, so a caller changing something else can't
    // send them back. An update within a mode keeps the ones it omits; a
    // change of mode leaves the old mode's keys behind.
    let current = get_identity(&state.db, state.db_backend).await?;
    // A did:web's DID names one of its domains, checked as choosing it
    // would be. The one a did:web already has stands, and is kept when the
    // request leaves it out.
    let current_web_did = current
        .as_ref()
        .filter(|c| c.mode == IdentityMode::DidWeb)
        .and_then(|c| c.did.clone());
    let did = match (&mode, body.did.as_deref()) {
        (IdentityMode::DidWeb, Some(did)) if current_web_did.as_deref() == Some(did) => {
            Some(did.to_string())
        }
        (IdentityMode::DidWeb, Some(did)) => {
            let host = super::identity_setup::host_of_did_web(did).ok_or_else(|| {
                AppError::BadRequest("a did:web identity's did must be a did:web".into())
            })?;
            let checked = super::identity_setup::requested_did_web(&state, Some(&host))
                .await?
                .unwrap_or_default();
            if checked != did {
                return Err(AppError::BadRequest(format!(
                    "{did} doesn't name {host} as a did:web does"
                )));
            }
            Some(checked)
        }
        (IdentityMode::DidWeb, None) => match current_web_did {
            Some(did) => Some(did),
            None => super::identity_setup::requested_did_web(&state, None).await?,
        },
        (_, did) => did.map(str::to_string),
    };

    // An update within a mode doesn't start setup over: a finished setup
    // stays finished, so nothing is offered again that only setup offers.
    let stays_complete = current
        .as_ref()
        .is_some_and(|c| c.setup_complete && c.mode.as_str() == mode.as_str());
    let (signing_key_enc, rotation_key_enc) = match current {
        Some(current) if current.mode.as_str() == mode.as_str() => (
            body.signing_key_enc.or(current.signing_key_enc),
            match body.rotation_key_enc {
                Some(key) => Some(key),
                None => stored_rotation_key(&state).await?,
            },
        ),
        _ => (body.signing_key_enc, body.rotation_key_enc),
    };

    if let Some(did) = body.attached_account_did.as_deref()
        && atrium_api::types::string::Did::new(did.to_string()).is_err()
    {
        return Err(AppError::BadRequest(
            "attached_account_did must be a DID".into(),
        ));
    }
    if stays_complete {
        // Within a finished setup's mode: one statement that leaves the
        // mode and the finished setup as they are, so setup never reads as
        // unfinished in between.
        crate::db::query(&crate::db::adapt_sql(
            "UPDATE happyview_service_identity SET did = ?, signing_key_enc = ?, \
             rotation_key_enc = ?, attached_account_did = ?, updated_at = ? WHERE id = 1",
            state.db_backend,
        ))
        .bind(did.as_deref())
        .bind(signing_key_enc.as_deref())
        .bind(rotation_key_enc.as_deref())
        .bind(body.attached_account_did.as_deref())
        .bind(crate::db::now_rfc3339())
        .execute(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to update the identity: {e}")))?;
    } else {
        upsert_identity(
            &state.db,
            state.db_backend,
            &mode,
            did.as_deref(),
            signing_key_enc.as_deref(),
            rotation_key_enc.as_deref(),
            body.attached_account_did.as_deref(),
        )
        .await?;
    }

    log_event(
        &state.db,
        EventLog {
            event_type: "service_identity.updated".to_string(),
            severity: Severity::Info,
            actor_did: Some(auth.did.clone()),
            subject: None,
            detail: serde_json::json!({ "mode": body.mode, "did": did }),
        },
        state.db_backend,
    )
    .await;

    Ok(StatusCode::NO_CONTENT)
}
