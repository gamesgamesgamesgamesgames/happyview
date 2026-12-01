//! Who HappyView acts as on the host of a repo that lives on its author's PDS.
//!
//! A native repo is read (sync) and written (the deprecated write bridge) on
//! the author's PDS. HappyView can do that with any of these, in this order:
//!
//! 1. the author's HappyView OAuth session (`happyview_oauth_sessions`), when
//!    its grant covers the space;
//! 2. one of the author's API-client sessions (`happyview_dpop_sessions`),
//!    newest first, whose authorization-server grant covers the space. Only
//!    the grant the authorization server reported counts (`granted_scope`),
//!    never the scopes the app registered;
//! 3. for reads only, a space credential HappyView issues itself as the
//!    space's host, for a space it holds an authority key for.
//!
//! So sync no longer depends on one session row, which a logout, an expiry or
//! a later narrower sign-in could take away.

use atrium_xrpc::http::{HeaderMap, HeaderName, HeaderValue};

use crate::AppState;
use crate::HappyViewOAuthSession;
use crate::error::AppError;
use crate::spaces::types::Space;

/// One way of reaching a native repo's host, held for the length of a sync
/// or a write.
pub enum RepoAccess {
    /// The author's HappyView OAuth session.
    OAuth(Box<HappyViewOAuthSession>),
    /// One of the author's API-client sessions.
    ApiClient {
        api_client_id: String,
        dpop_key_id: String,
        pds: String,
    },
    /// A space credential HappyView issues itself as the space's host.
    Host { pds: String },
}

impl std::fmt::Debug for RepoAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.kind())
    }
}

impl RepoAccess {
    /// What this is, for logs.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::OAuth(_) => "oauth-session",
            Self::ApiClient { .. } => "api-client-session",
            Self::Host { .. } => "host-credential",
        }
    }

    /// The host this calls.
    pub fn pds(&self) -> String {
        match self {
            Self::OAuth(session) => atrium_xrpc::XrpcClient::base_uri(session.as_ref()),
            Self::ApiClient { pds, .. } | Self::Host { pds } => pds.clone(),
        }
    }

    /// GET a space query, sending `send` with it, and answer its JSON body
    /// and the response's headers. A refusal is an error worded as
    /// [`crate::repo::pds::pds_get_json`] words one.
    pub async fn get_json(
        &self,
        state: &AppState,
        space: &Space,
        author_did: &str,
        method: &str,
        params: &[(&str, String)],
        send: Vec<(HeaderName, HeaderValue)>,
    ) -> Result<(serde_json::Value, HeaderMap), AppError> {
        match self {
            Self::OAuth(session) => {
                let request = crate::repo::pds::pds_get_json(state, session, method, params);
                let (body, received) = crate::http_retry::with_headers(send, request).await;
                Ok((body?, received))
            }
            Self::ApiClient {
                api_client_id,
                dpop_key_id,
                ..
            } => {
                let keyring = state.config.keyring().ok_or_else(|| {
                    AppError::Internal("TOKEN_ENCRYPTION_KEY not configured".into())
                })?;
                let query = params
                    .iter()
                    .map(|(k, v)| format!("{}={}", urlencoding::encode(k), urlencoding::encode(v)))
                    .collect::<Vec<_>>()
                    .join("&");
                let extra: Vec<(String, String)> = send
                    .iter()
                    .filter_map(|(k, v)| Some((k.to_string(), v.to_str().ok()?.to_string())))
                    .collect();
                let resp = crate::oauth::pds_write::dpop_pds_get(
                    &state.http,
                    &state.db,
                    state.db_backend,
                    &keyring,
                    &state.oauth,
                    &state.config.plc_url,
                    api_client_id,
                    author_did,
                    dpop_key_id,
                    method,
                    &query,
                    &extra,
                )
                .await?;
                json_answer(resp).await
            }
            Self::Host { pds } => {
                let mut extra = HeaderMap::new();
                for (k, v) in send {
                    extra.insert(k, v);
                }
                let resp = crate::spaces::native_client::host_get(
                    state, space, author_did, pds, method, params, extra,
                )
                .await?;
                json_answer(resp).await
            }
        }
    }

    /// POST a space procedure. A host credential grants reads only, so it
    /// writes nothing. A refusal is answered as the response, for the caller
    /// to word.
    pub async fn post_json(
        &self,
        state: &AppState,
        author_did: &str,
        method: &str,
        body: &serde_json::Value,
    ) -> Result<reqwest::Response, AppError> {
        match self {
            Self::OAuth(session) => {
                crate::repo::pds::pds_post_json_raw(state, session, method, body).await
            }
            Self::ApiClient {
                api_client_id,
                dpop_key_id,
                ..
            } => {
                let keyring = state.config.keyring().ok_or_else(|| {
                    AppError::Internal("TOKEN_ENCRYPTION_KEY not configured".into())
                })?;
                crate::oauth::pds_write::dpop_pds_post(
                    &state.http,
                    &state.db,
                    state.db_backend,
                    &keyring,
                    &state.oauth,
                    &state.config.plc_url,
                    api_client_id,
                    author_did,
                    dpop_key_id,
                    method,
                    body,
                )
                .await
            }
            Self::Host { .. } => Err(AppError::Forbidden(
                "a host credential reads a repo and cannot write to it".into(),
            )),
        }
    }
}

