use axum::extract::{FromRequest, OriginalUri, Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::AppState;
use crate::error::AppError;
use crate::event_log::{EventLog, Severity, log_event};

use super::client_auth;
use super::keys;
use super::sessions;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/dpop-keys", post(provision_dpop_key))
        .route("/sessions", post(register_session))
        .route("/sessions/{did}", get(get_session).delete(delete_session))
        .route("/sessions/{did}/devices", get(list_device_sessions))
        .route(
            "/sessions/{did}/devices/{session_id}",
            axum::routing::delete(delete_device_session),
        )
        .route("/clients/{id}/jwks.json", get(client_jwks))
        .route("/client-assertion", post(mint_client_assertion))
}

/// Public JWKS for an API client's authentication key.
///
/// Unauthenticated by necessity — the authorization server fetching this is a
/// stranger's PDS. It is public key material and reveals nothing: an unknown
/// or keyless client id returns an empty key set rather than a 404, so this
/// endpoint cannot be used to enumerate which client ids exist.
///
/// `Cache-Control` asks caches to keep it no longer than [`JWKS_MAX_AGE`],
/// well inside `client_keys::ROTATION_OVERLAP`, so a cache that honours it
/// has the staged key before it signs.
async fn client_jwks(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl axum::response::IntoResponse, AppError> {
    let keys = super::client_keys::load_keys(
        &state.db,
        state.db_backend,
        state.config.keyring().as_ref(),
        &id,
    )
    .await?;
    Ok((
        [(
            axum::http::header::CACHE_CONTROL,
            format!("public, max-age={JWKS_MAX_AGE}"),
        )],
        Json(super::client_keys::render_jwks(&keys)),
    ))
}

/// Seconds a key set may be cached for; see [`client_jwks`].
pub const JWKS_MAX_AGE: u64 = 600;

#[derive(Deserialize)]
struct ClientAssertionBody {
    issuer: String,
    /// Sign with this specific key rather than whichever is current.
    #[serde(default)]
    kid: Option<String>,
    /// Public-client authentication for the mint (see the handler): a public
    /// browser client signing in has no client secret and no session yet, so it
    /// proves it holds a live provision from this client by echoing the
    /// `provision_id` it just received from `/oauth/dpop-keys` together with the
    /// matching PKCE verifier. Both must be present to take that path.
    #[serde(default)]
    provision_id: Option<String>,
    #[serde(default)]
    pkce_verifier: Option<String>,
}

/// POST /oauth/client-assertion — mint a `private_key_jwt` assertion for the
/// calling client.
///
/// The app runs its own OAuth flow, so it needs one for PAR and one for the
/// token exchange. Authentication is the client's existing credentials, so
/// the blast radius is the client's own identity — which HappyView already
/// holds the key for.
async fn mint_client_assertion(
    State(state): State<AppState>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, AppError> {
    let request_path = original_request_path(&req);
    let headers = SessionAuthHeaders::from_request(&req);
    // Read before `Json::from_request` consumes `req`. Only the public path uses it.
    let origin = req
        .headers()
        .get("origin")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    let Json(body): Json<ClientAssertionBody> = Json::from_request(req, &state)
        .await
        .map_err(|e| AppError::BadRequest(format!("invalid client-assertion request: {e}")))?;

    // Three ways to authenticate a mint, resolving to the same client either way:
    //
    //   - a confidential client's `X-Client-Secret`, or an already-signed-in DPoP
    //     session (both handled by `authenticate_request_client`); and
    //   - ⚠ THE PUBLIC BROWSER PATH, added so a public client can be a *confidential
    //     atproto client* to a user's PDS. During initial sign-in it has no secret
    //     and no session, so neither branch above can carry it — that is the chicken
    //     and egg. It instead proves it holds a live provision from this client by
    //     echoing the `provision_id` from `/oauth/dpop-keys` and the matching PKCE
    //     verifier, checked exactly the way `register_session` checks it. The
    //     assertion only ever asserts the client's own identity — it grants no user
    //     access without a code, that PKCE, and a DPoP proof — so this does not widen
    //     the blast radius beyond the public-client trust `provision_dpop_key` already
    //     extends on `X-Client-Key` + `Origin`.
    let client = match (body.provision_id.as_deref(), body.pkce_verifier.as_deref()) {
        (Some(provision_id), Some(pkce_verifier)) => {
            let resolved = client_auth::authenticate_public(
                &state.db,
                state.db_backend,
                &headers.client_key,
                origin.as_deref(),
            )
            .await?;

            let encryption_key = &state
                .config
                .keyring()
                .ok_or_else(|| AppError::Internal("TOKEN_ENCRYPTION_KEY not configured".into()))?;

            let (_dpop_key_id, dpop_client_id, _private_jwk, _thumbprint, pkce_challenge) =
                keys::get_dpop_key(&state.db, state.db_backend, encryption_key, provision_id)
                    .await?;

            if dpop_client_id != resolved.id {
                return Err(AppError::Auth(
                    "provision_id does not belong to this client".into(),
                ));
            }

            let challenge = pkce_challenge.ok_or_else(|| {
                AppError::BadRequest("no PKCE challenge found for this provision".into())
            })?;

            if !client_auth::verify_pkce(&challenge, pkce_verifier) {
                return Err(AppError::Auth("PKCE verification failed".into()));
            }

            resolved
        }
        (Some(_), None) | (None, Some(_)) => {
            return Err(AppError::BadRequest(
                "provision_id and pkce_verifier must be sent together".into(),
            ));
        }
        (None, None) => {
            authenticate_request_client(&state, &headers, &request_path, "POST")
                .await?
                .resolved
        }
    };

    let keys = super::client_keys::load_keys(
        &state.db,
        state.db_backend,
        state.config.keyring().as_ref(),
        &client.id,
    )
    .await?;

    // A sign-in's PAR and its code exchange each need an assertion, and the
    // reference provider refuses an exchange signed by another key than the
    // PAR was. So a provision keeps the key its first assertion used, even
    // if a staged key took over in between, for as long as that key is held.
    let provision_kid = match body.provision_id.as_deref() {
        Some(provision_id) if body.kid.is_none() => {
            keys::provision_assertion_kid(&state.db, state.db_backend, provision_id)
                .await?
                .filter(|kid| keys_hold(&keys, kid))
        }
        _ => None,
    };
    let wanted_kid = body.kid.as_deref().or(provision_kid.as_deref());

    let key = super::client_keys::find_by_kid(&keys, wanted_kid).ok_or_else(|| {
        match body.kid.as_deref() {
            Some(kid) => AppError::BadRequest(format!(
                "no usable authentication key '{kid}' for this client; it may have been revoked, \
                 in which case any session established under it is gone and the app must run a \
                 fresh authorization rather than a refresh"
            )),
            None => AppError::BadRequest(
                "this client has no authentication key; provision one first".into(),
            ),
        }
    })?;

    let client_id_url =
        super::pds_write::lookup_client_id_url(&state.db, state.db_backend, &client.id).await?;

    // An app asking for an assertion is exactly the moment its
    // confidentiality matters, so this is one of the two on-demand call
    // sites for the probe (see `client_registry::refresh_client_confidentiality`).
    // A failure here (e.g. the app's metadata server is unreachable) must
    // never stop this client — which already holds a key — from getting its
    // assertion: the probe informs registration, it does not gate signing.
    if let Err(e) = state
        .oauth
        .refresh_client_confidentiality(&state, &client.id, &client_id_url)
        .await
    {
        tracing::warn!(
            client_id = %client.id,
            error = %e,
            "confidentiality re-probe failed; continuing to mint the assertion"
        );
    }

    let assertion =
        super::client_assertion::build(&key.private_jwk, &key.kid, &client_id_url, &body.issuer)?;

    if let Some(provision_id) = body.provision_id.as_deref() {
        keys::record_provision_assertion_kid(&state.db, state.db_backend, provision_id, &key.kid)
            .await?;
    }

    Ok(Json(serde_json::json!({
        "client_assertion": assertion,
        "client_assertion_type": super::client_assertion::CLIENT_ASSERTION_TYPE,
        "expires_in": super::client_assertion::ASSERTION_TTL_SECS,
        // Which key signed this. A caller that stores it alongside the session
        // can pass it back as `kid` when refreshing, and so keep signing with
        // the key the session was established under across a rotation.
        "kid": key.kid,
    })))
}

/// The request path exactly as the client sent it.
///
/// Two things make this different from `req.uri().path()`. This router is
/// nested under `/oauth`, so the handler's own URI has that prefix stripped;
/// and percent-encoding must survive, because a DPoP `htu` is whatever the
/// client signed, which is whatever it put on the wire. Rebuilding the path
/// from an already-decoded `Path` segment silently rejects any client that
/// encodes the DID — a mismatch the caller has no way to fix from their side.
fn original_request_path(req: &axum::extract::Request) -> String {
    req.extensions()
        .get::<OriginalUri>()
        .map(|uri| uri.path().to_string())
        .unwrap_or_else(|| req.uri().path().to_string())
}

/// Build the `htu` a DPoP proof is validated against.
fn dpop_htu(state: &AppState, host: &str, path: &str) -> String {
    let scheme = if state.config.public_url.starts_with("https") {
        "https"
    } else {
        "http"
    };
    format!("{}://{}{}", scheme, host, path)
}

// --- Request / response types ---

#[derive(Deserialize)]
struct ProvisionKeyBody {
    pkce_challenge: Option<String>,
}

#[derive(Serialize)]
struct ProvisionKeyResponse {
    provision_id: String,
    dpop_key: serde_json::Value,
    confidential: bool,
}

#[derive(Deserialize)]
struct RegisterSessionBody {
    provision_id: String,
    pkce_verifier: Option<String>,
    /// The kid of the client assertion that signed the token exchange, as
    /// `/oauth/client-assertion` returned it. Its refreshes must be signed
    /// with the same key. Optional: HappyView remembers it for assertions
    /// minted against this provision.
    #[serde(default)]
    signing_kid: Option<String>,
    did: String,
    access_token: String,
    refresh_token: Option<String>,
    expires_at: Option<String>,
    scopes: String,
    /// Accepted for older clients and ignored: the session is stored with the
    /// PDS resolved from the DID document, which verification reached.
    #[serde(default, rename = "pds_url")]
    _pds_url: Option<String>,
    issuer: Option<String>,
    /// A key proof (`hv-key-proof+jwt`, `lxm` "happyview.oauth.registerSession",
    /// `dpop_jkt` the provisioned key's thumbprint) pinning a key the client
    /// holds to this sign-in. Caller assertions for the sign-in can then name
    /// that key, and only that key (`auth::caller_assertion`).
    #[serde(default)]
    ticket_key_proof: Option<String>,
}

#[derive(Serialize)]
struct RegisterSessionResponse {
    session_id: String,
    did: String,
    scopes: Vec<String>,
    /// `pinned` or `refused`, when the registration carried a
    /// `ticket_key_proof`.
    #[serde(skip_serializing_if = "Option::is_none")]
    ticket_pin: Option<&'static str>,
}

#[derive(Serialize)]
struct GetSessionResponse {
    did: String,
    scopes: Vec<String>,
}

#[derive(Serialize)]
struct DeviceSessionInfo {
    id: String,
    dpop_key_id: String,
    scopes: Vec<String>,
    #[serde(serialize_with = "crate::db::serialize_timestamp")]
    created_at: String,
    #[serde(serialize_with = "crate::db::serialize_timestamp")]
    updated_at: String,
}

// --- Handlers ---

/// POST /oauth/dpop-keys — provision a new DPoP keypair.
///
/// Client credentials come from `X-Client-Key` and `X-Client-Secret` headers.
async fn provision_dpop_key(
    State(state): State<AppState>,
    req: axum::extract::Request,
) -> Result<(StatusCode, Json<ProvisionKeyResponse>), AppError> {
    let client_key = req
        .headers()
        .get("x-client-key")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| AppError::Auth("X-Client-Key header required".into()))?
        .to_string();

    let client_secret = req
        .headers()
        .get("x-client-secret")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    let origin = req
        .headers()
        .get("origin")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    let body: ProvisionKeyBody = Json::<ProvisionKeyBody>::from_request(req, &state)
        .await
        .map_err(|e| AppError::BadRequest(format!("invalid request body: {e}")))?
        .0;

    let encryption_key = state
        .config
        .token_encryption_key
        .as_ref()
        .ok_or_else(|| AppError::Internal("TOKEN_ENCRYPTION_KEY not configured".into()))?;

    // Authenticate the client
    let client = if let Some(ref secret) = client_secret {
        client_auth::authenticate_confidential(&state.db, state.db_backend, &client_key, secret)
            .await?
    } else {
        // Public client — must provide PKCE challenge
        if body.pkce_challenge.is_none() {
            return Err(AppError::BadRequest(
                "public clients must provide pkce_challenge".into(),
            ));
        }
        client_auth::authenticate_public(
            &state.db,
            state.db_backend,
            &client_key,
            origin.as_deref(),
        )
        .await?
    };

    // Generate keypair
    let keypair = keys::generate_dpop_keypair()?;
    let id = Uuid::new_v4().to_string();
    let provision_id = format!("hvp_{}", hex::encode(rand::random::<[u8; 16]>()));

    // Store encrypted key
    keys::store_dpop_key(
        &state.db,
        state.db_backend,
        encryption_key,
        &id,
        &provision_id,
        &client.id,
        &keypair,
        body.pkce_challenge.as_deref(),
    )
    .await?;

    let confidential =
        match super::pds_write::lookup_client_id_url(&state.db, state.db_backend, &client.id).await
        {
            Ok(client_id_url) => state
                .oauth
                .refresh_client_confidentiality(&state, &client.id, &client_id_url)
                .await
                .unwrap_or_else(|e| {
                    tracing::warn!(
                        client_id = %client.id,
                        error = %e,
                        "confidentiality probe failed at provision; using the registered verdict"
                    );
                    state.oauth.is_confidential(&client_id_url)
                }),
            Err(e) => {
                tracing::warn!(
                    client_id = %client.id,
                    error = %e,
                    "could not resolve client_id_url at provision; treating as public"
                );
                false
            }
        };

    log_event(
        &state.db,
        EventLog {
            event_type: "dpop_key.provisioned".to_string(),
            severity: Severity::Info,
            actor_did: None,
            subject: Some(provision_id.clone()),
            detail: serde_json::json!({
                "client_key": client.client_key,
                "thumbprint": keypair.thumbprint,
                "confidential": confidential,
            }),
        },
        state.db_backend,
    )
    .await;

    Ok((
        StatusCode::CREATED,
        Json(ProvisionKeyResponse {
            provision_id,
            dpop_key: keypair.private_jwk,
            confidential,
        }),
    ))
}

/// Refuse a registration whose scopes go beyond what the session's
/// authorization server granted. The grant is read from a refresh HappyView
/// makes itself, at the issuer the user's PDS names (see
/// [`super::pds_write::verified_granted_scope`]): the scope in the app's own
/// token response is relayed by the app, so it cannot vouch for itself. The
/// refresh rotates the tokens the app handed over; from here HappyView holds
/// the session's only live ones.
#[allow(clippy::too_many_arguments)]
async fn check_registered_scopes_against_grant(
    state: &AppState,
    encryption_key: &crate::plugin::encryption::Keyring,
    api_client_id: &str,
    did: &str,
    dpop_key_id: &str,
    registered: &str,
    pds_url: &str,
    require_space_consent: bool,
) -> Result<String, AppError> {
    let granted = super::pds_write::verified_granted_scope(
        &state.http,
        &state.db,
        state.db_backend,
        encryption_key,
        &state.oauth,
        &state.config.plc_url,
        api_client_id,
        did,
        dpop_key_id,
    )
    .await?;
    let mut missing =
        client_auth::scopes_beyond_grant(registered, &granted, did, &state.lexicons).await;
    // A PDS that doesn't support spaces can't grant `space:`. For the spaces
    // HappyView holds for such a user, a session may still register the
    // `space:` scopes its client declares, used only on the polyfill path
    // (`spaces::polyfill_consent`), when the user consented to it.
    let is_space = |s: &String| happyview_scopes::SpacePermission::parse(s).is_some();
    if missing.iter().any(is_space) {
        use crate::spaces::polyfill_consent as consent;
        // Registration asks the PDS now, as the user if it has to, and the
        // answer serves the session's requests from then on. Only a
        // conclusive "no spaces" opens the path.
        let session = consent::ProbeSession {
            did: did.to_string(),
            api_client_id: api_client_id.to_string(),
            dpop_key_id: dpop_key_id.to_string(),
        };
        let verdict = consent::refresh_verdict(state, pds_url, Some(&session)).await;
        if verdict == consent::Verdict::Absent {
            let consented = !require_space_consent
                || match consent::instance_did(state).await {
                    Some(did) => consent::grants_polyfill(&granted, &did),
                    None => false,
                };
            if !consented {
                return Err(consent::consent_needed(state).await);
            }
            missing.retain(|s| !is_space(s));
        }
    }
    if missing.is_empty() {
        return Ok(granted);
    }
    Err(AppError::BadRequest(format!(
        "the authorization server did not grant these scopes: {}. Register the session with \
         the scope the authorization server granted.",
        missing.join(" ")
    )))
}

/// POST /oauth/sessions — register a token set after OAuth callback.
///
/// Client credentials come from `X-Client-Key` and `X-Client-Secret` headers.
async fn register_session(
    State(state): State<AppState>,
    req: axum::extract::Request,
) -> Result<(StatusCode, Json<RegisterSessionResponse>), AppError> {
    let client_key = req
        .headers()
        .get("x-client-key")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| AppError::Auth("X-Client-Key header required".into()))?
        .to_string();

    let client_secret = req
        .headers()
        .get("x-client-secret")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    let body: RegisterSessionBody = Json::<RegisterSessionBody>::from_request(req, &state)
        .await
        .map_err(|e| AppError::BadRequest(format!("invalid request body: {e}")))?
        .0;

    let encryption_key = &state
        .config
        .keyring()
        .ok_or_else(|| AppError::Internal("TOKEN_ENCRYPTION_KEY not configured".into()))?;

    // Look up the DPoP key by provision_id
    let (dpop_key_id, dpop_client_id, private_jwk, dpop_thumbprint, pkce_challenge) =
        keys::get_dpop_key(
            &state.db,
            state.db_backend,
            encryption_key,
            &body.provision_id,
        )
        .await?;

    // Authenticate the client and verify it matches the key's client
    let client = if let Some(ref secret) = client_secret {
        client_auth::authenticate_confidential(&state.db, state.db_backend, &client_key, secret)
            .await?
    } else {
        // Public client — verify PKCE
        let verifier = body.pkce_verifier.as_deref().ok_or_else(|| {
            AppError::BadRequest("public clients must provide pkce_verifier".into())
        })?;

        let challenge = pkce_challenge.as_deref().ok_or_else(|| {
            AppError::BadRequest("no PKCE challenge found for this provision".into())
        })?;

        if !client_auth::verify_pkce(challenge, verifier) {
            return Err(AppError::Auth("PKCE verification failed".into()));
        }

        client_auth::resolve_client_by_key(&state.db, state.db_backend, &client_key).await?
    };

    // Verify client_key matches the key's owning client
    if client.id != dpop_client_id {
        return Err(AppError::Auth(
            "provision_id does not belong to this client".into(),
        ));
    }

    // Validate scopes
    if let Err(e) =
        client_auth::validate_scopes(&body.scopes, &client.scopes, &body.did, &state.lexicons).await
    {
        tracing::warn!(
            client_key = %client_key,
            did = %body.did,
            token_scopes = %body.scopes,
            client_scopes = %client.scopes,
            "session registration scope validation failed"
        );
        return Err(e);
    }

    // Anything beyond `atproto` is checked against what the authorization
    // server granted, which HappyView learns from a refresh of its own. With
    // no refresh token there is nothing to ask it with.
    let needs_grant = happyview_scopes::parse_scope_list(&body.scopes)
        .iter()
        .any(|scope| scope != "atproto");
    if needs_grant && body.refresh_token.is_none() {
        return Err(AppError::BadRequest(
            "a session registered without a refresh token may hold only the 'atproto' scope: \
             HappyView confirms any other scope with the authorization server by refreshing \
             the session's token"
                .into(),
        ));
    }

    // Verify the access token actually belongs to the claimed DID. The `did` in
    // the request body is client-supplied and untrusted; without this check any
    // holder of a provisioned DPoP key could register a session for an arbitrary
    // victim DID and be authenticated as them on every DPoP-accepting route.
    let (verified_did, pds_url) = super::pds_write::verify_access_token_did(
        &state.http,
        &state.config.plc_url,
        &private_jwk,
        &body.did,
        &body.access_token,
    )
    .await?;

    if verified_did != body.did {
        tracing::warn!(
            client_key = %client_key,
            claimed_did = %body.did,
            verified_did = %verified_did,
            "session registration rejected: access token does not belong to claimed DID"
        );
        return Err(AppError::Auth(
            "access token does not belong to the claimed DID".into(),
        ));
    }

    // The issuer is the app's word too, and a refresh and a revocation later
    // send this session's tokens to it. Checked once here, against the PDS
    // verification reached, so every later path holds a verified one.
    if let Some(issuer) = body.issuer.as_deref() {
        super::pds_write::verify_issuer_of(&state.http, &pds_url, issuer).await?;
    }

    // Pin the session to the key that signed its token exchange, not the one
    // current now: a staged key may have taken over in between, and a
    // refresh signed by another key than the session's destroys it.
    let client_keys = super::client_keys::load_keys(
        &state.db,
        state.db_backend,
        state.config.keyring().as_ref(),
        &client.id,
    )
    .await?;
    let provision_kid =
        keys::provision_assertion_kid(&state.db, state.db_backend, &body.provision_id).await?;
    let signing_kid = body
        .signing_kid
        .clone()
        .or(provision_kid)
        .filter(|kid| keys_hold(&client_keys, kid))
        .or_else(|| {
            client_keys
                .iter()
                .find(|k| k.status == super::client_keys::KeyStatus::Current)
                .map(|k| k.kid.clone())
        });

    // A pin never blocks a sign-in: a proof that doesn't verify, or that
    // names a different key than one already pinned, leaves the session
    // unpinned, and the response says so. Registration is the only place a
    // pin is ever written.
    let ticket_pin = match body.ticket_key_proof.as_deref() {
        None => None,
        Some(proof) => {
            let verified = crate::auth::caller_assertion::verify_key_proof(
                proof,
                &crate::auth::caller_assertion::issuer(&state),
                crate::auth::caller_assertion::SESSION_PIN_LXM,
                &dpop_thumbprint,
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0),
            );
            let pinned = match verified {
                Ok(jkt) => keys::pin_ticket_key(&state.db, state.db_backend, &dpop_key_id, &jkt)
                    .await
                    .map_err(|e| e.to_string()),
                Err(e) => Err(e.to_string()),
            };
            Some(match pinned {
                Ok(()) => "pinned",
                Err(reason) => {
                    tracing::warn!(did = %body.did, reason, "registered a session without its ticket key pin");
                    "refused"
                }
            })
        }
    };

    // Store the session
    let session_id = Uuid::new_v4().to_string();
    sessions::store_dpop_session(
        &state.db,
        state.db_backend,
        encryption_key.current(),
        &session_id,
        &client.id,
        &dpop_key_id,
        &body.did,
        &body.access_token,
        body.refresh_token.as_deref(),
        body.expires_at.as_deref(),
        // Held at `atproto` until the grant below covers the rest.
        if needs_grant { "atproto" } else { &body.scopes },
        Some(pds_url.as_str()),
        body.issuer.as_deref(),
        signing_kid.as_deref(),
    )
    .await?;

    // Checked above: the PDS was resolved from the DID document, and the
    // issuer, when given, was verified against it.
    sessions::mark_verified(
        &state.db,
        state.db_backend,
        &client.id,
        &body.did,
        &dpop_key_id,
        &pds_url,
    )
    .await?;

    if let Err(e) = sessions::repin_dpop_session_signing_kid(
        &state.db,
        state.db_backend,
        &client.id,
        &dpop_key_id,
        &body.did,
        signing_kid.as_deref(),
    )
    .await
    {
        tracing::error!(
            api_client_id = %client.id,
            did = %body.did,
            error = %e,
            "failed to re-pin DPoP session signing_kid after registration"
        );
    }

    if needs_grant {
        let checked = check_registered_scopes_against_grant(
            &state,
            encryption_key,
            &client.id,
            &body.did,
            &dpop_key_id,
            &body.scopes,
            &pds_url,
            client.require_space_consent,
        )
        .await;
        let widened = match &checked {
            Ok(granted) => {
                sessions::set_dpop_session_scopes(
                    &state.db,
                    state.db_backend,
                    &client.id,
                    &body.did,
                    &dpop_key_id,
                    &body.scopes,
                    granted,
                )
                .await
            }
            Err(_) => Ok(false),
        };
        // A refused check removes the session it held at `atproto`. A lost race
        // leaves the row alone: it is the other registration's now.
        let (refusal, remove) = match (checked, widened) {
            (Err(e), _) => (Some(e), true),
            (Ok(_), Err(e)) => (Some(e), false),
            (Ok(_), Ok(false)) => (
                Some(AppError::Conflict(
                    "the session was registered again while its scopes were being checked; \
                     register it again"
                        .into(),
                )),
                false,
            ),
            (Ok(_), Ok(true)) => (None, false),
        };
        if let Some(e) = refusal {
            tracing::warn!(
                client_key = %client_key,
                did = %body.did,
                registered_scopes = %body.scopes,
                error = %e,
                "session registration refused: scopes not confirmed by the authorization server"
            );
            if remove
                && let Err(del) = sessions::delete_dpop_session(
                    &state.db,
                    state.db_backend,
                    &client.id,
                    &body.did,
                    &dpop_key_id,
                )
                .await
            {
                tracing::error!(error = %del, "failed to remove a refused session registration");
            }
            return Err(e);
        }
    }

    // ⚠ A SESSION WITH NO REFRESH TOKEN CANNOT OUTLIVE ITS ACCESS TOKEN, AND IT
    // USED TO REGISTER IN COMPLETE SILENCE. Everything works until the access
    // token expires; from then on every PDS write fails in `pds_write.rs` with
    // "token expired and no refresh_token available" — hours later, surfacing
    // out of Lua, with nothing tying it back to the registration that doomed it.
    // The client cannot see it either: browsers persist only the access token,
    // so `restore()` keeps reporting a healthy signed-in user. Observed live as
    // a player who looked logged in and could not write anything.
    //
    // Still accepted rather than rejected: an access-token-only session is
    // genuinely usable until it expires, and refusing it would turn a
    // degraded login into no login at all for any authorization server that
    // does not issue refresh tokens. It only has to stop being invisible.
    let refreshable = body.refresh_token.is_some();
    if !refreshable {
        tracing::warn!(
            client_key = %client_key,
            did = %body.did,
            "registered a DPoP session with no refresh token; it will stop working when the access token expires"
        );
    }

    log_event(
        &state.db,
        EventLog {
            event_type: "dpop_session.created".to_string(),
            severity: if refreshable {
                Severity::Info
            } else {
                Severity::Warn
            },
            actor_did: Some(body.did.clone()),
            subject: Some(client.client_key.clone()),
            detail: serde_json::json!({
                "scopes": body.scopes,
                "refreshable": refreshable,
            }),
        },
        state.db_backend,
    )
    .await;

    // A session whose grant covers a space this user's repo is still held
    // here in may move it to their PDS.
    crate::spaces::migration_trigger::on_registered(
        &state,
        crate::spaces::migration_trigger::ApiSession {
            api_client_id: client.id.clone(),
            did: body.did.clone(),
            dpop_key_id: dpop_key_id.clone(),
        },
    );

    let scopes: Vec<String> = body.scopes.split_whitespace().map(String::from).collect();

    Ok((
        StatusCode::CREATED,
        Json(RegisterSessionResponse {
            session_id,
            did: body.did,
            scopes,
            ticket_pin,
        }),
    ))
}

