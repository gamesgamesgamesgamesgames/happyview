use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use p256::ecdsa::{SigningKey, signature::Signer};
use sha2::{Digest, Sha256};

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use crate::auth::OAuthClientRegistry;
use crate::db::DatabaseBackend;
use crate::error::AppError;

use super::sessions::DpopSession;

/// Resolved DPoP credentials needed to make authenticated PDS requests.
#[derive(Clone)]
struct DpopCredentials {
    session: DpopSession,
    pds_url: String,
    private_jwk: serde_json::Value,
    plc_url: String,
}

/// The XRPC error a write answers when the account's DID document names a PDS
/// other than the one its session was issued by.
pub const ACCOUNT_MOVED: &str = "AccountMoved";

/// The session's tokens are good only at the PDS that issued them, so a
/// session can't follow its account to another one.
pub(crate) fn account_moved() -> AppError {
    AppError::XrpcError {
        status: axum::http::StatusCode::UNAUTHORIZED,
        code: ACCOUNT_MOVED,
        message: "the account moved to another PDS; sign in again".into(),
    }
}

/// Load and decrypt a provisioned DPoP private key.
async fn load_dpop_private_jwk(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    encryption_key: &crate::plugin::encryption::Keyring,
    dpop_key_id: &str,
) -> Result<serde_json::Value, AppError> {
    let key_sql = crate::db::adapt_sql(
        "SELECT private_key_enc FROM happyview_dpop_keys WHERE id = ?",
        backend,
    );
    let row: Option<(Vec<u8>,)> = crate::db::query_as(&key_sql)
        .bind(dpop_key_id)
        .fetch_optional(pool)
        .await
        .map_err(|e| AppError::Internal(format!("failed to look up DPoP key: {e}")))?;

    let (encrypted_key,) = row.ok_or_else(|| AppError::Internal("DPoP key not found".into()))?;

    let key_bytes = encryption_key
        .decrypt(&encrypted_key)
        .map_err(|e| AppError::Internal(format!("failed to decrypt DPoP key: {e}")))?;

    serde_json::from_slice(&key_bytes)
        .map_err(|e| AppError::Internal(format!("failed to parse DPoP key: {e}")))
}

/// Check, once, a session stored before registration checked its PDS and
/// issuer: its `pds_url` becomes the PDS the user's DID document names, and
/// its issuer must be one that PDS lists, or the session is refused. Every
/// path that sends a session's tokens reads it through here or checks it the
/// same way, so none uses a PDS or issuer the app alone supplied.
pub(crate) async fn ensure_verified(
    http: &reqwest::Client,
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    plc_url: &str,
    session: &mut super::sessions::DpopSession,
) -> Result<(), AppError> {
    let (client, did, key) = (
        session.api_client_id.as_str(),
        session.user_did.as_str(),
        session.dpop_key_id.as_str(),
    );
    if super::sessions::is_verified(pool, backend, client, did, key).await? {
        return Ok(());
    }
    let pds = resolve_pds_from_did(http, plc_url, did).await?;
    if let Some(issuer) = session.issuer.as_deref() {
        verify_issuer_of(http, &pds, issuer).await?;
    }
    super::sessions::mark_verified(pool, backend, client, did, key, &pds).await?;
    session.pds_url = Some(pds);
    Ok(())
}

/// Resolve DPoP credentials: session, PDS URL, and decrypted private key.
#[allow(clippy::too_many_arguments)]
async fn resolve_credentials(
    http: &reqwest::Client,
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    encryption_key: &crate::plugin::encryption::Keyring,
    plc_url: &str,
    api_client_id: &str,
    user_did: &str,
    dpop_key_id: &str,
) -> Result<DpopCredentials, AppError> {
    let session = super::sessions::get_dpop_session(
        pool,
        backend,
        encryption_key,
        api_client_id,
        user_did,
        dpop_key_id,
    )
    .await?;

    let mut session = session;
    ensure_verified(http, pool, backend, plc_url, &mut session).await?;
    let pds_url = match session.pds_url {
        Some(ref url) => url.clone(),
        None => resolve_pds_from_did(http, plc_url, user_did).await?,
    };

    let private_jwk =
        load_dpop_private_jwk(pool, backend, encryption_key, &session.dpop_key_id).await?;

    Ok(DpopCredentials {
        session,
        pds_url,
        private_jwk,
        plc_url: plc_url.to_string(),
    })
}

/// A response whose body has been read.
///
/// Deciding whether to retry means inspecting the body, and reading a
/// `reqwest::Response` consumes it. Buffering first is what lets the retry
/// logic distinguish "the server wants a nonce" from "the record you sent is
/// invalid" — both of which can arrive as a 4xx carrying a `dpop-nonce` header.
struct BufferedResponse {
    status: reqwest::StatusCode,
    headers: reqwest::header::HeaderMap,
    body: bytes::Bytes,
}

impl BufferedResponse {
    async fn read(resp: reqwest::Response) -> Result<Self, AppError> {
        let status = resp.status();
        let headers = resp.headers().clone();
        let body = crate::http_retry::read_body(resp)
            .await
            .map_err(|e| AppError::Internal(format!("failed to read PDS response: {e}")))?;
        Ok(Self {
            status,
            headers,
            body,
        })
    }

    fn dpop_nonce(&self) -> Option<String> {
        self.headers
            .get("dpop-nonce")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    }

    fn www_authenticate(&self) -> Option<&str> {
        self.headers
            .get(reqwest::header::WWW_AUTHENTICATE)
            .and_then(|v| v.to_str().ok())
    }

    /// The `error` field of a JSON error body, if there is one.
    fn body_error(&self) -> Option<String> {
        serde_json::from_slice::<serde_json::Value>(&self.body)
            .ok()
            .and_then(|v| v["error"].as_str().map(str::to_string))
    }

    /// Is the server asking us to retry with a (new) nonce?
    ///
    /// A `dpop-nonce` header alone is not the signal: PDS implementations
    /// attach one to *every* error response, so keying off it meant a 400 for a
    /// malformed record was read as a nonce challenge and the write was resent
    /// unchanged.
    ///
    /// The header is necessary but not sufficient. Beyond it we accept an
    /// explicit `use_dpop_nonce` in `WWW-Authenticate` or the body — and, for a
    /// 401 only, a response that names no error we recognise. That last case is
    /// deliberate leniency: a 401 with a fresh nonce and no other explanation is
    /// what an unadorned nonce challenge looks like, and refusing to retry it
    /// would break a PDS that is merely terse. A 400 gets no such benefit,
    /// which is what fixes the resent-write bug.
    fn wants_dpop_nonce(&self) -> bool {
        if self.dpop_nonce().is_none() {
            return false;
        }

        let explicit = self
            .www_authenticate()
            .is_some_and(|h| h.contains("use_dpop_nonce"))
            || self.body_error().as_deref() == Some("use_dpop_nonce");

        if explicit {
            return true;
        }

        self.status == reqwest::StatusCode::UNAUTHORIZED && self.body_error().is_none()
    }

    /// Would refreshing the access token plausibly help?
    ///
    /// Only an invalid or expired *token* is worth a refresh. Treating every
    /// 401 as expiry — which is what `is_expired_token` used to do — meant an
    /// insufficient-scope or revoked-grant response triggered a refresh, and a
    /// refresh that came back `invalid_grant` **deleted the user's session**.
    /// An unrelated 401 could therefore destroy a working login.
    ///
    /// Both spellings are accepted: OAuth uses `invalid_token` in
    /// `WWW-Authenticate`, while an atproto XRPC error body names
    /// `InvalidToken` or `ExpiredToken`.
    fn indicates_invalid_token(&self) -> bool {
        if self.status != reqwest::StatusCode::UNAUTHORIZED {
            return false;
        }
        if self
            .www_authenticate()
            .is_some_and(|h| h.contains("invalid_token"))
        {
            return true;
        }
        matches!(
            self.body_error().as_deref(),
            Some("invalid_token" | "InvalidToken" | "ExpiredToken")
        )
    }

    /// Rebuild a `reqwest::Response` for the caller. Status, headers and body
    /// are preserved so downstream relaying is unchanged.
    fn into_response(self) -> Result<reqwest::Response, AppError> {
        let mut builder = atrium_xrpc::http::Response::builder().status(self.status);
        if let Some(headers) = builder.headers_mut() {
            *headers = self.headers;
        }
        let resp = builder
            .body(self.body)
            .map_err(|e| AppError::Internal(format!("failed to rebuild PDS response: {e}")))?;
        Ok(reqwest::Response::from(resp))
    }
}

/// How many times a single request may be re-sent to negotiate a nonce.
///
/// Nonces rotate, so one retry is not always enough: a server may hand back a
/// fresh nonce with the retried request's own rejection. The old code tried
/// exactly once and then fell through to a token refresh, which could not help.
const MAX_NONCE_ATTEMPTS: usize = 3;

