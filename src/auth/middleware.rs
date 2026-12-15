use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum_extra::extract::cookie::{Key, SignedCookieJar};

use crate::AppState;
use crate::auth::COOKIE_NAME;
use crate::error::AppError;

/// Authenticated user identity.
///
/// Tries two auth paths in order:
/// 1. Signed cookie (web UI sessions via OAuth)
/// 2. Bearer token starting with `hv_` (API key — handled downstream by UserAuth)
/// 3. Bearer service auth JWT (AT Protocol inter-service calls)
#[derive(Debug, Clone)]
pub struct Claims {
    did: String,
    /// The API client key (e.g. "hvc_...") if the user authenticated via an API client.
    client_key: Option<String>,
    /// The DPoP key ID identifying the specific device session.
    dpop_key_id: Option<String>,
    /// Set when the request authenticated with a service-auth JWT, to the
    /// method the token is bound to (`None` inside when it names none).
    service_auth_lxm: Option<Option<String>>,
    /// Signed in to HappyView directly, with its own session cookie, rather
    /// than through an app's session, service auth or an internal call.
    first_party: bool,
}

/// Separator used to encode `did` and `client_key` in a single cookie value.
/// Newlines cannot appear in DIDs or client keys, so this is safe.
const COOKIE_SEP: char = '\n';

impl Claims {
    /// Construct claims directly, for tests that need a specific session shape
    /// without standing up a full DPoP handshake.
    #[cfg(test)]
    pub fn for_test(did: &str, client_key: Option<&str>, dpop_key_id: Option<&str>) -> Self {
        Self {
            did: did.to_string(),
            client_key: client_key.map(str::to_string),
            dpop_key_id: dpop_key_id.map(str::to_string),
            service_auth_lxm: None,
            first_party: false,
        }
    }

    /// The authenticated user's DID.
    pub fn did(&self) -> &str {
        &self.did
    }

    /// The API client key, if the user logged in via an API client.
    pub fn client_key(&self) -> Option<&str> {
        self.client_key.as_deref()
    }

    /// The DPoP key ID, if the user authenticated via a DPoP session.
    pub fn dpop_key_id(&self) -> Option<&str> {
        self.dpop_key_id.as_deref()
    }

    /// Whether the caller signed in to HappyView directly, with its session
    /// cookie: not through an app's session, service auth, an API key or an
    /// internal call.
    pub fn is_first_party(&self) -> bool {
        self.first_party
    }

    /// For a request authenticated with a service-auth JWT, the method the
    /// token is bound to (`Some(None)` when it names none); `None` otherwise.
    pub fn service_auth_lxm(&self) -> Option<Option<&str>> {
        self.service_auth_lxm.as_ref().map(Option::as_deref)
    }

    /// Create claims for an internal call (e.g. Lua xrpc lib) with no client key.
    pub fn internal(did: String) -> Self {
        Self {
            did,
            client_key: None,
            dpop_key_id: None,
            service_auth_lxm: None,
            first_party: false,
        }
    }

    /// Test-only constructor.
    #[cfg(test)]
    pub fn new_for_test(did: String) -> Self {
        Self::internal(did)
    }

    #[cfg(test)]
    pub fn with_client_key(did: String, client_key: String) -> Self {
        Self {
            did,
            client_key: Some(client_key),
            dpop_key_id: None,
            service_auth_lxm: None,
            first_party: false,
        }
    }

    /// Claims as a service-auth JWT bound to `lxm` produces them.
    #[cfg(test)]
    pub fn service_auth_for_test(did: String, lxm: Option<String>) -> Self {
        Self {
            did,
            client_key: None,
            dpop_key_id: None,
            service_auth_lxm: Some(lxm),
            first_party: false,
        }
    }
}

impl FromRequestParts<AppState> for Claims {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        claims_from_parts(parts, state, true).await
    }
}

