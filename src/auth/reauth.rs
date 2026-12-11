//! Re-authentication before a sensitive action.
//!
//! Some admin actions can't be undone and hand over control: signing a PLC
//! operation for a space's DID, exporting the key that signs them, or turning
//! those tools on. A session cookie is not enough for those, and an API key
//! never is. The dashboard first sends the user through a sign-in with
//! `reauth=true`, which asks their PDS to prompt for a fresh login. When that
//! sign-in completes, the callback sets a reauth token as a cookie
//! ([`COOKIE`]): signed, `HttpOnly`, `SameSite=Strict`, scoped to the admin
//! API and lasting [`TTL_SECS`]. It never appears in a URL. A sensitive
//! request spends it with [`consume`], which also requires the request to be
//! authenticated by the dashboard session rather than an `Authorization`
//! header.
//!
//! A token belongs to one DID and one browser, and authorizes the one action
//! the sign-in was started for (`reauth_for`, such as
//! `rotation-keys:<space id>`; see [`valid_action`]). It is stored only as its
//! SHA-256.
//!
//! `prompt=login` is a request to the user's PDS, not something HappyView can
//! verify: atproto OAuth tells the client nothing about when the user last
//! entered their password. A PDS that ignores it lets the user through with
//! its existing session.

use axum::http::{HeaderMap, StatusCode};
use axum_extra::extract::cookie::{Cookie, Key, SameSite, SignedCookieJar};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::Rng;
use sha2::{Digest, Sha256};

use crate::AppState;
use crate::db::{adapt_sql, now_rfc3339};
use crate::error::AppError;

/// The cookie a reauth token travels in.
pub const COOKIE: &str = "happyview_reauth";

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

/// Whether `action` names an action a token can be minted for: a kind and a
/// target, as `kind:target`, in a small alphabet.
pub fn valid_action(action: &str) -> bool {
    let Some((kind, target)) = action.split_once(':') else {
        return false;
    };
    !kind.is_empty()
        && kind.len() <= 32
        && kind.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
        && !target.is_empty()
        && target.len() <= 128
        && target
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

/// Mint a token for `did` to take `action`, returning it. Expired tokens are
/// swept first.
pub async fn mint(state: &AppState, did: &str, action: &str) -> Result<String, AppError> {
    if !valid_action(action) {
        return Err(AppError::BadRequest(format!(
            "'{action}' isn't an action a sign-in can confirm"
        )));
    }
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
        "INSERT INTO happyview_reauth_tokens (token_hash, did, action, expires_at, created_at) VALUES (?, ?, ?, ?, ?)",
        state.db_backend,
    ))
    .bind(hash(&token))
    .bind(did)
    .bind(action)
    .bind(expires.to_rfc3339())
    .bind(now_rfc3339())
    .execute(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to store a reauth token: {e}")))?;
    Ok(token)
}

/// The path the cookie is scoped to: the admin API, under the base path.
fn cookie_path(base_path: Option<&str>) -> String {
    format!("{}/admin", base_path.unwrap_or("").trim_end_matches('/'))
}

/// The cookie that carries `token` to the admin API, and to nothing else.
pub fn cookie(token: String, public_url: &str, base_path: Option<&str>) -> Cookie<'static> {
    let mut cookie = Cookie::new(COOKIE, token);
    cookie.set_path(cookie_path(base_path));
    cookie.set_http_only(true);
    cookie.set_same_site(SameSite::Strict);
    cookie.set_secure(public_url.starts_with("https://"));
    cookie.set_max_age(time::Duration::seconds(TTL_SECS));
    cookie
}

/// Whether a request is authenticated by the dashboard's session cookie,
/// rather than by an API key, a DPoP or service-auth token, or any other
/// `Authorization` header.
pub fn by_session(headers: &HeaderMap) -> bool {
    !headers.contains_key(axum::http::header::AUTHORIZATION)
}