/// Which responses count as "the server wants a (new) nonce".
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum NoncePolicy {
    Resource,
    AuthServer,
}

impl NoncePolicy {
    fn wants_retry(self, resp: &BufferedResponse) -> bool {
        match self {
            NoncePolicy::Resource => resp.wants_dpop_nonce(),
            NoncePolicy::AuthServer => {
                resp.dpop_nonce().is_some()
                    && is_use_dpop_nonce_error(&String::from_utf8_lossy(&resp.body))
            }
        }
    }
}

/// Send a DPoP-signed request, renegotiating the nonce as far as the policy and
/// `MAX_NONCE_ATTEMPTS` allow, and hand back the last response with the nonce
/// that produced it.
async fn send_with_nonce_retry<F>(
    policy: NoncePolicy,
    initial_nonce: Option<String>,
    context: &str,
    mut build: F,
) -> Result<(BufferedResponse, Option<String>), AppError>
where
    F: FnMut(Option<&str>) -> Result<reqwest::RequestBuilder, AppError>,
{
    let mut nonce = initial_nonce;

    for attempt in 0..MAX_NONCE_ATTEMPTS {
        let resp = build(nonce.as_deref())?
            .send()
            .await
            .map_err(|e| AppError::Internal(format!("{context} failed: {e}")))?;

        let buffered = BufferedResponse::read(resp).await?;

        if policy.wants_retry(&buffered) {
            let fresh = buffered.dpop_nonce();
            if fresh.is_some() && fresh != nonce && attempt + 1 < MAX_NONCE_ATTEMPTS {
                nonce = fresh;
                continue;
            }
        }

        return Ok((buffered, nonce));
    }

    Err(AppError::Internal(format!(
        "{context}: DPoP nonce negotiation exhausted"
    )))
}

/// Make an authenticated request, handling DPoP nonce negotiation and token
/// refresh.
#[allow(clippy::too_many_arguments)]
async fn dpop_request_with_retry(
    http: &reqwest::Client,
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    encryption_key: &crate::plugin::encryption::Keyring,
    oauth_registry: &Arc<OAuthClientRegistry>,
    creds: &mut DpopCredentials,
    http_method: &str,
    target_url: &str,
    request_builder: impl Fn(&reqwest::Client, &str, &str) -> reqwest::RequestBuilder,
) -> Result<reqwest::Response, AppError> {
    let access_token = creds.session.access_token.clone();
    let private_jwk = creds.private_jwk.clone();

    let (buffered, nonce) =
        send_with_nonce_retry(NoncePolicy::Resource, None, "PDS request", |nonce| {
            let proof =
                generate_dpop_proof(&private_jwk, http_method, target_url, &access_token, nonce)?;
            Ok(request_builder(http, &access_token, &proof))
        })
        .await?;

    if buffered.indicates_invalid_token() {
        return retry_after_refresh(
            http,
            pool,
            backend,
            encryption_key,
            oauth_registry,
            creds,
            http_method,
            target_url,
            nonce.as_deref(),
            &request_builder,
        )
        .await;
    }

    refuse_if_moved(http, creds, buffered).await
}

/// Serialised refresh slots, keyed by the session a refresh would rewrite.
static REFRESH_LOCKS: LazyLock<std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

