use axum::extract::{DefaultBodyLimit, State};
use axum::http::{Method, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use tower_http::catch_panic::CatchPanicLayer;
use tower_http::trace::TraceLayer;

use crate::AppState;
use crate::admin;
use crate::auth::XrpcClaims;
use crate::domain_middleware::resolve_domain;
use crate::error::AppError;
use crate::profile;
use crate::rate_limit::CheckResult;
use crate::repo;
use crate::xrpc;

pub fn router(state: AppState) -> Router {
    let domain_routes = Router::new()
        .merge(
            crate::spaces::routes::space_routes()
                .layer(axum::middleware::from_fn_with_state(
                    state.clone(),
                    crate::spaces::forward::forward_unhosted,
                ))
                .layer(axum::middleware::from_fn_with_state(
                    state.clone(),
                    crate::xrpc::space_rate_limit,
                ))
                .layer(axum::middleware::from_fn_with_state(
                    state.clone(),
                    crate::feature_middleware::require_spaces,
                )),
        )
        // Public and unauthenticated: detection happens before authorization,
        // and must also answer on a build with spaces disabled.
        .merge(crate::spaces::describe::describe_routes())
        .merge(
            crate::spaces::simplespace::simplespace_routes()
                .layer(axum::middleware::from_fn_with_state(
                    state.clone(),
                    crate::spaces::forward::forward_unhosted,
                ))
                .layer(axum::middleware::from_fn_with_state(
                    state.clone(),
                    crate::xrpc::space_rate_limit,
                ))
                .layer(axum::middleware::from_fn_with_state(
                    state.clone(),
                    crate::feature_middleware::require_spaces,
                )),
        )
        .merge(
            crate::spaces::handoff::legacy::routes()
                .layer(axum::middleware::from_fn_with_state(
                    state.clone(),
                    crate::xrpc::space_rate_limit,
                ))
                .layer(axum::middleware::from_fn_with_state(
                    state.clone(),
                    crate::feature_middleware::require_spaces,
                )),
        )
        .nest("/auth", crate::auth::routes::routes())
        .nest("/owner", crate::spaces::owner_key::routes())
        .route(
            "/auth/linked-repo/start",
            get(crate::linked_repos::flow::start_handler),
        )
        .route(
            "/auth/linked-repo/info",
            get(crate::linked_repos::flow::invite_info_handler),
        )
        .nest("/external-auth", crate::external_auth::routes())
        .nest("/oauth", crate::oauth::routes::routes())
        // https://atproto.com/specs/oauth#types-of-clients
        .route("/oauth-client-metadata.json", get(client_metadata))
        .route("/.well-known/did.json", get(well_known_did_json))
        .route(
            "/.well-known/happyview-probe/{nonce}",
            get(crate::did_web_probe::answer),
        )
        .nest("/api/setup", crate::setup::routes())
        .route("/xrpc/app.bsky.actor.getProfile", get(get_profile))
        .route(
            "/xrpc/com.atproto.repo.uploadBlob",
            post(repo::upload_blob).layer(DefaultBodyLimit::max(50 * 1024 * 1024)),
        )
        .route(
            "/xrpc/dev.happyview.listApiClients",
            get(crate::dev_happyview::list_api_clients),
        )
        .route(
            "/xrpc/dev.happyview.getApiClient",
            get(crate::dev_happyview::get_api_client),
        )
        .route(
            "/xrpc/dev.happyview.createApiClient",
            post(crate::dev_happyview::create_api_client),
        )
        .route(
            "/xrpc/dev.happyview.deleteApiClient",
            post(crate::dev_happyview::delete_api_client),
        )
        // Delegation
        .route(
            "/xrpc/dev.happyview.delegation.linkAccount",
            post(crate::delegation::link_account::link_account),
        )
        .route(
            "/xrpc/dev.happyview.delegation.unlinkAccount",
            post(crate::delegation::unlink_account::unlink_account),
        )
        .route(
            "/xrpc/dev.happyview.delegation.addDelegate",
            post(crate::delegation::add_delegate::add_delegate),
        )
        .route(
            "/xrpc/dev.happyview.delegation.removeDelegate",
            post(crate::delegation::remove_delegate::remove_delegate),
        )
        .route(
            "/xrpc/dev.happyview.delegation.listAccounts",
            get(crate::delegation::list_accounts::list_accounts),
        )
        .route(
            "/xrpc/dev.happyview.delegation.getAccount",
            get(crate::delegation::get_account::get_account),
        )
        .route(
            "/xrpc/dev.happyview.delegation.listDelegates",
            get(crate::delegation::list_delegates::list_delegates),
        )
        // Catch-all for dynamically registered lexicons
        .route("/xrpc/{method}", get(xrpc::xrpc_get).post(xrpc::xrpc_post))
        .route("/config", get(config_endpoint))
        .route("/settings/logo", get(crate::admin::settings::serve_logo))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            resolve_domain,
        ));

    let app_routes = crate::dashboard::attach(
        Router::new()
            .nest("/admin", admin::admin_routes(state.clone()))
            .merge(domain_routes)
            .route("/", get(|| async { Redirect::to("/dashboard/") })),
        &state.config,
    );

    let outer = if let Some(ref base_path) = state.config.base_path {
        let bp = base_path.clone();
        let rewrite_redirects =
            axum::middleware::from_fn(move |req, next: axum::middleware::Next| {
                let bp = bp.clone();
                async move {
                    let mut response: Response = next.run(req).await;
                    if response.status().is_redirection()
                        && let Some(loc) = response.headers().get(header::LOCATION)
                        && let Ok(loc_str) = loc.to_str()
                        && loc_str.starts_with('/')
                        && !(loc_str.starts_with(&bp)
                            && (loc_str.len() == bp.len()
                                || loc_str.as_bytes().get(bp.len()) == Some(&b'/')))
                        && let Ok(new_loc) = format!("{}{}", bp, loc_str).parse()
                    {
                        response.headers_mut().insert(header::LOCATION, new_loc);
                    }
                    response
                }
            });
        Router::new()
            .route("/health", get(health))
            .nest(base_path, app_routes.layer(rewrite_redirects))
    } else {
        Router::new()
            .route("/health", get(health))
            .merge(app_routes)
    };

    outer
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::csrf::guard,
        ))
        .layer(CatchPanicLayer::custom(panic_response))
        .layer(TraceLayer::new_for_http())
        .layer(axum::middleware::from_fn_with_state(state.clone(), cors))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::telemetry_middleware::count_http_bytes,
        ))
        .layer(axum::middleware::from_fn(nosniff))
        .with_state(state)
}