/// Spend `did`'s token for `action` from the reauth cookie in `headers`.
/// Refused with [`required`] when the request isn't authenticated by a
/// session cookie, or the cookie is missing, unsigned, expired, spent, another
/// DID's, or minted for another action.
///
/// One `DELETE` both checks and spends the token, so two requests carrying
/// it can't both succeed.
pub async fn consume(
    state: &AppState,
    key: &Key,
    did: &str,
    action: &str,
    headers: &HeaderMap,
) -> Result<(), AppError> {
    if !by_session(headers) {
        return Err(AppError::Forbidden(
            "this action needs the dashboard session; an API key or token can't confirm it".into(),
        ));
    }
    let jar = SignedCookieJar::from_headers(headers, key.clone());
    let token = jar.get(COOKIE).ok_or_else(required)?;
    let spent = crate::db::query(&adapt_sql(
        "DELETE FROM happyview_reauth_tokens WHERE token_hash = ? AND did = ? AND action = ? AND expires_at > ?",
        state.db_backend,
    ))
    .bind(hash(token.value()))
    .bind(did)
    .bind(action)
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

/// Whether a reauth sign-in may return to `redirect`: this instance's
/// dashboard, at `{base_path}/dashboard/`, on its own origin or one of its
/// domains.
pub fn redirect_allowed(redirect: &str, own_origins: &[String], base_path: Option<&str>) -> bool {
    let dashboard = format!(
        "{}/dashboard/",
        base_path.unwrap_or("").trim_end_matches('/')
    );
    if redirect.is_empty() {
        return true;
    }
    own_origins.iter().any(|own| {
        let Ok(base) = url::Url::parse(own) else {
            return false;
        };
        checked_redirect(redirect, &base)
            .is_some_and(|url| url.origin() == base.origin() && url.path().starts_with(&dashboard))
    })
}

/// `redirect` as the browser would follow it from `base`, or `None` when it
/// could be read as something else: neither a path from the root nor an
/// absolute http(s) address, a backslash, whitespace or control character,
/// percent-encoding before the query, or a user name or password.
pub fn checked_redirect(redirect: &str, base: &url::Url) -> Option<url::Url> {
    // A path from the root, or an absolute address: a relative one would be
    // followed from the callback's path, not checked as it is.
    let rooted = redirect.starts_with('/') && !redirect.starts_with("//");
    let absolute = redirect.starts_with("https://") || redirect.starts_with("http://");
    if !rooted && !absolute {
        return None;
    }
    if redirect
        .chars()
        .any(|c| c == '\\' || c.is_control() || c.is_whitespace())
    {
        return None;
    }
    let before_query = redirect.split(['?', '#']).next().unwrap_or("");
    if before_query.contains('%') {
        return None;
    }
    let url = base.join(redirect).ok()?;
    (url.username().is_empty() && url.password().is_none()).then_some(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn state() -> AppState {
        crate::test_support::test_state_with_pool(crate::test_support::migrated_memory_pool().await)
    }

    const ACTION: &str = "rotation-keys:space-1";

    fn key() -> Key {
        Key::derive_from(&[7u8; 64])
    }

    /// Headers carrying `token` in a signed reauth cookie, as the browser
    /// sends back what the callback set.
    fn headers(token: &str) -> HeaderMap {
        use axum::response::IntoResponse;
        let jar =
            SignedCookieJar::new(key()).add(cookie(token.to_string(), "https://hv.example", None));
        let response = jar.into_response();
        let set = response
            .headers()
            .get(axum::http::header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap();
        let pair = set.split(';').next().unwrap();
        let mut h = HeaderMap::new();
        h.insert(axum::http::header::COOKIE, pair.parse().unwrap());
        h
    }

    fn is_required(err: &AppError) -> bool {
        matches!(err, AppError::XrpcError { code, .. } if *code == "ReauthRequired")
    }

    #[tokio::test]
    async fn a_token_authorizes_one_action_by_its_own_did() {
        let state = state().await;
        let token = mint(&state, "did:plc:alice", ACTION).await.unwrap();

        let err = consume(&state, &key(), "did:plc:bob", ACTION, &headers(&token))
            .await
            .unwrap_err();
        assert!(is_required(&err), "{err:?}");
        consume(&state, &key(), "did:plc:alice", ACTION, &headers(&token))
            .await
            .unwrap();
        let err = consume(&state, &key(), "did:plc:alice", ACTION, &headers(&token))
            .await
            .unwrap_err();
        assert!(is_required(&err), "{err:?}");
    }

    #[tokio::test]
    async fn a_token_confirms_only_the_action_it_was_minted_for() {
        let state = state().await;
        let token = mint(&state, "did:plc:alice", ACTION).await.unwrap();
        let err = consume(
            &state,
            &key(),
            "did:plc:alice",
            "export:space-1",
            &headers(&token),
        )
        .await
        .unwrap_err();
        assert!(is_required(&err), "{err:?}");
        let err = consume(
            &state,
            &key(),
            "did:plc:alice",
            "rotation-keys:space-2",
            &headers(&token),
        )
        .await
        .unwrap_err();
        assert!(is_required(&err), "{err:?}");
        consume(&state, &key(), "did:plc:alice", ACTION, &headers(&token))
            .await
            .unwrap();
    }

    #[test]
    fn only_well_formed_actions_are_minted() {
        for ok in [
            "rotation-keys:3f2a",
            "setting:space_handoff.rotation_keys",
            "export:a1b2-c3",
        ] {
            assert!(valid_action(ok), "{ok}");
        }
        for bad in [
            "",
            "export",
            ":x",
            "Export:x",
            "export:",
            "export:a b",
            "export:<x>",
        ] {
            assert!(!valid_action(bad), "{bad}");
        }
    }

    #[tokio::test]
    async fn two_requests_cant_both_spend_one_token() {
        let state = state().await;
        let token = mint(&state, "did:plc:alice", ACTION).await.unwrap();
        let h = headers(&token);
        let k = key();
        let (a, b) = tokio::join!(
            consume(&state, &k, "did:plc:alice", ACTION, &h),
            consume(&state, &k, "did:plc:alice", ACTION, &h),
        );
        assert_eq!(a.is_ok() as u8 + b.is_ok() as u8, 1, "{a:?} {b:?}");
    }

    #[tokio::test]
    async fn an_unsigned_cookie_is_refused() {
        let state = state().await;
        let token = mint(&state, "did:plc:alice", ACTION).await.unwrap();
        let mut h = HeaderMap::new();
        h.insert(
            axum::http::header::COOKIE,
            format!("{COOKIE}={token}").parse().unwrap(),
        );
        let err = consume(&state, &key(), "did:plc:alice", ACTION, &h)
            .await
            .unwrap_err();
        assert!(is_required(&err), "{err:?}");
    }

    #[tokio::test]
    async fn a_request_with_an_authorization_header_cant_spend_a_token() {
        let state = state().await;
        let token = mint(&state, "did:plc:alice", ACTION).await.unwrap();
        let mut h = headers(&token);
        h.insert(
            axum::http::header::AUTHORIZATION,
            "Bearer hv_apikey".parse().unwrap(),
        );
        let err = consume(&state, &key(), "did:plc:alice", ACTION, &h)
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::Forbidden(_)), "{err:?}");
        // The token wasn't spent by the refusal.
        consume(&state, &key(), "did:plc:alice", ACTION, &headers(&token))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn no_token_or_an_expired_one_is_refused() {
        let state = state().await;
        let err = consume(&state, &key(), "did:plc:alice", ACTION, &HeaderMap::new())
            .await
            .unwrap_err();
        assert!(is_required(&err), "{err:?}");

        let token = mint(&state, "did:plc:alice", ACTION).await.unwrap();
        crate::db::query(&adapt_sql(
            "UPDATE happyview_reauth_tokens SET expires_at = ?",
            state.db_backend,
        ))
        .bind((chrono::Utc::now() - chrono::Duration::seconds(1)).to_rfc3339())
        .execute(&state.db)
        .await
        .unwrap();
        let err = consume(&state, &key(), "did:plc:alice", ACTION, &headers(&token))
            .await
            .unwrap_err();
        assert!(is_required(&err), "{err:?}");
    }

    #[tokio::test]
    async fn only_the_hash_is_stored() {
        let state = state().await;
        let token = mint(&state, "did:plc:alice", ACTION).await.unwrap();
        let (stored,): (String,) =
            crate::db::query_as("SELECT token_hash FROM happyview_reauth_tokens")
                .fetch_one(&state.db)
                .await
                .unwrap();
        assert_ne!(stored, token);
        assert_eq!(stored, hash(&token));
    }

    #[tokio::test]
    async fn a_reauth_sign_in_to_another_site_is_refused_before_it_starts() {
        use tower::ServiceExt;
        let mut state = state().await;
        state.config.public_url = "https://hv.example".into();
        state.config.session_secret =
            "a-session-secret-long-enough-for-cookie-auth-0123456789".into();
        state
            .domain_cache
            .insert(crate::domain::Domain {
                id: "primary".into(),
                url: "https://hv.example".into(),
                is_primary: true,
                created_at: now_rfc3339(),
                updated_at: now_rfc3339(),
            })
            .await;
        for redirect in [
            "https%3A%2F%2Fevil.example%2Fdashboard%2F",
            "%2F%5Cevil.example%2Fdashboard%2F",
            "%2Fadmin%2F",
        ] {
            let req = axum::http::Request::builder()
                .uri(format!(
                    "/auth/login?handle=alice.example&reauth=true&reauth_for=export%3Aspace-1&redirect_uri={redirect}"
                ))
                .header("host", "hv.example")
                .body(axum::body::Body::empty())
                .unwrap();
            let resp = crate::testkit::app::router(&state)
                .oneshot(req)
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{redirect}");
        }
        // Nor one that doesn't say what it confirms.
        for reauth_for in ["", "&reauth_for=", "&reauth_for=export"] {
            let req = axum::http::Request::builder()
                .uri(format!(
                    "/auth/login?handle=alice.example&reauth=true&redirect_uri=%2Fdashboard%2F{reauth_for}"
                ))
                .header("host", "hv.example")
                .body(axum::body::Body::empty())
                .unwrap();
            let resp = crate::testkit::app::router(&state)
                .oneshot(req)
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{reauth_for}");
        }
    }

    #[test]
    fn the_cookie_stays_with_the_admin_api() {
        let c = cookie("t".into(), "https://hv.example", Some("/hv"));
        assert_eq!(c.path(), Some("/hv/admin"));
        assert_eq!(c.http_only(), Some(true));
        assert_eq!(c.same_site(), Some(SameSite::Strict));
        assert_eq!(c.secure(), Some(true));
        assert_eq!(c.max_age(), Some(time::Duration::seconds(TTL_SECS)));
        assert_eq!(
            cookie("t".into(), "http://127.0.0.1", None).path(),
            Some("/admin")
        );
    }

    #[test]
    fn a_reauth_sign_in_returns_only_to_the_dashboard() {
        let own = vec!["https://hv.example".to_string()];
        for ok in [
            "",
            "/dashboard/",
            "/dashboard/spaces/abc?tab=identity",
            "https://hv.example/dashboard/spaces/abc",
        ] {
            assert!(redirect_allowed(ok, &own, None), "{ok}");
        }
        for refused in [
            "//evil.example/dashboard/",
            "/\\evil.example/dashboard/",
            "/%09/evil.example/dashboard/",
            "/\tevil.example/dashboard/",
            "/%2F%2Fevil.example/dashboard/",
            "/%5Cevil.example/dashboard/",
            "https://evil.example/dashboard/",
            "https://hv.example.evil.example/dashboard/",
            "http://hv.example/dashboard/",
            "https://user@hv.example/dashboard/",
            "javascript:alert(1)",
            "/admin/settings",
            "/",
            "/dashboardx/",
            "/dashboard/../admin/",
            "dashboard/x",
            "./dashboard/x",
        ] {
            assert!(!redirect_allowed(refused, &own, None), "{refused}");
        }
        assert!(redirect_allowed("/hv/dashboard/", &own, Some("/hv")));
        assert!(!redirect_allowed("/dashboard/", &own, Some("/hv")));
    }
}