/// The refresh slot for one session, created on first use.
fn refresh_lock(
    api_client_id: &str,
    user_did: &str,
    dpop_key_id: &str,
) -> Arc<tokio::sync::Mutex<()>> {
    // Unit separator: it cannot occur in a client id, DID or key id, so no
    // combination of the three can collide with a different triple.
    let key = format!("{api_client_id}\u{1f}{user_did}\u{1f}{dpop_key_id}");
    let mut locks = REFRESH_LOCKS.lock().unwrap_or_else(|e| e.into_inner());
    // Bound memory: drop slots nobody is waiting on once the map grows large.
    if locks.len() > 10_000 {
        locks.retain(|_, slot| Arc::strong_count(slot) > 1);
    }
    locks
        .entry(key)
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

/// Refresh the access token and retry the PDS request.
#[allow(clippy::too_many_arguments)]
async fn retry_after_refresh(
    http: &reqwest::Client,
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    encryption_key: &crate::plugin::encryption::Keyring,
    oauth_registry: &Arc<OAuthClientRegistry>,
    creds: &mut DpopCredentials,
    http_method: &str,
    target_url: &str,
    nonce: Option<&str>,
    request_builder: &impl Fn(&reqwest::Client, &str, &str) -> reqwest::RequestBuilder,
) -> Result<reqwest::Response, AppError> {
    let stale_access_token = creds.session.access_token.clone();
    let api_client_id = creds.session.api_client_id.clone();
    let user_did = creds.session.user_did.clone();
    let dpop_key_id = creds.session.dpop_key_id.clone();

    // Scoped so the slot is released before the retried PDS request goes out —
    // it guards the refresh, not the work that follows it.
    {
        let mut slot = Some(
            refresh_lock(&api_client_id, &user_did, &dpop_key_id)
                .lock_owned()
                .await,
        );

        // Whoever held this slot before us may already have done the work.
        // Re-reading here is what collapses N concurrent refreshes into one.
        let fresh_session = super::sessions::get_dpop_session(
            pool,
            backend,
            encryption_key,
            &api_client_id,
            &user_did,
            &dpop_key_id,
        )
        .await?;

        if fresh_session.access_token != stale_access_token {
            tracing::debug!(
                %user_did,
                %api_client_id,
                "another request refreshed this session, using its token"
            );
            creds.session = fresh_session;
        } else if let Err(e) = refresh_and_record_grant(
            http,
            pool,
            backend,
            encryption_key,
            oauth_registry,
            creds,
            &mut slot,
        )
        .await
        {
            if !is_invalid_grant_error(&e) {
                return Err(e);
            }

            // We hold the slot, so nothing in this process refreshed behind our
            // back — but another instance may have. Re-read once before
            // concluding anything about the grant.
            let fresh_session = super::sessions::get_dpop_session(
                pool,
                backend,
                encryption_key,
                &api_client_id,
                &user_did,
                &dpop_key_id,
            )
            .await?;

            if fresh_session.access_token != stale_access_token {
                tracing::info!(
                    %user_did,
                    %api_client_id,
                    "concurrent refresh detected, using updated token"
                );
                creds.session = fresh_session;
            } else {
                // ⚠ NOTHING IS DELETED HERE, AND THAT IS THE POINT. This used
                // to call `delete_dpop_session`, which drops the session row
                // *and* the `happyview_dpop_keys` row it depends on — so a
                // client holding that key was not logged out, it was wedged:
                // every later call 401s, including the `DELETE
                // /oauth/sessions/{did}` that logout itself needs.
                tracing::warn!(
                    %user_did,
                    %api_client_id,
                    "refresh token rejected and no concurrent refresh found; session left intact for re-authentication"
                );
                return Err(AppError::Auth(
                    "session expired, please re-authenticate".into(),
                ));
            }
        }
    }

    // The refreshed token needs its own nonce negotiation: the nonce is bound
    // to the proof, not the token, but a server may rotate it on the way past.
    let access_token = creds.session.access_token.clone();
    let private_jwk = creds.private_jwk.clone();

    let (buffered, _) = send_with_nonce_retry(
        NoncePolicy::Resource,
        nonce.map(str::to_string),
        "PDS request",
        |nonce| {
            let proof =
                generate_dpop_proof(&private_jwk, http_method, target_url, &access_token, nonce)?;
            Ok(request_builder(http, &access_token, &proof))
        },
    )
    .await?;

    refuse_if_moved(http, creds, buffered).await
}

/// The PDS's answer, or [`account_moved`] when it says the account is
/// deactivated there and the DID document now names another PDS. A DID that
/// can't be resolved leaves the answer as it was.
async fn refuse_if_moved(
    http: &reqwest::Client,
    creds: &DpopCredentials,
    buffered: BufferedResponse,
) -> Result<reqwest::Response, AppError> {
    if buffered.body_error().as_deref() == Some("AccountDeactivated")
        && let Ok(current) = current_pds(http, creds).await
        && !same_pds(&current, &creds.pds_url)
    {
        tracing::warn!(
            user_did = %creds.session.user_did,
            session_pds = %creds.pds_url,
            current_pds = %current,
            "the account moved off its session's PDS; refusing until it signs in again"
        );
        return Err(account_moved());
    }
    buffered.into_response()
}

const MOVE_CHECK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

async fn current_pds(http: &reqwest::Client, creds: &DpopCredentials) -> Result<String, AppError> {
    let url = did_document_url(&creds.plc_url, &creds.session.user_did)?;
    pds_from_did_document(
        http.get(url).timeout(MOVE_CHECK_TIMEOUT),
        &creds.session.user_did,
    )
    .await
}

fn same_pds(a: &str, b: &str) -> bool {
    match (reqwest::Url::parse(a), reqwest::Url::parse(b)) {
        (Ok(a), Ok(b)) => {
            a.origin() == b.origin()
                && a.path().trim_end_matches('/') == b.path().trim_end_matches('/')
        }
        _ => a.trim_end_matches('/') == b.trim_end_matches('/'),
    }
}

fn is_invalid_grant_error(e: &AppError) -> bool {
    matches!(e, AppError::Auth(msg) if msg.contains("invalid_grant"))
}

/// Make an authenticated POST to a PDS XRPC endpoint using a DPoP session.
#[allow(clippy::too_many_arguments)]
pub async fn dpop_pds_post(
    http: &reqwest::Client,
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    encryption_key: &crate::plugin::encryption::Keyring,
    oauth_registry: &Arc<OAuthClientRegistry>,
    plc_url: &str,
    api_client_id: &str,
    user_did: &str,
    dpop_key_id: &str,
    xrpc_method: &str,
    body: &serde_json::Value,
) -> Result<reqwest::Response, AppError> {
    let mut creds = resolve_credentials(
        http,
        pool,
        backend,
        encryption_key,
        plc_url,
        api_client_id,
        user_did,
        dpop_key_id,
    )
    .await?;

    let target_url = format!(
        "{}/xrpc/{}",
        creds.pds_url.trim_end_matches('/'),
        xrpc_method
    );

    let body = body.clone();
    let target = target_url.clone();
    dpop_request_with_retry(
        http,
        pool,
        backend,
        encryption_key,
        oauth_registry,
        &mut creds,
        "POST",
        &target_url,
        |http, access_token, proof| {
            http.post(&target)
                .header("Authorization", format!("DPoP {access_token}"))
                .header("DPoP", proof)
                .header("Content-Type", "application/json")
                .json(&body)
        },
    )
    .await
}

/// As [`dpop_pds_post`], additionally forwarding `extra_headers` verbatim.
///
/// The headers are attached on every attempt, including nonce retries and the
/// retry after a token refresh — dropping them on a retry would send a
/// materially different request than the one that was retried.
#[allow(clippy::too_many_arguments)]
pub async fn dpop_pds_post_with_headers(
    http: &reqwest::Client,
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    encryption_key: &crate::plugin::encryption::Keyring,
    oauth_registry: &Arc<OAuthClientRegistry>,
    plc_url: &str,
    api_client_id: &str,
    user_did: &str,
    dpop_key_id: &str,
    xrpc_method: &str,
    body: &serde_json::Value,
    extra_headers: &[(String, String)],
) -> Result<reqwest::Response, AppError> {
    let mut creds = resolve_credentials(
        http,
        pool,
        backend,
        encryption_key,
        plc_url,
        api_client_id,
        user_did,
        dpop_key_id,
    )
    .await?;

    let target_url = format!(
        "{}/xrpc/{}",
        creds.pds_url.trim_end_matches('/'),
        xrpc_method
    );

    let body = body.clone();
    let target = target_url.clone();
    let extra: Vec<(String, String)> = extra_headers.to_vec();
    dpop_request_with_retry(
        http,
        pool,
        backend,
        encryption_key,
        oauth_registry,
        &mut creds,
        "POST",
        &target_url,
        move |http, access_token, proof| {
            let mut request = http
                .post(&target)
                .header("Authorization", format!("DPoP {access_token}"))
                .header("DPoP", proof)
                .header("Content-Type", "application/json");
            for (name, value) in &extra {
                request = request.header(name, value);
            }
            request.json(&body)
        },
    )
    .await
}

/// Make an authenticated GET to a PDS XRPC endpoint using a DPoP session.
///
/// `query` is the raw query string, forwarded verbatim so repeated parameters
/// survive — re-encoding through a map would collapse `?a=1&a=2`.
#[allow(clippy::too_many_arguments)]
pub async fn dpop_pds_get(
    http: &reqwest::Client,
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    encryption_key: &crate::plugin::encryption::Keyring,
    oauth_registry: &Arc<OAuthClientRegistry>,
    plc_url: &str,
    api_client_id: &str,
    user_did: &str,
    dpop_key_id: &str,
    xrpc_method: &str,
    query: &str,
    extra_headers: &[(String, String)],
) -> Result<reqwest::Response, AppError> {
    let mut creds = resolve_credentials(
        http,
        pool,
        backend,
        encryption_key,
        plc_url,
        api_client_id,
        user_did,
        dpop_key_id,
    )
    .await?;

    // The proof's `htu` is the target URI **without** query or fragment
    // (RFC 9449 §4.2), so the proof is generated against this bare URL while
    // the request itself carries the query. For POST the two were always the
    // same, which is why this distinction has not come up before.
    let proof_url = format!(
        "{}/xrpc/{}",
        creds.pds_url.trim_end_matches('/'),
        xrpc_method
    );

    let mut request_url = proof_url.clone();
    if !query.is_empty() {
        request_url.push('?');
        request_url.push_str(query);
    }

    let extra: Vec<(String, String)> = extra_headers.to_vec();
    dpop_request_with_retry(
        http,
        pool,
        backend,
        encryption_key,
        oauth_registry,
        &mut creds,
        "GET",
        &proof_url,
        move |http, access_token, proof| {
            let mut request = http
                .get(&request_url)
                .header("Authorization", format!("DPoP {access_token}"))
                .header("DPoP", proof);
            for (name, value) in &extra {
                request = request.header(name, value);
            }
            request
        },
    )
    .await
}

/// A GET to a PDS XRPC endpoint with a DPoP session's current access token,
/// never refreshing it: for reads that must not rotate the session's tokens,
/// such as a probe. Negotiates a DPoP nonce as any request does. Answers the
/// status and body, or `None` when the PDS refused the token as invalid or
/// expired. `timeout` bounds each request.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn dpop_pds_get_once(
    http: &reqwest::Client,
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    encryption_key: &crate::plugin::encryption::Keyring,
    plc_url: &str,
    api_client_id: &str,
    user_did: &str,
    dpop_key_id: &str,
    xrpc_method: &str,
    timeout: std::time::Duration,
) -> Result<Option<(u16, bytes::Bytes)>, AppError> {
    let creds = resolve_credentials(
        http,
        pool,
        backend,
        encryption_key,
        plc_url,
        api_client_id,
        user_did,
        dpop_key_id,
    )
    .await?;
    let url = format!(
        "{}/xrpc/{}",
        creds.pds_url.trim_end_matches('/'),
        xrpc_method
    );
    let access_token = creds.session.access_token.clone();
    let (buffered, _) =
        send_with_nonce_retry(NoncePolicy::Resource, None, "PDS request", |nonce| {
            let proof = generate_dpop_proof(&creds.private_jwk, "GET", &url, &access_token, nonce)?;
            Ok(http
                .get(&url)
                .timeout(timeout)
                .header("Authorization", format!("DPoP {access_token}"))
                .header("DPoP", proof))
        })
        .await?;
    if buffered.indicates_invalid_token() {
        return Ok(None);
    }
    Ok(Some((buffered.status.as_u16(), buffered.body)))
}

/// Refresh the session's access token first when it has expired, or its
/// expiry isn't known, under the session's refresh lock: a request already
/// refreshing it is waited for, and its token used. A token still current is
/// left as it is, without taking the lock.
///
/// A refresh the authorization server refuses (`invalid_grant`) is checked
/// against the stored session once more, as [`retry_after_refresh`] does: if
/// another instance refreshed it meanwhile, its token is used. Otherwise the
/// session is left intact and the caller is told to re-authenticate. With an
/// unknown expiry and an unreachable authorization server, this fails where
/// the token might still have worked.
#[allow(clippy::too_many_arguments)]
pub async fn refresh_if_expired(
    http: &reqwest::Client,
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    encryption_key: &crate::plugin::encryption::Keyring,
    oauth_registry: &Arc<OAuthClientRegistry>,
    plc_url: &str,
    api_client_id: &str,
    user_did: &str,
    dpop_key_id: &str,
) -> Result<(), AppError> {
    let expiry = || async {
        Ok::<_, AppError>(
            super::sessions::get_granted_scope_and_expiry(
                pool,
                backend,
                api_client_id,
                user_did,
                dpop_key_id,
            )
            .await?
            .and_then(|(_, expires_at)| expires_at),
        )
    };
    // The common case, a current token, takes no lock and decrypts nothing.
    if !token_expired(expiry().await?.as_deref()) {
        return Ok(());
    }

    let mut slot = Some(
        refresh_lock(api_client_id, user_did, dpop_key_id)
            .lock_owned()
            .await,
    );
    // Read again under the lock, so a refresh that just finished is seen.
    let seen = expiry().await?;
    if !token_expired(seen.as_deref()) {
        return Ok(());
    }
    let mut creds = resolve_credentials(
        http,
        pool,
        backend,
        encryption_key,
        plc_url,
        api_client_id,
        user_did,
        dpop_key_id,
    )
    .await?;
    match refresh_and_record_grant(
        http,
        pool,
        backend,
        encryption_key,
        oauth_registry,
        &mut creds,
        &mut slot,
    )
    .await
    {
        Ok(()) => Ok(()),
        Err(e) if is_invalid_grant_error(&e) => {
            // Another instance may have refreshed it with the same refresh
            // token; its result is as good as ours.
            if expiry().await? != seen {
                return Ok(());
            }
            tracing::warn!(
                %user_did,
                %api_client_id,
                "refresh token rejected and no concurrent refresh found; session left intact for re-authentication"
            );
            Err(AppError::Auth(
                "session expired, please re-authenticate".into(),
            ))
        }
        Err(e) => Err(e),
    }
}

