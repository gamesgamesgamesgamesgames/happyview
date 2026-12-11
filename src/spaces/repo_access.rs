//! Who HappyView acts as on the host of a repo that lives on its author's PDS.
//!
//! A native repo is read (sync) and written (the deprecated write bridge) on
//! the author's PDS.
//!
//! **Reads** ([`readers`]) try, in order:
//!
//! 1. a space credential HappyView issues itself as the space's host, for a
//!    space it holds an authority key for. It needs no user's tokens;
//! 2. the author's HappyView OAuth session, when its grant covers the space;
//! 3. a few of the author's API-client sessions (`happyview_dpop_sessions`) of
//!    active apps, newest first, whose access token is current and whose
//!    authorization-server grant covers the space. Only the grant the
//!    authorization server reported counts (`granted_scope`), never the
//!    scopes the app registered. A read never refreshes an app's tokens.
//!
//! **Writes** ([`writer`]) use only the caller's own session: an app's write
//! goes through that app's session for the author, and a write from HappyView
//! itself (its dashboard, a space credential, a plugin) through HappyView's
//! OAuth session. The session's grant must permit the write.
//!
//! So sync no longer depends on one session row, which a logout, an expiry or
//! a later narrower sign-in could take away.

use atrium_xrpc::http::{HeaderMap, HeaderName, HeaderValue};

use crate::AppState;
use crate::HappyViewOAuthSession;
use crate::error::AppError;
use crate::spaces::native_client::HostKey;
use crate::spaces::types::Space;

/// How many API-client sessions a read tries.
const MAX_API_CLIENT_READERS: usize = 2;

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
    Host { pds: String, key: HostKey },
    /// The space credential the host of a space HappyView handed to another
    /// PDS gave it as a syncer, with the key it is bound to. Read-only.
    Syncer {
        pds: String,
        credential: zeroize::Zeroizing<String>,
        key: p256::ecdsa::SigningKey,
    },
}

/// Whether a read may refresh an API-client session's tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenRefresh {
    /// Never. The session may be another app's, as one from [`readers`] is.
    Never,
    /// Refresh as a write does. The caller holds this session to act with,
    /// as a migration job holds the session it was enqueued for.
    OwnSession,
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
            Self::Syncer { .. } => "syncer-credential",
        }
    }

    /// The host this calls, without a trailing slash.
    pub fn pds(&self) -> String {
        let pds = match self {
            Self::OAuth(session) => atrium_xrpc::XrpcClient::base_uri(session.as_ref()),
            Self::ApiClient { pds, .. } | Self::Host { pds, .. } | Self::Syncer { pds, .. } => {
                pds.clone()
            }
        };
        pds.trim_end_matches('/').to_string()
    }

    /// GET a space query, sending `send` with it, and answer its JSON body
    /// and the response's headers. A refusal is an error worded as
    /// [`crate::repo::pds::pds_get_json`] words one. An API-client session's
    /// tokens are never refreshed here.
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
                let (query, extra) = (query_of(params), header_pairs(&send));
                let resp = crate::oauth::pds_write::dpop_pds_get_unrefreshed(
                    &state.http,
                    &state.db,
                    state.db_backend,
                    &keyring,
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
            Self::Host { pds, key } => {
                let mut extra = HeaderMap::new();
                for (k, v) in send {
                    extra.insert(k, v);
                }
                let resp = crate::spaces::native_client::host_get(
                    state, space, key, author_did, pds, method, params, extra,
                )
                .await?;
                json_answer(resp).await
            }
            Self::Syncer {
                pds,
                credential,
                key,
            } => {
                let mut extra = HeaderMap::new();
                for (k, v) in send {
                    extra.insert(k, v);
                }
                // The credential names the space in the `at:space/` form, as
                // this instance asked for it, so the space is always sent in
                // that form. Another form couldn't match it, so a refusal of
                // the form isn't passed on as one: retrying in the other form
                // would only be refused again.
                let params: Vec<(&str, String)> = params
                    .iter()
                    .map(|(k, v)| {
                        if *k == "space" {
                            (*k, crate::spaces::UriForm::AtSpace.write(v))
                        } else {
                            (*k, v.clone())
                        }
                    })
                    .collect();
                let resp = crate::spaces::native_client::credential_get(
                    state, credential, key, author_did, pds, method, &params, extra,
                )
                .await
                .map_err(|e| {
                    if crate::spaces::pds_support::refuses_space_uri_form(&e) {
                        AppError::BadGateway(format!(
                            "{pds} refused the space in the form this instance's sync credential names"
                        ))
                    } else {
                        e
                    }
                })?;
                json_answer(resp).await
            }
        }
    }

    /// [`Self::get_json`] or [`Self::get_json_refreshing`], as `refresh` says.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn get_json_with(
        &self,
        refresh: TokenRefresh,
        state: &AppState,
        space: &Space,
        author_did: &str,
        method: &str,
        params: &[(&str, String)],
        send: Vec<(HeaderName, HeaderValue)>,
    ) -> Result<(serde_json::Value, HeaderMap), AppError> {
        match refresh {
            TokenRefresh::Never => {
                self.get_json(state, space, author_did, method, params, send)
                    .await
            }
            TokenRefresh::OwnSession => {
                self.get_json_refreshing(state, space, author_did, method, params, send)
                    .await
            }
        }
    }

    /// [`Self::get_json`], refreshing an API-client session's tokens as a
    /// write does: first when the access token has expired or its expiry
    /// isn't known, and again if the PDS refuses it as invalid or expired.
    /// For a caller that holds this session to act with, such as a migration
    /// job, whose reads must not fail when a token lapses mid-run. Never for
    /// a session from [`readers`], which may be another app's.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn get_json_refreshing(
        &self,
        state: &AppState,
        space: &Space,
        author_did: &str,
        method: &str,
        params: &[(&str, String)],
        send: Vec<(HeaderName, HeaderValue)>,
    ) -> Result<(serde_json::Value, HeaderMap), AppError> {
        let Self::ApiClient {
            api_client_id,
            dpop_key_id,
            ..
        } = self
        else {
            return self
                .get_json(state, space, author_did, method, params, send)
                .await;
        };
        let keyring = state
            .config
            .keyring()
            .ok_or_else(|| AppError::Internal("TOKEN_ENCRYPTION_KEY not configured".into()))?;
        crate::oauth::pds_write::refresh_if_expired(
            &state.http,
            &state.db,
            state.db_backend,
            &keyring,
            &state.oauth,
            &state.config.plc_url,
            api_client_id,
            author_did,
            dpop_key_id,
        )
        .await?;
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
            &query_of(params),
            &header_pairs(&send),
        )
        .await?;
        json_answer(resp).await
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
            Self::Host { .. } | Self::Syncer { .. } => Err(AppError::Forbidden(
                "a space credential reads a repo and cannot write to it".into(),
            )),
        }
    }

    /// For a caller that already holds the access it may write with, such as
    /// a migration job's own session: never one from [`readers`], which may
    /// be another app's. A forwarded write takes its access from [`writer`].
    ///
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
        let (status, body) = match self {
            Self::OAuth(session) => {
                let resp =
                    crate::repo::pds::pds_post_blob(state, session, content_type, blob).await?;
                let status = resp.status().as_u16();
                let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
                    .await
                    .map_err(|e| AppError::Internal(format!("failed to read PDS response: {e}")))?;
                (status, body)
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
                let status = resp.status().as_u16();
                let body = resp
                    .bytes()
                    .await
                    .map_err(|e| AppError::Internal(format!("failed to read PDS response: {e}")))?;
                (status, body)
            }
            Self::Host { .. } | Self::Syncer { .. } => {
                return Err(AppError::Forbidden(
                    "a space credential reads a repo and cannot write to it".into(),
                ));
            }
        };
        if !(200..300).contains(&status) {
            return Err(refused(status, &body));
        }
        serde_json::from_slice(&body)
            .map_err(|e| AppError::Internal(format!("PDS returned invalid JSON: {e}")))
    }
}

