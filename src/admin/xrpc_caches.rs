//! `/admin/xrpc-caches`: cached queries. See [`crate::xrpc_cache`].

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::error::AppError;
use crate::xrpc_cache::policy::{CachePolicy, Params};
use crate::xrpc_cache::store::{CacheStore, SqlStore};
use crate::xrpc_cache::{CacheSpec, Nsid, Source, policy, refresh};

use super::auth::UserAuth;
use super::permissions::Permission;

fn nsid_of(nsid: &str) -> Result<Nsid, AppError> {
    Nsid::parse(nsid).map_err(AppError::BadRequest)
}

/// A cache as the admin API shows it, with `max_keys` resolved from its
/// lexicon when unset.
async fn view(state: &AppState, cache: &CachePolicy) -> Result<Value, AppError> {
    let mut view = serde_json::to_value(cache)
        .map_err(|e| AppError::Internal(format!("failed to serialize a cache: {e}")))?;
    if let Some(lexicon) = state.lexicons.get(cache.nsid.as_str()).await {
        view["max_keys"] = json!(cache.settings.max_keys(Params::of(&lexicon)));
    }
    Ok(view)
}

/// `GET /admin/xrpc-caches`
pub async fn list_caches(
    State(state): State<AppState>,
    auth: UserAuth,
) -> Result<Json<Value>, AppError> {
    auth.require(Permission::ScriptsRead).await?;
    let store = SqlStore::new(&state.db, state.db_backend);
    let mut caches = Vec::new();
    for cache in policy::list(&state.db, state.db_backend).await? {
        let entries = store.count(&cache.nsid).await?;
        let mut cache = view(&state, &cache).await?;
        cache["entries"] = json!(entries);
        caches.push(cache);
    }
    Ok(Json(json!({ "caches": caches })))
}

/// `GET /admin/xrpc-caches/{nsid}`: the policy and its answers, without their
/// bodies.
pub async fn get_cache(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(nsid): Path<String>,
) -> Result<Json<Value>, AppError> {
    auth.require(Permission::ScriptsRead).await?;
    let nsid = nsid_of(&nsid)?;
    let cache = policy::get(&state.db, state.db_backend, &nsid)
        .await?
        .ok_or_else(|| AppError::NotFound("XRPC cache not found".into()))?;
    let store = SqlStore::new(&state.db, state.db_backend);
    let ttl_ms = cache.settings.ttl_ms();
    let entries: Vec<Value> = store
        .summaries(&nsid)
        .await?
        .into_iter()
        .map(|entry| {
            let expires_at = entry.generated_at + ttl_ms;
            let mut entry = json!(entry);
            entry["expires_at"] = json!(expires_at);
            entry
        })
        .collect();
    let mut cache = view(&state, &cache).await?;
    cache["entries"] = json!(entries);
    Ok(Json(cache))
}

/// `PUT /admin/xrpc-caches/{nsid}`: create or replace the policy.
pub async fn put_cache(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(nsid): Path<String>,
    Json(spec): Json<CacheSpec>,
) -> Result<Json<Value>, AppError> {
    auth.require(Permission::ScriptsManage).await?;
    let nsid = nsid_of(&nsid)?;
    refuse_project(&state, &nsid).await?;
    policy::query_lexicon(&state.lexicons, &nsid).await?;
    let saved = policy::put(&state.db, state.db_backend, &nsid, &spec, &auth.did).await?;
    state.xrpc_caches.forget(&nsid);
    Ok(Json(view(&state, &saved).await?))
}

/// `DELETE /admin/xrpc-caches/{nsid}`: stop caching, and drop what was cached.
pub async fn delete_cache(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(nsid): Path<String>,
) -> Result<StatusCode, AppError> {
    auth.require(Permission::ScriptsManage).await?;
    let nsid = nsid_of(&nsid)?;
    refuse_project(&state, &nsid).await?;
    let deleted = policy::delete(&state.db, state.db_backend, &nsid).await?;
    state.xrpc_caches.forget(&nsid);
    if deleted {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(AppError::NotFound("XRPC cache not found".into()))
    }
}

/// A refresh or invalidation: one answer's parameters, or all of them.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    #[serde(default)]
    params: Option<Value>,
}

/// `POST /admin/xrpc-caches/{nsid}/refresh`
pub async fn refresh_cache(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(nsid): Path<String>,
    body: Option<Json<Target>>,
) -> Result<Json<Value>, AppError> {
    auth.require(Permission::ScriptsManage).await?;
    let nsid = nsid_of(&nsid)?;
    let target = body.map(|Json(t)| t).unwrap_or_default();
    let job_id = refresh::request(&state, &nsid, &target.params.unwrap_or(Value::Null)).await?;
    Ok(Json(json!({ "job_id": job_id })))
}

/// `POST /admin/xrpc-caches/{nsid}/invalidate`
pub async fn invalidate_cache(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(nsid): Path<String>,
    body: Option<Json<Target>>,
) -> Result<Json<Value>, AppError> {
    auth.require(Permission::ScriptsManage).await?;
    let nsid = nsid_of(&nsid)?;
    let target = body.map(|Json(t)| t).unwrap_or_default();
    let removed = refresh::invalidate(&state, &nsid, &target.params.unwrap_or(Value::Null)).await?;
    Ok(Json(json!({ "removed": removed })))
}

/// happyview.toml owns a project cache, and its next deploy would undo an
/// edit made here.
async fn refuse_project(state: &AppState, nsid: &Nsid) -> Result<(), AppError> {
    match policy::get(&state.db, state.db_backend, nsid).await? {
        Some(cache) if cache.source == Source::Project => Err(AppError::Conflict(format!(
            "the {nsid} cache is declared in happyview.toml; change it there"
        ))),
        _ => Ok(()),
    }
}