/// The outermost layer, so every response carries `nosniff`, preflights and
/// caught panics included. A route that sets the header itself keeps its own.
async fn nosniff(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let mut response = next.run(req).await;
    response
        .headers_mut()
        .entry(header::X_CONTENT_TYPE_OPTIONS)
        .or_insert(axum::http::HeaderValue::from_static("nosniff"));
    response
}

/// A handler that panics answers as an internal error does: a logged detail and
/// a generic body. Left uncaught, the panic drops the connection with no
/// response at all.
fn panic_response(panic: Box<dyn std::any::Any + Send + 'static>) -> axum::response::Response {
    let detail = panic
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| panic.downcast_ref::<&str>().copied())
        .unwrap_or("non-string panic payload");
    AppError::Internal(format!("handler panicked: {detail}")).into_response()
}

/// Allowed request methods, shared by both CORS policies: every method a route
/// answers. The admin API updates with PUT and PATCH (scripts, users, API
/// clients, service entries, publishing rules), and a browser client such as
/// the HappyProto dashboard can only send them if the preflight allows them.
const CORS_ALLOW_METHODS: &str = "GET, POST, PUT, PATCH, DELETE, OPTIONS";

/// Headers a credentialed (first-party, cookie-bearing) request may send.
/// The last four are what a spaces reader sends: a space credential's signed
/// audience (`atproto-space-audience`, `signature-input`, `signature`) and a
/// MAC request (`accept-signature`).
const CORS_ALLOW_HEADERS_CREDENTIALED: &str = "content-type, authorization, cookie, x-client-key, x-client-secret, dpop, \
     atproto-accept-labelers, atproto-proxy, hv-ticket-proof, \
     atproto-space-audience, signature-input, signature, accept-signature";