/// [`Claims`] for a route outside `/admin`: the session cookie counts only on
/// a request from the instance's own pages
/// ([`crate::csrf::cookie_request_is_same_origin`]), and any other request is
/// read as if it carried none. `/admin` takes [`Claims`] through `UserAuth`,
/// where the CSRF guard judges the cookie.
pub struct PageClaims(pub Claims);

impl FromRequestParts<AppState> for PageClaims {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let cookie_counts = crate::csrf::cookie_request_is_same_origin(state, &parts.headers).await;
        claims_from_parts(parts, state, cookie_counts)
            .await
            .map(PageClaims)
    }
}

async fn claims_from_parts(
    parts: &mut Parts,
    state: &AppState,
    cookie_counts: bool,
) -> Result<Claims, AppError> {
    // Path 1: Cookie auth (web UI)
    let jar: SignedCookieJar<Key> = SignedCookieJar::from_request_parts(parts, state)
        .await
        .map_err(|_| AppError::Auth("failed to read cookies".into()))?;

    if cookie_counts && let Some(cookie) = jar.get(COOKIE_NAME) {
        // Cookie auth relies on the SESSION_SECRET-derived signing key. If
        // that secret is insecure the key is forgeable, so we refuse cookie
        // auth outright with a clear error rather than trust it.
        if !state.config.session_secret_secure() {
            return Err(AppError::ServerMisconfigured(
                crate::auth::COOKIE_AUTH_DISABLED_MSG.into(),
            ));
        }
        let value = cookie.value().to_string();
        let (did, client_key) = if let Some((d, k)) = value.split_once(COOKIE_SEP) {
            (d.to_string(), Some(k.to_string()))
        } else {
            (value, None)
        };
        return Ok(Claims {
            did,
            client_key,
            dpop_key_id: None,
            service_auth_lxm: None,
            first_party: true,
        });
    }

    // Path 2: Authorization header
    let header = parts
        .headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| AppError::Auth("missing Authorization header or session cookie".into()))?;

    if let Some(token) = header.strip_prefix("Bearer ") {
        // API key tokens start with hv_ — let them through with a placeholder DID.
        // The admin middleware (UserAuth) will resolve the actual DID from the API key.
        if token.starts_with("hv_") {
            // API key auth is handled by UserAuth extractor which looks up the key.
            // We need to extract the DID from the api_keys table.
            let did = resolve_api_key_did(state, token).await?;
            return Ok(Claims {
                did,
                client_key: None,
                dpop_key_id: None,
                service_auth_lxm: None,
                first_party: false,
            });
        }

        // Otherwise, try service auth JWT. Route through the same helper the
        // XRPC path uses so the token's `aud` is verified against this
        // instance's service DID — otherwise a JWT the user minted for a
        // different audience would authenticate here and impersonate them
        // (H6). `from_bearer` alone checks only the signature and `exp`.
        let host = parts
            .headers
            .get(axum::http::header::HOST)
            .and_then(|v| v.to_str().ok());
        let service_claims = try_parse_service_auth(token, state, host, parts.uri.path()).await?;
        return Ok(Claims {
            did: service_claims.did,
            client_key: None,
            dpop_key_id: None,
            service_auth_lxm: Some(service_claims.lxm),
            first_party: false,
        });
    }

    if let Some(token) = header.strip_prefix("DPoP ") {
        return resolve_dpop_claims(state, parts, token).await;
    }

    Err(AppError::Auth("invalid Authorization scheme".into()))
}

/// Look up the DID associated with an API key.
async fn resolve_api_key_did(state: &AppState, token: &str) -> Result<String, AppError> {
    use crate::db::adapt_sql;
    use sha2::{Digest, Sha256};

    let hash = hex::encode(Sha256::digest(token.as_bytes()));
    let sql = adapt_sql(
        "SELECT u.did FROM happyview_api_keys k JOIN happyview_users u ON k.user_id = u.id WHERE k.key_hash = ? AND k.revoked_at IS NULL",
        state.db_backend,
    );
    let row: Option<(String,)> = crate::db::query_as(&sql)
        .bind(&hash)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("API key lookup failed: {e}")))?;

    row.map(|(did,)| did)
        .ok_or_else(|| AppError::Auth("invalid API key".into()))
}