impl RepoAccess {
    /// Upload a blob to the author's PDS (`com.atproto.repo.uploadBlob`),
    /// with `content_type` as its media type, and answer the PDS's JSON
    /// (the blob ref). A refusal is an error carrying its status and body. A
    /// host credential uploads nothing.
    pub async fn post_blob(
        &self,
        state: &AppState,
        author_did: &str,
        content_type: &str,
        blob: axum::body::Bytes,
    ) -> Result<serde_json::Value, AppError> {
        let refused = |status: u16, body: &[u8]| {
            AppError::Internal(format!(
                "the PDS refused a blob upload: {status} {}",
                String::from_utf8_lossy(body)
            ))
        };
        match self {
            Self::OAuth(session) => {
                let resp =
                    crate::repo::pds::pds_post_blob(state, session, content_type, blob).await?;
                let status = resp.status();
                let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
                    .await
                    .map_err(|e| AppError::Internal(format!("failed to read PDS response: {e}")))?;
                if !status.is_success() {
                    return Err(refused(status.as_u16(), &body));
                }
                serde_json::from_slice(&body)
                    .map_err(|e| AppError::Internal(format!("PDS returned invalid JSON: {e}")))
            }
            Self::ApiClient {
                api_client_id,
                dpop_key_id,
                ..
            } => {
                let keyring = state.config.keyring().ok_or_else(|| {
                    AppError::Internal("TOKEN_ENCRYPTION_KEY not configured".into())
                })?;
                let resp = crate::oauth::pds_write::dpop_pds_post_blob(
                    &state.http,
                    &state.db,
                    state.db_backend,
                    &keyring,
                    &state.oauth,
                    &state.config.plc_url,
                    api_client_id,
                    author_did,
                    dpop_key_id,
                    content_type,
                    blob,
                )
                .await?;
                let status = resp.status();
                let body = resp
                    .bytes()
                    .await
                    .map_err(|e| AppError::Internal(format!("failed to read PDS response: {e}")))?;
                if !status.is_success() {
                    return Err(refused(status.as_u16(), &body));
                }
                serde_json::from_slice(&body)
                    .map_err(|e| AppError::Internal(format!("PDS returned invalid JSON: {e}")))
            }
            Self::Host { .. } => Err(AppError::Forbidden(
                "a host credential reads a repo and cannot write to it".into(),
            )),
        }
    }
}

async fn json_answer(resp: reqwest::Response) -> Result<(serde_json::Value, HeaderMap), AppError> {
    let status = resp.status();
    let headers = resp.headers().clone();
    let body = resp
        .bytes()
        .await
        .map_err(|e| AppError::Internal(format!("failed to read PDS response: {e}")))?;
    if !status.is_success() {
        return Err(AppError::Internal(format!(
            "PDS query failed: {status} {}",
            String::from_utf8_lossy(&body)
        )));
    }
    let json = serde_json::from_slice(&body)
        .map_err(|e| AppError::Internal(format!("PDS returned invalid JSON: {e}")))?;
    Ok((json, headers))
}

/// Whether `granted` covers `author_did`'s repo in `space` at all: a `space`
/// permission that reaches the space. The host decides each request.
fn covers(granted: &str, author_did: &str, space: &Space) -> bool {
    happyview_scopes::ScopePermissions::parse(granted).allows_space_for_user(
        author_did,
        &space.type_nsid,
        &space.authority_did,
        &space.skey,
        happyview_scopes::SpaceTarget::Read,
    )
}

