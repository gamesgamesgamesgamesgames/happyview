//! A space's creator taking control of its DID themselves.
//!
//! Where the operator sets `space_handoff.rotation_keys` to `owner`, a
//! space's creator can see its DID's rotation keys and add a key of their own
//! ahead of HappyView's, through an app, with two XRPC methods:
//!
//! - `dev.happyview.space.getIdentity`: the DID's state, as admins see it.
//! - `dev.happyview.space.addRotationKey`: add a key. Two things are needed
//!   on top of being the creator:
//!   1. the app's session for them must hold the dedicated scope
//!      `rpc:dev.happyview.space.addRotationKey`, both as registered and as
//!      its authorization server granted it, and that grant must have been
//!      registered in the last [`GRANT_MAX_AGE_SECS`]: a sign-in made for
//!      this, with `prompt=login`, not a session left open;
//!   2. a proof that they hold the key: a compact JWS signed with it, whose
//!      claims name them, the space's DID, this method and the key, and
//!      which expires within [`PROOF_MAX_AGE_SECS`].
//!
//! The operation itself goes through [`crate::spaces::identity`], under the
//! same per-DID limits and audit as an admin's.

use axum::Json;
use axum::extract::{Query, State};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;

use crate::AppState;
use crate::admin::space_identity::{Mode, ROTATION_KEYS_SETTING, mode};
use crate::auth::middleware::{Claims, XrpcClaims};
use crate::error::AppError;
use crate::spaces::identity::{self, Confirmations, Edit, IdentityView, Summary};
use crate::spaces::types::Space;

pub const GET_IDENTITY: &str = "dev.happyview.space.getIdentity";
pub const ADD_ROTATION_KEY: &str = "dev.happyview.space.addRotationKey";

/// How recently the session's grant must have been registered.
pub const GRANT_MAX_AGE_SECS: i64 = 5 * 60;

/// The longest a proof may live, from its `iat` to its `exp`.
pub const PROOF_MAX_AGE_SECS: i64 = 5 * 60;

/// Leeway for clocks that disagree a little.
const CLOCK_SKEW_SECS: i64 = 30;

fn forbidden(message: &str) -> AppError {
    AppError::Forbidden(message.into())
}

/// The caller, who must be `space`'s creator, acting where the operator
/// lets owners act.
async fn owner_of(
    state: &AppState,
    claims: &XrpcClaims,
    space_ref: &str,
) -> Result<(Claims, Space), AppError> {
    if mode(state, ROTATION_KEYS_SETTING).await < Mode::Owner {
        return Err(forbidden(
            "this instance's operator doesn't let owners manage their space's identity",
        ));
    }
    let caller = claims
        .identity
        .clone()
        .ok_or_else(|| AppError::Auth("sign in to manage your space's identity".into()))?;
    let space = crate::spaces::service::resolve_space(state, space_ref).await?;
    if space.creator_did != caller.did() {
        return Err(forbidden(
            "only the space's creator can manage its identity",
        ));
    }
    Ok((caller, space))
}

#[derive(Deserialize)]
pub(crate) struct GetIdentityParams {
    space: String,
}