/// [`dpop_pds_get`] with the session's current access token, never
/// refreshing it: for background reads that must not rotate an app's tokens.
/// An expired or refused token comes back as the PDS's answer.
#[allow(clippy::too_many_arguments)]
pub async fn dpop_pds_get_unrefreshed(
    http: &reqwest::Client,
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    encryption_key: &crate::plugin::encryption::Keyring,
    plc_url: &str,
    api_client_id: &str,
    user_did: &str,
    dpop_key_id: &str,
    xrpc_method: &str,
    query: &str,
    extra_headers: &[(String, String)],
) -> Result<reqwest::Response, AppError> {
    let creds = resolve_credentials(
        http,
        pool,
        backend,
        encryption_key,
        plc_url,
        api_client_id,
        user_did,
        dpop_key_id,
    )
    .await?;
    // The proof's `htu` carries no query (RFC 9449 §4.2).
    let proof_url = format!(
        "{}/xrpc/{}",
        creds.pds_url.trim_end_matches('/'),
        xrpc_method
    );
    let mut request_url = proof_url.clone();
    if !query.is_empty() {
        request_url.push('?');
        request_url.push_str(query);
    }
    let access_token = creds.session.access_token.clone();
    let (buffered, _) =
        send_with_nonce_retry(NoncePolicy::Resource, None, "PDS request", |nonce| {
            let proof =
                generate_dpop_proof(&creds.private_jwk, "GET", &proof_url, &access_token, nonce)?;
            let mut request = http
                .get(&request_url)
                .header("Authorization", format!("DPoP {access_token}"))
                .header("DPoP", proof);
            for (name, value) in extra_headers {
                request = request.header(name, value);
            }
            Ok(request)
        })
        .await?;
    buffered.into_response()
}

/// Make an authenticated blob upload to a PDS using a DPoP session.
#[allow(clippy::too_many_arguments)]
pub async fn dpop_pds_post_blob(
    http: &reqwest::Client,
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    encryption_key: &crate::plugin::encryption::Keyring,
    oauth_registry: &Arc<OAuthClientRegistry>,
    plc_url: &str,
    api_client_id: &str,
    user_did: &str,
    dpop_key_id: &str,
    content_type: &str,
    blob: bytes::Bytes,
) -> Result<reqwest::Response, AppError> {
    dpop_pds_post_bytes(
        http,
        pool,
        backend,
        encryption_key,
        oauth_registry,
        plc_url,
        api_client_id,
        user_did,
        dpop_key_id,
        "com.atproto.repo.uploadBlob",
        content_type,
        blob,
    )
    .await
}

/// Make an authenticated POST of a raw body, such as an archive, to a PDS
/// XRPC procedure using a DPoP session.
#[allow(clippy::too_many_arguments)]
pub async fn dpop_pds_post_bytes(
    http: &reqwest::Client,
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    encryption_key: &crate::plugin::encryption::Keyring,
    oauth_registry: &Arc<OAuthClientRegistry>,
    plc_url: &str,
    api_client_id: &str,
    user_did: &str,
    dpop_key_id: &str,
    xrpc_method: &str,
    content_type: &str,
    blob: bytes::Bytes,
) -> Result<reqwest::Response, AppError> {
    let mut creds = resolve_credentials(
        http,
        pool,
        backend,
        encryption_key,
        plc_url,
        api_client_id,
        user_did,
        dpop_key_id,
    )
    .await?;

    let target_url = format!("{}/xrpc/{xrpc_method}", creds.pds_url.trim_end_matches('/'));

    let content_type = content_type.to_string();
    let target = target_url.clone();
    dpop_request_with_retry(
        http,
        pool,
        backend,
        encryption_key,
        oauth_registry,
        &mut creds,
        "POST",
        &target_url,
        |http, access_token, proof| {
            http.post(&target)
                .header("Authorization", format!("DPoP {access_token}"))
                .header("DPoP", proof)
                .header("Content-Type", &content_type)
                .body(blob.clone())
        },
    )
    .await
}

/// Build the token-endpoint form for a refresh, with client authentication
/// when the client is confidential.
///
/// Used at both the initial attempt and the nonce-retry call site, so the two
/// cannot drift: a confidential client's assertion must be present either
/// way, or a nonce retry would silently downgrade to an unauthenticated
/// refresh.
fn build_refresh_form(
    refresh_token: &str,
    client_id: &str,
    assertion: Option<String>,
) -> Vec<(&'static str, String)> {
    let mut form = vec![
        ("grant_type", "refresh_token".to_string()),
        ("refresh_token", refresh_token.to_string()),
        ("client_id", client_id.to_string()),
    ];
    if let Some(assertion) = assertion {
        form.push((
            "client_assertion_type",
            super::client_assertion::CLIENT_ASSERTION_TYPE.to_string(),
        ));
        form.push(("client_assertion", assertion));
    }
    form
}

/// Refresh an expired access token using the session's refresh_token.
///
/// Discovers the token endpoint from the issuer's OAuth metadata, sends a
/// `grant_type=refresh_token` request with a DPoP proof, and updates the
/// stored session with the new tokens.
///
/// Unlike PDS resource endpoints, the token endpoint response body is read
/// before deciding whether a `dpop-nonce` header indicates a retry — this
/// avoids misinterpreting `invalid_grant` as a nonce requirement when the
/// PDS includes `dpop-nonce` on all error responses.
async fn refresh_access_token(
    http: &reqwest::Client,
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    encryption_key: &crate::plugin::encryption::Keyring,
    oauth_registry: &Arc<OAuthClientRegistry>,
    creds: &mut DpopCredentials,
    slot: &mut RefreshSlot,
) -> Result<Option<String>, AppError> {
    let refresh_token = creds
        .session
        .refresh_token
        .as_deref()
        .ok_or_else(|| AppError::Auth("token expired and no refresh_token available".into()))?;

    let issuer = creds
        .session
        .issuer
        .as_deref()
        .ok_or_else(|| AppError::Auth("token expired and no issuer URL stored".into()))?;

    let token_endpoint = discover_token_endpoint(http, issuer).await?;

    // The client_id the session's tokens were issued to. A loopback client's
    // is its registered `client_id_url`, byte for byte: the authorization
    // server refuses, and deletes, a refresh token presented under any other
    // spelling.
    let client_id_url = lookup_client_id_url(pool, backend, &creds.session.api_client_id).await?;
    let client_id = oauth_registry
        .get_resolved_client_id(&client_id_url)
        .unwrap_or(client_id_url);

    let keys = super::client_keys::load_keys(
        pool,
        backend,
        Some(encryption_key),
        &creds.session.api_client_id,
    )
    .await?;
    let resolved =
        super::client_keys::resolve_signing_key(&keys, creds.session.signing_kid.as_deref())?;

    if creds.session.signing_kid.is_none()
        && let Some(key) = resolved
        && let Err(e) = crate::auth::oauth_store::stamp_signing_kid_if_unset(
            pool,
            backend,
            "happyview_dpop_sessions",
            "id",
            &creds.session.id,
            &key.kid,
        )
        .await
    {
        tracing::warn!(
            error = %e,
            session_id = %creds.session.id,
            "failed to lazily stamp DPoP session signing_kid"
        );
    }

    let assertion = match resolved {
        Some(key) => Some(super::client_assertion::build(
            &key.private_jwk,
            &key.kid,
            &client_id,
            issuer,
        )?),
        None => None,
    };

    // The exchange and saving its answer run as a task of their own, holding
    // the refresh slot, so a request dropped partway (a client gone, a
    // script past its request time) can't stop between the two. A refresh
    // token is spent once the server answers, and an answer never saved
    // leaves the session with a token the server has already used.
    let http = http.clone();
    let pool = pool.clone();
    let encryption_key = *encryption_key.current();
    let refresh_token = refresh_token.to_string();
    let mut owned = creds.clone();
    let held = slot.take();
    let exchange = async move {
        let result = async {
            let (buffered, _) = send_with_nonce_retry(
                NoncePolicy::AuthServer,
                None,
                "token refresh request",
                |nonce| {
                    let proof = generate_dpop_proof_no_ath(
                        &owned.private_jwk,
                        "POST",
                        &token_endpoint,
                        nonce,
                    )?;
                    Ok(http
                        .post(&token_endpoint)
                        .header("DPoP", proof)
                        .header("Content-Type", "application/x-www-form-urlencoded")
                        .form(&build_refresh_form(
                            &refresh_token,
                            &client_id,
                            assertion.clone(),
                        )))
                },
            )
            .await?;

            let status = buffered.status;
            let body = String::from_utf8_lossy(&buffered.body).to_string();
            if status.is_success() {
                return apply_refresh_response(&pool, backend, &encryption_key, &mut owned, &body)
                    .await;
            }
            Err(AppError::Auth(format!(
                "token refresh failed ({status}): {body}"
            )))
        }
        .await;
        (result, owned, held)
    };
    let exchange = tokio::spawn(tracing::Instrument::instrument(
        exchange,
        tracing::Span::current(),
    ));
    let (result, refreshed, held) = exchange
        .await
        .map_err(|e| AppError::Internal(format!("token refresh task failed: {e}")))?;
    *creds = refreshed;
    *slot = held;
    result
}