/// The author's sessions whose grant covers the space, in the order they are
/// tried: HappyView's own, then API-client sessions, newest first. A session
/// that can't be read is left out, and logged.
pub async fn sessions(state: &AppState, space: &Space, author_did: &str) -> Vec<RepoAccess> {
    let mut out = Vec::new();

    match crate::jobs::native::migrate_space_repo::granted_scope(state, author_did).await {
        Ok(Some(scope)) if covers(&scope, author_did, space) => {
            match crate::repo::get_oauth_session(state, author_did).await {
                Ok(session) => out.push(RepoAccess::OAuth(Box::new(session))),
                Err(e) => {
                    tracing::debug!(author_did, error = %e, "the OAuth session can't be resumed")
                }
            }
        }
        Ok(_) => {}
        Err(e) => tracing::warn!(author_did, error = %e, "could not read the OAuth session"),
    }

    match api_client_sessions(state, author_did).await {
        Ok(rows) => {
            for (api_client_id, dpop_key_id, granted, pds) in rows {
                let (Some(granted), Some(pds)) = (granted, pds) else {
                    continue;
                };
                if covers(&granted, author_did, space) {
                    out.push(RepoAccess::ApiClient {
                        api_client_id,
                        dpop_key_id,
                        pds,
                    });
                }
            }
        }
        Err(e) => tracing::warn!(author_did, error = %e, "could not list API-client sessions"),
    }
    out
}

/// [`sessions`], then the host credential, for a read.
pub async fn readers(state: &AppState, space: &Space, author_did: &str) -> Vec<RepoAccess> {
    let mut out = sessions(state, space, author_did).await;
    match crate::profile::resolve_pds_endpoint(&state.http, &state.config.plc_url, author_did).await
    {
        Ok(pds) => out.push(RepoAccess::Host { pds }),
        Err(e) => tracing::debug!(author_did, error = %e, "the author's PDS can't be resolved"),
    }
    out
}