/// Headers a credential-less (third-party, cookieless DPoP) request may send.
/// Identical to the credentialed set minus `cookie`.
const CORS_ALLOW_HEADERS_ANON: &str = "content-type, authorization, x-client-key, x-client-secret, dpop, \
     atproto-accept-labelers, atproto-proxy, hv-ticket-proof, \
     atproto-space-audience, signature-input, signature, accept-signature";

/// Cross-Origin Resource Sharing policy.
///
/// This deliberately replaces a single permissive `CorsLayer`. The old policy
/// reflected *any* `Origin` **and** allowed credentials, which let a malicious
/// page drive the admin API with the victim's cookie and read the response
/// (finding C2). Instead we apply two policies keyed on trust:
///
/// - **Trusted first-party origins** — those in the [`DomainCache`] (the domains
///   HappyView actually serves the dashboard/admin UI on) — get their origin
///   reflected *with* `Access-Control-Allow-Credentials: true`, so the
///   cookie-authenticated dashboard works cross-origin if ever hosted on a
///   second registered domain.
/// - **Any other origin** — e.g. a third-party app or an attacker page — gets a
///   credential-*less* grant: its origin is reflected but credentials are never
///   allowed. Third-party clients authenticate with explicit DPoP + client-key
///   headers (never ambient cookies), so they keep working; an attacker page
///   can neither ride the admin cookie nor read a credentialed response.
///
/// The one rule that must never be violated: reflecting an arbitrary origin and
/// allowing credentials at the same time.
async fn cors(
    State(state): State<AppState>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let origin = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    // No `Origin` header → not a CORS request (same-origin navigation,
    // server-to-server, curl). Emit no CORS headers at all.
    let Some(origin) = origin else {
        return next.run(req).await;
    };

    let credentialed = state.domain_cache.is_allowed_origin(&origin).await;

    let is_preflight = req.method() == Method::OPTIONS
        && req
            .headers()
            .contains_key(header::ACCESS_CONTROL_REQUEST_METHOD);

    let mut cors_headers = header::HeaderMap::new();
    if let Ok(value) = header::HeaderValue::from_str(&origin) {
        cors_headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, value);
    } else {
        // Malformed origin — refuse it entirely rather than emit a broken header.
        if is_preflight {
            return preflight_response(cors_headers);
        }
        return next.run(req).await;
    }
    cors_headers.insert(header::VARY, header::HeaderValue::from_static("origin"));
    if credentialed {
        cors_headers.insert(
            header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
            header::HeaderValue::from_static("true"),
        );
    }

    if is_preflight {
        cors_headers.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            header::HeaderValue::from_static(CORS_ALLOW_METHODS),
        );
        cors_headers.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            header::HeaderValue::from_static(if credentialed {
                CORS_ALLOW_HEADERS_CREDENTIALED
            } else {
                CORS_ALLOW_HEADERS_ANON
            }),
        );
        cors_headers.insert(
            header::ACCESS_CONTROL_MAX_AGE,
            header::HeaderValue::from_static("86400"),
        );
        return preflight_response(cors_headers);
    }

    let mut resp = next.run(req).await;
    add_cors_headers(resp.headers_mut(), cors_headers);
    resp
}

/// Add the CORS headers to a response. `Vary` is appended rather than
/// replaced, so a handler's own `Vary` (a response that varies with a request
/// header) survives alongside `Vary: origin`.
fn add_cors_headers(headers: &mut header::HeaderMap, cors_headers: header::HeaderMap) {
    for (name, value) in cors_headers {
        let Some(name) = name else { continue };
        if name == header::VARY {
            headers.append(name, value);
        } else {
            headers.insert(name, value);
        }
    }
}

