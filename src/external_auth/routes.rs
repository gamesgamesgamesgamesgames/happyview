use axum::{
    Json, Router,
    extract::{Path, Query, State},
    response::Redirect,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;

use crate::AppState;
use crate::auth::middleware::PageClaims;
use crate::error::AppError;
use crate::external_auth::refresh::{RefreshError, RefreshOutcome, ensure_fresh_tokens};
use crate::external_auth::{state, tokens};
use crate::plugin::secrets::load_plugin_secrets;
use crate::plugin::{LoadedPlugin, PluginExecutor, PluginType, TokenSetExt};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/providers", get(list_providers))
        .route("/accounts", get(list_accounts))
        .route("/{plugin_id}/authorize", get(authorize))
        .route("/{plugin_id}/callback", get(callback))
        .route("/{plugin_id}/connect", post(connect_with_config))
        .route("/{plugin_id}/unlink", post(unlink))
        .route("/{plugin_id}/refresh", post(refresh))
}

#[derive(Serialize)]
struct ProviderInfo {
    id: String,
    name: String,
    icon_url: Option<String>,
    auth_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    config_schema: Option<serde_json::Value>,
}

/// The installed auth plugin `plugin_id`. Any other kind of plugin answers as
/// if nothing by that id were installed, because these routes run sign-in
/// exports that only an auth plugin has.
async fn auth_plugin(state: &AppState, plugin_id: &str) -> Result<Arc<LoadedPlugin>, AppError> {
    state
        .plugin_registry
        .get(plugin_id)
        .await
        .filter(|p| p.plugin_type() == PluginType::Auth)
        .ok_or_else(|| AppError::NotFound(format!("Plugin not found: {plugin_id}")))
}

async fn list_providers(
    State(state): State<AppState>,
) -> Result<Json<Vec<ProviderInfo>>, AppError> {
    let plugins = state.plugin_registry.list().await;

    let providers: Vec<ProviderInfo> = plugins
        .into_iter()
        .filter(|p| p.plugin_type() == PluginType::Auth)
        .map(|p| ProviderInfo {
            id: p.info.id.clone(),
            name: p.info.name.clone(),
            icon_url: p.info.icon_url.clone(),
            auth_type: p.info.auth_type.clone(),
            config_schema: p.info.config_schema.clone(),
        })
        .collect();

    Ok(Json(providers))
}

async fn list_accounts(
    State(app_state): State<AppState>,
    PageClaims(claims): PageClaims,
) -> Result<Json<Vec<tokens::LinkedAccountSummary>>, AppError> {
    let accounts = tokens::list_linked_accounts(&app_state.db, app_state.db_backend, claims.did())
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;

    Ok(Json(accounts))
}

#[derive(Deserialize)]
struct AuthorizeQuery {
    redirect_uri: String,
}

async fn authorize(
    State(app_state): State<AppState>,
    Path(plugin_id): Path<String>,
    Query(query): Query<AuthorizeQuery>,
    domain: Option<axum::extract::Extension<std::sync::Arc<crate::domain::Domain>>>,
    PageClaims(claims): PageClaims,
) -> Result<Json<serde_json::Value>, AppError> {
    auth_plugin(&app_state, &plugin_id).await?;

    let own: Vec<String> = std::iter::once(app_state.config.public_url.clone())
        .chain(domain.as_ref().map(|d| d.0.url.clone()))
        .collect();
    let client_origins = match claims.client_key() {
        Some(key) => client_origins(&app_state.db, app_state.db_backend, key).await?,
        None => Vec::new(),
    };
    if !return_allowed(&query.redirect_uri, &own, &client_origins) {
        return Err(AppError::BadRequest(
            "redirect_uri must be on this instance or the calling app's origin".into(),
        ));
    }

    // Generate state parameter for CSRF protection
    let state_param = uuid::Uuid::new_v4().to_string();

    // Store state -> user mapping for callback validation
    // Store the frontend's redirect_uri so we can redirect back after callback
    state::store_state(
        &app_state.db,
        app_state.db_backend,
        &state_param,
        claims.did(),
        &plugin_id,
        &query.redirect_uri,
    )
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;

    // Get plugin config (empty for now, could come from DB)
    let config = serde_json::Value::Null;

    // Load secrets from DB (with env var fallback)
    let secrets = load_plugin_secrets(
        &app_state.db,
        app_state.db_backend,
        app_state.config.keyring().as_ref(),
        &plugin_id,
    )
    .await;

    // Create executor and instance
    let executor = PluginExecutor::new(
        app_state.wasm_runtime.clone(),
        app_state.plugin_registry.clone(),
        app_state.db.clone(),
        app_state.db_backend,
        app_state.http.clone(),
        Arc::new(app_state.lexicons.clone()),
    )
    .with_app_state(app_state.clone());

    let mut instance = executor
        .instantiate(&plugin_id, &state_param, secrets, config.clone())
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;

    // Build the backend callback URL for OpenID/OAuth return_to
    // This ensures the auth provider redirects back to the backend, not the frontend
    let domain_url = domain
        .map(|d| app_state.config.url_with_base_path(&d.0.url))
        .unwrap_or_else(|| app_state.config.effective_public_url());

    let callback_url = format!(
        "{}/external-auth/{}/callback",
        domain_url.trim_end_matches('/'),
        plugin_id
    );

    let authorize_url = instance
        .call_get_authorize_url(&state_param, &callback_url, &config)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;

    Ok(Json(serde_json::json!({
        "authorize_url": authorize_url,
        "state": state_param
    })))
}