/// GET /oauth/sessions/:did — retrieve session info (scopes).
///
/// Same auth as DELETE: `X-Client-Key` + `X-Client-Secret` looks the session up
/// by (client, user); otherwise `X-Client-Key` + `Authorization: DPoP <token>` +
/// a `DPoP` proof identifies the specific device session.
async fn get_session(
    State(state): State<AppState>,
    Path(did): Path<String>,
    req: axum::extract::Request,
) -> Result<Json<GetSessionResponse>, AppError> {
    let request_path = original_request_path(&req);
    let headers = SessionAuthHeaders::from_request(&req);

    let encryption_key = &state
        .config
        .keyring()
        .ok_or_else(|| AppError::Internal("TOKEN_ENCRYPTION_KEY not configured".into()))?;

    let authenticated = authenticate_request_client(&state, &headers, &request_path, "GET").await?;

    let session = match authenticated.dpop_key_id {
        // Confidential clients: look up by (client, user) — no DPoP proof needed
        None => {
            sessions::get_dpop_session_for_user(
                &state.db,
                state.db_backend,
                encryption_key,
                &authenticated.resolved.id,
                &did,
            )
            .await?
        }
        Some(dpop_key_id) => {
            sessions::get_dpop_session_by_key_id(
                &state.db,
                state.db_backend,
                encryption_key,
                &authenticated.resolved.id,
                &dpop_key_id,
            )
            .await?
        }
    };

    let scopes: Vec<String> = session
        .scopes
        .split_whitespace()
        .map(String::from)
        .collect();

    Ok(Json(GetSessionResponse { did, scopes }))
}