/// Build a `204 No Content` preflight response carrying the given CORS headers.
fn preflight_response(cors_headers: header::HeaderMap) -> Response {
    let mut resp = Response::new(axum::body::Body::empty());
    *resp.status_mut() = axum::http::StatusCode::NO_CONTENT;
    resp.headers_mut().extend(cors_headers);
    resp
}

async fn health() -> &'static str {
    "ok"
}

async fn config_endpoint(
    State(state): State<AppState>,
    req: axum::extract::Request,
) -> Json<serde_json::Value> {
    let domain_url = crate::domain_middleware::extract_domain(&req)
        .map(|d| state.config.url_with_base_path(&d.url))
        .unwrap_or_else(|| state.config.effective_public_url());

    let pool = &state.db;
    let backend = state.db_backend;

    let app_name = crate::admin::settings::get_setting(pool, "app_name", backend)
        .await
        .or_else(|| state.config.app_name.clone());

    let has_logo_data = crate::admin::settings::get_setting(pool, "logo_data", backend)
        .await
        .is_some();
    let logo_url = if has_logo_data {
        Some(format!(
            "{}/settings/logo",
            domain_url.trim_end_matches('/')
        ))
    } else {
        crate::admin::settings::get_setting(pool, "logo_uri", backend)
            .await
            .or_else(|| state.config.logo_uri.clone())
    };

    let version: &str = crate::version::version();

    let spaces_enabled = crate::feature_flags::is_enabled(
        pool,
        crate::feature_flags::FeatureFlag::SPACES_ENABLED,
        backend,
    )
    .await;
    let space_inspector_enabled =
        crate::admin::space_access::inspector_enabled(pool, backend).await;

    Json(serde_json::json!({
        "public_url": domain_url,
        "version": version,
        "database_backend": format!("{:?}", state.config.database_backend).to_lowercase(),
        "jetstream_url": state.config.jetstream_url,
        "relay_url": state.config.relay_url,
        "plc_url": state.config.plc_url,
        "default_rate_limit_capacity": state.config.default_rate_limit_capacity,
        "default_rate_limit_refill_rate": state.config.default_rate_limit_refill_rate,
        "app_name": app_name,
        // Whether a managed-hosting platform administers this instance, so the
        // dashboard can say so.
        "platform_managed": state.config.platform_managed(),
        "logo_url": logo_url,
        // The key hpy signs in with; see `auth::cli_client`.
        "cli_client_key": crate::auth::cli_client::CLIENT_KEY,
        "features": {
            "spaces": spaces_enabled,
            "space_inspector": space_inspector_enabled,
        },
        // Startup configuration problems (e.g. an insecure SESSION_SECRET) so the
        // dashboard can surface them to an operator. Empty when healthy.
        "configErrors": state.config.config_errors(),
    }))
}