/// The origins an API client registered: its `client_uri`, each of its
/// `redirect_uris` and its `allowed_origins`.
async fn client_origins(
    pool: &sqlx::AnyPool,
    backend: crate::db::DatabaseBackend,
    client_key: &str,
) -> Result<Vec<url::Origin>, AppError> {
    let sql = crate::db::adapt_sql(
        "SELECT client_uri, redirect_uris, allowed_origins FROM happyview_api_clients WHERE client_key = ? AND is_active = 1",
        backend,
    );
    let row: Option<(String, String, Option<String>)> = crate::db::query_as(&sql)
        .bind(client_key)
        .fetch_optional(pool)
        .await
        .map_err(|e| AppError::Internal(format!("client lookup failed: {e}")))?;
    Ok(row
        .map(|(client_uri, redirect_uris, allowed_origins)| {
            registered_origins(&client_uri, &redirect_uris, allowed_origins.as_deref())
        })
        .unwrap_or_default())
}

/// The origins in an API client's row: `client_uri`, and each entry of the
/// `redirect_uris` and `allowed_origins` JSON lists.
fn registered_origins(
    client_uri: &str,
    redirect_uris: &str,
    allowed_origins: Option<&str>,
) -> Vec<url::Origin> {
    let listed = |json: Option<&str>| -> Vec<String> {
        json.and_then(|j| serde_json::from_str(j).ok())
            .unwrap_or_default()
    };
    std::iter::once(client_uri.to_string())
        .chain(listed(Some(redirect_uris)))
        .chain(listed(allowed_origins))
        .filter_map(|u| url::Url::parse(&u).ok())
        .map(|u| u.origin())
        .filter(|o| o.is_tuple())
        .collect()
}

/// Whether the callback may send the user to `redirect`: a page on this
/// instance's own origin or one of its domains, or on an origin the calling
/// app registered. A path from the root is read against the first own origin.
fn return_allowed(redirect: &str, own_origins: &[String], client_origins: &[url::Origin]) -> bool {
    let own: Vec<url::Url> = own_origins
        .iter()
        .filter_map(|o| url::Url::parse(o).ok())
        .collect();
    let Some(base) = own.first() else {
        return false;
    };
    let Some(url) = crate::auth::reauth::checked_redirect(redirect, base) else {
        return false;
    };
    let origin = url.origin();
    own.iter().any(|o| o.origin() == origin)
        || client_origins
            .iter()
            .any(|registered| app_origin_matches(registered, &origin))
}

/// A registered origin matches the same scheme, host and port. On a loopback
/// host (`localhost`, `127.0.0.1`, `[::1]`) any port matches, since a native
/// or development app's loopback port changes from run to run (RFC 8252).
fn app_origin_matches(registered: &url::Origin, origin: &url::Origin) -> bool {
    use url::{Host, Origin};
    match (registered, origin) {
        (Origin::Tuple(rs, rh, rp), Origin::Tuple(s, h, p)) => {
            let loopback = match rh {
                Host::Domain(d) => d.eq_ignore_ascii_case("localhost"),
                Host::Ipv4(a) => a.is_loopback(),
                Host::Ipv6(a) => a.is_loopback(),
            };
            rs == s && rh == h && (rp == p || loopback)
        }
        _ => false,
    }
}

/// `base_uri` with `params` added to its query, ahead of any fragment.
fn redirect_with_params(base_uri: &str, params: &[(&str, &str)]) -> Redirect {
    Redirect::to(&with_params(base_uri, params))
}