/// `dev.happyview.space.getIdentity`
pub(crate) async fn get_identity(
    State(state): State<AppState>,
    claims: XrpcClaims,
    Query(params): Query<GetIdentityParams>,
) -> Result<Json<IdentityView>, AppError> {
    let (_, space) = owner_of(&state, &claims, &params.space).await?;
    Ok(Json(identity::view(&state, &space.did).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AddRotationKeyInput {
    space: String,
    key: String,
    position: Option<usize>,
    proof: String,
}

/// `dev.happyview.space.addRotationKey`
pub(crate) async fn add_rotation_key(
    State(state): State<AppState>,
    claims: XrpcClaims,
    Json(input): Json<AddRotationKeyInput>,
) -> Result<Json<Summary>, AppError> {
    let (caller, space) = owner_of(&state, &claims, &input.space).await?;
    let key = input.key.trim();
    verify_proof(&input.proof, caller.did(), &space.did, key, now())?;
    require_fresh_grant(&state, &caller).await?;
    let edit = Edit::AddRotationKey {
        key: key.to_string(),
        position: input.position,
    };
    let prepared = identity::prepare(&state, &space.did, &edit, Confirmations::default()).await?;
    identity::check_limit(&state, &space.did).await?;
    Ok(Json(
        identity::commit(&state, caller.did(), prepared).await?,
    ))
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// Whether one of `scopes` is the dedicated `rpc:` permission for
/// [`ADD_ROTATION_KEY`], naming the method itself (not `*`) for any audience
/// or this instance. A blanket `transition:generic` doesn't count.
fn holds_dedicated_scope(scopes: &str, instance_did: &str) -> bool {
    happyview_scopes::parse_scope_list(scopes)
        .iter()
        .filter_map(|s| happyview_scopes::RpcPermission::parse(s))
        .any(|p| {
            // An audience's `#` travels percent-encoded in a scope string.
            let aud = urlencoding::decode(&p.aud)
                .map(|a| a.into_owned())
                .unwrap_or_else(|_| p.aud.clone());
            p.lxm.iter().any(|l| l == ADD_ROTATION_KEY)
                && (aud == "*"
                    || aud == instance_did
                    || aud.starts_with(&format!("{instance_did}#")))
        })
}

/// The caller's app session holds the dedicated scope, as registered and as
/// granted, from a grant registered in the last [`GRANT_MAX_AGE_SECS`].
async fn require_fresh_grant(state: &AppState, caller: &Claims) -> Result<(), AppError> {
    let (Some(client_key), Some(dpop_key_id)) = (caller.client_key(), caller.dpop_key_id()) else {
        return Err(forbidden(
            "adding a rotation key needs an app session granted for it",
        ));
    };
    let api_client_id = crate::repo::session::get_dpop_client_id(state, client_key).await?;
    let registered = crate::oauth::sessions::get_dpop_session_scopes(
        &state.db,
        state.db_backend,
        &api_client_id,
        dpop_key_id,
    )
    .await?
    .ok_or_else(|| forbidden("no session is registered for this app"))?;
    let instance_did = crate::auth::service_auth::instance_did(
        &state.db,
        state.db_backend,
        &state.config.public_url,
    )
    .await?;
    let missing_scope = || {
        forbidden(&format!(
            "the app's session needs the scope rpc:{ADD_ROTATION_KEY}"
        ))
    };
    if !holds_dedicated_scope(&registered, &instance_did) {
        return Err(missing_scope());
    }
    let granted_at = crate::oauth::sessions::get_dpop_session_granted_at(
        &state.db,
        state.db_backend,
        &api_client_id,
        dpop_key_id,
    )
    .await?
    .and_then(|at| chrono::DateTime::parse_from_rfc3339(&at).ok())
    .map(|at| at.timestamp());
    match granted_at {
        Some(at) if now() - at <= GRANT_MAX_AGE_SECS => {}
        _ => {
            return Err(AppError::XrpcError {
                status: axum::http::StatusCode::UNAUTHORIZED,
                code: "ReauthRequired",
                message: format!(
                    "sign in again, granting rpc:{ADD_ROTATION_KEY}, to confirm this action"
                ),
            });
        }
    }
    let encryption_key = state
        .config
        .keyring()
        .ok_or_else(|| AppError::Internal("TOKEN_ENCRYPTION_KEY not configured".into()))?;
    let granted = crate::oauth::pds_write::verified_granted_scope(
        &state.http,
        &state.db,
        state.db_backend,
        &encryption_key,
        &state.oauth,
        &state.config.plc_url,
        &api_client_id,
        caller.did(),
        dpop_key_id,
    )
    .await
    .map_err(|_| {
        forbidden(
            "HappyView couldn't confirm this session's grant with its authorization server; sign in again",
        )
    })?;
    if !holds_dedicated_scope(&granted, &instance_did) {
        return Err(missing_scope());
    }
    Ok(())
}

/// The algorithm and public key of a P-256 or secp256k1 did:key.
fn did_key_public(key: &str) -> Option<(&'static str, Vec<u8>)> {
    let multibase = key.strip_prefix("did:key:")?;
    let (_, bytes) = multibase::decode(multibase).ok()?;
    match bytes.get(..2)? {
        [0x80, 0x24] => Some(("ES256", bytes[2..].to_vec())),
        [0xe7, 0x01] => Some(("ES256K", bytes[2..].to_vec())),
        _ => None,
    }
}

#[derive(Deserialize)]
struct ProofHeader {
    alg: String,
}

#[derive(Deserialize)]
struct ProofClaims {
    iss: String,
    aud: String,
    lxm: String,
    key: String,
    iat: i64,
    exp: i64,
}

/// Check that `proof` is a compact JWS signed by `key`, from `caller`, for
/// adding `key` to `space_did` through [`ADD_ROTATION_KEY`], and live at
/// `now`.
fn verify_proof(
    proof: &str,
    caller: &str,
    space_did: &str,
    key: &str,
    now: i64,
) -> Result<(), AppError> {
    let invalid = |why: &str| AppError::BadRequest(format!("the key's proof is invalid: {why}"));
    let (alg, public) =
        did_key_public(key).ok_or_else(|| invalid("the key isn't a P-256 or secp256k1 did:key"))?;
    let mut parts = proof.split('.');
    let (Some(header), Some(payload), Some(signature), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(invalid("not a compact JWS"));
    };
    let decode = |part: &str| {
        URL_SAFE_NO_PAD
            .decode(part)
            .map_err(|_| invalid("bad encoding"))
    };
    let header: ProofHeader =
        serde_json::from_slice(&decode(header)?).map_err(|_| invalid("bad header"))?;
    if header.alg != alg {
        return Err(invalid("its algorithm doesn't match the key"));
    }
    let message = format!(
        "{}.{}",
        proof.split('.').next().unwrap_or(""),
        proof.split('.').nth(1).unwrap_or("")
    );
    let signature = decode(signature)?;
    let verified = match alg {
        "ES256" => crate::auth::service_auth::verify_es256(message.as_bytes(), &signature, &public),
        _ => crate::auth::service_auth::verify_es256k(message.as_bytes(), &signature, &public),
    };
    if !verified {
        return Err(invalid("it isn't signed by the key"));
    }
    let claims: ProofClaims =
        serde_json::from_slice(&decode(payload)?).map_err(|_| invalid("bad claims"))?;
    if claims.iss != caller
        || claims.aud != space_did
        || claims.lxm != ADD_ROTATION_KEY
        || claims.key != key
    {
        return Err(invalid(
            "its claims must name you (iss), the space's DID (aud), this method (lxm) and the key",
        ));
    }
    if claims.exp <= now - CLOCK_SKEW_SECS
        || claims.iat > now + CLOCK_SKEW_SECS
        || claims.exp - claims.iat > PROOF_MAX_AGE_SECS
    {
        return Err(invalid(&format!(
            "it must be live, and expire within {PROOF_MAX_AGE_SECS} seconds of being issued"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