/// Revoke sessions at the user's authorization server, then report nothing.
async fn revoke_sessions_best_effort(
    state: &AppState,
    api_client_id: &str,
    did: &str,
    dpop_key_ids: &[String],
) {
    let Some(encryption_key) = &state.config.keyring() else {
        return;
    };

    for dpop_key_id in dpop_key_ids {
        if let Err(e) = crate::oauth::pds_write::revoke_dpop_session_at_as(
            &state.http,
            &state.db,
            state.db_backend,
            encryption_key,
            &state.oauth,
            &state.config.plc_url,
            api_client_id,
            did,
            dpop_key_id,
        )
        .await
        {
            tracing::warn!(
                %e,
                user_did = %did,
                %api_client_id,
                "failed to revoke session at authorization server; deleting locally anyway"
            );
        }
    }
}

/// DELETE /oauth/sessions/:did — logout / revoke a session.
///
/// With `X-Client-Secret`, every session for this user+client is revoked.
/// Otherwise the caller authenticates with `X-Client-Key` + `Authorization:
/// DPoP <token>` + a `DPoP` proof, and only that device's session is revoked.
///
/// DPoP auth is accepted regardless of `client_type`, matching what `/xrpc/*`
/// already accepts. Requiring the client secret here — but not for the calls
/// the same credentials make everywhere else — meant a confidential client
/// using DPoP could never log out: the 401 left the session in local storage,
/// the next restore signed the user back in, and the next logout failed the
/// same way. The DPoP proof is possession of the session key, which is the
/// same thing that authorises using the session; revoking it is strictly less
/// dangerous than continuing to use it.
async fn delete_session(
    State(state): State<AppState>,
    Path(did): Path<String>,
    req: axum::extract::Request,
) -> Result<StatusCode, AppError> {
    let request_path = original_request_path(&req);
    let headers = SessionAuthHeaders::from_request(&req);

    let authenticated =
        authenticate_request_client(&state, &headers, &request_path, "DELETE").await?;
    let client = authenticated.resolved;

    match authenticated.dpop_key_id {
        // Confidential clients: delete all sessions for this user+client
        None => {
            let key_ids =
                sessions::dpop_key_ids_for_user(&state.db, state.db_backend, &client.id, &did)
                    .await
                    .unwrap_or_default();
            revoke_sessions_best_effort(&state, &client.id, &did, &key_ids).await;
            sessions::delete_all_dpop_sessions(&state.db, state.db_backend, &client.id, &did)
                .await?;
        }
        Some(dpop_key_id) => {
            revoke_sessions_best_effort(
                &state,
                &client.id,
                &did,
                std::slice::from_ref(&dpop_key_id),
            )
            .await;
            sessions::delete_dpop_session(
                &state.db,
                state.db_backend,
                &client.id,
                &did,
                &dpop_key_id,
            )
            .await?;
        }
    }

    log_event(
        &state.db,
        EventLog {
            event_type: "dpop_session.deleted".to_string(),
            severity: Severity::Info,
            actor_did: Some(did),
            subject: Some(client.client_key),
            detail: serde_json::json!({}),
        },
        state.db_backend,
    )
    .await;

    Ok(StatusCode::NO_CONTENT)
}