/// Resolve claims from a DPoP-authenticated request.
///
/// Expects:
/// - `Authorization: DPoP <access_token>`
/// - `DPoP: <proof_jwt>` header
/// - `X-Client-Key: <client_key>` header
pub async fn resolve_dpop_claims(
    state: &AppState,
    parts: &Parts,
    access_token: &str,
) -> Result<Claims, AppError> {
    let client_key = parts
        .headers
        .get("x-client-key")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| AppError::Auth("DPoP auth requires X-Client-Key header".into()))?;

    let dpop_proof = parts
        .headers
        .get("dpop")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| AppError::Auth("DPoP auth requires DPoP header".into()))?;

    let encryption_key = &state
        .config
        .keyring()
        .ok_or_else(|| AppError::Internal("TOKEN_ENCRYPTION_KEY not configured".into()))?;

    // Resolve the API client
    let client =
        crate::oauth::client_auth::resolve_client_by_key(&state.db, state.db_backend, client_key)
            .await?;

    // Extract JWK thumbprint from the DPoP proof and resolve the key ID
    let thumbprint = crate::oauth::dpop_proof::extract_proof_thumbprint(dpop_proof)?;
    let dpop_key_id = crate::oauth::keys::get_dpop_key_id_by_thumbprint(
        &state.db,
        state.db_backend,
        &client.id,
        &thumbprint,
    )
    .await?;

    // Look up the session by key ID (stable across token rotations)
    let session = crate::oauth::sessions::get_dpop_session_by_key_id(
        &state.db,
        state.db_backend,
        encryption_key,
        &client.id,
        &dpop_key_id,
    )
    .await?;

    // Build the request URL for htu validation
    let scheme = if state.config.public_url.starts_with("https") {
        "https"
    } else {
        "http"
    };
    let host = parts
        .headers
        .get("host")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("localhost");
    // The client signed the path it sent. Inside a nested router such as
    // `/admin`, `parts.uri` has the prefix stripped, so read the original.
    let path = parts
        .extensions
        .get::<axum::extract::OriginalUri>()
        .map(|uri| uri.path())
        .unwrap_or_else(|| parts.uri.path());
    let request_url = format!("{}://{}{}", scheme, host, path);
    let method = parts.method.as_str();

    // Validate the DPoP proof
    crate::oauth::dpop_proof::validate_dpop_proof(
        dpop_proof,
        method,
        &request_url,
        access_token,
        &thumbprint,
    )?;

    crate::spaces::migration_trigger::on_used(
        state,
        crate::spaces::migration_trigger::ApiSession {
            api_client_id: client.id.clone(),
            did: session.user_did.clone(),
            dpop_key_id: dpop_key_id.clone(),
        },
    );

    Ok(Claims {
        did: session.user_did,
        client_key: Some(client_key.to_string()),
        dpop_key_id: Some(dpop_key_id),
        service_auth_lxm: None,
        first_party: false,
    })
}

/// XRPC-specific claims extractor.
///
/// Accepts DPoP auth (`Authorization: DPoP <token>`), space credentials
/// (`Authorization: Atproto-Space-Credential <credential>` with an HTTP Message Signature
/// by the credential's bound key), or Bearer service auth JWTs
/// (`Authorization: Bearer <service_jwt>`). Bearer API keys are rejected on
/// XRPC routes. With no `Authorization` header, the session cookie is the
/// caller only on a request from the instance's own pages
/// ([`crate::csrf::cookie_request_is_same_origin`]); otherwise the request is
/// anonymous. The session belongs to the dashboard, and a navigation another
/// site starts still carries it, while the CSRF guard lets every `GET` through.
#[derive(Debug, Clone)]
pub struct XrpcClaims {
    pub identity: Option<Claims>,
    /// A space credential whose bound key signed this request. The credential
    /// itself is verified where it is used, against the space it names.
    pub space_credential: Option<String>,
    /// The DID a credential-authenticated request is addressed to. Handlers
    /// compare it with the repo or space they serve.
    pub space_audience: Option<String>,
    pub service_auth: Option<ServiceAuthClaims>,
}

