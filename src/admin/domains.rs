use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;

use crate::AppState;
use crate::db::{adapt_sql, now_rfc3339};
use crate::domain::Domain;
use crate::error::AppError;
use crate::event_log::{EventLog, Severity, log_event};

use super::auth::AllowPlatform;
use super::types::{CreateDomainBody, DomainResponse};

fn domain_to_response(d: &Domain) -> DomainResponse {
    DomainResponse {
        id: d.id.clone(),
        url: d.url.clone(),
        is_primary: d.is_primary,
        created_at: d.created_at.clone(),
        updated_at: d.updated_at.clone(),
    }
}

/// GET /admin/domains
pub(super) async fn list(
    State(state): State<AppState>,
    AllowPlatform(auth): AllowPlatform,
) -> Result<Json<Vec<DomainResponse>>, AppError> {
    auth.require_domain_read().await?;

    let sql = adapt_sql(
        "SELECT id, url, is_primary, created_at, updated_at FROM happyview_domains ORDER BY created_at",
        state.db_backend,
    );
    let rows: Vec<(String, String, i32, String, String)> = crate::db::query_as(&sql)
        .fetch_all(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to list domains: {e}")))?;

    let domains: Vec<DomainResponse> = rows
        .into_iter()
        .map(
            |(id, url, is_primary, created_at, updated_at)| DomainResponse {
                id,
                url,
                is_primary: is_primary != 0,
                created_at,
                updated_at,
            },
        )
        .collect();

    Ok(Json(domains))
}

/// POST /admin/domains
pub(super) async fn create(
    State(state): State<AppState>,
    AllowPlatform(auth): AllowPlatform,
    Json(body): Json<CreateDomainBody>,
) -> Result<(StatusCode, Json<DomainResponse>), AppError> {
    auth.require_domain_write(state.config.platform_managed())
        .await?;

    let parsed = reqwest::Url::parse(body.url.trim_end_matches('/'))
        .map_err(|_| AppError::BadRequest("invalid URL".into()))?;

    if parsed.path() != "/" && !parsed.path().is_empty() {
        return Err(AppError::BadRequest("URL must not contain a path".into()));
    }

    if parsed.host_str().is_none() {
        return Err(AppError::BadRequest("URL must contain a host".into()));
    }

    // The parsed origin, so the scheme and host are lowercased and a case
    // variant of an existing domain is a duplicate. Hosts match lowercased.
    let url = parsed.origin().ascii_serialization();

    let is_loopback = crate::auth::client_registry::is_loopback_url(&state.config.public_url);

    if parsed.scheme() != "https" && !is_loopback {
        return Err(AppError::BadRequest("URL scheme must be https".into()));
    }

    // Check for duplicates
    let existing: Option<(String,)> = crate::db::query_as(&adapt_sql(
        "SELECT id FROM happyview_domains WHERE url = ?",
        state.db_backend,
    ))
    .bind(&url)
    .fetch_optional(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to check domain: {e}")))?;

    if existing.is_some() {
        return Err(AppError::BadRequest(format!(
            "domain '{url}' already exists"
        )));
    }

    let id = uuid::Uuid::new_v4().to_string();
    let now = now_rfc3339();

    let instance_keys = crate::oauth::client_keys::load_keys(
        &state.db,
        state.db_backend,
        state.config.keyring().as_ref(),
        crate::oauth::client_keys::INSTANCE_OWNER,
    )
    .await?;
    let (domain_client_keys, domain_signing_kid) = match instance_keys
        .iter()
        .find(|k| k.status == crate::oauth::client_keys::KeyStatus::Current)
    {
        Some(k) => (
            Some(vec![crate::oauth::client_keys::to_atrium_jwk(k)?]),
            Some(k.kid.clone()),
        ),
        None if !state.client_jwks.is_empty() => (Some(state.client_jwks.clone()), None),
        None => (None, None),
    };

    let mut tx = state
        .db
        .begin()
        .await
        .map_err(|e| AppError::Internal(format!("failed to begin transaction: {e}")))?;

    let sql = adapt_sql(
        "INSERT INTO happyview_domains (id, url, is_primary, created_at, updated_at) VALUES (?, ?, 0, ?, ?)",
        state.db_backend,
    );
    crate::db::query(&sql)
        .bind(&id)
        .bind(&url)
        .bind(&now)
        .bind(&now)
        .execute(&mut *tx)
        .await
        .map_err(|e| AppError::Internal(format!("failed to create domain: {e}")))?;

    let domain = Domain {
        id: id.clone(),
        url: url.clone(),
        is_primary: false,
        created_at: now.clone(),
        updated_at: now,
    };

    // Build the base-path-aware URLs for this domain
    let domain_base_url = state.config.url_with_base_path(&url);
    let client_id_url = format!(
        "{}/oauth-client-metadata.json",
        domain_base_url.trim_end_matches('/')
    );

    let domain_is_loopback = crate::auth::client_registry::is_loopback_url(&url);
    if domain_is_loopback {
        let (primary_client, primary_kid) = state.oauth.primary_client_and_kid();
        state.oauth.register_domain_client(
            url.clone(),
            client_id_url.clone(),
            primary_client,
            primary_kid,
        );
    } else {
        let registered_signing_kid = domain_signing_kid.clone();
        let callback = format!("{}/auth/callback", domain_base_url.trim_end_matches('/'));
        match state.oauth.register_api_client(
            &client_id_url,
            &url,
            vec![callback],
            "atproto",
            &crate::auth::client_registry::ApiClientOAuthParams {
                plc_url: state.config.plc_url.clone(),
                state_store: state.oauth_state_store.clone(),
                session_store_pool: state.db.clone(),
                db_backend: state.db_backend,
                client_keys: domain_client_keys,
                signing_kid: domain_signing_kid.clone(),
            },
        ) {
            Ok(()) => {
                if let Some(client) = state.oauth.get(&client_id_url) {
                    state.oauth.remove(&client_id_url);
                    state.oauth.register_domain_client(
                        url.clone(),
                        client_id_url.clone(),
                        client,
                        registered_signing_kid.clone(),
                    );
                }
            }
            Err(e) => {
                tracing::error!(domain = %url, error = %e, "Failed to create OAuth client for domain");
                return Err(AppError::Internal(format!(
                    "failed to create OAuth client for domain '{url}': {e}"
                )));
            }
        }
    }

    if let Err(e) = tx.commit().await {
        state.oauth.remove_domain_client(&url, &client_id_url);
        return Err(AppError::Internal(format!(
            "failed to commit domain creation: {e}"
        )));
    }

    // Update in-memory cache
    state.domain_cache.insert(domain.clone()).await;

    log_event(
        &state.db,
        EventLog {
            event_type: "domain.created".to_string(),
            severity: Severity::Info,
            actor_did: Some(auth.did.clone()),
            subject: Some(url),
            detail: serde_json::json!({ "id": id }),
        },
        state.db_backend,
    )
    .await;

    let response = domain_to_response(&domain);
    Ok((StatusCode::CREATED, Json(response)))
}

/// DELETE /admin/domains/{id}
pub(super) async fn delete(
    State(state): State<AppState>,
    AllowPlatform(auth): AllowPlatform,
    Path(id): Path<String>,
) -> Result<StatusCode, AppError> {
    auth.require_domain_write(state.config.platform_managed())
        .await?;

    let sql = adapt_sql(
        "SELECT id, url, is_primary, created_at, updated_at FROM happyview_domains WHERE id = ?",
        state.db_backend,
    );
    let row: Option<(String, String, i32, String, String)> = crate::db::query_as(&sql)
        .bind(&id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to find domain: {e}")))?;

    let (_, url, is_primary, _, _) =
        row.ok_or_else(|| AppError::NotFound("domain not found".into()))?;

    let (count,): (i64,) = crate::db::query_as("SELECT COUNT(*) FROM happyview_domains")
        .fetch_one(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to count domains: {e}")))?;
    if count <= 1 {
        return Err(AppError::BadRequest(
            "cannot delete the last domain — add another domain first".into(),
        ));
    }

    if is_primary != 0 {
        return Err(AppError::BadRequest(
            "cannot delete the primary domain — set a different domain as primary first".into(),
        ));
    }

    // The domain a did:web service identity names can't go while it does.
    let identity = crate::service_identity::get_identity(&state.db, state.db_backend).await?;
    if let Some(chosen) = identity
        .filter(|i| i.mode == crate::service_identity::IdentityMode::DidWeb)
        .and_then(|i| i.did)
        .as_deref()
        .and_then(super::identity_setup::host_of_did_web)
        && super::identity_setup::request_host(&url).as_deref() == Some(chosen.as_str())
    {
        return Err(AppError::BadRequest(format!(
            "cannot delete {chosen}: the service identity's did:web uses it. Move the service identity to another domain first."
        )));
    }

    let delete_sql = adapt_sql(
        "DELETE FROM happyview_domains WHERE id = ?",
        state.db_backend,
    );
    crate::db::query(&delete_sql)
        .bind(&id)
        .execute(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to delete domain: {e}")))?;

    // Remove OAuth client and cache entry
    let domain_base_url = state.config.url_with_base_path(&url);
    let client_id_url = format!(
        "{}/oauth-client-metadata.json",
        domain_base_url.trim_end_matches('/')
    );
    state.oauth.remove_domain_client(&url, &client_id_url);
    let host = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(&url);
    state.domain_cache.remove(host).await;

    log_event(
        &state.db,
        EventLog {
            event_type: "domain.deleted".to_string(),
            severity: Severity::Info,
            actor_did: Some(auth.did.clone()),
            subject: Some(url),
            detail: serde_json::json!({ "id": id }),
        },
        state.db_backend,
    )
    .await;

    Ok(StatusCode::NO_CONTENT)
}

/// POST /admin/domains/{id}/primary
pub(super) async fn set_primary(
    State(state): State<AppState>,
    AllowPlatform(auth): AllowPlatform,
    Path(id): Path<String>,
) -> Result<StatusCode, AppError> {
    auth.require_domain_write(state.config.platform_managed())
        .await?;

    let sql = adapt_sql(
        "SELECT id, url, is_primary, created_at, updated_at FROM happyview_domains WHERE id = ?",
        state.db_backend,
    );
    let row: Option<(String, String, i32, String, String)> = crate::db::query_as(&sql)
        .bind(&id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to find domain: {e}")))?;

    let (_, url, _, _, _) = row.ok_or_else(|| AppError::NotFound("domain not found".into()))?;

    let now = now_rfc3339();

    let mut tx = state
        .db
        .begin()
        .await
        .map_err(|e| AppError::Internal(format!("failed to begin transaction: {e}")))?;

    let unset_sql = adapt_sql(
        "UPDATE happyview_domains SET is_primary = 0, updated_at = ? WHERE is_primary = 1",
        state.db_backend,
    );
    crate::db::query(&unset_sql)
        .bind(&now)
        .execute(&mut *tx)
        .await
        .map_err(|e| AppError::Internal(format!("failed to unset primary: {e}")))?;

    let set_sql = adapt_sql(
        "UPDATE happyview_domains SET is_primary = 1, updated_at = ? WHERE id = ?",
        state.db_backend,
    );
    let set_result = crate::db::query(&set_sql)
        .bind(&now)
        .bind(&id)
        .execute(&mut *tx)
        .await
        .map_err(|e| AppError::Internal(format!("failed to set primary: {e}")))?;

    // The domain can be deleted between the lookup and here; dropping `tx`
    // rolls back the unset so the old primary survives.
    if set_result.rows_affected() != 1 {
        return Err(AppError::NotFound("domain not found".into()));
    }

    tx.commit()
        .await
        .map_err(|e| AppError::Internal(format!("failed to commit primary change: {e}")))?;

    // Update cache
    let host = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(&url);
    state.domain_cache.set_primary(host).await;

    // Update OAuth primary client.
    let promoted_base_url = state.config.url_with_base_path(&url);
    let promoted_client_id_url = format!(
        "{}/oauth-client-metadata.json",
        promoted_base_url.trim_end_matches('/')
    );
    if let Some((client, kid)) = state.oauth.get_with_kid(&promoted_client_id_url) {
        state.oauth.set_primary_client_with_kid(client, kid);
    }

    log_event(
        &state.db,
        EventLog {
            event_type: "domain.primary_changed".to_string(),
            severity: Severity::Info,
            actor_did: Some(auth.did.clone()),
            subject: Some(url),
            detail: serde_json::json!({ "id": id }),
        },
        state.db_backend,
    )
    .await;

    Ok(StatusCode::NO_CONTENT)
}