fn with_params(base_uri: &str, params: &[(&str, &str)]) -> String {
    let (base_uri, fragment) = match base_uri.split_once('#') {
        Some((before, after)) => (before, Some(after)),
        None => (base_uri, None),
    };
    let separator = if base_uri.contains('?') { "&" } else { "?" };
    let query: String = params
        .iter()
        .map(|(k, v)| format!("{}={}", urlencoding::encode(k), urlencoding::encode(v)))
        .collect::<Vec<_>>()
        .join("&");
    match fragment {
        Some(fragment) => format!("{base_uri}{separator}{query}#{fragment}"),
        None => format!("{base_uri}{separator}{query}"),
    }
}

async fn callback(
    State(app_state): State<AppState>,
    Path(plugin_id): Path<String>,
    Query(query_params): Query<HashMap<String, String>>,
) -> Result<Redirect, AppError> {
    // Phase 1: Extract state param — required for both OAuth and OpenID
    // For OAuth: "state" param
    // For OpenID 2.0: also "state" (we pass it via return_to query string)
    let state_param = query_params
        .get("state")
        .ok_or_else(|| AppError::BadRequest("Missing state".into()))?;

    // Check for error param (OAuth error response)
    if let Some(error) = query_params.get("error") {
        return Err(AppError::BadRequest(error.clone()));
    }

    // Phase 2: Consume state — after this we have a redirect_uri
    let stored_state = state::consume_state(&app_state.db, app_state.db_backend, state_param)
        .await
        .map_err(|_| AppError::BadRequest("Invalid or expired state".into()))?;

    // Phase 3: Verify plugin_id matches — redirect on mismatch
    if stored_state.plugin_id != plugin_id {
        return Ok(redirect_with_params(
            &stored_state.redirect_uri,
            &[("auth", "error"), ("message", "Connection failed")],
        ));
    }

    // Phase 4: Everything after this redirects on error (never returns HTTP error)
    match callback_inner(&app_state, &stored_state, &query_params).await {
        Ok(()) => Ok(redirect_with_params(
            &stored_state.redirect_uri,
            &[("auth", "success")],
        )),
        Err(e) => {
            tracing::error!(
                plugin_id = %plugin_id,
                did = %stored_state.did,
                "OAuth callback failed: {e:#}"
            );
            Ok(redirect_with_params(
                &stored_state.redirect_uri,
                &[("auth", "error"), ("message", "Connection failed")],
            ))
        }
    }
}

async fn callback_inner(
    app_state: &AppState,
    stored_state: &state::StoredState,
    params: &HashMap<String, String>,
) -> Result<(), Box<dyn std::error::Error>> {
    auth_plugin(app_state, &stored_state.plugin_id)
        .await
        .map_err(|e| e.to_string())?;
    let config = serde_json::Value::Null;
    let secrets = load_plugin_secrets(
        &app_state.db,
        app_state.db_backend,
        app_state.config.keyring().as_ref(),
        &stored_state.plugin_id,
    )
    .await;

    let executor = PluginExecutor::new(
        app_state.wasm_runtime.clone(),
        app_state.plugin_registry.clone(),
        app_state.db.clone(),
        app_state.db_backend,
        app_state.http.clone(),
        Arc::new(app_state.lexicons.clone()),
    )
    .with_app_state(app_state.clone());

    let mut instance = executor
        .instantiate(
            &stored_state.plugin_id,
            &stored_state.did,
            secrets,
            config.clone(),
        )
        .await?;

    let token_set = instance.call_handle_callback(params, &config).await?;

    let profile = instance
        .call_get_profile(&token_set.access_token, &config)
        .await?;

    // An `expires_at` in any format but RFC 3339 fails the call here.
    let expires_at = token_set.resolved_expires_at()?.map(|dt| dt.to_rfc3339());

    tokens::store_tokens(
        &app_state.db,
        app_state.db_backend,
        app_state.config.token_encryption_key.as_ref(),
        &stored_state.did,
        &stored_state.plugin_id,
        &profile.account_id,
        &token_set.access_token,
        token_set.refresh_token.as_deref(),
        Some(&token_set.token_type),
        None,
        expires_at.as_deref(),
    )
    .await?;

    Ok(())
}

/// Connect with user-provided config (for API key auth type)
#[derive(Deserialize)]
struct ConnectConfigBody {
    /// User-provided configuration matching the plugin's config_schema
    config: serde_json::Value,
}