/// The credential revocation methods, under both names.
fn is_revocation_route(path: &str) -> bool {
    matches!(
        path.strip_prefix("/xrpc/"),
        Some(
            "com.atproto.space.notifyCredentialsRevoked"
                | "com.atproto.space.notifyCredentialRevoked"
        )
    )
}

/// Whether a path serves space data, the only routes a space credential opens:
/// an XRPC method in one of the space namespaces.
fn is_space_route(path: &str) -> bool {
    let Some(method) = path.strip_prefix("/xrpc/") else {
        return false;
    };
    [
        "com.atproto.space.",
        "com.atproto.simplespace.",
        "dev.happyview.space.",
    ]
    .iter()
    .any(|ns| method.starts_with(ns))
}

#[derive(Debug, Clone)]
pub struct ServiceAuthClaims {
    pub did: String,
    /// The space DID the token is addressed to, when it is addressed to one
    /// this instance holds rather than to the instance itself.
    pub space_audience: Option<String>,
    /// The account DID a credential revocation is addressed to, when it is
    /// addressed neither to the instance nor to a space DID this instance
    /// holds. The handler accepts it only from the space's authority, and
    /// only for an account whose repo in that space this instance holds.
    pub repo_audience: Option<String>,
    pub aud_fragment: String,
    /// The token's whole `aud`, as signed.
    pub aud: String,
    /// The method the token is bound to, if it names one.
    pub lxm: Option<String>,
}

/// Claims a middleware already resolved for this request, so the handler's
/// extractor reuses them rather than authenticating twice: a DPoP proof is
/// single use, and would be refused the second time.
#[derive(Debug, Clone)]
pub(crate) struct ResolvedXrpcClaims(pub(crate) XrpcClaims);

impl FromRequestParts<AppState> for XrpcClaims {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        if let Some(resolved) = parts.extensions.get::<ResolvedXrpcClaims>() {
            return Ok(resolved.0.clone());
        }
        // A test run forges its caller the way the browser suite forges a
        // session cookie. The extension cannot arrive over a socket, and a
        // state without a harness ignores it, so neither half alone opens
        // anything.
        if state.test.is_some()
            && let Some(forged) = parts.extensions.get::<crate::testing::ForgedCaller>()
        {
            // A forged caller stands in for a signed-in user, as the browser
            // suite's forged session cookie does.
            let mut identity = Claims::internal(forged.did().to_string());
            identity.first_party = true;
            return Ok(XrpcClaims {
                identity: Some(identity),
                space_credential: None,
                space_audience: None,
                service_auth: None,
            });
        }

        let header = parts
            .headers
            .get("authorization")
            .and_then(|v| v.to_str().ok());