/// The refresh slot's guard, moved into a refresh's task while it runs and
/// handed back when it ends.
type RefreshSlot = Option<tokio::sync::OwnedMutexGuard<()>>;

/// The scope a DPoP session's authorization server granted, as HappyView read
/// it from a token response of its own.
///
/// The scope an app registers a session with is the app's word, and an access
/// token carries a scope only when its server issues stateless tokens, so
/// neither can authorize anything. A refresh can: the token response carries
/// the granted scope, with any `include:` already expanded. The answer is
/// reused while the session's access token is live, which only a refresh the
/// server accepted can extend; once it lapses the answer is read again, so a
/// grant revoked at the server stops counting within one token lifetime.
///
/// The refresh goes to the issuer the app named only once the user's own PDS
/// lists it, since an app that could pick the issuer could pick the answer.
#[allow(clippy::too_many_arguments)]
pub async fn verified_granted_scope(
    http: &reqwest::Client,
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    encryption_key: &crate::plugin::encryption::Keyring,
    oauth_registry: &Arc<OAuthClientRegistry>,
    plc_url: &str,
    api_client_id: &str,
    user_did: &str,
    dpop_key_id: &str,
) -> Result<String, AppError> {
    let mut slot = Some(
        refresh_lock(api_client_id, user_did, dpop_key_id)
            .lock_owned()
            .await,
    );

    // A live cached answer needs neither the tokens nor the network.
    if let Some((Some(scope), expires_at)) = super::sessions::get_granted_scope_and_expiry(
        pool,
        backend,
        api_client_id,
        user_did,
        dpop_key_id,
    )
    .await?
        && !token_expired(expires_at.as_deref())
    {
        return Ok(scope);
    }

    let mut creds = resolve_credentials(
        http,
        pool,
        backend,
        encryption_key,
        plc_url,
        api_client_id,
        user_did,
        dpop_key_id,
    )
    .await?;

    verify_issuer(http, plc_url, user_did, creds.session.issuer.as_deref()).await?;

    let granted = refresh_access_token(
        http,
        pool,
        backend,
        encryption_key,
        oauth_registry,
        &mut creds,
        &mut slot,
    )
    .await?
    .ok_or_else(|| {
        AppError::Forbidden(
            "the authorization server did not say what it granted this session".into(),
        )
    })?;
    super::sessions::set_granted_scope(
        pool,
        backend,
        api_client_id,
        dpop_key_id,
        user_did,
        Some(&granted),
    )
    .await?;
    Ok(granted)
}

/// How long a refreshed access token is assumed to live when the token
/// response omits `expires_in`.
const UNKNOWN_TOKEN_LIFETIME_SECS: i64 = 300;

/// [`refresh_access_token`], recording the grant the response reports for the
/// session, so a later scope check reuses what the server said rather than
/// refreshing again. A response that reports none leaves no grant on record.
async fn refresh_and_record_grant(
    http: &reqwest::Client,
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    encryption_key: &crate::plugin::encryption::Keyring,
    oauth_registry: &Arc<OAuthClientRegistry>,
    creds: &mut DpopCredentials,
    slot: &mut RefreshSlot,
) -> Result<(), AppError> {
    let granted = refresh_access_token(
        http,
        pool,
        backend,
        encryption_key,
        oauth_registry,
        creds,
        slot,
    )
    .await?;
    super::sessions::set_granted_scope(
        pool,
        backend,
        &creds.session.api_client_id,
        &creds.session.dpop_key_id,
        &creds.session.user_did,
        granted.as_deref(),
    )
    .await
}

/// An unknown expiry counts as expired: it is the case that re-checks.
fn token_expired(expires_at: Option<&str>) -> bool {
    expires_at
        .and_then(|e| chrono::DateTime::parse_from_rfc3339(e).ok())
        .is_none_or(|e| e <= chrono::Utc::now())
}

/// Refuses an issuer the user's PDS does not name as its authorization
/// server, or whose metadata names a different issuer (RFC 8414 §3.3).
async fn verify_issuer(
    http: &reqwest::Client,
    plc_url: &str,
    did: &str,
    issuer: Option<&str>,
) -> Result<(), AppError> {
    let issuer = issuer.ok_or_else(issuer_refused)?;
    let pds = resolve_pds_from_did(http, plc_url, did).await?;
    verify_issuer_of(http, &pds, issuer).await
}

fn issuer_refused() -> AppError {
    AppError::Forbidden("the session's authorization server is not the account's".into())
}

/// [`verify_issuer`] for a PDS already resolved from the account's DID
/// document: `issuer` must be listed by `pds` and name itself.
pub(crate) async fn verify_issuer_of(
    http: &reqwest::Client,
    pds: &str,
    issuer: &str,
) -> Result<(), AppError> {
    let refused = issuer_refused;
    let same = |a: &str, b: &str| a.trim_end_matches('/') == b.trim_end_matches('/');
    let resource_url = format!(
        "{}/.well-known/oauth-protected-resource",
        pds.trim_end_matches('/')
    );
    let resource: serde_json::Value = http
        .get(&resource_url)
        .send()
        .await
        .map_err(|e| AppError::BadGateway(format!("failed to fetch PDS resource metadata: {e}")))?
        .json()
        .await
        .map_err(|e| AppError::BadGateway(format!("invalid PDS resource metadata: {e}")))?;
    let listed = resource["authorization_servers"]
        .as_array()
        .is_some_and(|servers| {
            servers
                .iter()
                .filter_map(|s| s.as_str())
                .any(|s| same(s, issuer))
        });
    if !listed {
        return Err(refused());
    }

    let metadata = fetch_auth_server_metadata(http, issuer).await?;
    if !metadata["issuer"].as_str().is_some_and(|s| same(s, issuer)) {
        return Err(refused());
    }
    Ok(())
}

/// Check if a token endpoint error body indicates a `use_dpop_nonce` error.
fn is_use_dpop_nonce_error(body: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v["error"].as_str().map(|s| s == "use_dpop_nonce"))
        .unwrap_or(false)
}

/// Parse a successful token refresh response body and update the stored session.
///
/// Answers the scope the response reports, when its `sub` is the session's
/// DID: what the authorization server says it granted, which the scope the app
/// registered with is not.
async fn apply_refresh_response(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    encryption_key: &[u8; 32],
    creds: &mut DpopCredentials,
    body: &str,
) -> Result<Option<String>, AppError> {
    let token_resp: serde_json::Value = serde_json::from_str(body)
        .map_err(|e| AppError::Internal(format!("invalid token refresh response: {e}")))?;

    let new_access_token = token_resp["access_token"]
        .as_str()
        .ok_or_else(|| AppError::Internal("refresh response missing access_token".into()))?;

    let new_refresh_token = token_resp["refresh_token"].as_str();

    let expires_in = token_resp["expires_in"].as_u64();
    // A response that omits `expires_in` says nothing about how long the new
    // token lives, and the expiry the app registered with described the token
    // it replaced. Assume a short lifetime, which bounds how long the grant
    // this refresh reports is reused.
    let new_expires_at = (chrono::Utc::now()
        + chrono::Duration::seconds(
            expires_in.map_or(UNKNOWN_TOKEN_LIFETIME_SECS, |secs| secs as i64),
        ))
    .to_rfc3339();

    super::sessions::store_dpop_session(
        pool,
        backend,
        encryption_key,
        &creds.session.id,
        &creds.session.api_client_id,
        &creds.session.dpop_key_id,
        &creds.session.user_did,
        new_access_token,
        new_refresh_token.or(creds.session.refresh_token.as_deref()),
        Some(new_expires_at.as_str()),
        &creds.session.scopes,
        creds.session.pds_url.as_deref(),
        creds.session.issuer.as_deref(),
        creds.session.signing_kid.as_deref(),
    )
    .await?;

    // Update the in-memory credentials
    creds.session.access_token = new_access_token.to_string();
    if let Some(rt) = new_refresh_token {
        creds.session.refresh_token = Some(rt.to_string());
    }
    creds.session.token_expires_at = Some(new_expires_at);

    tracing::info!(
        user_did = %creds.session.user_did,
        api_client_id = %creds.session.api_client_id,
        "refreshed DPoP access token"
    );

    let granted = (token_resp["sub"].as_str() == Some(creds.session.user_did.as_str()))
        .then(|| token_resp["scope"].as_str().map(str::to_string))
        .flatten();
    Ok(granted)
}