async fn client_metadata(
    State(state): State<AppState>,
    req: axum::extract::Request,
) -> Json<serde_json::Value> {
    let raw_domain_url = crate::domain_middleware::extract_domain(&req)
        .map(|d| d.url.clone())
        .unwrap_or_else(|| state.config.public_url.clone());
    let domain_url = state.config.url_with_base_path(&raw_domain_url);

    let oauth_client = state.oauth.get_for_domain(&raw_domain_url);
    let mut metadata = serde_json::to_value(&oauth_client.client_metadata).unwrap_or_default();

    // The `client_id` field in the response must exactly match the URL the
    // authorization server fetched.
    let client_id = format!(
        "{}/oauth-client-metadata.json",
        domain_url.trim_end_matches('/')
    );
    metadata["client_id"] = serde_json::Value::String(client_id);

    let pool = &state.db;
    let backend = state.db_backend;

    if let Some(name) = crate::admin::settings::get_setting(pool, "app_name", backend).await {
        metadata["client_name"] = serde_json::Value::String(name);
    }

    if let Some(uri) = crate::admin::settings::get_setting(pool, "client_uri", backend).await {
        metadata["client_uri"] = serde_json::Value::String(uri);
    }

    // Logo: prefer uploaded logo_data (served at /settings/logo), fall back to logo_uri setting
    let has_logo_data = crate::admin::settings::get_setting(pool, "logo_data", backend)
        .await
        .is_some();
    if has_logo_data {
        metadata["logo_uri"] = serde_json::Value::String(format!(
            "{}/settings/logo",
            domain_url.trim_end_matches('/')
        ));
    } else if let Some(uri) = crate::admin::settings::get_setting(pool, "logo_uri", backend).await {
        metadata["logo_uri"] = serde_json::Value::String(uri);
    }

    if let Some(uri) = crate::admin::settings::get_setting(pool, "tos_uri", backend).await {
        metadata["tos_uri"] = serde_json::Value::String(uri);
    }

    if let Some(uri) = crate::admin::settings::get_setting(pool, "policy_uri", backend).await {
        metadata["policy_uri"] = serde_json::Value::String(uri);
    }

    let base_scopes = crate::linked_repos::scope::client_base_scopes(
        oauth_client.client_metadata.scope.as_deref(),
        &oauth_client.client_metadata.client_id,
    );
    match crate::linked_repos::db::all_scopes(&state).await {
        Ok(grant_scopes) => {
            let union = crate::linked_repos::scope::union(&grant_scopes, &base_scopes);
            metadata["scope"] = serde_json::Value::String(union);
        }
        Err(e) => {
            // Serving a doc without grant scopes would break every linked-repo
            // authorization; log loudly rather than failing silently.
            tracing::error!(error = %e, "failed to compute linked-repo scope union");
        }
    }

    // Point at the key set rather than inlining it. Authorization servers
    // cache this document; one that meets a signature by a key it has not
    // seen can refetch a `jwks_uri` (Tranquil does, at most once a minute)
    // but cannot refresh an inline set until the whole document expires.
    apply_jwks_uri(&mut metadata, &domain_url);

    Json(metadata)
}

/// Swap a confidential client's inline `jwks` for the `jwks_uri` that
/// serves the instance's published keys (`oauth::routes::client_jwks`):
/// `current`, `pending` and `retiring`. A public client has neither.
fn apply_jwks_uri(metadata: &mut serde_json::Value, domain_url: &str) {
    let Some(fields) = metadata.as_object_mut() else {
        return;
    };
    if fields.remove("jwks").is_none() {
        return;
    }
    fields.insert(
        "jwks_uri".into(),
        serde_json::Value::String(format!(
            "{}/oauth/clients/{}/jwks.json",
            domain_url.trim_end_matches('/'),
            crate::oauth::client_keys::INSTANCE_OWNER
        )),
    );
}

pub(crate) fn extract_public_key_multibase(
    identity: &crate::service_identity::ServiceIdentity,
    state: &AppState,
) -> Result<String, AppError> {
    let enc_b64 = identity
        .signing_key_enc
        .as_ref()
        .ok_or_else(|| AppError::Internal("no signing key configured".into()))?;

    let encrypted = base64::engine::general_purpose::STANDARD
        .decode(enc_b64)
        .map_err(|e| AppError::Internal(format!("invalid signing key encoding: {e}")))?;

    let encryption_key = state
        .config
        .keyring()
        .ok_or_else(|| AppError::Internal("TOKEN_ENCRYPTION_KEY not configured".into()))?;

    let private_bytes = encryption_key
        .decrypt(&encrypted)
        .map_err(|e| AppError::Internal(format!("failed to decrypt signing key: {e}")))?;

    let signing_key = p256::ecdsa::SigningKey::from_slice(private_bytes.as_slice())
        .map_err(|e| AppError::Internal(format!("invalid signing key: {e}")))?;
    let public_key = signing_key.verifying_key();
    let compressed = public_key.to_sec1_point(true);

    // Multikey format: multicodec varint prefix for P-256 (0x1200) then base58btc with 'z' prefix
    let mut multikey_bytes = vec![0x80, 0x24];
    multikey_bytes.extend_from_slice(compressed.as_bytes());
    let encoded = multibase::encode(multibase::Base::Base58Btc, &multikey_bytes);
    Ok(encoded)
}