/// Extracted headers for session endpoint authentication.
struct SessionAuthHeaders {
    client_key: String,
    client_secret: Option<String>,
    auth_header: Option<String>,
    dpop_proof: Option<String>,
    host: String,
}

impl SessionAuthHeaders {
    fn from_request(req: &axum::extract::Request) -> Self {
        Self {
            client_key: req
                .headers()
                .get("x-client-key")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string(),
            client_secret: req
                .headers()
                .get("x-client-secret")
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string()),
            auth_header: req
                .headers()
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string()),
            dpop_proof: req
                .headers()
                .get("dpop")
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string()),
            host: req
                .headers()
                .get("host")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("localhost")
                .to_string(),
        }
    }
}

/// GET /oauth/sessions/:did/devices — list all device sessions for a user.
async fn list_device_sessions(
    State(state): State<AppState>,
    Path(did): Path<String>,
    req: axum::extract::Request,
) -> Result<Json<Vec<DeviceSessionInfo>>, AppError> {
    let request_path = original_request_path(&req);
    let headers = SessionAuthHeaders::from_request(&req);
    let client = authenticate_request_client(&state, &headers, &request_path, "GET")
        .await?
        .resolved;

    let sessions =
        sessions::list_dpop_sessions(&state.db, state.db_backend, &client.id, &did).await?;

    let result: Vec<DeviceSessionInfo> = sessions
        .into_iter()
        .map(|s| DeviceSessionInfo {
            id: s.id,
            dpop_key_id: s.dpop_key_id,
            scopes: s.scopes.split_whitespace().map(String::from).collect(),
            created_at: s.created_at,
            updated_at: s.updated_at,
        })
        .collect();

    Ok(Json(result))
}

