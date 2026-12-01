//! Re-authentication before a sensitive action.
//!
//! Some admin actions can't be undone and hand over control: signing a PLC
//! operation for a space's DID, or exporting the key that signs them. A
//! session cookie or API key is not enough for those. The dashboard first
//! sends the user through a sign-in with `reauth=true`, which asks their PDS
//! to prompt for a fresh login. When that sign-in completes, the callback
//! mints a reauth token for the signed-in DID and hands it to the dashboard
//! once, in the redirect's fragment. The sensitive request carries it in
//! [`HEADER`], and spends it.
//!
//! A token lasts [`TTL_SECS`], belongs to one DID, authorizes one action, and
//! is stored only as its SHA-256.

use axum::http::{HeaderMap, StatusCode};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::Rng;
use sha2::{Digest, Sha256};

use crate::AppState;
use crate::db::{adapt_sql, now_rfc3339};
use crate::error::AppError;

/// The header a sensitive request carries its reauth token in.
pub const HEADER: &str = "x-happyview-reauth";

/// The fragment parameter the callback hands a new token over in.
pub const FRAGMENT_PARAM: &str = "reauth";

/// How long a token lasts once minted.
pub const TTL_SECS: i64 = 5 * 60;

/// The error a sensitive request without a valid token is refused with. The
/// dashboard reads its code as "send the user through a reauth sign-in".
pub fn required() -> AppError {
    AppError::XrpcError {
        status: StatusCode::UNAUTHORIZED,
        code: "ReauthRequired",
        message: "sign in again to confirm this action".into(),
    }
}

fn hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

/// Mint a token for `did`, returning it. Expired tokens are swept first.
pub async fn mint(state: &AppState, did: &str) -> Result<String, AppError> {
    let now = chrono::Utc::now();
    crate::db::query(&adapt_sql(
        "DELETE FROM happyview_reauth_tokens WHERE expires_at <= ?",
        state.db_backend,
    ))
    .bind(now.to_rfc3339())
    .execute(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to sweep reauth tokens: {e}")))?;

    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    let token = URL_SAFE_NO_PAD.encode(bytes);
    bytes.fill(0);

    let expires = now + chrono::Duration::seconds(TTL_SECS);
    crate::db::query(&adapt_sql(
        "INSERT INTO happyview_reauth_tokens (token_hash, did, expires_at, created_at) VALUES (?, ?, ?, ?)",
        state.db_backend,
    ))
    .bind(hash(&token))
    .bind(did)
    .bind(expires.to_rfc3339())
    .bind(now_rfc3339())
    .execute(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to store a reauth token: {e}")))?;
    Ok(token)
}

/// Spend the token `headers` carry, which must be `did`'s and unexpired.
/// Refused with [`required`] otherwise. A token is spent even when the action
/// it authorized then fails, so a retry signs in again.
pub async fn consume(state: &AppState, did: &str, headers: &HeaderMap) -> Result<(), AppError> {
    let token = headers
        .get(HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(required)?;
    let spent = crate::db::query(&adapt_sql(
        "DELETE FROM happyview_reauth_tokens WHERE token_hash = ? AND did = ? AND expires_at > ?",
        state.db_backend,
    ))
    .bind(hash(token))
    .bind(did)
    .bind(chrono::Utc::now().to_rfc3339())
    .execute(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to check a reauth token: {e}")))?;
    if spent.rows_affected() == 1 {
        Ok(())
    } else {
        Err(required())
    }
}

/// `redirect` with a new token for `did` added to its fragment.
pub fn with_token(redirect: &str, token: &str) -> String {
    let separator = if redirect.contains('#') { '&' } else { '#' };
    format!("{redirect}{separator}{FRAGMENT_PARAM}={token}")
}

/// Whether a reauth sign-in may hand its token to `redirect`: a path on this
/// instance, or an address on its own origin or one of its domains. A token
/// handed to another site would leave the dashboard.
pub fn redirect_allowed(redirect: &str, own_origins: &[String]) -> bool {
    if redirect.is_empty() {
        return true;
    }
    if redirect.starts_with('/') && !redirect.starts_with("//") {
        return true;
    }
    let Ok(url) = url::Url::parse(redirect) else {
        return false;
    };
    let origin = url.origin().ascii_serialization();
    own_origins.iter().any(|own| {
        url::Url::parse(own)
            .map(|u| u.origin().ascii_serialization() == origin)
            .unwrap_or(false)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn state() -> AppState {
        crate::test_support::test_state_with_pool(crate::test_support::migrated_memory_pool().await)
    }

    fn headers(token: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(HEADER, token.parse().unwrap());
        h
    }

    fn is_required(err: &AppError) -> bool {
        matches!(err, AppError::XrpcError { code, .. } if *code == "ReauthRequired")
    }

    #[tokio::test]
    async fn a_token_authorizes_one_action_by_its_own_did() {
        let state = state().await;
        let token = mint(&state, "did:plc:alice").await.unwrap();

        let err = consume(&state, "did:plc:bob", &headers(&token))
            .await
            .unwrap_err();
        assert!(is_required(&err), "{err:?}");
        consume(&state, "did:plc:alice", &headers(&token))
            .await
            .unwrap();
        let err = consume(&state, "did:plc:alice", &headers(&token))
            .await
            .unwrap_err();
        assert!(is_required(&err), "{err:?}");
    }

    #[tokio::test]
    async fn no_token_or_an_expired_one_is_refused() {
        let state = state().await;
        let err = consume(&state, "did:plc:alice", &HeaderMap::new())
            .await
            .unwrap_err();
        assert!(is_required(&err), "{err:?}");

        let token = mint(&state, "did:plc:alice").await.unwrap();
        crate::db::query(&adapt_sql(
            "UPDATE happyview_reauth_tokens SET expires_at = ?",
            state.db_backend,
        ))
        .bind((chrono::Utc::now() - chrono::Duration::seconds(1)).to_rfc3339())
        .execute(&state.db)
        .await
        .unwrap();
        let err = consume(&state, "did:plc:alice", &headers(&token))
            .await
            .unwrap_err();
        assert!(is_required(&err), "{err:?}");
    }

    #[tokio::test]
    async fn only_the_hash_is_stored() {
        let state = state().await;
        let token = mint(&state, "did:plc:alice").await.unwrap();
        let (stored,): (String,) =
            crate::db::query_as("SELECT token_hash FROM happyview_reauth_tokens")
                .fetch_one(&state.db)
                .await
                .unwrap();
        assert_ne!(stored, token);
        assert_eq!(stored, hash(&token));
    }

    #[test]
    fn the_token_goes_in_the_fragment() {
        assert_eq!(with_token("/dashboard/", "t"), "/dashboard/#reauth=t");
        assert_eq!(
            with_token("https://hv.example/dashboard/#spaces", "t"),
            "https://hv.example/dashboard/#spaces&reauth=t"
        );
    }

    #[test]
    fn a_token_is_handed_only_to_this_instance() {
        let own = vec!["https://hv.example".to_string()];
        for ok in ["", "/dashboard/", "https://hv.example/dashboard/"] {
            assert!(redirect_allowed(ok, &own), "{ok}");
        }
        for refused in [
            "//evil.example/x",
            "https://evil.example/dashboard/",
            "https://hv.example.evil.example/",
            "http://hv.example/",
            "javascript:alert(1)",
        ] {
            assert!(!redirect_allowed(refused, &own), "{refused}");
        }
    }
}