/// The did:web document for `host`, as `/.well-known/did.json` serves it.
pub(crate) async fn did_web_document(
    state: &AppState,
    identity: &crate::service_identity::ServiceIdentity,
    host: &str,
) -> Result<serde_json::Value, AppError> {
    let entries = crate::service_entries::list_entries(&state.db, state.db_backend).await?;
    let entry_pairs: Vec<(String, String)> = entries
        .iter()
        .map(|e| (e.fragment_id.clone(), e.service_type.clone()))
        .collect();

    let extra_vms = crate::verification_methods::list_methods(&state.db, state.db_backend)
        .await?
        .into_iter()
        .map(|m| (m.fragment_id, m.key_type, m.public_key_multibase))
        .collect::<Vec<_>>();

    let service_endpoint = format!("https://{host}");

    let signing_key_multibase = extract_public_key_multibase(identity, state)?;

    crate::service_identity::generate_did_document(
        identity,
        host,
        &signing_key_multibase,
        &entry_pairs,
        &service_endpoint,
        &extra_vms,
    )
    .ok_or_else(|| AppError::NotFound("DID document not available".into()))
}

async fn well_known_did_json(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
) -> Result<Json<serde_json::Value>, AppError> {
    let identity = crate::service_identity::get_identity(&state.db, state.db_backend).await?;
    let identity =
        identity.ok_or_else(|| AppError::NotFound("no service identity configured".into()))?;

    if identity.mode != crate::service_identity::IdentityMode::DidWeb {
        return Err(AppError::NotFound(
            "DID document only served in did:web mode".into(),
        ));
    }

    let host = headers
        .get(axum::http::header::HOST)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| AppError::BadRequest("missing Host header".into()))?;

    // A did:web on a chosen domain is served there only; one that follows
    // the request's domain is served on each.
    if let Some(chosen) = identity
        .did
        .as_deref()
        .and_then(crate::admin::identity_setup::host_of_did_web)
        && !chosen.eq_ignore_ascii_case(
            host.strip_suffix(":443")
                .or_else(|| host.strip_suffix(":80"))
                .unwrap_or(host),
        )
    {
        return Err(AppError::NotFound(
            "DID document not served on this domain".into(),
        ));
    }

    let doc = did_web_document(&state, &identity, host).await?;
    Ok(Json(doc))
}