/// DELETE /oauth/sessions/:did/devices/:session_id — revoke a specific device session.
async fn delete_device_session(
    State(state): State<AppState>,
    Path((did, session_id)): Path<(String, String)>,
    req: axum::extract::Request,
) -> Result<StatusCode, AppError> {
    let request_path = original_request_path(&req);
    let headers = SessionAuthHeaders::from_request(&req);
    let client = authenticate_request_client(&state, &headers, &request_path, "DELETE")
        .await?
        .resolved;

    if let Ok(Some(dpop_key_id)) = sessions::dpop_key_id_for_session(
        &state.db,
        state.db_backend,
        &session_id,
        &client.id,
        &did,
    )
    .await
    {
        revoke_sessions_best_effort(&state, &client.id, &did, std::slice::from_ref(&dpop_key_id))
            .await;
    }

    sessions::delete_dpop_session_by_id(&state.db, state.db_backend, &session_id, &client.id, &did)
        .await?;

    log_event(
        &state.db,
        EventLog {
            event_type: "dpop_session.device_deleted".to_string(),
            severity: Severity::Info,
            actor_did: Some(did),
            subject: Some(client.client_key),
            detail: serde_json::json!({ "session_id": session_id }),
        },
        state.db_backend,
    )
    .await;

    Ok(StatusCode::NO_CONTENT)
}