/// The author's API-client sessions, newest first: client, key, the grant
/// the authorization server reported, and the PDS registration verified.
async fn api_client_sessions(
    state: &AppState,
    author_did: &str,
) -> Result<Vec<(String, String, Option<String>, Option<String>)>, AppError> {
    let sql = crate::db::adapt_sql(
        "SELECT api_client_id, dpop_key_id, granted_scope, pds_url FROM happyview_dpop_sessions \
         WHERE user_did = ? AND verified_at IS NOT NULL ORDER BY updated_at DESC, id DESC",
        state.db_backend,
    );
    crate::db::query_as(&sql)
        .bind(author_did)
        .fetch_all(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to list API-client sessions: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{adapt_sql, now_rfc3339};

    fn space(authority: &str) -> Space {
        Space {
            id: "sp".into(),
            did: authority.into(),
            authority_did: authority.into(),
            creator_did: authority.into(),
            type_nsid: "com.example.forum".into(),
            skey: "main".into(),
            display_name: None,
            description: None,
            read_policy: crate::spaces::types::Policy::MemberList,
            write_policy: crate::spaces::types::Policy::MemberList,
            app_access: crate::spaces::types::AppAccess::Open,
            config: Default::default(),
            revision: None,
            created_at: now_rfc3339(),
            updated_at: now_rfc3339(),
        }
    }

    /// An API-client session for `did`, whose authorization server granted
    /// `granted`, registered with `registered`.
    async fn seed_api_session(
        state: &AppState,
        did: &str,
        n: &str,
        granted: Option<&str>,
        registered: &str,
    ) {
        let now = now_rfc3339();
        let exec = |sql: &str| adapt_sql(sql, state.db_backend);
        crate::db::query(&exec(
            "INSERT INTO happyview_api_clients (id, client_key, client_secret_hash, name, client_id_url, client_uri, redirect_uris, scopes, client_type, is_active, created_by, created_at, updated_at) \
             VALUES (?, ?, '', 'test', ?, '', '[]', '', 'confidential', 1, ?, ?, ?)",
        ))
        .bind(format!("c-{n}"))
        .bind(format!("hvc_{n}"))
        .bind(format!("https://{n}.example"))
        .bind(did)
        .bind(&now)
        .bind(&now)
        .execute(&state.db)
        .await
        .unwrap();
        crate::db::query(&exec(
            "INSERT INTO happyview_dpop_keys (id, provision_id, api_client_id, private_key_enc, jwk_thumbprint, created_at) VALUES (?, ?, ?, ?, ?, ?)",
        ))
        .bind(format!("k-{n}"))
        .bind(format!("p-{n}"))
        .bind(format!("c-{n}"))
        .bind(vec![0u8])
        .bind(format!("t-{n}"))
        .bind(&now)
        .execute(&state.db)
        .await
        .unwrap();
        crate::db::query(&exec(
            "INSERT INTO happyview_dpop_sessions (id, api_client_id, dpop_key_id, user_did, access_token_enc, scopes, granted_scope, pds_url, verified_at, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, 'https://pds.example', ?, ?, ?)",
        ))
        .bind(format!("s-{n}"))
        .bind(format!("c-{n}"))
        .bind(format!("k-{n}"))
        .bind(did)
        .bind(vec![0u8])
        .bind(registered)
        .bind(granted)
        .bind(&now)
        .bind(&now)
        .bind(&now)
        .execute(&state.db)
        .await
        .unwrap();
    }

    const GRANT: &str = "atproto space:com.example.forum?collection=com.example.forum.post";

    fn kinds(access: &[RepoAccess]) -> Vec<String> {
        access
            .iter()
            .map(|a| match a {
                RepoAccess::ApiClient { api_client_id, .. } => api_client_id.clone(),
                other => other.kind().to_string(),
            })
            .collect()
    }

    /// Only an API-client session whose authorization server granted the
    /// space is used; the scopes an app registered don't count, and neither
    /// does a grant for another space type.
    #[tokio::test]
    async fn only_a_granted_space_scope_makes_an_api_client_session_usable() {
        for (pool, backend) in crate::test_support::test_pools().await {
            let state = crate::test_support::test_state_with_pool_on(pool, backend);
            let n = uuid::Uuid::new_v4().simple().to_string();
            let did = format!("did:plc:{}", &n[..24]);
            seed_api_session(&state, &did, &format!("{n}a"), Some(GRANT), "atproto").await;
            seed_api_session(&state, &did, &format!("{n}b"), Some("atproto"), GRANT).await;
            seed_api_session(
                &state,
                &did,
                &format!("{n}c"),
                Some("atproto space:com.example.chat?collection=com.example.chat.msg"),
                "atproto",
            )
            .await;
            seed_api_session(&state, &did, &format!("{n}d"), None, GRANT).await;

            let found = sessions(&state, &space(&did), &did).await;
            assert_eq!(kinds(&found), vec![format!("c-{n}a")], "{backend:?}");
        }
    }

    #[tokio::test]
    async fn a_host_credential_uploads_no_blob() {
        let state = crate::test_support::test_state_with_pool(
            crate::test_support::migrated_memory_pool().await,
        );
        let host = RepoAccess::Host {
            pds: "https://pds.example".into(),
        };
        let err = host
            .post_blob(
                &state,
                "did:plc:a",
                "image/png",
                axum::body::Bytes::from_static(b"x"),
            )
            .await
            .expect_err("a host credential is read-only");
        assert!(matches!(err, AppError::Forbidden(_)), "{err:?}");
    }

    /// HappyView's own session counts only when its grant covers the space:
    /// a narrower sign-in's doesn't.
    #[tokio::test]
    async fn a_session_without_the_space_grant_is_not_used() {
        for (pool, backend) in crate::test_support::test_pools().await {
            let state = crate::test_support::test_state_with_pool_on(pool, backend);
            let n = uuid::Uuid::new_v4().simple().to_string();
            let did = format!("did:plc:{}", &n[..24]);
            let data = serde_json::json!({ "token_set": { "scope": "atproto" } }).to_string();
            crate::db::query(&adapt_sql(
                "INSERT INTO happyview_oauth_sessions (did, session_data) VALUES (?, ?)",
                state.db_backend,
            ))
            .bind(&did)
            .bind(&data)
            .execute(&state.db)
            .await
            .unwrap();

            assert!(sessions(&state, &space(&did), &did).await.is_empty());
        }
    }
}