async fn get_profile(
    State(state): State<AppState>,
    xrpc_claims: XrpcClaims,
) -> Result<Response, AppError> {
    let claims = xrpc_claims
        .identity
        .ok_or_else(|| AppError::Auth("getProfile requires DPoP authentication".into()))?;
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

    let profile =
        profile::resolve_profile(&state.http, &state.config.plc_url, claims.did()).await?;
    let mut response = Json(profile).into_response();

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

#[cfg(test)]
mod tests {
    #[test]
    fn a_handlers_vary_survives_the_cors_headers() {
        use axum::http::{HeaderMap, HeaderValue, header};
        let mut response = HeaderMap::new();
        response.insert(header::VARY, HeaderValue::from_static("Accept-Signature"));
        response.insert(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static("https://stale.example"),
        );
        let mut cors = HeaderMap::new();
        cors.insert(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static("https://app.example"),
        );
        cors.insert(header::VARY, HeaderValue::from_static("origin"));

        super::add_cors_headers(&mut response, cors);

        let vary: Vec<_> = response.get_all(header::VARY).iter().collect();
        assert_eq!(vary, ["Accept-Signature", "origin"]);
        let origins: Vec<_> = response
            .get_all(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .iter()
            .collect();
        assert_eq!(
            origins,
            ["https://app.example"],
            "other headers are replaced"
        );
    }

    #[test]
    fn cors_allows_every_method_the_admin_routes_use() {
        let allowed: Vec<&str> = super::CORS_ALLOW_METHODS.split(", ").collect();
        let routes = include_str!("admin/mod.rs");
        for (method, call) in [
            ("PUT", "put("),
            ("PATCH", "patch("),
            ("DELETE", "delete("),
            ("POST", "post("),
        ] {
            if routes.contains(call) {
                assert!(
                    allowed.contains(&method),
                    "the admin API uses {method}, so CORS must allow it"
                );
            }
        }
    }

    use super::apply_jwks_uri;

    #[test]
    fn a_public_clients_metadata_gets_no_key_set() {
        let mut metadata = serde_json::json!({
            "client_id": "https://example.com/oauth-client-metadata.json",
            "client_name": "Example",
        });

        apply_jwks_uri(&mut metadata, "https://example.com");

        assert!(metadata.get("jwks").is_none());
        assert!(metadata.get("jwks_uri").is_none());
    }

    #[test]
    fn a_confidential_clients_inline_key_set_becomes_a_jwks_uri() {
        let mut metadata = serde_json::json!({
            "client_id": "https://example.com/base/oauth-client-metadata.json",
            // atrium's single-key projection.
            "jwks": {"keys": []},
        });

        apply_jwks_uri(&mut metadata, "https://example.com/base/");

        assert!(metadata.get("jwks").is_none(), "{metadata}");
        assert_eq!(
            metadata["jwks_uri"],
            "https://example.com/base/oauth/clients/instance/jwks.json"
        );
    }
}

#[cfg(test)]
mod panic_tests {
    use super::*;
    use tower::ServiceExt;

    #[tokio::test]
    async fn a_panicking_handler_answers_500_without_its_detail() {
        async fn panics() -> &'static str {
            panic!("internal detail");
        }
        let app = Router::new()
            .route("/", get(panics))
            .layer(CatchPanicLayer::custom(panic_response));

        let response = app
            .oneshot(
                axum::http::Request::get("/")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(
            response.status(),
            axum::http::StatusCode::INTERNAL_SERVER_ERROR
        );
        let body = http_body_util::BodyExt::collect(response.into_body())
            .await
            .unwrap()
            .to_bytes();
        assert!(!String::from_utf8_lossy(&body).contains("internal detail"));
    }
}

#[cfg(test)]
mod nosniff_tests {
    use super::*;
    use tower::ServiceExt;

    async fn get_from(app: Router, uri: &str) -> Response {
        app.oneshot(
            axum::http::Request::get(uri)
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn refusals_and_misses_carry_nosniff() {
        async fn refused(
            axum::extract::Query(_): axum::extract::Query<std::collections::HashMap<String, u32>>,
        ) -> &'static str {
            "ok"
        }
        let app = Router::new()
            .route("/q", get(refused))
            .layer(axum::middleware::from_fn(nosniff));

        let response = get_from(app.clone(), "/q?n=%3Cb%3E").await;
        assert_eq!(response.status(), axum::http::StatusCode::BAD_REQUEST);
        assert_eq!(
            response.headers()[header::X_CONTENT_TYPE_OPTIONS],
            "nosniff"
        );

        let missing = get_from(app, "/nowhere").await;
        assert_eq!(missing.status(), axum::http::StatusCode::NOT_FOUND);
        assert_eq!(missing.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    }

    #[tokio::test]
    async fn a_route_that_sets_the_header_keeps_its_own() {
        let app = Router::new()
            .route(
                "/",
                get(|| async { ([(header::X_CONTENT_TYPE_OPTIONS, "nosniff")], "ok") }),
            )
            .layer(axum::middleware::from_fn(nosniff));

        let response = get_from(app, "/").await;
        let values: Vec<_> = response
            .headers()
            .get_all(header::X_CONTENT_TYPE_OPTIONS)
            .iter()
            .collect();
        assert_eq!(values, ["nosniff"]);
    }
}