        match header {
            Some(h) if h.starts_with("DPoP ") => {
                let token = &h[5..];
                let claims = resolve_dpop_claims(state, parts, token).await?;
                Ok(XrpcClaims {
                    identity: Some(claims),
                    space_credential: None,
                    space_audience: None,
                    service_auth: None,
                })
            }
            Some(h) if h.starts_with("Bearer ") => {
                let token = &h[7..];

                // Try service auth first
                let host = parts
                    .headers
                    .get(axum::http::header::HOST)
                    .and_then(|v| v.to_str().ok());
                match try_parse_service_auth(token, state, host, parts.uri.path()).await {
                    Ok(service_claims) => {
                        return Ok(XrpcClaims {
                            identity: None,
                            space_credential: None,
                            space_audience: None,
                            service_auth: Some(service_claims),
                        });
                    }
                    // A verified token bound to another method, or to none,
                    // says so rather than reading as an unknown Bearer token.
                    Err(e) if is_lxm_refusal(&e) => return Err(e),
                    Err(_) => {}
                }

                match crate::spaces::credential::peek_jwt_typ(token) {
                    Some(typ) if typ == crate::spaces::credential::SPACE_CREDENTIAL_TYP => {
                        Err(AppError::Auth(
                            "space credentials use the Atproto-Space-Credential authorization scheme".into(),
                        ))
                    }
                    _ => Err(AppError::Auth(
                        "XRPC routes do not accept Bearer auth. Use DPoP auth, a space credential, or omit the Authorization header for anonymous access.".into(),
                    )),
                }
            }
            Some(h) if space_credential_token(h).is_some() => {
                let token = space_credential_token(h).unwrap_or_default();
                if !is_space_route(parts.uri.path()) {
                    return Err(AppError::Auth(
                        "space credentials are only accepted on space routes".into(),
                    ));
                }
                let bound_key =
                    crate::spaces::credential::peek_bound_key(token).ok_or_else(|| {
                        AppError::Auth("space credential is not bound to a key".into())
                    })?;
                crate::spaces::http_signature::verify(&parts.headers, &bound_key)?;
                let audience = parts
                    .headers
                    .get(crate::spaces::http_signature::AUDIENCE_HEADER)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                Ok(XrpcClaims {
                    identity: None,
                    space_credential: Some(token.to_string()),
                    space_audience: audience,
                    service_auth: None,
                })
            }
            // The simplespace scheme: the same credential, presented with an
            // `atproto-space` signature over `Authorization` and the audience.
            Some(h) if legacy_space_credential_token(h).is_some() => {
                let token = legacy_space_credential_token(h).unwrap_or_default();
                if !is_space_route(parts.uri.path()) {
                    return Err(AppError::Auth(
                        "space credentials are only accepted on space routes".into(),
                    ));
                }
                let bound_key =
                    crate::spaces::credential::peek_bound_key(token).ok_or_else(|| {
                        AppError::Auth("space credential is not bound to a key".into())
                    })?;
                crate::spaces::http_signature::verify_legacy(&parts.headers, Some(&bound_key))?;
                let audience = parts
                    .headers
                    .get(crate::spaces::http_signature::AUDIENCE_HEADER)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                Ok(XrpcClaims {
                    identity: None,
                    space_credential: Some(token.to_string()),
                    space_audience: audience,
                    service_auth: None,
                })
            }
            Some(_) => Err(AppError::Auth("invalid Authorization scheme".into())),
            None => {
                // No auth header — try cookie auth, fall back to anonymous
                let jar: SignedCookieJar<Key> = SignedCookieJar::from_request_parts(parts, state)
                    .await
                    .map_err(|_| AppError::Auth("failed to read cookies".into()))?;

                // Only trust the session cookie when the signing key is secure.
                // When SESSION_SECRET is insecure we ignore the cookie and treat
                // the request as anonymous, so public/DPoP reads keep working for
                // clients that happen to carry a stale cookie. A cookie on a
                // request another site started is ignored the same way.
                if state.config.session_secret_secure()
                    && let Some(cookie) = jar.get(COOKIE_NAME)
                    && crate::csrf::cookie_request_is_same_origin(state, &parts.headers).await
                {
                    let value = cookie.value().to_string();
                    let (did, client_key) = if let Some((d, k)) = value.split_once(COOKIE_SEP) {
                        (d.to_string(), Some(k.to_string()))
                    } else {
                        (value, None)
                    };
                    return Ok(XrpcClaims {
                        identity: Some(Claims {
                            did,
                            client_key,
                            dpop_key_id: None,
                            service_auth_lxm: None,
                            first_party: true,
                        }),
                        space_credential: None,
                        space_audience: None,
                        service_auth: None,
                    });
                }

                Ok(XrpcClaims {
                    identity: None,
                    space_credential: None,
                    space_audience: None,
                    service_auth: None,
                })
            }
        }
    }
}