async fn connect_with_config(
    State(app_state): State<AppState>,
    Path(plugin_id): Path<String>,
    PageClaims(claims): PageClaims,
    Json(body): Json<ConnectConfigBody>,
) -> Result<Json<serde_json::Value>, AppError> {
    let user_did = claims.did();

    let plugin = auth_plugin(&app_state, &plugin_id).await?;

    // Verify this is an API key plugin
    if plugin.info.auth_type != "api_key" {
        return Err(AppError::BadRequest(
            "This endpoint is only for API key authentication".into(),
        ));
    }

    let secrets = load_plugin_secrets(
        &app_state.db,
        app_state.db_backend,
        app_state.config.keyring().as_ref(),
        &plugin_id,
    )
    .await;

    let executor = PluginExecutor::new(
        app_state.wasm_runtime.clone(),
        app_state.plugin_registry.clone(),
        app_state.db.clone(),
        app_state.db_backend,
        app_state.http.clone(),
        Arc::new(app_state.lexicons.clone()),
    )
    .with_app_state(app_state.clone());

    // For API key auth, we pass the user's config to handle_callback
    // The params are empty since there's no OAuth flow
    let mut instance = executor
        .instantiate(&plugin_id, user_did, secrets, body.config.clone())
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;

    // Call handle_callback with empty params (for API key auth, the config contains the key)
    let empty_params = HashMap::new();
    let token_set = instance
        .call_handle_callback(&empty_params, &body.config)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;

    // Get profile to get the account_id
    let profile = instance
        .call_get_profile(&token_set.access_token, &body.config)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;

    // Format expires_at as RFC3339 string
    let expires_at = token_set
        .resolved_expires_at()
        .map_err(|e| AppError::Internal(e.to_string()))?
        .map(|dt| dt.to_rfc3339());

    // Store encrypted tokens
    tokens::store_tokens(
        &app_state.db,
        app_state.db_backend,
        app_state.config.token_encryption_key.as_ref(),
        user_did,
        &plugin_id,
        &profile.account_id,
        &token_set.access_token,
        token_set.refresh_token.as_deref(),
        Some(&token_set.token_type),
        None,
        expires_at.as_deref(),
    )
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;

    Ok(Json(serde_json::json!({
        "status": "connected",
        "account_id": profile.account_id,
        "display_name": profile.display_name
    })))
}

async fn unlink(
    State(app_state): State<AppState>,
    Path(plugin_id): Path<String>,
    PageClaims(claims): PageClaims,
) -> Result<Json<serde_json::Value>, AppError> {
    let user_did = claims.did();

    // Delete tokens
    let deleted = tokens::delete_tokens(&app_state.db, app_state.db_backend, user_did, &plugin_id)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;

    // TODO: Delete accountLink record from user's PDS

    Ok(Json(serde_json::json!({
        "status": "ok",
        "was_linked": deleted
    })))
}