/// Revoke a DPoP session's tokens at its authorization server (RFC 7009).
#[allow(clippy::too_many_arguments)]
pub async fn revoke_dpop_session_at_as(
    http: &reqwest::Client,
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    encryption_key: &crate::plugin::encryption::Keyring,
    oauth_registry: &Arc<OAuthClientRegistry>,
    plc_url: &str,
    api_client_id: &str,
    user_did: &str,
    dpop_key_id: &str,
) -> Result<(), AppError> {
    let mut session = super::sessions::get_dpop_session(
        pool,
        backend,
        encryption_key,
        api_client_id,
        user_did,
        dpop_key_id,
    )
    .await?;

    ensure_verified(http, pool, backend, plc_url, &mut session).await?;
    let Some(issuer) = session.issuer.clone() else {
        tracing::debug!(%user_did, "session has no issuer recorded; nothing to revoke");
        return Ok(());
    };

    let metadata = fetch_auth_server_metadata(http, &issuer).await?;
    let Some(revocation_endpoint) = metadata["revocation_endpoint"].as_str() else {
        tracing::debug!(
            %user_did,
            %issuer,
            "authorization server advertises no revocation_endpoint"
        );
        return Ok(());
    };

    // RFC 7009 §2.1: revoking a refresh token SHOULD also invalidate the access
    // tokens derived from it, so the refresh token is the one worth sending.
    let (token, token_type_hint) = match session.refresh_token.as_deref() {
        Some(refresh) => (refresh.to_string(), "refresh_token"),
        None => (session.access_token.clone(), "access_token"),
    };

    let client_id_url = lookup_client_id_url(pool, backend, api_client_id).await?;
    let client_id = oauth_registry
        .get_resolved_client_id(&client_id_url)
        .unwrap_or(client_id_url);

    // Signed by the key that established this session, not by whatever is
    // `current` now — the same pinning a refresh follows. A kid the server does
    // not associate with this session reads as a client mismatch.
    let keys =
        super::client_keys::load_keys(pool, backend, Some(encryption_key), api_client_id).await?;
    let assertion =
        match super::client_keys::resolve_signing_key(&keys, session.signing_kid.as_deref())? {
            Some(key) => Some(super::client_assertion::build(
                &key.private_jwk,
                &key.kid,
                &client_id,
                &issuer,
            )?),
            None => None,
        };

    let mut form: Vec<(&'static str, String)> = vec![
        ("token", token),
        ("token_type_hint", token_type_hint.to_string()),
        ("client_id", client_id),
    ];
    if let Some(assertion) = assertion {
        form.push((
            "client_assertion_type",
            super::client_assertion::CLIENT_ASSERTION_TYPE.to_string(),
        ));
        form.push(("client_assertion", assertion));
    }

    let private_jwk =
        load_dpop_private_jwk(pool, backend, encryption_key, &session.dpop_key_id).await?;

    let (buffered, _) = send_with_nonce_retry(
        NoncePolicy::AuthServer,
        None,
        "token revocation request",
        |nonce| {
            let proof =
                generate_dpop_proof_no_ath(&private_jwk, "POST", revocation_endpoint, nonce)?;
            Ok(http
                .post(revocation_endpoint)
                .header("DPoP", proof)
                .header("Content-Type", "application/x-www-form-urlencoded")
                .form(&form))
        },
    )
    .await?;

    // RFC 7009 §2.2: a token the server does not recognise is already revoked
    // as far as anyone is concerned, and answers 200.
    if buffered.status.is_success() {
        tracing::info!(%user_did, %api_client_id, "revoked session tokens at authorization server");
        return Ok(());
    }

    Err(AppError::Internal(format!(
        "token revocation failed ({}): {}",
        buffered.status,
        String::from_utf8_lossy(&buffered.body)
    )))
}

/// Fetch an OAuth authorization server's metadata document.
async fn fetch_auth_server_metadata(
    http: &reqwest::Client,
    issuer: &str,
) -> Result<serde_json::Value, AppError> {
    let metadata_url = format!(
        "{}/.well-known/oauth-authorization-server",
        issuer.trim_end_matches('/')
    );

    let resp =
        http.get(&metadata_url).send().await.map_err(|e| {
            AppError::Internal(format!("failed to fetch auth server metadata: {e}"))
        })?;

    if !resp.status().is_success() {
        return Err(AppError::Internal(format!(
            "auth server metadata returned {}",
            resp.status()
        )));
    }

    resp.json()
        .await
        .map_err(|e| AppError::Internal(format!("invalid auth server metadata: {e}")))
}

/// Discover the token endpoint from an OAuth authorization server's metadata.
async fn discover_token_endpoint(http: &reqwest::Client, issuer: &str) -> Result<String, AppError> {
    let metadata = fetch_auth_server_metadata(http, issuer).await?;

    metadata["token_endpoint"]
        .as_str()
        .map(|s| s.to_string())
        .ok_or_else(|| AppError::Internal("auth server metadata missing token_endpoint".into()))
}

/// The tokens a refresh returned, for a caller that keeps its own session.
#[derive(Clone, serde::Deserialize)]
pub(crate) struct RefreshedTokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub token_type: Option<String>,
    pub expires_in: Option<i64>,
    pub scope: Option<String>,
    pub sub: Option<String>,
}

/// Leaves the tokens out of logs.
impl std::fmt::Debug for RefreshedTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RefreshedTokens")
            .field("access_token", &"[redacted]")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "[redacted]"),
            )
            .field("token_type", &self.token_type)
            .field("expires_in", &self.expires_in)
            .field("scope", &self.scope)
            .field("sub", &self.sub)
            .finish()
    }
}

/// Refresh a token set at `issuer`'s token endpoint with a DPoP proof from
/// `dpop_private_jwk`, as `client_id`. A confidential client passes
/// `assertion_key` (`(private_jwk, kid)`), and each attempt, nonce retries
/// included, carries its own freshly signed client assertion.
///
/// A refusal is an error naming the status and body as atrium does
/// (`http status: 400 Bad Request, body: …`), so
/// `linked_repos::refresh::classify` reads both alike.
pub(crate) async fn refresh_token_set(
    http: &reqwest::Client,
    issuer: &str,
    refresh_token: &str,
    client_id: &str,
    dpop_private_jwk: &serde_json::Value,
    assertion_key: Option<(&serde_json::Value, &str)>,
) -> Result<RefreshedTokens, AppError> {
    let token_endpoint = discover_token_endpoint(http, issuer).await?;

    let (buffered, _) = send_with_nonce_retry(
        NoncePolicy::AuthServer,
        None,
        "token refresh request",
        |nonce| {
            let assertion = assertion_key
                .map(|(jwk, kid)| super::client_assertion::build(jwk, kid, client_id, issuer))
                .transpose()?;
            let proof =
                generate_dpop_proof_no_ath(dpop_private_jwk, "POST", &token_endpoint, nonce)?;
            Ok(http
                .post(&token_endpoint)
                .header("DPoP", proof)
                .header("Content-Type", "application/x-www-form-urlencoded")
                .form(&build_refresh_form(refresh_token, client_id, assertion)))
        },
    )
    .await?;

    let body = String::from_utf8_lossy(&buffered.body).to_string();
    if !buffered.status.is_success() {
        return Err(AppError::Auth(format!(
            "token refresh failed: http status: {}, body: {body}",
            buffered.status
        )));
    }
    serde_json::from_str(&body)
        .map_err(|e| AppError::Internal(format!("invalid token refresh response: {e}")))
}

