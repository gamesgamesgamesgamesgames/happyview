use axum::Json;
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;

use super::{Manager, row_to_view};
use crate::AppState;
use crate::auth::XrpcClaims;
use crate::db::adapt_sql;
use crate::error::AppError;
use crate::rate_limit::CheckResult;

#[derive(Debug, Deserialize)]
pub struct GetApiClientParams {
    pub id: String,
}

pub async fn get_api_client(
    State(state): State<AppState>,
    xrpc_claims: XrpcClaims,
    Query(params): Query<GetApiClientParams>,
) -> Result<Response, AppError> {
    let claims = xrpc_claims
        .identity
        .ok_or_else(|| AppError::Auth("getApiClient requires DPoP authentication, or the session cookie on a request from this instance".into()))?;

    let check = if let Some(client_key) = claims.client_key() {
        let cost = state
            .rate_limiter
            .default_cost_for_type(client_key, "query");
        Some(
            state
                .rate_limiter
                .check_as(client_key, Some(claims.did()), cost),
        )
    } else {
        None
    };

    if let Some(CheckResult::Limited {
        retry_after,
        limit,
        reset,
    }) = check
    {
        return Err(AppError::OverBudget {
            budget: crate::rate_limit::RateBudget::Client,
            retry_after,
            limit,
            reset,
        });
    }

    let did = claims.did();
    let (filter, app_id) = Manager::of(&state, &claims).await?.filter();

    let sql = adapt_sql(
        &format!(
            "SELECT id, client_key, name, client_id_url, client_uri, redirect_uris, scopes, client_type, allowed_origins, is_active, created_at, require_space_consent \
             FROM happyview_api_clients \
             WHERE id = ? AND owner_did = ?{filter}"
        ),
        state.db_backend,
    );

    let mut query = crate::db::query(&sql).bind(&params.id).bind(did);
    if let Some(app_id) = app_id {
        query = query.bind(app_id);
    }
    let row = query
        .fetch_optional(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to get client: {e}")))?
        .ok_or_else(|| AppError::NotFound("API client not found".into()))?;

    let client =
        row_to_view(&row).map_err(|e| AppError::Internal(format!("failed to read client: {e}")))?;

    let mut response = Json(serde_json::json!({ "client": client })).into_response();

    if let Some(CheckResult::Allowed {
        remaining,
        limit,
        reset,
    }) = check
    {
        let h = response.headers_mut();
        h.insert("RateLimit-Limit", limit.into());
        h.insert("RateLimit-Remaining", remaining.into());
        h.insert("RateLimit-Reset", reset.into());
    }

    Ok(response)
}
