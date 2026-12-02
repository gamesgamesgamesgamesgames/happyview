//! This instance as a syncer of a space it handed to another PDS.
//!
//! Once a space is delegated, this instance no longer hosts it, but it keeps
//! indexing it. It asks the new host for a space credential like any other
//! application, then reads members' repos from their PDSes with it.
//!
//! Two ways to the credential, in order:
//!
//! 1. As an application, with this instance's own client attestation and no
//!    delegation token. The host then asks this instance's checkAccess with no
//!    repo and our client id, which answers read for the pinned client.
//! 2. As the space's own account: a delegation token from the account's
//!    session, which the authority's account is always granted. A host that
//!    caches DID documents may refuse it for a while after the switch, so this
//!    is retried.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use p256::ecdsa::signature::Signer;

use crate::AppState;
use crate::error::AppError;
use crate::spaces::handoff::target::{Session, Target};

pub const CLIENT_ATTESTATION_TYP: &str = crate::spaces::client_attestation::CLIENT_ATTESTATION_TYP;

/// How long an attestation lives.
const ATTESTATION_TTL_SECS: u64 = 60;

/// The client id this instance attests as.
pub fn client_id(state: &AppState) -> String {
    state.config.instance_client_id_url()
}

/// A client attestation for this instance, addressed to `aud` (the space's
/// `did#atproto_pds`), signed with the instance's current OAuth client key.
pub async fn client_attestation(state: &AppState, aud: &str) -> Result<String, AppError> {
    let keyring = state.config.keyring();
    let keys = crate::oauth::client_keys::load_keys(
        &state.db,
        state.db_backend,
        keyring.as_ref(),
        crate::oauth::client_keys::INSTANCE_OWNER,
    )
    .await?;
    let key = crate::oauth::client_keys::find_by_kid(&keys, None).ok_or_else(|| {
        AppError::ServerMisconfigured("this instance has no OAuth client key".into())
    })?;
    let d = key.private_jwk["d"]
        .as_str()
        .and_then(|d| URL_SAFE_NO_PAD.decode(d).ok())
        .ok_or_else(|| AppError::Internal("client key missing d parameter".into()))?;
    let d = zeroize::Zeroizing::new(d);
    let signing = p256::ecdsa::SigningKey::from_slice(&d)
        .map_err(|e| AppError::Internal(format!("invalid client signing key: {e}")))?;
    let now = chrono::Utc::now().timestamp() as u64;
    let client_id = client_id(state);
    let header =
        serde_json::json!({ "typ": CLIENT_ATTESTATION_TYP, "alg": "ES256", "kid": key.kid });
    let claims = serde_json::json!({
        "iss": client_id,
        "sub": client_id,
        "aud": aud,
        "iat": now,
        "exp": now + ATTESTATION_TTL_SECS,
        "jti": uuid::Uuid::new_v4().simple().to_string(),
    });
    let message = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(header.to_string()),
        URL_SAFE_NO_PAD.encode(claims.to_string())
    );
    let signature: p256::ecdsa::Signature = signing.sign(message.as_bytes());
    let signature = signature.normalize_s();
    Ok(format!(
        "{message}.{}",
        URL_SAFE_NO_PAD.encode(signature.to_bytes())
    ))
}

/// Get a space credential for `space_ref` from `target`, and store it with
/// the fresh key it is bound to on hand-off `handoff_id`. Tries the
/// application path, then the space account's own.
pub async fn authorize(
    state: &AppState,
    target: &Target,
    session: Option<&Session>,
    handoff_id: &str,
    space_did: &str,
    space_ref: &str,
) -> Result<(), AppError> {
    let key = crate::spaces::authority::random_key()?;
    let key_did =
        happyview_plc::private_key_to_did_key(&zeroize::Zeroizing::new(key.to_bytes().to_vec()))?;

    let attestation = client_attestation(state, &format!("{space_did}#atproto_pds")).await;
    let as_app = match &attestation {
        Ok(attestation) => {
            target
                .authorize_space_sync(space_ref, &key_did, None, Some(attestation))
                .await
        }
        Err(e) => Err(AppError::Internal(format!("no client attestation: {e}"))),
    };
    let (credential, expires_at) = match as_app {
        Ok(answer) => answer,
        Err(app_error) => {
            let Some(session) = session else {
                return Err(app_error);
            };
            let token = target.delegation_token(session, space_ref).await?;
            target
                .authorize_space_sync(space_ref, &key_did, Some(&token), None)
                .await
                .map_err(|account_error| {
                    AppError::XrpcError {
                        status: axum::http::StatusCode::BAD_GATEWAY,
                        code: "SyncUnauthorized",
                        message: format!(
                            "the new host gave this instance no credential, as an app ({app_error}) or as the space's account ({account_error})"
                        ),
                    }
                })?
        }
    };
    crate::spaces::handoff::store::store_sync_credential(
        state,
        handoff_id,
        &credential,
        &key,
        expires_at.as_deref(),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_attestation_names_this_instance_and_the_space_host() {
        let mut state = crate::test_support::test_state_with_pool(
            crate::test_support::migrated_memory_pool().await,
        );
        state.config.public_url = "https://hv.example".into();
        crate::oauth::client_keys::ensure_instance_key(
            &state.db,
            state.db_backend,
            state.config.keyring().as_ref(),
        )
        .await
        .unwrap();
        let token = client_attestation(&state, "did:plc:space#atproto_pds")
            .await
            .unwrap();
        let parts: Vec<&str> = token.split('.').collect();
        let decode = |p: &str| -> serde_json::Value {
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(p).unwrap()).unwrap()
        };
        let header = decode(parts[0]);
        let claims = decode(parts[1]);
        assert_eq!(header["typ"], CLIENT_ATTESTATION_TYP);
        assert_eq!(header["alg"], "ES256");
        assert_eq!(
            claims["iss"],
            "https://hv.example/oauth-client-metadata.json"
        );
        assert_eq!(claims["sub"], claims["iss"]);
        assert_eq!(claims["aud"], "did:plc:space#atproto_pds");
    }
}