/// Refresh the caller's own link on demand. The tokens themselves never leave
/// the server; the response says whether an exchange happened and when the
/// stored token now expires.
async fn refresh(
    State(app_state): State<AppState>,
    Path(plugin_id): Path<String>,
    PageClaims(claims): PageClaims,
) -> Result<Json<serde_json::Value>, AppError> {
    auth_plugin(&app_state, &plugin_id).await?;
    let outcome = ensure_fresh_tokens(&app_state, claims.did(), &plugin_id)
        .await
        .map_err(|e| match e {
            RefreshError::NotLinked => {
                AppError::NotFound(format!("No linked account for plugin: {plugin_id}"))
            }
            RefreshError::NoRefreshToken => AppError::Conflict(e.to_string()),
            RefreshError::Plugin(err) => AppError::BadGateway(err.to_string()),
            RefreshError::Token(err) => AppError::Internal(err.to_string()),
        })?;

    let refreshed = matches!(outcome, RefreshOutcome::Refreshed(_));
    Ok(Json(serde_json::json!({
        "refreshed": refreshed,
        "expires_at": outcome.tokens().expires_at,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWN: &str = "https://hv.example";

    fn app_origins() -> Vec<url::Origin> {
        registered_origins(
            "https://app.example",
            r#"["https://app.example/callback","http://127.0.0.1:5173/cb"]"#,
            Some(r#"["https://beta.app.example"]"#),
        )
    }

    #[test]
    fn a_page_on_this_instance_is_allowed() {
        let own = [OWN.to_string(), "https://custom.example".to_string()];
        for ok in [
            "/dashboard/settings",
            "https://hv.example/anywhere?x=1",
            "https://custom.example/settings/accounts",
        ] {
            assert!(return_allowed(ok, &own, &[]), "{ok}");
        }
    }

    #[test]
    fn a_page_on_the_calling_apps_origin_is_allowed() {
        let own = [OWN.to_string()];
        for ok in [
            "https://app.example/settings/accounts",
            "http://127.0.0.1:5173/settings",
            "https://beta.app.example/",
        ] {
            assert!(return_allowed(ok, &own, &app_origins()), "{ok}");
        }
    }

    #[test]
    fn anything_else_is_refused() {
        let own = [OWN.to_string()];
        for refused in [
            "",
            "https://other.example/back",
            "https://app.example/back",
            "//other.example/back",
            "relative/path",
            "javascript:alert(1)",
            "data:text/html,x",
            "https://hv.example@other.example/",
            "https://user:pw@hv.example/",
            "/\\other.example",
            "https://hv.example%2eother.example/",
            "https://hv.example/ back",
            "http://hv.example/",
            "https://hv.example:8443/",
        ] {
            assert!(!return_allowed(refused, &own, &[]), "{refused}");
        }
        // An app's origins never stretch to a sibling or another scheme.
        for refused in [
            "https://evil.app.example/",
            "http://app.example/",
            "https://app.example.other.example/",
        ] {
            assert!(!return_allowed(refused, &own, &app_origins()), "{refused}");
        }
    }

    #[tokio::test]
    async fn only_an_active_clients_registrations_count() {
        let pool = crate::test_support::migrated_memory_pool().await;
        let backend = crate::db::DatabaseBackend::Sqlite;
        for (id, active) in [("on", 1), ("off", 0)] {
            crate::db::query(
                "INSERT INTO happyview_api_clients (id, client_key, client_secret_hash, name, client_id_url, client_uri, redirect_uris, scopes, client_type, allowed_origins, is_active, created_by, created_at, updated_at) VALUES (?, ?, '', ?, ?, ?, ?, '', 'public', ?, ?, 'did:plc:u', '', '')",
            )
            .bind(id)
            .bind(format!("hvc_{id}"))
            .bind(id)
            .bind(format!("https://{id}.example/client-metadata.json"))
            .bind(format!("https://{id}.example"))
            .bind(format!(r#"["https://{id}.example/callback"]"#))
            .bind(format!(r#"["https://{id}-beta.example"]"#))
            .bind(active)
            .execute(&pool)
            .await
            .unwrap();
        }

        let origins = client_origins(&pool, backend, "hvc_on").await.unwrap();
        let own = [OWN.to_string()];
        assert!(return_allowed(
            "https://on.example/settings",
            &own,
            &origins
        ));
        assert!(return_allowed("https://on-beta.example/", &own, &origins));

        for key in ["hvc_off", "hvc_missing"] {
            let origins = client_origins(&pool, backend, key).await.unwrap();
            assert!(origins.is_empty(), "{key}: {origins:?}");
        }
    }

    #[test]
    fn the_outcome_goes_in_the_query_ahead_of_any_fragment() {
        let outcome = [("auth", "success")];
        assert_eq!(
            with_params("https://a.example/s", &outcome),
            "https://a.example/s?auth=success"
        );
        assert_eq!(
            with_params("https://a.example/s?t=1", &outcome),
            "https://a.example/s?t=1&auth=success"
        );
        assert_eq!(
            with_params("https://a.example/s#tab", &outcome),
            "https://a.example/s?auth=success#tab"
        );
        assert_eq!(
            with_params("https://a.example/s?t=1#tab", &outcome),
            "https://a.example/s?t=1&auth=success#tab"
        );
    }

    #[test]
    fn a_registered_loopback_origin_matches_any_port() {
        let own = [OWN.to_string()];
        let origins = registered_origins(
            "http://localhost:3000",
            r#"["http://127.0.0.1:8080/cb","http://[::1]/cb"]"#,
            None,
        );
        for ok in [
            "http://localhost:4123/settings",
            "http://localhost/settings",
            "http://127.0.0.1:61234/cb",
            "http://[::1]:5173/",
        ] {
            assert!(return_allowed(ok, &own, &origins), "{ok}");
        }
        for refused in [
            "https://localhost:4123/",
            "http://127.0.0.2:8080/",
            "http://localhost.other.example:3000/",
        ] {
            assert!(!return_allowed(refused, &own, &origins), "{refused}");
        }
    }

    #[test]
    fn a_registered_origin_elsewhere_matches_its_port_exactly() {
        let own = [OWN.to_string()];
        let origins = registered_origins("https://app.example:8443", "[]", None);
        assert!(return_allowed("https://app.example:8443/s", &own, &origins));
        assert!(!return_allowed("https://app.example/s", &own, &origins));
        assert!(!return_allowed(
            "https://app.example:9443/s",
            &own,
            &origins
        ));
    }

    #[test]
    fn unusable_registrations_add_no_origin() {
        let origins = registered_origins("not a url", "not json", Some(r#"["file:///x"]"#));
        assert!(origins.is_empty(), "{origins:?}");
    }
}