/// The space credential in an `Authorization` value using the
/// `Atproto-Space-Credential` scheme. Like any HTTP authentication scheme it
/// is recognised regardless of case; the signature covers the value as
/// received.
fn space_credential_token(authorization: &str) -> Option<&str> {
    let (scheme, token) = authorization.split_once(' ')?;
    let token = token.trim_start();
    (scheme.eq_ignore_ascii_case("Atproto-Space-Credential") && !token.is_empty()).then_some(token)
}

/// The token in an `Authorization` value using the simplespace generation's
/// `Atproto-Space` scheme.
fn legacy_space_credential_token(authorization: &str) -> Option<&str> {
    let (scheme, token) = authorization.split_once(' ')?;
    let token = token.trim_start();
    (scheme.eq_ignore_ascii_case("Atproto-Space") && !token.is_empty()).then_some(token)
}

/// Authenticates a service-auth token for the request to `path`, then
/// requires it to be bound to the method called there.
///
/// The token's `lxm` must name that method, as Bluesky's `verifyJwt`
/// requires: a token naming no method, or another one, is refused. A route
/// outside `/xrpc` has no method to bind a token to, so service auth is not
/// accepted there at all.
async fn try_parse_service_auth(
    token: &str,
    state: &AppState,
    host: Option<&str>,
    path: &str,
) -> Result<ServiceAuthClaims, AppError> {
    let claims = verify_service_auth(token, state, host, path).await?;
    let Some(method) = path.strip_prefix("/xrpc/") else {
        return Err(AppError::Forbidden(
            "service-auth tokens are accepted on XRPC methods only; use an admin API key or a \
             signed-in session"
                .into(),
        ));
    };
    check_lxm(claims.lxm.as_deref(), method)?;
    Ok(claims)
}