/// The client an OAuth-surface request authenticated as, plus — when
/// authentication went through a DPoP-bound session rather than a client
/// secret — the id of the specific device session it authenticated.
struct AuthenticatedClient {
    resolved: client_auth::ResolvedClient,
    /// `Some` only on the DPoP branch. Endpoints scoped to one device
    /// (`get_session`, `delete_session`) need it; endpoints that act on the
    /// client as a whole (`list_device_sessions`, `delete_device_session`,
    /// `mint_client_assertion`) ignore it.
    dpop_key_id: Option<String>,
}

/// Authenticate an OAuth-surface request as its calling API client: either a
/// confidential client's `X-Client-Key`/`X-Client-Secret`, or a public
/// client's `X-Client-Key` plus proof of an active DPoP-bound session
/// (`Authorization: DPoP <token>` + a `DPoP` proof covering this request).
///
/// Shared by every endpoint that authenticates the *client itself* this way —
/// as opposed to `provision_dpop_key`/`register_session`, which authenticate
/// a client that does not yet have a session, via PKCE, and stay separate
/// because their public-client verification differs at each call site.
async fn authenticate_request_client(
    state: &AppState,
    headers: &SessionAuthHeaders,
    request_path: &str,
    method: &str,
) -> Result<AuthenticatedClient, AppError> {
    if headers.client_key.is_empty() {
        return Err(AppError::Auth("X-Client-Key header required".into()));
    }

    if let Some(ref secret) = headers.client_secret {
        let resolved = client_auth::authenticate_confidential(
            &state.db,
            state.db_backend,
            &headers.client_key,
            secret,
        )
        .await?;
        return Ok(AuthenticatedClient {
            resolved,
            dpop_key_id: None,
        });
    }

    let resolved =
        client_auth::resolve_client_by_key(&state.db, state.db_backend, &headers.client_key)
            .await?;

    let auth_header = headers
        .auth_header
        .as_deref()
        .ok_or_else(|| AppError::Auth("DPoP auth requires Authorization: DPoP <token>".into()))?;
    let access_token = auth_header
        .strip_prefix("DPoP ")
        .ok_or_else(|| AppError::Auth("DPoP auth requires the DPoP authorization scheme".into()))?;
    let dpop_proof = headers
        .dpop_proof
        .as_deref()
        .ok_or_else(|| AppError::Auth("DPoP auth requires a DPoP proof header".into()))?;

    let thumbprint = crate::oauth::dpop_proof::extract_proof_thumbprint(dpop_proof)?;
    let dpop_key_id =
        keys::get_dpop_key_id_by_thumbprint(&state.db, state.db_backend, &resolved.id, &thumbprint)
            .await?;

    let request_url = dpop_htu(state, &headers.host, request_path);

    crate::oauth::dpop_proof::validate_dpop_proof(
        dpop_proof,
        method,
        &request_url,
        access_token,
        &thumbprint,
    )?;

    Ok(AuthenticatedClient {
        resolved,
        dpop_key_id: Some(dpop_key_id),
    })
}

/// Whether `kid` is one of the client's published keys: a session can only
/// be pinned to, and an assertion only signed with, a key that is.
fn keys_hold(keys: &[super::client_keys::ClientKey], kid: &str) -> bool {
    keys.iter().any(|k| k.kid == kid)
}