/// Look up the client_id_url for an API client by its internal ID.
pub(crate) async fn lookup_client_id_url(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    api_client_id: &str,
) -> Result<String, AppError> {
    let sql = crate::db::adapt_sql(
        "SELECT client_id_url FROM happyview_api_clients WHERE id = ?",
        backend,
    );
    let row: Option<(String,)> = crate::db::query_as(&sql)
        .bind(api_client_id)
        .fetch_optional(pool)
        .await
        .map_err(|e| AppError::Internal(format!("failed to look up API client: {e}")))?;

    row.map(|(url,)| url)
        .ok_or_else(|| AppError::Internal("API client not found".into()))
}

/// Generate a DPoP proof JWT for a PDS request.
pub fn generate_dpop_proof(
    private_jwk: &serde_json::Value,
    method: &str,
    url: &str,
    access_token: &str,
    nonce: Option<&str>,
) -> Result<String, AppError> {
    let ath = URL_SAFE_NO_PAD.encode(Sha256::digest(access_token.as_bytes()));
    generate_dpop_proof_inner(private_jwk, method, url, Some(&ath), nonce)
}

/// Generate a DPoP proof JWT without an `ath` claim (for token endpoint requests).
fn generate_dpop_proof_no_ath(
    private_jwk: &serde_json::Value,
    method: &str,
    url: &str,
    nonce: Option<&str>,
) -> Result<String, AppError> {
    generate_dpop_proof_inner(private_jwk, method, url, None, nonce)
}

fn generate_dpop_proof_inner(
    private_jwk: &serde_json::Value,
    method: &str,
    url: &str,
    ath: Option<&str>,
    nonce: Option<&str>,
) -> Result<String, AppError> {
    let d_b64 = private_jwk["d"]
        .as_str()
        .ok_or_else(|| AppError::Internal("DPoP key missing d parameter".into()))?;
    let x_b64 = private_jwk["x"]
        .as_str()
        .ok_or_else(|| AppError::Internal("DPoP key missing x parameter".into()))?;
    let y_b64 = private_jwk["y"]
        .as_str()
        .ok_or_else(|| AppError::Internal("DPoP key missing y parameter".into()))?;

    let d_bytes = URL_SAFE_NO_PAD
        .decode(d_b64)
        .map_err(|_| AppError::Internal("invalid DPoP key d parameter".into()))?;

    let signing_key = SigningKey::from_slice(&d_bytes[..])
        .map_err(|e| AppError::Internal(format!("invalid DPoP signing key: {e}")))?;

    let public_jwk = serde_json::json!({
        "kty": "EC",
        "crv": "P-256",
        "x": x_b64,
        "y": y_b64,
    });

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();

    let header = serde_json::json!({
        "alg": "ES256",
        "typ": "dpop+jwt",
        "jwk": public_jwk,
    });

    let mut payload = serde_json::json!({
        "htm": method,
        "htu": url,
        "iat": now,
        "jti": format!("{:x}", rand::random::<u64>()),
    });
    if let Some(ath) = ath {
        payload["ath"] = serde_json::json!(ath);
    }
    if let Some(nonce) = nonce {
        payload["nonce"] = serde_json::json!(nonce);
    }

    let header_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header).unwrap());
    let payload_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap());

    let message = format!("{}.{}", header_b64, payload_b64);
    let signature: p256::ecdsa::Signature = signing_key.sign(message.as_bytes());
    let sig_b64 = URL_SAFE_NO_PAD.encode(signature.to_bytes());

    Ok(format!("{}.{}.{}", header_b64, payload_b64, sig_b64))
}

/// Verify that a DPoP access token belongs to `did` by calling
/// `com.atproto.server.getSession` on the DID's own PDS.
///
/// This is the trust anchor for session registration: the caller supplies a
/// `did` and an `access_token`, but nothing proves the token was issued for
/// that DID. We resolve the PDS **authoritatively from the DID document** (never
/// from a client-supplied PDS URL, which an attacker could point at a server
/// that lies), then present the token with a DPoP proof signed by the
/// provisioned key the token is bound to. The PDS reports which DID the token
/// actually belongs to; the caller compares it against the claimed `did`.
///
/// Returns the DID the PDS reports for the token and the PDS URL resolved for
/// `did`, or an auth error if the token is rejected.
pub async fn verify_access_token_did(
    http: &reqwest::Client,
    plc_url: &str,
    private_jwk: &serde_json::Value,
    did: &str,
    access_token: &str,
) -> Result<(String, String), AppError> {
    let pds_url = resolve_pds_from_did(http, plc_url, did).await?;
    let target_url = format!(
        "{}/xrpc/com.atproto.server.getSession",
        pds_url.trim_end_matches('/')
    );

    // The PDS may demand a DPoP nonce, and may rotate it. The previous
    // `nonce.is_none()` guard meant only the *first* challenge was honoured, so
    // a rotation on the retry could never be satisfied.
    let (buffered, _) =
        send_with_nonce_retry(NoncePolicy::Resource, None, "getSession request", |nonce| {
            let proof = generate_dpop_proof(private_jwk, "GET", &target_url, access_token, nonce)?;
            Ok(http
                .get(&target_url)
                .header("Authorization", format!("DPoP {access_token}"))
                .header("DPoP", proof))
        })
        .await?;

    if buffered.status.is_success() {
        let body: serde_json::Value = serde_json::from_slice(&buffered.body)
            .map_err(|e| AppError::Internal(format!("invalid getSession response: {e}")))?;
        return body["did"]
            .as_str()
            .map(|s| (s.to_string(), pds_url.clone()))
            .ok_or_else(|| AppError::Auth("getSession response missing did".into()));
    }

    Err(AppError::Auth(format!(
        "access token verification failed ({})",
        buffered.status
    )))
}

/// Resolve a user's PDS URL from their DID document.
async fn resolve_pds_from_did(
    http: &reqwest::Client,
    plc_url: &str,
    did: &str,
) -> Result<String, AppError> {
    let url = did_document_url(plc_url, did)?;
    pds_from_did_document(http.get(url), did).await
}

fn did_document_url(plc_url: &str, did: &str) -> Result<String, AppError> {
    if did.starts_with("did:plc:") {
        Ok(format!("{}/{}", plc_url.trim_end_matches('/'), did))
    } else if let Some(host) = did.strip_prefix("did:web:") {
        Ok(format!("https://{}/.well-known/did.json", host))
    } else {
        Err(AppError::Internal(format!("unsupported DID method: {did}")))
    }
}