/// Verifies a service-auth token's signature, expiry and audience. Its
/// method binding is [`try_parse_service_auth`]'s to check.
async fn verify_service_auth(
    token: &str,
    state: &AppState,
    host: Option<&str>,
    path: &str,
) -> Result<ServiceAuthClaims, AppError> {
    // 1. The instance's own DID, when it exposes one. A space's own DID is an
    // audience whatever the instance's identity mode, so a missing instance
    // identity refuses only tokens that are not addressed to a space DID.
    let identity = crate::service_identity::get_identity(&state.db, state.db_backend).await?;
    let instance_did = match identity {
        None => Err(AppError::Auth("no service identity configured".into())),
        Some(identity) if identity.mode == crate::service_identity::IdentityMode::NotExposed => {
            Err(AppError::Auth("service auth disabled".into()))
        }
        Some(identity) => match &identity.mode {
            crate::service_identity::IdentityMode::DidWeb => {
                did_web_audience(identity.did.as_deref(), host)
                    .ok_or_else(|| AppError::Auth("missing Host header for did:web".into()))
            }
            _ => identity
                .did
                .clone()
                .ok_or_else(|| AppError::Auth("no DID configured".into())),
        },
    };

    // 2. Decode the payload to read aud, and settle whether it names a space
    // DID this instance holds before any network resolution.
    let payload = crate::auth::service_auth::decode_jwt_payload(token)
        .map_err(|_| AppError::Auth("failed to decode JWT".into()))?;
    let aud = payload
        .aud
        .clone()
        .ok_or_else(|| AppError::Auth("JWT missing aud field".into()))?;
    let (aud_did, aud_fragment) = match aud.split_once('#') {
        Some((did, fragment)) => (did, format!("#{fragment}")),
        None => (aud.as_str(), String::new()),
    };
    let space_did_audience = is_space_route(path)
        && crate::spaces::authority::holds(&state.db, state.db_backend, aud_did).await?;
    // Proposal 0016 addresses a credential revocation to the DID of an
    // account whose repo the receiving host serves. Which accounts those are
    // is the handler's to check, once it knows the space and the caller.
    let repo_did_audience = !space_did_audience
        && is_revocation_route(path)
        && aud_did.starts_with("did:")
        && instance_did.as_deref().ok() != Some(aud_did);
    let instance_did = if space_did_audience || repo_did_audience {
        None
    } else {
        Some(instance_did?)
    };

    // 3. Verify the JWT (this resolves the issuer's DID doc and checks signature)
    let service_auth = crate::auth::service_auth::ServiceAuth::from_bearer(token, state)
        .await
        .map_err(|_| AppError::Auth("invalid service auth token".into()))?;

    // 4. A space's DID is addressed bare or as its `#atproto_pds`, the service
    // Proposal 0016 names as the space host.
    let Some(instance_did) = instance_did else {
        if !aud_fragment.is_empty() && aud_fragment != "#atproto_pds" {
            return Err(AppError::Auth(format!(
                "JWT aud '{aud}' names a service other than #atproto_pds"
            )));
        }
        if repo_did_audience {
            return Ok(ServiceAuthClaims {
                did: service_auth.did,
                space_audience: None,
                repo_audience: Some(aud_did.to_string()),
                aud_fragment,
                aud: aud.clone(),
                lxm: payload.lxm,
            });
        }
        return Ok(ServiceAuthClaims {
            did: service_auth.did,
            space_audience: Some(aud_did.to_string()),
            repo_audience: None,
            aud_fragment,
            aud: aud.clone(),
            lxm: payload.lxm,
        });
    };

    // 5. Verify aud starts with instance DID and extract fragment
    if !aud.starts_with(&*instance_did) {
        return Err(AppError::Auth(format!(
            "JWT aud '{}' does not match instance DID '{}'",
            aud, instance_did
        )));
    }

    let fragment = aud.strip_prefix(&*instance_did).unwrap_or("").to_string();
    // Space hosts are addressed as `#atproto_space_host` or as the bare
    // authority DID, so space routes accept both.
    let bare_space_host = fragment.is_empty() && is_space_route(path);
    if !bare_space_host && !fragment.starts_with('#') {
        return Err(AppError::Auth(
            "JWT aud must include a service fragment".into(),
        ));
    }

    Ok(ServiceAuthClaims {
        did: service_auth.did,
        space_audience: None,
        repo_audience: None,
        aud_fragment: fragment,
        aud,
        lxm: payload.lxm,
    })
}

/// The error name Bluesky's `verifyJwt` answers with when a token's `lxm`
/// does not bind it to the called method.
pub const BAD_JWT_LEXICON_METHOD: &str = "BadJwtLexiconMethod";

/// Refuses a service-auth token whose `lxm` is missing or names a method
/// other than `method`, with the error and messages Bluesky's `verifyJwt`
/// uses.
fn check_lxm(lxm: Option<&str>, method: &str) -> Result<(), AppError> {
    let message = match lxm {
        Some(lxm) if lxm == method => return Ok(()),
        Some(_) => format!("bad jwt lexicon method (\"lxm\"). must match: {method}"),
        None => format!("missing jwt lexicon method (\"lxm\"). must match: {method}"),
    };
    Err(AppError::XrpcError {
        status: axum::http::StatusCode::UNAUTHORIZED,
        code: BAD_JWT_LEXICON_METHOD,
        message,
    })
}

/// Whether `err` is [`check_lxm`]'s refusal, which XRPC routes report as is
/// rather than as a generic Bearer refusal.
fn is_lxm_refusal(err: &AppError) -> bool {
    matches!(err, AppError::XrpcError { code, .. } if *code == BAD_JWT_LEXICON_METHOD)
}