/// `params` as a query string.
fn query_of(params: &[(&str, String)]) -> String {
    params
        .iter()
        .map(|(k, v)| format!("{}={}", urlencoding::encode(k), urlencoding::encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// Headers as the DPoP request functions take them.
fn header_pairs(headers: &[(HeaderName, HeaderValue)]) -> Vec<(String, String)> {
    headers
        .iter()
        .filter_map(|(k, v)| Some((k.to_string(), v.to_str().ok()?.to_string())))
        .collect()
}

/// The sync credential for a space this instance handed to another PDS,
/// pointed at `author_did`'s PDS.
async fn syncer(
    state: &AppState,
    space: &Space,
    author_did: &str,
) -> Result<Option<RepoAccess>, AppError> {
    let Some(held) = crate::spaces::handoff::store::sync_credential(state, &space.id).await? else {
        return Ok(None);
    };
    // An expired credential would only be refused. The hand-off's watcher
    // renews it before it runs out; one that lapsed anyway is left out until
    // then, and the watcher alerts on a renewal that fails.
    let expired = held
        .expires_at
        .as_deref()
        .and_then(|e| chrono::DateTime::parse_from_rfc3339(e).ok())
        .is_some_and(|e| e.with_timezone(&chrono::Utc) <= chrono::Utc::now());
    if expired {
        tracing::debug!(space_id = %space.id, "the sync credential has expired; waiting for its renewal");
        return Ok(None);
    }
    let pds = crate::profile::resolve_pds_endpoint(&state.http, &state.config.plc_url, author_did)
        .await?;
    Ok(Some(RepoAccess::Syncer {
        pds: pds.trim_end_matches('/').to_string(),
        credential: held.credential,
        key: held.key,
    }))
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

/// Who a forwarded write is made for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteCaller {
    /// An app, by its session for the author.
    ApiClient {
        api_client_id: String,
        dpop_key_id: String,
    },
    /// HappyView itself: its dashboard, a space credential, a plugin.
    HappyView,
    /// An app whose session can't be named. Writes through no session.
    Unknown,
}

tokio::task_local! {
    static WRITE_CALLER: WriteCaller;
}

/// Run `fut` with writes forwarded for `caller`. Outside one, a write goes
/// through no session: every path that forwards writes names its caller.
pub async fn as_caller<F: std::future::Future>(caller: WriteCaller, fut: F) -> F::Output {
    WRITE_CALLER.scope(caller, fut).await
}

fn current_caller() -> WriteCaller {
    WRITE_CALLER
        .try_with(Clone::clone)
        .unwrap_or(WriteCaller::Unknown)
}

/// The caller a plugin's write is made for. A plugin running for a request
/// writes for that request's caller, by the session it authenticated with.
/// One with no request behind it (a job, a schedule) is code the operator
/// configured, acting as HappyView, and writes with HappyView's session.
pub fn caller_of_plugin(session: Option<&crate::plugin::caller::CallerSession>) -> WriteCaller {
    let Some(session) = session else {
        return WriteCaller::HappyView;
    };
    match Some(session.pds_auth.as_ref()) {
        Some(crate::repo::pds::PdsAuth::Dpop {
            api_client_id,
            dpop_key_id,
            ..
        }) => WriteCaller::ApiClient {
            api_client_id: api_client_id.clone(),
            dpop_key_id: dpop_key_id.clone(),
        },
        Some(crate::repo::pds::PdsAuth::OAuth(_)) => WriteCaller::HappyView,
        // The in-process PDS of a test run, which forwards no write.
        Some(crate::repo::pds::PdsAuth::Fake(_)) | None => WriteCaller::Unknown,
    }
}

/// The caller an XRPC request writes for: the app and session it
/// authenticated with, or HappyView for a request with no app.
pub async fn caller_of(
    state: &AppState,
    claims: &crate::auth::middleware::XrpcClaims,
) -> WriteCaller {
    let Some(identity) = claims.identity.as_ref() else {
        return WriteCaller::HappyView;
    };
    match (identity.client_key(), identity.dpop_key_id()) {
        (None, _) => WriteCaller::HappyView,
        (Some(client_key), Some(dpop_key_id)) => {
            match crate::repo::get_dpop_client_id(state, client_key).await {
                Ok(api_client_id) => WriteCaller::ApiClient {
                    api_client_id,
                    dpop_key_id: dpop_key_id.to_string(),
                },
                Err(_) => WriteCaller::Unknown,
            }
        }
        // A sign-in through an app's client id: a cookie session, whose
        // session is HappyView's own OAuth session.
        (Some(_), None) => WriteCaller::HappyView,
    }
}

/// What a write needs a grant for: every entry, each met by any one of its
/// `(action, collection)` alternatives (a putRecord creates or updates). Empty
/// means the write names no collection, and a grant to create or delete
/// some record in the space is needed.
pub type WriteTargets = Vec<Vec<(happyview_scopes::SpaceAction, String)>>;

/// The targets of a forwarded write's body.
pub fn write_targets(method: &str, body: &serde_json::Value) -> WriteTargets {
    use happyview_scopes::SpaceAction::{Create, Delete, Update};
    let collection = |v: &serde_json::Value| {
        v.get("collection")
            .and_then(|c| c.as_str())
            .unwrap_or_default()
            .to_string()
    };
    match method {
        "com.atproto.space.createRecord" => vec![vec![(Create, collection(body))]],
        // Creates or updates, as the record is there or not; the route asks
        // for the one it does.
        "com.atproto.space.putRecord" => {
            vec![vec![(Create, collection(body)), (Update, collection(body))]]
        }
        "com.atproto.space.deleteRecord" => vec![vec![(Delete, collection(body))]],
        "com.atproto.space.applyWrites" => body
            .get("writes")
            .and_then(|w| w.as_array())
            .into_iter()
            .flatten()
            .filter_map(|w| {
                let kind = w.get("$type").and_then(|t| t.as_str())?;
                let action = if kind.ends_with("#create") {
                    Create
                } else if kind.ends_with("#update") {
                    Update
                } else if kind.ends_with("#delete") {
                    Delete
                } else {
                    return None;
                };
                Some(vec![(action, collection(w))])
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Whether `granted` reaches `author_did`'s repo in `space` at all.
fn covers_read(granted: &str, author_did: &str, space: &Space) -> bool {
    happyview_scopes::ScopePermissions::parse(granted).allows_space_for_user(
        author_did,
        &space.type_nsid,
        &space.authority_did,
        &space.skey,
        happyview_scopes::SpaceTarget::Read,
    )
}

/// Whether `granted` permits every one of `targets` in the repo, a bare
/// grant taking the space type's `declared` collections, as the space routes
/// check it. With no targets, a grant to create or delete some record in the
/// space is needed.
fn covers_write(
    granted: &str,
    author_did: &str,
    space: &Space,
    declared: &[String],
    targets: &WriteTargets,
) -> bool {
    use crate::spaces::scope::{grants_action_somewhere, grants_cover};
    use happyview_scopes::SpaceAction::{Create, Delete};
    if targets.is_empty() {
        return [Create, Delete].into_iter().any(|action| {
            grants_action_somewhere(
                granted,
                author_did,
                declared,
                &space.type_nsid,
                &space.authority_did,
                &space.skey,
                action,
            )
        });
    }
    targets.iter().all(|alternatives| {
        alternatives.iter().any(|(action, collection)| {
            grants_cover(
                granted,
                author_did,
                declared,
                &space.type_nsid,
                &space.authority_did,
                &space.skey,
                happyview_scopes::SpaceTarget::Write {
                    action: *action,
                    collection,
                },
            )
        })
    })
}

/// HappyView's own session for the author, when its grant passes `ok`.
async fn oauth_session(
    state: &AppState,
    author_did: &str,
    ok: impl Fn(&str) -> bool,
) -> Option<RepoAccess> {
    match crate::jobs::native::migrate_space_repo::granted_scope(state, author_did).await {
        Ok(Some(scope)) if ok(&scope) => {
            match crate::repo::get_oauth_session(state, author_did).await {
                Ok(session) => Some(RepoAccess::OAuth(Box::new(session))),
                Err(e) => {
                    tracing::debug!(author_did, error = %e, "the OAuth session can't be resumed");
                    None
                }
            }
        }
        Ok(_) => None,
        Err(e) => {
            tracing::warn!(author_did, error = %e, "could not read the OAuth session");
            None
        }
    }
}

/// The ways to read the author's repo in the space, in the order to try them.
pub async fn readers(state: &AppState, space: &Space, author_did: &str) -> Vec<RepoAccess> {
    let mut out = Vec::new();

    match crate::spaces::native_client::host_credential_key(state, space).await {
        Ok(key) => match crate::profile::resolve_pds_endpoint(
            &state.http,
            &state.config.plc_url,
            author_did,
        )
        .await
        {
            Ok(pds) => out.push(RepoAccess::Host {
                pds: pds.trim_end_matches('/').to_string(),
                key,
            }),
            Err(e) => tracing::debug!(author_did, error = %e, "the author's PDS can't be resolved"),
        },
        // A space handed to another PDS: the credential its new host gave
        // this instance as a syncer.
        Err(AppError::XrpcError {
            code: "SpaceMoved", ..
        }) => match syncer(state, space, author_did).await {
            Ok(Some(access)) => out.push(access),
            Ok(None) => tracing::debug!(space_id = %space.id, "no sync credential for the space"),
            Err(e) => {
                tracing::debug!(space_id = %space.id, error = %e, "no sync credential for the space")
            }
        },
        Err(e) => {
            tracing::debug!(space_id = %space.id, error = %e, "no host credential for the space")
        }
    }

    if let Some(access) =
        oauth_session(state, author_did, |g| covers_read(g, author_did, space)).await
    {
        out.push(access);
    }

    match api_client_sessions(state, author_did).await {
        Ok(rows) => {
            let now = chrono::Utc::now();
            out.extend(
                rows.into_iter()
                    .filter(|row| {
                        // A read never refreshes, so an expired token is no use.
                        row.expires_at
                            .as_deref()
                            .and_then(|e| chrono::DateTime::parse_from_rfc3339(e).ok())
                            .is_some_and(|e| e > now)
                            && row
                                .granted
                                .as_deref()
                                .is_some_and(|g| covers_read(g, author_did, space))
                    })
                    .filter_map(|row| {
                        Some(RepoAccess::ApiClient {
                            api_client_id: row.api_client_id,
                            dpop_key_id: row.dpop_key_id,
                            pds: row.pds?.trim_end_matches('/').to_string(),
                        })
                    })
                    .take(MAX_API_CLIENT_READERS),
            );
        }
        Err(e) => tracing::warn!(author_did, error = %e, "could not list API-client sessions"),
    }
    out
}

/// The session a write to the author's repo in the space goes through, for
/// the current caller ([`as_caller`]): the calling app's own session for the
/// author, or HappyView's own. `None` when that session isn't there or its
/// grant doesn't permit `targets`. Never another app's session.
pub async fn writer(
    state: &AppState,
    space: &Space,
    author_did: &str,
    targets: &WriteTargets,
) -> Result<Option<RepoAccess>, AppError> {
    let caller = current_caller();
    if caller == WriteCaller::Unknown {
        return Ok(None);
    }
    let declared = crate::spaces::scope::declared_collections(state, &space.type_nsid).await;
    match caller {
        WriteCaller::HappyView => Ok(oauth_session(state, author_did, |g| {
            covers_write(g, author_did, space, &declared, targets)
        })
        .await),
        WriteCaller::Unknown => Ok(None),
        WriteCaller::ApiClient {
            api_client_id,
            dpop_key_id,
        } => {
            let Some(pds) =
                active_session_pds(state, &api_client_id, author_did, &dpop_key_id).await?
            else {
                return Ok(None);
            };
            let Some(keyring) = state.config.keyring() else {
                return Ok(None);
            };
            // The grant as the authorization server reported it in the
            // current token's lifetime.
            let granted = match crate::oauth::pds_write::verified_granted_scope(
                &state.http,
                &state.db,
                state.db_backend,
                &keyring,
                &state.oauth,
                &state.config.plc_url,
                &api_client_id,
                author_did,
                &dpop_key_id,
            )
            .await
            {
                Ok(granted) => granted,
                Err(e) => {
                    tracing::debug!(author_did, error = %e, "no current grant for the session");
                    return Ok(None);
                }
            };
            if !covers_write(&granted, author_did, space, &declared, targets) {
                return Ok(None);
            }
            Ok(Some(RepoAccess::ApiClient {
                api_client_id,
                dpop_key_id,
                pds: pds.trim_end_matches('/').to_string(),
            }))
        }
    }
}

/// One of the author's API-client sessions.
struct ApiSessionRow {
    api_client_id: String,
    dpop_key_id: String,
    granted: Option<String>,
    expires_at: Option<String>,
    pds: Option<String>,
}

/// The author's verified sessions with active apps, newest first.
async fn api_client_sessions(
    state: &AppState,
    author_did: &str,
) -> Result<Vec<ApiSessionRow>, AppError> {
    let sql = crate::db::adapt_sql(
        "SELECT s.api_client_id, s.dpop_key_id, s.granted_scope, s.token_expires_at, s.pds_url \
         FROM happyview_dpop_sessions s \
         JOIN happyview_api_clients c ON c.id = s.api_client_id AND c.is_active = 1 \
         WHERE s.user_did = ? AND s.verified_at IS NOT NULL \
         ORDER BY s.updated_at DESC, s.id DESC",
        state.db_backend,
    );
    #[allow(clippy::type_complexity)]
    let rows: Vec<(
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
    )> = crate::db::query_as(&sql)
        .bind(author_did)
        .fetch_all(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to list API-client sessions: {e}")))?;
    Ok(rows
        .into_iter()
        .map(
            |(api_client_id, dpop_key_id, granted, expires_at, pds)| ApiSessionRow {
                api_client_id,
                dpop_key_id,
                granted,
                expires_at,
                pds,
            },
        )
        .collect())
}

/// The verified PDS of one session, when its app is active.
async fn active_session_pds(
    state: &AppState,
    api_client_id: &str,
    author_did: &str,
    dpop_key_id: &str,
) -> Result<Option<String>, AppError> {
    let sql = crate::db::adapt_sql(
        "SELECT s.pds_url FROM happyview_dpop_sessions s \
         JOIN happyview_api_clients c ON c.id = s.api_client_id AND c.is_active = 1 \
         WHERE s.api_client_id = ? AND s.user_did = ? AND s.dpop_key_id = ? \
         AND s.verified_at IS NOT NULL",
        state.db_backend,
    );
    let row: Option<(Option<String>,)> = crate::db::query_as(&sql)
        .bind(api_client_id)
        .bind(author_did)
        .bind(dpop_key_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to read a session: {e}")))?;
    Ok(row.and_then(|(pds,)| pds))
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

    fn in_an_hour() -> String {
        (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339()
    }

    /// An API-client session `c-{n}`/`k-{n}` for `did`, whose authorization
    /// server granted `granted`, registered with `registered`, its token
    /// expiring at `expires_at`.
    async fn seed_api_session(
        state: &AppState,
        did: &str,
        n: &str,
        granted: Option<&str>,
        registered: &str,
        expires_at: &str,
    ) {
        let now = now_rfc3339();
        let sql = |sql: &str| adapt_sql(sql, state.db_backend);
        crate::db::query(&sql(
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
        crate::db::query(&sql(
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
        crate::db::query(&sql(
            "INSERT INTO happyview_dpop_sessions (id, api_client_id, dpop_key_id, user_did, access_token_enc, scopes, granted_scope, token_expires_at, pds_url, verified_at, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'https://pds.example/', ?, ?, ?)",
        ))
        .bind(format!("s-{n}"))
        .bind(format!("c-{n}"))
        .bind(format!("k-{n}"))
        .bind(did)
        .bind(vec![0u8])
        .bind(registered)
        .bind(granted)
        .bind(expires_at)
        .bind(&now)
        .bind(&now)
        .bind(&now)
        .execute(&state.db)
        .await
        .unwrap();
    }

    async fn deactivate(state: &AppState, n: &str) {
        crate::db::query(&adapt_sql(
            "UPDATE happyview_api_clients SET is_active = 0 WHERE id = ?",
            state.db_backend,
        ))
        .bind(format!("c-{n}"))
        .execute(&state.db)
        .await
        .unwrap();
    }

    const GRANT: &str = "atproto space:com.example.forum?collection=com.example.forum.post";
    const READ_ONLY: &str =
        "atproto space:com.example.forum?collection=com.example.forum.post&action=read";

    fn names(access: &[RepoAccess]) -> Vec<String> {
        access
            .iter()
            .map(|a| match a {
                RepoAccess::ApiClient { api_client_id, .. } => api_client_id.clone(),
                other => other.kind().to_string(),
            })
            .collect()
    }

    fn create() -> WriteTargets {
        vec![vec![(
            happyview_scopes::SpaceAction::Create,
            "com.example.forum.post".to_string(),
        )]]
    }

    /// Declare `com.example.forum` as a space type whose records are
    /// `com.example.forum.post`.
    async fn declare_forum(state: &AppState) {
        let parsed = crate::lexicon::ParsedLexicon::parse(
            serde_json::json!({
                "lexicon": 1,
                "id": "com.example.forum",
                "defs": { "main": {
                    "type": "space",
                    "key": "any",
                    "name": "Forum",
                    "collections": ["com.example.forum.post"],
                }},
            }),
            1,
            None,
        )
        .unwrap();
        state.lexicons.upsert(parsed).await;
    }

    async fn written_by(
        state: &AppState,
        did: &str,
        caller: WriteCaller,
        targets: WriteTargets,
    ) -> Option<String> {
        as_caller(caller, writer(state, &space(did), did, &targets))
            .await
            .unwrap()
            .map(|a| names(&[a]).remove(0))
    }

    /// Reads use active apps' sessions whose authorization server granted the
    /// space and whose token is current: not registered-only scopes, another
    /// space type's grant, an expired token or a deactivated app.
    #[tokio::test]
    async fn a_read_uses_only_current_granted_sessions_of_active_apps() {
        for (pool, backend) in crate::test_support::test_pools().await {
            let state = crate::test_support::test_state_with_pool_on(pool, backend);
            let n = uuid::Uuid::new_v4().simple().to_string();
            let did = format!("did:plc:{}", &n[..24]);
            let hour = in_an_hour();
            let ok = format!("{n}a");
            seed_api_session(&state, &did, &ok, Some(GRANT), "atproto", &hour).await;
            seed_api_session(
                &state,
                &did,
                &format!("{n}b"),
                Some("atproto"),
                GRANT,
                &hour,
            )
            .await;
            seed_api_session(
                &state,
                &did,
                &format!("{n}c"),
                Some("atproto space:com.example.chat?collection=com.example.chat.msg"),
                "atproto",
                &hour,
            )
            .await;
            seed_api_session(
                &state,
                &did,
                &format!("{n}d"),
                Some(GRANT),
                "atproto",
                "2020-01-01T00:00:00+00:00",
            )
            .await;
            seed_api_session(
                &state,
                &did,
                &format!("{n}e"),
                Some(GRANT),
                "atproto",
                &hour,
            )
            .await;
            deactivate(&state, &format!("{n}e")).await;

            let found = readers(&state, &space(&did), &did).await;
            assert_eq!(names(&found), vec![format!("c-{ok}")], "{backend:?}");
            assert_eq!(found[0].pds(), "https://pds.example");
        }
    }

    /// An app's write goes through its own session for the author, never
    /// another app's, however well the other's grant covers it.
    #[tokio::test]
    async fn an_apps_write_never_uses_another_apps_session() {
        for (pool, backend) in crate::test_support::test_pools().await {
            let state = crate::test_support::test_state_with_pool_on(pool, backend);
            let n = uuid::Uuid::new_v4().simple().to_string();
            let did = format!("did:plc:{}", &n[..24]);
            let (a, b) = (format!("{n}a"), format!("{n}b"));
            seed_api_session(&state, &did, &a, Some(GRANT), "atproto", &in_an_hour()).await;
            seed_api_session(&state, &did, &b, Some("atproto"), "atproto", &in_an_hour()).await;

            let as_app = |n: &str| WriteCaller::ApiClient {
                api_client_id: format!("c-{n}"),
                dpop_key_id: format!("k-{n}"),
            };
            assert_eq!(
                written_by(&state, &did, as_app(&a), create()).await,
                Some(format!("c-{a}")),
                "{backend:?}"
            );
            assert_eq!(
                written_by(&state, &did, as_app(&b), create()).await,
                None,
                "{backend:?}"
            );
            // Nor does HappyView's own write, or an app's that can't be named.
            assert_eq!(
                written_by(&state, &did, WriteCaller::HappyView, create()).await,
                None
            );
            assert_eq!(
                written_by(&state, &did, WriteCaller::Unknown, create()).await,
                None
            );
            // Nor one with another key of app A.
            let other_key = WriteCaller::ApiClient {
                api_client_id: format!("c-{a}"),
                dpop_key_id: format!("k-{b}"),
            };
            assert_eq!(written_by(&state, &did, other_key, create()).await, None);
        }
    }

    /// A write needs a grant for it: not a read-only one, and not a
    /// deactivated app's.
    #[tokio::test]
    async fn a_write_needs_an_active_app_whose_grant_permits_it() {
        for (pool, backend) in crate::test_support::test_pools().await {
            let state = crate::test_support::test_state_with_pool_on(pool, backend);
            let n = uuid::Uuid::new_v4().simple().to_string();
            let did = format!("did:plc:{}", &n[..24]);
            let (r, d) = (format!("{n}r"), format!("{n}d"));
            seed_api_session(&state, &did, &r, Some(READ_ONLY), "atproto", &in_an_hour()).await;
            seed_api_session(&state, &did, &d, Some(GRANT), "atproto", &in_an_hour()).await;
            deactivate(&state, &d).await;
            let as_app = |n: &str| WriteCaller::ApiClient {
                api_client_id: format!("c-{n}"),
                dpop_key_id: format!("k-{n}"),
            };

            assert_eq!(
                written_by(&state, &did, as_app(&r), create()).await,
                None,
                "{backend:?}"
            );
            assert_eq!(
                written_by(&state, &did, as_app(&d), create()).await,
                None,
                "{backend:?}"
            );
        }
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

            assert!(readers(&state, &space(&did), &did).await.is_empty());
            assert_eq!(
                written_by(&state, &did, WriteCaller::HappyView, create()).await,
                None,
                "{backend:?}"
            );
        }
    }

    /// A bare grant writes the collections its space type declares, as the
    /// space routes let it; a putRecord needs create or update, not both.
    #[tokio::test]
    async fn a_bare_grant_writes_its_types_declared_collections() {
        for (pool, backend) in crate::test_support::test_pools().await {
            let state = crate::test_support::test_state_with_pool_on(pool, backend);
            declare_forum(&state).await;
            let n = uuid::Uuid::new_v4().simple().to_string();
            let did = format!("did:plc:{}", &n[..24]);
            let (bare, update) = (format!("{n}a"), format!("{n}u"));
            seed_api_session(
                &state,
                &did,
                &bare,
                Some("atproto space:com.example.forum"),
                "atproto",
                &in_an_hour(),
            )
            .await;
            seed_api_session(
                &state,
                &did,
                &update,
                Some("atproto space:com.example.forum?collection=com.example.forum.post&action=update"),
                "atproto",
                &in_an_hour(),
            )
            .await;
            let as_app = |n: &str| WriteCaller::ApiClient {
                api_client_id: format!("c-{n}"),
                dpop_key_id: format!("k-{n}"),
            };
            let put = write_targets(
                "com.atproto.space.putRecord",
                &serde_json::json!({ "collection": "com.example.forum.post" }),
            );
            let clear = write_targets("com.atproto.space.clearRecords", &serde_json::json!({}));

            assert_eq!(
                written_by(&state, &did, as_app(&bare), create()).await,
                Some(format!("c-{bare}")),
                "{backend:?}"
            );
            assert_eq!(
                written_by(&state, &did, as_app(&bare), clear).await,
                Some(format!("c-{bare}"))
            );
            assert_eq!(
                written_by(&state, &did, as_app(&update), put).await,
                Some(format!("c-{update}"))
            );
            assert_eq!(
                written_by(&state, &did, as_app(&update), create()).await,
                None
            );
        }
    }

    /// A sign-in through an app's client id is a cookie session with no DPoP
    /// key: its session is HappyView's own.
    #[tokio::test]
    async fn a_cookie_session_from_an_apps_sign_in_writes_as_happyview() {
        let state = crate::test_support::test_state_with_pool(
            crate::test_support::migrated_memory_pool().await,
        );
        let claims = crate::auth::middleware::XrpcClaims {
            identity: Some(crate::auth::Claims::for_test(
                "did:plc:cookie",
                Some("hvc_app"),
                None,
            )),
            space_credential: None,
            space_audience: None,
            service_auth: None,
        };
        assert_eq!(caller_of(&state, &claims).await, WriteCaller::HappyView);
        let no_identity = crate::auth::middleware::XrpcClaims {
            identity: None,
            space_credential: Some("credential".into()),
            space_audience: None,
            service_auth: None,
        };
        assert_eq!(
            caller_of(&state, &no_identity).await,
            WriteCaller::HappyView
        );
    }

    /// A plugin writes for the request it runs for, and with none (a job, a
    /// schedule) as HappyView; a write path that names no caller writes
    /// through no session.
    #[tokio::test]
    async fn a_plugin_writes_for_the_request_it_runs_for() {
        let state = crate::test_support::test_state_with_pool(
            crate::test_support::migrated_memory_pool().await,
        );
        let session = |pds_auth: crate::repo::pds::PdsAuth| crate::plugin::caller::CallerSession {
            did: "did:plc:p".into(),
            delegate_did: None,
            claims: std::sync::Arc::new(crate::auth::Claims::for_test("did:plc:p", None, None)),
            pds_auth: std::sync::Arc::new(pds_auth),
            delegate_pds_auth: None,
            read_only: false,
            app_state: state.clone(),
            refusals: Default::default(),
        };
        let app = session(crate::repo::pds::PdsAuth::Dpop {
            api_client_id: "c-app".into(),
            dpop_key_id: "k-app".into(),
            encryption_key: state.config.keyring().unwrap(),
        });
        assert_eq!(
            caller_of_plugin(Some(&app)),
            WriteCaller::ApiClient {
                api_client_id: "c-app".into(),
                dpop_key_id: "k-app".into(),
            }
        );
        // A plugin with no request behind it acts as HappyView.
        assert_eq!(caller_of_plugin(None), WriteCaller::HappyView);
        assert_eq!(current_caller(), WriteCaller::Unknown);
    }

    #[test]
    fn a_writes_targets_come_from_its_body() {
        use happyview_scopes::SpaceAction::{Create, Delete, Update};
        let c = "com.example.forum.post".to_string();
        assert_eq!(
            write_targets(
                "com.atproto.space.putRecord",
                &serde_json::json!({ "collection": c })
            ),
            vec![vec![(Create, c.clone()), (Update, c.clone())]]
        );
        assert_eq!(
            write_targets(
                "com.atproto.space.applyWrites",
                &serde_json::json!({ "writes": [
                    { "$type": "com.atproto.space.applyWrites#create", "collection": c },
                    { "$type": "com.atproto.space.applyWrites#delete", "collection": c },
                ]})
            ),
            vec![vec![(Create, c.clone())], vec![(Delete, c.clone())]]
        );
        assert!(write_targets("com.atproto.space.clearRecords", &serde_json::json!({})).is_empty());
    }

    #[tokio::test]
    async fn a_host_credential_uploads_no_blob() {
        let state = crate::test_support::test_state_with_pool(
            crate::test_support::migrated_memory_pool().await,
        );
        let key = HostKey::for_test();
        let host = RepoAccess::Host {
            pds: "https://pds.example".into(),
            key,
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

    #[tokio::test]
    async fn a_sync_credential_writes_nothing() {
        let state = crate::test_support::test_state_with_pool(
            crate::test_support::migrated_memory_pool().await,
        );
        let syncer = RepoAccess::Syncer {
            pds: "https://pds.example".into(),
            credential: zeroize::Zeroizing::new("credential".into()),
            key: p256::ecdsa::SigningKey::from_slice(&[0x42u8; 32]).unwrap(),
        };
        let err = syncer
            .post_blob(
                &state,
                "did:plc:a",
                "image/png",
                axum::body::Bytes::from_static(b"x"),
            )
            .await
            .expect_err("a sync credential is read-only");
        assert!(matches!(err, AppError::Forbidden(_)), "{err:?}");
        let err = syncer
            .post_json(
                &state,
                "did:plc:a",
                "com.atproto.space.createRecord",
                &serde_json::json!({}),
            )
            .await
            .expect_err("a sync credential is read-only");
        assert!(matches!(err, AppError::Forbidden(_)), "{err:?}");
        // Nor does it print what it holds.
        assert_eq!(format!("{syncer:?}"), "syncer-credential");
    }
}

#[cfg(test)]
mod refresh_tests {
    use super::*;
    use crate::db::{DatabaseBackend, adapt_sql, now_rfc3339};
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const GRANT: &str = "atproto space:com.example.gallery?authority=*&collection=*";
    /// The session's token as stored.
    const FIRST: &str = "token-first";
    /// The token a refresh hands out, the only one the PDS takes.
    const SECOND: &str = "token-second";

    fn token_response(token: &str) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": token,
            "refresh_token": format!("{token}-refresh"),
            "token_type": "DPoP",
            "expires_in": 3600,
            "scope": GRANT,
        }))
    }

    struct Fixture {
        state: AppState,
        did: String,
        dpop_key_id: String,
        access: RepoAccess,
        issuer: MockServer,
        _pds: MockServer,
    }

    /// An app's session for a new user, its token `FIRST` expiring at
    /// `expires_at`; an authorization server that answers refreshes with
    /// `refresh`; and a PDS that takes only `SECOND`, answering others with
    /// `refused`.
    async fn fixture(
        pool: sqlx::AnyPool,
        backend: DatabaseBackend,
        expires_at: Option<&str>,
        refresh: ResponseTemplate,
        refused: ResponseTemplate,
    ) -> Fixture {
        let state = crate::test_support::test_state_with_pool_on(pool, backend);
        let n = uuid::Uuid::new_v4().simple().to_string();
        let did = format!("did:plc:{}", &n[..24]);
        let (api_client_id, dpop_key_id) = (format!("c-{n}"), format!("k-{n}"));

        let issuer = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/.well-known/oauth-authorization-server"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "issuer": issuer.uri(),
                "token_endpoint": format!("{}/oauth/token", issuer.uri()),
            })))
            .mount(&issuer)
            .await;
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(refresh)
            .mount(&issuer)
            .await;
        let pds = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/xrpc/com.atproto.space.listRepoOps"))
            .and(header("authorization", format!("DPoP {SECOND}").as_str()))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "ops": [] })),
            )
            .with_priority(1)
            .mount(&pds)
            .await;
        Mock::given(method("GET"))
            .and(path("/xrpc/com.atproto.space.listRepoOps"))
            .respond_with(refused)
            .with_priority(2)
            .mount(&pds)
            .await;

        let now = now_rfc3339();
        crate::db::query(&adapt_sql(
            "INSERT INTO happyview_api_clients (id, client_key, client_secret_hash, name, client_id_url, client_uri, redirect_uris, scopes, client_type, is_active, created_by, created_at, updated_at) \
             VALUES (?, ?, '', 'test', ?, '', '[]', ?, 'public', 1, ?, ?, ?)",
            backend,
        ))
        .bind(&api_client_id)
        .bind(format!("hvc_{n}"))
        .bind(format!("https://{n}.example/client-metadata.json"))
        .bind(GRANT)
        .bind(&did)
        .bind(&now)
        .bind(&now)
        .execute(&state.db)
        .await
        .unwrap();
        let keyring = state.config.keyring().unwrap();
        let keypair = crate::oauth::keys::generate_dpop_keypair().unwrap();
        crate::oauth::keys::store_dpop_key(
            &state.db,
            backend,
            keyring.current(),
            &dpop_key_id,
            &format!("p-{n}"),
            &api_client_id,
            &keypair,
            None,
        )
        .await
        .unwrap();
        crate::oauth::sessions::store_dpop_session(
            &state.db,
            backend,
            keyring.current(),
            &format!("s-{n}"),
            &api_client_id,
            &dpop_key_id,
            &did,
            FIRST,
            Some("refresh-first"),
            expires_at,
            GRANT,
            Some(&pds.uri()),
            Some(&issuer.uri()),
            None,
        )
        .await
        .unwrap();
        crate::oauth::sessions::mark_verified(
            &state.db,
            backend,
            &api_client_id,
            &did,
            &dpop_key_id,
            &pds.uri(),
        )
        .await
        .unwrap();
        let access = RepoAccess::ApiClient {
            api_client_id,
            dpop_key_id: dpop_key_id.clone(),
            pds: pds.uri(),
        };
        Fixture {
            state,
            did,
            dpop_key_id,
            access,
            issuer,
            _pds: pds,
        }
    }

    fn expired() -> ResponseTemplate {
        ResponseTemplate::new(401)
            .set_body_json(serde_json::json!({ "error": "ExpiredToken", "message": "expired" }))
    }

    fn in_an_hour() -> String {
        (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339()
    }

    const LONG_AGO: &str = "2020-01-01T00:00:00+00:00";

    fn space(did: &str) -> Space {
        Space {
            id: "sp".into(),
            did: did.into(),
            authority_did: did.into(),
            creator_did: did.into(),
            type_nsid: "com.example.gallery".into(),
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

    impl Fixture {
        fn params(&self) -> [(&'static str, String); 2] {
            [("space", "at:space/x".into()), ("repo", self.did.clone())]
        }

        async fn read(&self, refresh: TokenRefresh) -> Result<serde_json::Value, AppError> {
            let (space, params) = (space(&self.did), self.params());
            self.access
                .get_json_with(
                    refresh,
                    &self.state,
                    &space,
                    &self.did,
                    "com.atproto.space.listRepoOps",
                    &params,
                    Vec::new(),
                )
                .await
                .map(|(body, _)| body)
        }

        async fn refreshes(&self) -> usize {
            self.issuer
                .received_requests()
                .await
                .unwrap_or_default()
                .iter()
                .filter(|r| r.url.path() == "/oauth/token")
                .count()
        }

        async fn expires_at(&self) -> Option<String> {
            let (expires_at,): (Option<String>,) = crate::db::query_as(&adapt_sql(
                "SELECT token_expires_at FROM happyview_dpop_sessions WHERE dpop_key_id = ?",
                self.state.db_backend,
            ))
            .bind(&self.dpop_key_id)
            .fetch_one(&self.state.db)
            .await
            .unwrap();
            expires_at
        }
    }

    /// A token the PDS refuses as expired, though its expiry hasn't passed,
    /// is refreshed and the read made again; a sync read never refreshes.
    #[tokio::test]
    async fn a_refused_token_is_refreshed_for_the_read() {
        for (pool, backend) in crate::test_support::test_pools().await {
            let f = fixture(
                pool,
                backend,
                Some(&in_an_hour()),
                token_response(SECOND),
                expired(),
            )
            .await;
            assert!(f.read(TokenRefresh::Never).await.is_err(), "{backend:?}");
            assert_eq!(f.refreshes().await, 0);
            assert_eq!(
                f.read(TokenRefresh::OwnSession).await.unwrap(),
                serde_json::json!({ "ops": [] })
            );
            assert_eq!(f.refreshes().await, 1, "{backend:?}");
        }
    }

    /// Past its expiry, or with none on record, a token is refreshed before
    /// the read, and the new expiry recorded.
    #[tokio::test]
    async fn an_expired_or_unknown_token_is_refreshed_first() {
        for (pool, backend) in crate::test_support::test_pools().await {
            for expiry in [Some(LONG_AGO), None] {
                let f = fixture(
                    pool.clone(),
                    backend,
                    expiry,
                    token_response(SECOND),
                    expired(),
                )
                .await;
                assert_eq!(
                    f.read(TokenRefresh::OwnSession).await.unwrap(),
                    serde_json::json!({ "ops": [] })
                );
                assert_eq!(f.refreshes().await, 1, "{expiry:?} on {backend:?}");
                let expires_at = f.expires_at().await.unwrap();
                let expires_at = chrono::DateTime::parse_from_rfc3339(&expires_at).unwrap();
                assert!(expires_at > chrono::Utc::now());
            }
        }
    }

    /// A read that may not refresh leaves an expired token as it is, even
    /// when that means the read fails: the session may be another app's.
    #[tokio::test]
    async fn a_read_that_may_not_refresh_never_does() {
        for (pool, backend) in crate::test_support::test_pools().await {
            let f = fixture(
                pool,
                backend,
                Some(LONG_AGO),
                token_response(SECOND),
                expired(),
            )
            .await;
            assert!(f.read(TokenRefresh::Never).await.is_err(), "{backend:?}");
            assert_eq!(f.refreshes().await, 0, "{backend:?}");
        }
    }

    /// A current token the PDS takes is not refreshed.
    #[tokio::test]
    async fn a_current_token_is_not_refreshed() {
        for (pool, backend) in crate::test_support::test_pools().await {
            let f = fixture(
                pool,
                backend,
                Some(&in_an_hour()),
                token_response(SECOND),
                expired(),
            )
            .await;
            f.read(TokenRefresh::OwnSession).await.unwrap();
            let after_first = f.refreshes().await;
            for _ in 0..3 {
                f.read(TokenRefresh::OwnSession).await.unwrap();
            }
            assert_eq!(f.refreshes().await, after_first, "{backend:?}");
        }
    }

    /// Reads at once on an expired token refresh it once.
    #[tokio::test]
    async fn concurrent_reads_on_an_expired_token_refresh_it_once() {
        for (pool, backend) in crate::test_support::test_pools().await {
            let f = fixture(
                pool,
                backend,
                Some(LONG_AGO),
                token_response(SECOND),
                expired(),
            )
            .await;
            let reads =
                futures::future::join_all((0..5).map(|_| f.read(TokenRefresh::OwnSession))).await;
            for read in reads {
                assert_eq!(read.unwrap(), serde_json::json!({ "ops": [] }));
            }
            assert_eq!(f.refreshes().await, 1, "{backend:?}");
        }
    }

    /// A refresh the authorization server refuses leaves the session in
    /// place, and asks for a new sign-in.
    #[tokio::test]
    async fn a_refused_refresh_leaves_the_session_and_asks_to_sign_in_again() {
        for (pool, backend) in crate::test_support::test_pools().await {
            let refused = ResponseTemplate::new(400).set_body_json(serde_json::json!({
                "error": "invalid_grant",
                "error_description": "refresh token revoked",
            }));
            let f = fixture(pool, backend, Some(LONG_AGO), refused, expired()).await;
            let err = f.read(TokenRefresh::OwnSession).await.unwrap_err();
            assert!(matches!(err, AppError::Auth(_)), "{err:?}");
            assert!(err.to_string().contains("re-authenticate"), "{err}");
            let (sessions,): (i64,) = crate::db::query_as(&adapt_sql(
                "SELECT COUNT(*) FROM happyview_dpop_sessions WHERE dpop_key_id = ?",
                backend,
            ))
            .bind(&f.dpop_key_id)
            .fetch_one(&f.state.db)
            .await
            .unwrap();
            assert_eq!(sessions, 1, "the session is left for re-authentication");
        }
    }

    /// A refusal that isn't about the token (here, missing scope) is the
    /// PDS's answer, not a reason to refresh.
    #[tokio::test]
    async fn a_refusal_not_about_the_token_is_not_refreshed() {
        for (pool, backend) in crate::test_support::test_pools().await {
            let insufficient = ResponseTemplate::new(401).set_body_json(serde_json::json!({
                "error": "InsufficientScope",
                "message": "missing space scope",
            }));
            let f = fixture(
                pool,
                backend,
                Some(&in_an_hour()),
                token_response(SECOND),
                insufficient,
            )
            .await;
            let err = f.read(TokenRefresh::OwnSession).await.unwrap_err();
            assert!(err.to_string().contains("InsufficientScope"), "{err}");
            assert_eq!(f.refreshes().await, 0, "{backend:?}");
        }
    }
}