async fn pds_from_did_document(
    request: reqwest::RequestBuilder,
    did: &str,
) -> Result<String, AppError> {
    let resp = request
        .send()
        .await
        .map_err(|e| AppError::Internal(format!("failed to resolve DID: {e}")))?;

    let doc: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| AppError::Internal(format!("failed to parse DID document: {e}")))?;

    let services = doc["service"]
        .as_array()
        .ok_or_else(|| AppError::Internal("DID document missing service array".into()))?;

    for service in services {
        let id = service["id"].as_str().unwrap_or("");
        if (id == "#atproto_pds" || id.ends_with("#atproto_pds"))
            && let Some(endpoint) = service["serviceEndpoint"].as_str()
        {
            return Ok(endpoint.to_string());
        }
    }

    Err(AppError::Internal(format!(
        "no #atproto_pds service found in DID document for {did}"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_pds_ignores_case_default_ports_and_trailing_slashes() {
        assert!(same_pds(
            "https://PDS.example.com/",
            "https://pds.example.com"
        ));
        assert!(same_pds(
            "https://pds.example.com:443",
            "https://pds.example.com/"
        ));
        assert!(!same_pds(
            "https://pds.example.com",
            "https://other.example.com"
        ));
        assert!(!same_pds("https://example.com/a", "https://example.com/b"));
    }

    #[test]
    fn refresh_form_is_unauthenticated_for_a_public_client() {
        let form = build_refresh_form("tok", "https://app.example.com/meta.json", None);
        assert_eq!(form.len(), 3);
        assert!(form.iter().all(|(k, _)| *k != "client_assertion"));
    }

    #[test]
    fn refresh_form_carries_the_assertion_for_a_confidential_client() {
        let form = build_refresh_form(
            "tok",
            "https://app.example.com/meta.json",
            Some("signed.jwt.here".to_string()),
        );
        let get = |name: &str| {
            form.iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| v.clone())
                .unwrap()
        };
        assert_eq!(get("grant_type"), "refresh_token");
        assert_eq!(get("client_assertion"), "signed.jwt.here");
        assert_eq!(
            get("client_assertion_type"),
            "urn:ietf:params:oauth:client-assertion-type:jwt-bearer"
        );
    }

    #[test]
    fn generate_dpop_proof_produces_valid_jwt() {
        let keypair = super::super::keys::generate_dpop_keypair().unwrap();

        let proof = generate_dpop_proof(
            &keypair.private_jwk,
            "POST",
            "https://pds.example.com/xrpc/com.atproto.repo.createRecord",
            "test-access-token",
            None,
        )
        .unwrap();

        let parts: Vec<&str> = proof.split('.').collect();
        assert_eq!(parts.len(), 3);

        let header_bytes = URL_SAFE_NO_PAD.decode(parts[0]).unwrap();
        let header: serde_json::Value = serde_json::from_slice(&header_bytes).unwrap();
        assert_eq!(header["alg"], "ES256");
        assert_eq!(header["typ"], "dpop+jwt");
        assert_eq!(header["jwk"]["kty"], "EC");

        let payload_bytes = URL_SAFE_NO_PAD.decode(parts[1]).unwrap();
        let payload: serde_json::Value = serde_json::from_slice(&payload_bytes).unwrap();
        assert_eq!(payload["htm"], "POST");
        assert_eq!(
            payload["htu"],
            "https://pds.example.com/xrpc/com.atproto.repo.createRecord"
        );
        assert!(payload["iat"].is_number());
        assert!(payload["ath"].is_string());
        assert!(payload["jti"].is_string());
    }

    #[test]
    fn generate_dpop_proof_includes_nonce() {
        let keypair = super::super::keys::generate_dpop_keypair().unwrap();

        let proof = generate_dpop_proof(
            &keypair.private_jwk,
            "POST",
            "https://pds.example.com/xrpc/test",
            "token",
            Some("server-nonce-123"),
        )
        .unwrap();

        let parts: Vec<&str> = proof.split('.').collect();
        let payload_bytes = URL_SAFE_NO_PAD.decode(parts[1]).unwrap();
        let payload: serde_json::Value = serde_json::from_slice(&payload_bytes).unwrap();
        assert_eq!(payload["nonce"], "server-nonce-123");
    }

    #[test]
    fn generate_dpop_proof_no_ath_omits_ath() {
        let keypair = super::super::keys::generate_dpop_keypair().unwrap();

        let proof = generate_dpop_proof_no_ath(
            &keypair.private_jwk,
            "POST",
            "https://auth.example.com/oauth/token",
            None,
        )
        .unwrap();

        let parts: Vec<&str> = proof.split('.').collect();
        let payload_bytes = URL_SAFE_NO_PAD.decode(parts[1]).unwrap();
        let payload: serde_json::Value = serde_json::from_slice(&payload_bytes).unwrap();
        assert!(payload.get("ath").is_none());
        assert!(payload["htm"].is_string());
        assert!(payload["htu"].is_string());
    }

    #[test]
    fn generated_proof_validates_against_own_key() {
        let keypair = super::super::keys::generate_dpop_keypair().unwrap();
        let url = "https://pds.example.com/xrpc/test.method";
        let token = "my-access-token";

        let proof = generate_dpop_proof(&keypair.private_jwk, "POST", url, token, None).unwrap();

        let result = super::super::dpop_proof::validate_dpop_proof(
            &proof,
            "POST",
            url,
            token,
            &keypair.thumbprint,
        );
        assert!(result.is_ok(), "validation failed: {:?}", result.err());
    }

    fn buffered(status: u16, headers: &[(&str, &str)], body: &str) -> BufferedResponse {
        let mut map = reqwest::header::HeaderMap::new();
        for (name, value) in headers {
            map.insert(
                reqwest::header::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                reqwest::header::HeaderValue::from_str(value).unwrap(),
            );
        }
        BufferedResponse {
            status: reqwest::StatusCode::from_u16(status).unwrap(),
            headers: map,
            body: bytes::Bytes::from(body.to_string()),
        }
    }

    // -----------------------------------------------------------------------
    // nonce detection
    // -----------------------------------------------------------------------

    #[test]
    fn nonce_wanted_when_www_authenticate_says_so() {
        let r = buffered(
            401,
            &[
                ("dpop-nonce", "abc"),
                ("www-authenticate", r#"DPoP error="use_dpop_nonce""#),
            ],
            "",
        );
        assert!(r.wants_dpop_nonce());
    }

    #[test]
    fn nonce_wanted_when_body_says_so() {
        let r = buffered(
            400,
            &[("dpop-nonce", "abc")],
            r#"{"error":"use_dpop_nonce"}"#,
        );
        assert!(r.wants_dpop_nonce());
    }

    /// The bug this fixes: PDS implementations attach `dpop-nonce` to every
    /// error response, so a validation failure looked like a nonce challenge
    /// and the write was resent unchanged.
    #[test]
    fn a_validation_error_carrying_a_nonce_is_not_a_nonce_challenge() {
        let r = buffered(
            400,
            &[("dpop-nonce", "abc")],
            r#"{"error":"InvalidRequest","message":"Invalid record"}"#,
        );
        assert!(!r.wants_dpop_nonce());
    }

    /// Deliberate leniency: a bare 401 with a fresh nonce and no other
    /// explanation is what a terse nonce challenge looks like, and refusing it
    /// would break a PDS that simply does not elaborate.
    #[test]
    fn a_bare_401_with_a_nonce_is_treated_as_a_challenge() {
        let r = buffered(401, &[("dpop-nonce", "abc")], "");
        assert!(r.wants_dpop_nonce());
    }

    #[test]
    fn a_401_naming_another_error_is_not_a_nonce_challenge() {
        let r = buffered(401, &[("dpop-nonce", "abc")], r#"{"error":"InvalidToken"}"#);
        assert!(!r.wants_dpop_nonce());
    }

    #[test]
    fn no_nonce_header_means_no_challenge() {
        let r = buffered(401, &[], r#"{"error":"use_dpop_nonce"}"#);
        assert!(!r.wants_dpop_nonce());
    }

    // -----------------------------------------------------------------------
    // token-expiry detection
    // -----------------------------------------------------------------------

    #[test]
    fn invalid_token_detected_from_www_authenticate() {
        let r = buffered(
            401,
            &[("www-authenticate", r#"DPoP error="invalid_token""#)],
            "",
        );
        assert!(r.indicates_invalid_token());
    }

    #[test]
    fn invalid_token_detected_from_atproto_error_names() {
        for name in ["InvalidToken", "ExpiredToken", "invalid_token"] {
            let body = format!(r#"{{"error":"{name}"}}"#);
            assert!(
                buffered(401, &[], &body).indicates_invalid_token(),
                "{name} should be treated as a token problem"
            );
        }
    }

    /// The bug this fixes: every 401 was treated as expiry, so an unrelated
    /// one triggered a refresh — and a refresh returning `invalid_grant`
    /// deletes the session. An authorization failure could destroy a login.
    #[test]
    fn an_unrelated_401_does_not_look_like_an_expired_token() {
        for body in [
            r#"{"error":"AuthMissing","message":"Authentication Required"}"#,
            r#"{"error":"InsufficientScope"}"#,
            r#"{"error":"AccountTakedown"}"#,
        ] {
            assert!(
                !buffered(401, &[], body).indicates_invalid_token(),
                "{body} should not trigger a token refresh"
            );
        }
    }

    #[test]
    fn a_non_401_is_never_an_expired_token() {
        assert!(
            !buffered(400, &[], r#"{"error":"ExpiredToken"}"#).indicates_invalid_token(),
            "only a 401 can mean the token is the problem"
        );
        assert!(!buffered(200, &[], "{}").indicates_invalid_token());
    }

    #[test]
    fn buffered_response_round_trips_status_and_body() {
        let r = buffered(409, &[("content-type", "application/json")], r#"{"a":1}"#);
        let resp = r.into_response().unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::CONFLICT);
        assert_eq!(
            resp.headers().get("content-type").unwrap(),
            "application/json"
        );
    }

    #[test]
    fn is_use_dpop_nonce_error_detects_nonce_error() {
        assert!(is_use_dpop_nonce_error(r#"{"error":"use_dpop_nonce"}"#));
    }

    #[test]
    fn is_use_dpop_nonce_error_rejects_invalid_grant() {
        assert!(!is_use_dpop_nonce_error(
            r#"{"error":"invalid_grant","error_description":"Invalid refresh token"}"#
        ));
    }

    #[test]
    fn is_use_dpop_nonce_error_rejects_garbage() {
        assert!(!is_use_dpop_nonce_error("not json"));
        assert!(!is_use_dpop_nonce_error(""));
        assert!(!is_use_dpop_nonce_error("{}"));
    }

    #[test]
    fn is_invalid_grant_error_matches() {
        let e = AppError::Auth("token refresh failed (400 Bad Request): {\"error\":\"invalid_grant\",\"error_description\":\"Invalid refresh token\"}".into());
        assert!(is_invalid_grant_error(&e));
    }

    #[test]
    fn is_invalid_grant_error_ignores_other_errors() {
        assert!(!is_invalid_grant_error(&AppError::Auth(
            "token expired".into()
        )));
        assert!(!is_invalid_grant_error(&AppError::Internal(
            "something broke".into()
        )));
    }
}