/// The DID a did:web instance answers service auth as: the one on its
/// chosen domain, or with none chosen, the domain the request names.
fn did_web_audience(chosen: Option<&str>, host: Option<&str>) -> Option<String> {
    match chosen {
        Some(did) => Some(did.to_string()),
        None => host.map(|h| format!("did:web:{}", h.replace(':', "%3A"))),
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_chosen_did_web_is_the_audience_whatever_the_request_names() {
        assert_eq!(
            super::did_web_audience(Some("did:web:a.example"), Some("b.example")).as_deref(),
            Some("did:web:a.example")
        );
        assert_eq!(
            super::did_web_audience(None, Some("b.example:8080")).as_deref(),
            Some("did:web:b.example%3A8080")
        );
        assert_eq!(super::did_web_audience(None, None), None);
    }
    use super::is_space_route;

    #[test]
    fn a_token_must_name_the_called_method() {
        use super::{BAD_JWT_LEXICON_METHOD, check_lxm};
        use crate::error::AppError;
        const METHOD: &str = "com.example.getThing";

        assert!(check_lxm(Some(METHOD), METHOD).is_ok());
        for (lxm, message) in [
            (
                None,
                "missing jwt lexicon method (\"lxm\"). must match: com.example.getThing",
            ),
            (
                Some("com.example.other"),
                "bad jwt lexicon method (\"lxm\"). must match: com.example.getThing",
            ),
        ] {
            match check_lxm(lxm, METHOD) {
                Err(AppError::XrpcError {
                    status,
                    code,
                    message: got,
                }) => {
                    assert_eq!(status, axum::http::StatusCode::UNAUTHORIZED, "{lxm:?}");
                    assert_eq!(code, BAD_JWT_LEXICON_METHOD, "{lxm:?}");
                    assert_eq!(got, message, "{lxm:?}");
                }
                other => panic!("{lxm:?}: {other:?}"),
            }
        }
    }

    #[test]
    fn a_space_route_is_an_xrpc_method_in_a_space_namespace() {
        for path in [
            "/xrpc/com.atproto.space.getRecord",
            "/xrpc/com.atproto.simplespace.getSpace",
            "/xrpc/dev.happyview.space.listSpaces",
            "/xrpc/com.atproto.space.notARealMethod",
        ] {
            assert!(is_space_route(path), "{path}");
        }
    }

    #[test]
    fn the_credential_scheme_is_recognised_regardless_of_case() {
        use super::space_credential_token;
        for value in [
            "Atproto-Space-Credential tok",
            "atproto-space-credential tok",
            "ATPROTO-SPACE-CREDENTIAL tok",
        ] {
            assert_eq!(space_credential_token(value), Some("tok"), "{value}");
        }
        for value in [
            "Atproto-Space tok",
            "Bearer tok",
            "Atproto-Space-Credential",
            "Atproto-Space-Credential ",
            "Atproto-Space-Credentials tok",
        ] {
            assert_eq!(space_credential_token(value), None, "{value}");
        }
    }

    #[test]
    fn the_simplespace_scheme_is_told_apart_from_the_current_one() {
        use super::{legacy_space_credential_token, space_credential_token};
        for value in ["Atproto-Space tok", "atproto-space tok"] {
            assert_eq!(legacy_space_credential_token(value), Some("tok"), "{value}");
            assert_eq!(space_credential_token(value), None, "{value}");
        }
        for value in [
            "Atproto-Space-Credential tok",
            "Atproto-Space",
            "Bearer tok",
        ] {
            assert_eq!(legacy_space_credential_token(value), None, "{value}");
        }
    }

    #[test]
    fn other_paths_are_not_space_routes() {
        for path in [
            "/xrpc/com.example.nothing",
            "/xrpc/app.bsky.actor.getProfile",
            "/xrpc/dev.happyview.listApiClients",
            "/xrpc/com.atproto.spaces.getRecord",
            "/xrpc/com.example.com.atproto.space.getRecord",
            "/admin/lexicons/com.atproto.space.getRecord",
            "/com.atproto.space.getRecord",
            "/xrpc/",
            "",
        ] {
            assert!(!is_space_route(path), "{path}");
        }
    }
}
