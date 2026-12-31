//! Reading spaces this instance doesn't host, as the signed-in caller.
//!
//! A space can live on any PDS or space host. To read one as a member, this
//! instance acts as an application for the caller:
//!
//! 1. It asks the caller's own PDS for a delegation token for the space,
//!    with the caller's session (`com.atproto.space.getDelegationToken`).
//! 2. It trades the token at the space's host for a space credential bound
//!    to a fresh key of its own, attesting as this instance's OAuth client
//!    (`com.atproto.space.authorizeSpaceSync`, or `getSpaceCredential` on a
//!    host from before it).
//! 3. It reads a member's repo in the space from that member's PDS, with the
//!    credential and a request signed with the bound key.
//!
//! A credential is cached for the caller, session, and space it was issued
//! for, and never used for anything else. Records are never cached: each read asks the
//! host again, so a member who loses access loses it at once.
//!
//! [`list_caller_spaces`] lists the spaces the caller belongs to, from their
//! own PDS (`com.atproto.space.listSpaces`).

use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use p256::ecdsa::SigningKey;
use serde_json::Value;
use zeroize::Zeroizing;

use crate::AppState;
use crate::error::AppError;
use crate::plugin::caller::CallerSession;
use crate::spaces::{SpaceUri, UriForm};
use happyview_scopes::{SpaceAction, SpaceTarget};

/// What went wrong reading a remote space. Each variant is one envelope code
/// a plugin can branch on.
#[derive(Debug, thiserror::Error)]
pub enum RemoteSpaceError {
    /// The call needs the caller's session and the runner holds none.
    #[error("{0}")]
    NoSession(String),
    /// The space, or the caller's PDS, refused the caller: not a member, or
    /// the app's sign-in doesn't grant the space scope.
    #[error("{0}")]
    NotAuthorized(String),
    #[error("{0}")]
    NotFound(String),
    /// The caller's account moved to another PDS since their session began.
    #[error("{0}")]
    AccountMoved(String),
    #[error("{0}")]
    BadInput(String),
    /// A PDS or space host answered with an error this module doesn't map.
    #[error("{0}")]
    Upstream(String),
    #[error("{0}")]
    Other(String),
}

impl RemoteSpaceError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::NoSession(_) => "NO_SESSION",
            Self::NotAuthorized(_) => "NOT_AUTHORIZED",
            Self::NotFound(_) => "NOT_FOUND",
            Self::AccountMoved(_) => "ACCOUNT_MOVED",
            Self::BadInput(_) => "BAD_INPUT",
            Self::Upstream(_) => "PDS_ERROR",
            Self::Other(_) => "HOST_ERROR",
        }
    }
}

impl From<AppError> for RemoteSpaceError {
    fn from(e: AppError) -> Self {
        match e {
            AppError::BadRequest(m) => Self::BadInput(m),
            AppError::NotFound(m) => Self::NotFound(m),
            AppError::Auth(m) | AppError::Forbidden(m) => Self::NotAuthorized(m),
            other => Self::Other(other.to_string()),
        }
    }
}

/// A space credential and the key it is bound to.
struct Credential {
    token: Zeroizing<String>,
    key: SigningKey,
    /// The form the space was named in when the credential was issued. A
    /// read names the space the same way, since a host matches the two.
    form: UriForm,
    /// When to stop using it: a little before the host's expiry.
    use_until: Instant,
}

/// How long before a credential's expiry it stops being used.
const EXPIRY_MARGIN: Duration = Duration::from_secs(60);
/// The longest a credential is kept, whatever the host says, so a revoked
/// one is dropped soon even by a host that doesn't send revocations here.
const MAX_CREDENTIAL_AGE: Duration = Duration::from_secs(5 * 60);
/// How many credentials are kept at once.
const CACHE_CAPACITY: usize = 1024;

/// Keyed by the caller's DID, their session, and the space in its legacy
/// form.
type CacheKey = (String, String, String);

/// The session part of the key for the auths that have one session per DID.
const OAUTH_SESSION: &str = "oauth";
const FAKE_SESSION: &str = "fake";

fn cache_key(did: &str, auth: &crate::repo::PdsAuth, space: &SpaceUri) -> CacheKey {
    use crate::repo::PdsAuth;
    let session = match auth {
        PdsAuth::Dpop {
            api_client_id,
            dpop_key_id,
            ..
        } => format!("{api_client_id} {dpop_key_id}"),
        PdsAuth::OAuth(_) => OAUTH_SESSION.to_string(),
        PdsAuth::Fake(_) => FAKE_SESSION.to_string(),
    };
    (did.to_string(), session, space.space_uri())
}

type Cache = std::collections::HashMap<CacheKey, Arc<Credential>>;

fn cache() -> &'static Mutex<Cache> {
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Cache::new()))
}

fn cached(key: &CacheKey) -> Option<Arc<Credential>> {
    let mut cache = cache().lock().unwrap_or_else(|e| e.into_inner());
    match cache.get(key) {
        Some(credential) if credential.use_until > Instant::now() => Some(credential.clone()),
        Some(_) => {
            cache.remove(key);
            None
        }
        None => None,
    }
}

/// Keep `credential`. A full cache first drops what has expired, and starts
/// over if that frees nothing: a dropped credential only costs an exchange.
fn remember(key: CacheKey, credential: Arc<Credential>) {
    let mut cache = cache().lock().unwrap_or_else(|e| e.into_inner());
    if cache.len() >= CACHE_CAPACITY {
        let now = Instant::now();
        cache.retain(|_, kept| kept.use_until > now);
        if cache.len() >= CACHE_CAPACITY {
            cache.clear();
        }
    }
    cache.insert(key, credential);
}

/// Drop the caller's credential for a space, after a host refused it.
fn forget(key: &CacheKey) {
    cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(key);
}

/// The query string for `params`, values percent-encoded.
fn query_string(params: &[(&str, String)]) -> String {
    params
        .iter()
        .map(|(k, v)| format!("{k}={}", urlencoding::encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// Map a PDS or host refusal to an error a plugin can act on.
fn refusal(what: &str, status: reqwest::StatusCode, body: &str) -> RemoteSpaceError {
    let error_name = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_default();
    let message = format!("{what}: {status} {body}");
    match (status.as_u16(), error_name.as_str()) {
        (401 | 403, _)
        | (_, "AuthRequired" | "InvalidToken" | "ExpiredToken" | "InsufficientScope") => {
            RemoteSpaceError::NotAuthorized(message)
        }
        (_, "SpaceNotFound" | "RecordNotFound" | "RepoNotFound" | "BlobNotFound" | "NotFound")
        | (404, _) => RemoteSpaceError::NotFound(message),
        _ => RemoteSpaceError::Upstream(message),
    }
}

/// Whether a refusal was of the space URI's form rather than of the space.
fn refuses_form(message: &str) -> bool {
    crate::spaces::pds_support::refuses_space_uri_form(&AppError::BadRequest(message.to_string()))
}

/// Whether a host answered as one that doesn't serve `method` at all.
fn unimplemented(status: reqwest::StatusCode, body: &str) -> bool {
    status == reqwest::StatusCode::NOT_IMPLEMENTED
        || body.contains("MethodNotImplemented")
        || (status == reqwest::StatusCode::NOT_FOUND && !body.contains("NotFound\""))
}

/// An error from a call on the caller's PDS. An OAuth session's refusal
/// arrives as atrium renders it, `xrpc response error: <status> <body>`, and
/// is mapped like any other refusal.
fn pds_error(method: &str, error: AppError) -> RemoteSpaceError {
    match error {
        AppError::Auth(m) => return RemoteSpaceError::NotAuthorized(m),
        AppError::XrpcError { code, message, .. }
            if code == crate::oauth::pds_write::ACCOUNT_MOVED =>
        {
            return RemoteSpaceError::AccountMoved(message);
        }
        _ => {}
    }
    let message = error.to_string();
    let refused = message
        .split_once("xrpc response error: ")
        .and_then(|(_, rest)| {
            let (status, body) = rest.split_once(' ').unwrap_or((rest, ""));
            let status = reqwest::StatusCode::from_u16(status.parse().ok()?).ok()?;
            Some(refusal(method, status, body))
        });
    refused.unwrap_or_else(|| RemoteSpaceError::Upstream(format!("{method}: {message}")))
}

fn require_session(caller: Option<&CallerSession>) -> Result<&CallerSession, RemoteSpaceError> {
    caller.ok_or_else(|| {
        RemoteSpaceError::NoSession(
            "reading a space as the caller needs their session; this script context has none"
                .into(),
        )
    })
}

/// GET `method` on the caller's own PDS with their session, answering the
/// JSON body.
async fn caller_pds_get(
    caller: &CallerSession,
    method: &str,
    params: &[(&str, String)],
) -> Result<Value, RemoteSpaceError> {
    let response = caller
        .pds_auth
        .get_with_headers(
            &caller.app_state,
            &caller.did,
            method,
            &query_string(params),
            &[],
        )
        .await
        .map_err(|e| pds_error(method, e))?;
    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|e| RemoteSpaceError::Upstream(format!("{method}: {e}")))?;
    if !status.is_success() {
        return Err(refusal(method, status, &body));
    }
    serde_json::from_str(&body)
        .map_err(|e| RemoteSpaceError::Upstream(format!("{method} answered with bad JSON: {e}")))
}

/// The spaces the caller belongs to, as their own PDS lists them.
///
/// `space_type` filters by the space's type NSID. It goes out as `spaceType`
/// and, to a PDS from before that name, as `type`.
pub async fn list_caller_spaces(
    caller: Option<&CallerSession>,
    space_type: Option<&str>,
    space_did: Option<&str>,
    limit: Option<u32>,
    cursor: Option<&str>,
) -> Result<Value, RemoteSpaceError> {
    let caller = require_session(caller)?;
    let mut params: Vec<(&str, String)> = Vec::new();
    if let Some(did) = space_did {
        params.push(("spaceDid", did.to_string()));
    }
    if let Some(limit) = limit {
        params.push(("limit", limit.clamp(1, 100).to_string()));
    }
    if let Some(cursor) = cursor {
        params.push(("cursor", cursor.to_string()));
    }
    let Some(space_type) = space_type else {
        return caller_pds_get(caller, "com.atproto.space.listSpaces", &params).await;
    };
    let mut current = params.clone();
    current.push(("spaceType", space_type.to_string()));
    match caller_pds_get(caller, "com.atproto.space.listSpaces", &current).await {
        Err(RemoteSpaceError::Upstream(message)) if message.contains("spaceType") => {
            let mut earlier = params;
            earlier.push(("type", space_type.to_string()));
            caller_pds_get(caller, "com.atproto.space.listSpaces", &earlier).await
        }
        other => other,
    }
}

/// The base URL of `did`'s PDS, which hosts its repo and, for a space
/// authority, its spaces.
async fn pds_of(state: &AppState, did: &str) -> Result<String, RemoteSpaceError> {
    crate::profile::resolve_pds_endpoint(&state.http, &state.config.plc_url, did)
        .await
        .map(|url| url.trim_end_matches('/').to_string())
        .map_err(|e| RemoteSpaceError::NotFound(format!("can't resolve {did}'s PDS: {e}")))
}

/// A credential for `space` as `caller`, from the cache or a new exchange.
async fn credential(
    caller: &CallerSession,
    space: &SpaceUri,
) -> Result<(CacheKey, Arc<Credential>), RemoteSpaceError> {
    let key = cache_key(&caller.did, &caller.pds_auth, space);
    if let Some(credential) = cached(&key) {
        return Ok((key, credential));
    }
    let credential = Arc::new(exchange(caller, space).await?);
    remember(key.clone(), credential.clone());
    Ok((key, credential))
}

/// Trade a delegation token from the caller's PDS for a space credential at
/// the space's host.
async fn exchange(
    caller: &CallerSession,
    space: &SpaceUri,
) -> Result<Credential, RemoteSpaceError> {
    let state = &caller.app_state;
    // The `at:space/` form since Nov 24; a PDS from before it refuses that
    // form by name, and is asked again in the earlier one.
    let mut form = UriForm::AtSpace;
    let answer = match caller_pds_get(
        caller,
        "com.atproto.space.getDelegationToken",
        &[("space", space.to_form(form))],
    )
    .await
    {
        Err(RemoteSpaceError::Upstream(message)) if refuses_form(&message) => {
            form = UriForm::Legacy;
            caller_pds_get(
                caller,
                "com.atproto.space.getDelegationToken",
                &[("space", space.to_form(form))],
            )
            .await?
        }
        other => other?,
    };
    let named = space.to_form(form);
    let token = answer
        .get("token")
        .or_else(|| answer.get("delegationToken"))
        .and_then(Value::as_str)
        .ok_or_else(|| {
            RemoteSpaceError::Upstream("getDelegationToken answered with no token".into())
        })?
        .to_string();

    let host = pds_of(state, &space.did).await?;
    let host_aud = format!("{}#atproto_pds", space.did);
    let attestation = crate::spaces::handoff::syncer::client_attestation(state, &host_aud)
        .await
        .map_err(|e| RemoteSpaceError::Other(format!("no client attestation: {e}")))?;
    let bound = crate::spaces::authority::random_key()?;
    let bound_did = crate::spaces::http_signature::did_key(bound.verifying_key());
    let body = serde_json::json!({
        "space": named,
        "credentialKey": bound_did,
        "delegationToken": token,
        "clientAttestation": attestation,
    });

    // `authorizeSpaceSync` since the Dec 1 GA text; `getSpaceCredential`
    // before it, which takes the same body.
    let mut answered = None;
    'methods: for method in [
        "com.atproto.space.authorizeSpaceSync",
        "com.atproto.space.getSpaceCredential",
    ] {
        let mut body = body.clone();
        loop {
            let response = state
                .http
                .post(format!("{host}/xrpc/{method}"))
                .json(&body)
                .send()
                .await
                .map_err(|e| RemoteSpaceError::Upstream(format!("{method}: {e}")))?;
            let status = response.status();
            let text = bounded_text(method, response, MAX_CREDENTIAL_ANSWER).await?;
            if status.is_success() {
                answered = Some(text);
                break 'methods;
            }
            // A host that can't check this instance's attestation, such as
            // one that can't reach its client metadata, may still take the
            // caller's delegation token alone.
            if text.contains("InvalidClientAttestation")
                && body
                    .as_object_mut()
                    .and_then(|b| b.remove("clientAttestation"))
                    .is_some()
            {
                continue;
            }
            if unimplemented(status, &text) {
                continue 'methods;
            }
            return Err(refusal(method, status, &text));
        }
    }
    let answer: Value = answered
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
        .map_err(|e| RemoteSpaceError::Upstream(format!("space credential: bad JSON: {e}")))?
        .ok_or_else(|| {
            RemoteSpaceError::Upstream(format!("{host} serves no space credential exchange"))
        })?;
    let credential = answer
        .get("credential")
        .and_then(Value::as_str)
        .ok_or_else(|| RemoteSpaceError::Upstream("the space host gave no credential".into()))?;
    let host_expiry = answer
        .get("expiresAt")
        .and_then(Value::as_str)
        .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
        .and_then(|at| {
            (at.with_timezone(&chrono::Utc) - chrono::Utc::now())
                .to_std()
                .ok()
        })
        .map(|left| left.saturating_sub(EXPIRY_MARGIN));
    let lifetime = host_expiry.map_or(MAX_CREDENTIAL_AGE, |left| left.min(MAX_CREDENTIAL_AGE));
    Ok(Credential {
        token: Zeroizing::new(credential.to_string()),
        key: bound,
        form,
        use_until: Instant::now() + lifetime,
    })
}

/// GET a space read on `repo`'s PDS with the caller's credential for the
/// space. A refused credential is dropped and exchanged once more, since the
/// host may have revoked it.
async fn space_get(
    caller: &CallerSession,
    space: &SpaceUri,
    repo: &str,
    method: &str,
    extra: &[(&str, String)],
) -> Result<Value, RemoteSpaceError> {
    let pds = pds_of(&caller.app_state, repo).await?;
    let mut params = vec![("repo", repo.to_string())];
    params.extend(extra.iter().cloned());
    signed_get(caller, space, &pds, repo, method, &params).await
}

/// The largest answer a space read takes from a host.
const MAX_READ_ANSWER: usize = 2 * 1024 * 1024;
/// The largest answer a credential exchange takes from a host.
const MAX_CREDENTIAL_ANSWER: usize = 64 * 1024;

/// A response's body as text, refused past `limit` bytes.
async fn bounded_text(
    method: &str,
    response: reqwest::Response,
    limit: usize,
) -> Result<String, RemoteSpaceError> {
    match crate::http_retry::read_limited(response, limit).await {
        Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
        Err(crate::http_retry::BodyReadError::TooLarge(_)) => Err(RemoteSpaceError::Upstream(
            format!("{method} answered with more than {limit} bytes"),
        )),
        Err(e) => Err(RemoteSpaceError::Upstream(format!("{method}: {e}"))),
    }
}

/// What a host answered a signed read: its JSON, or its refusal.
enum Answer {
    Json(Value),
    Refused(reqwest::StatusCode, String),
}

/// GET `method` at `base` with the caller's credential for `space`, signed
/// for `audience`, the DID of the server at `base`. A refused credential is
/// dropped and exchanged once more.
async fn signed_get(
    caller: &CallerSession,
    space: &SpaceUri,
    base: &str,
    audience: &str,
    method: &str,
    extra: &[(&str, String)],
) -> Result<Value, RemoteSpaceError> {
    match signed_answer(caller, space, base, audience, method, extra).await? {
        Answer::Json(value) => Ok(value),
        Answer::Refused(status, body) => Err(refusal(method, status, &body)),
    }
}

async fn signed_answer(
    caller: &CallerSession,
    space: &SpaceUri,
    base: &str,
    audience: &str,
    method: &str,
    extra: &[(&str, String)],
) -> Result<Answer, RemoteSpaceError> {
    match signed_response(caller, space, base, audience, method, extra).await? {
        Reply::Ok(response) => {
            let body = bounded_text(method, response, MAX_READ_ANSWER).await?;
            serde_json::from_str(&body).map(Answer::Json).map_err(|e| {
                RemoteSpaceError::Upstream(format!("{method} answered with bad JSON: {e}"))
            })
        }
        Reply::Refused(status, body) => Ok(Answer::Refused(status, body)),
    }
}

/// What a host answered a signed read, before its body is read.
enum Reply {
    Ok(reqwest::Response),
    Refused(reqwest::StatusCode, String),
}

async fn signed_response(
    caller: &CallerSession,
    space: &SpaceUri,
    base: &str,
    audience: &str,
    method: &str,
    extra: &[(&str, String)],
) -> Result<Reply, RemoteSpaceError> {
    let state = &caller.app_state;
    let url = format!("{base}/xrpc/{method}");

    for attempt in 0..2 {
        let (key, credential) = credential(caller, space).await?;
        let mut params: Vec<(&str, String)> = vec![("space", space.to_form(credential.form))];
        params.extend(extra.iter().cloned());
        let authorization = format!("Atproto-Space-Credential {}", credential.token.as_str());
        let headers =
            crate::spaces::http_signature::sign(&credential.key, &authorization, audience);
        let response = state
            .http
            .get(&url)
            .query(&params)
            .headers(headers)
            .send()
            .await
            .map_err(|e| RemoteSpaceError::Upstream(format!("{method}: {e}")))?;
        let status = response.status();
        if status.is_success() {
            return Ok(Reply::Ok(response));
        }
        let body = bounded_text(method, response, MAX_READ_ANSWER).await?;
        if attempt == 0
            && matches!(
                refusal(method, status, &body),
                RemoteSpaceError::NotAuthorized(_)
            )
        {
            forget(&key);
            continue;
        }
        return Ok(Reply::Refused(status, body));
    }
    unreachable!("the loop returns on its second attempt")
}

fn parse_space(space: &str) -> Result<SpaceUri, RemoteSpaceError> {
    let parsed = SpaceUri::parse(space).map_err(|e| RemoteSpaceError::BadInput(e.to_string()))?;
    if !parsed.is_space_uri() {
        return Err(RemoteSpaceError::BadInput(format!(
            "{space} names a record, not a space"
        )));
    }
    if !parsed.did.starts_with("did:") {
        return Err(RemoteSpaceError::BadInput(format!(
            "{space} must name its authority by DID"
        )));
    }
    Ok(parsed)
}

/// One record from `repo`'s copy of `space`, as the caller. `None` when the
/// space holds no such record.
pub async fn get_record(
    caller: Option<&CallerSession>,
    space: &str,
    repo: &str,
    collection: &str,
    rkey: &str,
) -> Result<Option<Value>, RemoteSpaceError> {
    let caller = require_session(caller)?;
    let space = parse_space(space)?;
    let answer = space_get(
        caller,
        &space,
        repo,
        "com.atproto.space.getRecord",
        &[
            ("collection", collection.to_string()),
            ("rkey", rkey.to_string()),
        ],
    )
    .await;
    match answer {
        Ok(value) => Ok(Some(value)),
        Err(RemoteSpaceError::NotFound(message)) if message.contains("RecordNotFound") => Ok(None),
        Err(e) => Err(e),
    }
}

/// The largest blob [`get_image`] takes.
pub const MAX_IMAGE_BYTES: usize = 1024 * 1024;

/// A blob read from a space, with the media type its host gave it.
pub struct SpaceBlob {
    pub bytes: bytes::Bytes,
    pub mime_type: String,
}

/// An image blob from `repo`'s copy of `space`, as the caller, checked
/// against `cid`. `None` when the space holds no such blob. Refuses anything
/// but PNG, JPEG, GIF, WebP, and AVIF, and anything past [`MAX_IMAGE_BYTES`].
pub async fn get_image(
    caller: Option<&CallerSession>,
    space: &str,
    repo: &str,
    cid: &str,
) -> Result<Option<SpaceBlob>, RemoteSpaceError> {
    const METHOD: &str = "com.atproto.space.getBlob";
    let caller = require_session(caller)?;
    let space = parse_space(space)?;
    cid.parse::<cid::Cid>()
        .map_err(|_| RemoteSpaceError::BadInput(format!("not a CID: {cid}")))?;
    let pds = pds_of(&caller.app_state, repo).await?;
    let params = [("repo", repo.to_string()), ("cid", cid.to_string())];
    let response = match signed_response(caller, &space, &pds, repo, METHOD, &params).await? {
        Reply::Ok(response) => response,
        Reply::Refused(status, body) => {
            return match refusal(METHOD, status, &body) {
                RemoteSpaceError::NotFound(m) if m.contains("BlobNotFound") => Ok(None),
                e => Err(e),
            };
        }
    };
    let mime_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .map(|v| v.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if !is_raster_image(&mime_type) {
        return Err(RemoteSpaceError::Upstream(format!(
            "blob {cid} is not a raster image: {mime_type:?}"
        )));
    }
    let bytes = match crate::http_retry::read_limited(response, MAX_IMAGE_BYTES).await {
        Ok(bytes) => bytes,
        Err(crate::http_retry::BodyReadError::TooLarge(_)) => {
            return Err(RemoteSpaceError::Upstream(format!(
                "blob {cid} is larger than {MAX_IMAGE_BYTES} bytes"
            )));
        }
        Err(e) => return Err(RemoteSpaceError::Upstream(format!("{METHOD}: {e}"))),
    };
    crate::spaces::native_client::check_blob_cid(&bytes, cid)
        .map_err(|e| RemoteSpaceError::Upstream(e.to_string()))?;
    Ok(Some(SpaceBlob { bytes, mime_type }))
}

fn is_raster_image(mime_type: &str) -> bool {
    matches!(
        mime_type,
        "image/png" | "image/jpeg" | "image/gif" | "image/webp" | "image/avif"
    )
}

/// A page of `repo`'s records in one collection of `space`, as the caller.
pub async fn list_records(
    caller: Option<&CallerSession>,
    space: &str,
    repo: &str,
    collection: &str,
    limit: Option<u32>,
    cursor: Option<&str>,
) -> Result<Value, RemoteSpaceError> {
    let caller = require_session(caller)?;
    let space = parse_space(space)?;
    let mut extra = vec![("collection", collection.to_string())];
    if let Some(limit) = limit {
        extra.push(("limit", limit.clamp(1, 100).to_string()));
    }
    if let Some(cursor) = cursor {
        extra.push(("cursor", cursor.to_string()));
    }
    space_get(
        caller,
        &space,
        repo,
        "com.atproto.space.listRecords",
        &extra,
    )
    .await
}

/// The space's writer set, with each repo's latest revision, from the
/// space's host as the caller (`listWriters`, or `listRepos` on a host from
/// before it).
pub async fn list_writers(
    caller: Option<&CallerSession>,
    space: &str,
    limit: Option<u32>,
    cursor: Option<&str>,
) -> Result<Value, RemoteSpaceError> {
    let caller = require_session(caller)?;
    let space = parse_space(space)?;
    let host = pds_of(&caller.app_state, &space.did).await?;
    let mut params = Vec::new();
    if let Some(limit) = limit {
        params.push(("limit", limit.clamp(1, 1000).to_string()));
    }
    if let Some(cursor) = cursor {
        params.push(("cursor", cursor.to_string()));
    }
    let methods = [
        "com.atproto.space.listWriters",
        "com.atproto.space.listRepos",
    ];
    for method in methods {
        match signed_answer(caller, &space, &host, &space.did, method, &params).await? {
            Answer::Json(value) => return Ok(value),
            Answer::Refused(status, body) if unimplemented(status, &body) => continue,
            Answer::Refused(status, body) => return Err(refusal(method, status, &body)),
        }
    }
    Err(RemoteSpaceError::Upstream(format!(
        "{host} lists no writers for spaces"
    )))
}

/// The largest answer a space write reads from the caller's PDS.
const MAX_WRITE_ANSWER: usize = 64 * 1024;

/// A write to the caller's own repo in a space.
pub struct SpaceWrite<'a> {
    pub space: &'a str,
    pub collection: &'a str,
    pub rkey: Option<&'a str>,
    pub record: Option<Value>,
    pub validate: Option<bool>,
}

/// Create a record in the caller's own repo in a space, through their PDS.
pub async fn create_record(
    caller: Option<&CallerSession>,
    write: SpaceWrite<'_>,
) -> Result<Value, RemoteSpaceError> {
    space_write(
        caller,
        "com.atproto.space.createRecord",
        &[SpaceAction::Create],
        write,
    )
    .await
}

/// Create or replace a record in the caller's own repo in a space. It may do
/// either, so it needs both actions.
pub async fn put_record(
    caller: Option<&CallerSession>,
    write: SpaceWrite<'_>,
) -> Result<Value, RemoteSpaceError> {
    space_write(
        caller,
        "com.atproto.space.putRecord",
        &[SpaceAction::Create, SpaceAction::Update],
        write,
    )
    .await
}

/// Delete a record from the caller's own repo in a space.
pub async fn delete_record(
    caller: Option<&CallerSession>,
    write: SpaceWrite<'_>,
) -> Result<Value, RemoteSpaceError> {
    space_write(
        caller,
        "com.atproto.space.deleteRecord",
        &[SpaceAction::Delete],
        write,
    )
    .await
}

/// POST a record write to the caller's own PDS, which keeps their repo in the
/// space. Only ever the caller's own repo, and only when the session may
/// write and, where its grant is known here, holds the space scope for it.
async fn space_write(
    caller: Option<&CallerSession>,
    method: &str,
    actions: &[SpaceAction],
    write: SpaceWrite<'_>,
) -> Result<Value, RemoteSpaceError> {
    let caller = require_session(caller)?;
    caller
        .check_may_write()
        .map_err(RemoteSpaceError::NoSession)?;
    let auth = caller.auth_for(&caller.did).map_err(|did| {
        RemoteSpaceError::NoSession(format!(
            "{did} has no session with this app, so nothing can write to its repo"
        ))
    })?;
    let space = parse_space(write.space)?;
    happyview_nsid::validate_nsid(write.collection).map_err(|e| {
        RemoteSpaceError::BadInput(format!("collection {:?}: {e}", write.collection))
    })?;
    let state = &caller.app_state;
    if let Some(granted) = auth.granted_scopes(state).await? {
        let permissions = happyview_scopes::ScopePermissions::parse(&granted);
        for &action in actions {
            let target = SpaceTarget::Write {
                action,
                collection: write.collection,
            };
            let allowed = permissions.allows_space_for_user(
                &caller.did,
                &space.type_nsid,
                &space.did,
                &space.skey,
                target,
            );
            if !allowed {
                return Err(RemoteSpaceError::NotAuthorized(format!(
                    "the app's sign-in grants no space scope to {} {} records in {}",
                    action.as_str(),
                    write.collection,
                    space.space_uri()
                )));
            }
        }
    }

    let mut body = serde_json::json!({
        "repo": caller.did,
        "collection": write.collection,
    });
    if let Some(rkey) = write.rkey {
        body["rkey"] = Value::from(rkey);
    }
    if let Some(record) = write.record {
        body["record"] = record;
    }
    if let Some(validate) = write.validate {
        body["validate"] = Value::from(validate);
    }
    // The `at:space/` form since Nov 24; a PDS from before it refuses that
    // form by name, and is asked again in the earlier one.
    for form in [UriForm::AtSpace, UriForm::Legacy] {
        body["space"] = Value::from(space.to_form(form));
        let (answer, too_large) = crate::http_retry::body_limited(
            MAX_WRITE_ANSWER,
            caller_pds_post(caller, auth, method, &body),
        )
        .await;
        if too_large {
            return Err(RemoteSpaceError::Upstream(format!(
                "{method} answered with more than {MAX_WRITE_ANSWER} bytes"
            )));
        }
        match answer {
            Err(RemoteSpaceError::Upstream(message))
                if form == UriForm::AtSpace && refuses_form(&message) =>
            {
                continue;
            }
            other => return other,
        }
    }
    unreachable!("the legacy form returns")
}

async fn caller_pds_post(
    caller: &CallerSession,
    auth: &crate::repo::PdsAuth,
    method: &str,
    body: &Value,
) -> Result<Value, RemoteSpaceError> {
    let response = auth
        .post_json(&caller.app_state, &caller.did, method, body)
        .await
        .map_err(|e| pds_error(method, e))?;
    let status = response.status();
    let bytes = crate::http_retry::read_body(response)
        .await
        .map_err(|e| RemoteSpaceError::Upstream(format!("{method}: {e}")))?;
    let text = String::from_utf8_lossy(&bytes);
    if !status.is_success() {
        return Err(refusal(method, status, &text));
    }
    if bytes.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&bytes)
        .map_err(|e| RemoteSpaceError::Upstream(format!("{method} answered with bad JSON: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_maps_to_the_code_a_plugin_can_act_on() {
        let forbidden = refusal("m", reqwest::StatusCode::FORBIDDEN, "{}");
        assert_eq!(forbidden.code(), "NOT_AUTHORIZED");
        let scope = refusal(
            "m",
            reqwest::StatusCode::BAD_REQUEST,
            r#"{"error":"InsufficientScope"}"#,
        );
        assert_eq!(scope.code(), "NOT_AUTHORIZED");
        let missing = refusal(
            "m",
            reqwest::StatusCode::BAD_REQUEST,
            r#"{"error":"SpaceNotFound"}"#,
        );
        assert_eq!(missing.code(), "NOT_FOUND");
        let other = refusal(
            "m",
            reqwest::StatusCode::BAD_REQUEST,
            r#"{"error":"InvalidRequest"}"#,
        );
        assert_eq!(other.code(), "PDS_ERROR");
    }

    #[test]
    fn a_moved_account_keeps_its_own_code() {
        let err = pds_error(
            "com.atproto.space.createRecord",
            crate::oauth::pds_write::account_moved(),
        );
        assert_eq!(err.code(), "ACCOUNT_MOVED");
        assert_eq!(
            err.to_string(),
            "the account moved to another PDS; sign in again"
        );
    }

    #[test]
    fn an_oauth_refusal_maps_like_any_other() {
        let err = pds_error(
            "com.atproto.space.putRecord",
            AppError::Internal(
                r#"PDS request failed: xrpc response error: 400 {"error":"InsufficientScope"}"#
                    .into(),
            ),
        );
        assert_eq!(err.code(), "NOT_AUTHORIZED");
    }

    #[test]
    fn only_a_host_that_lacks_the_method_is_unimplemented() {
        assert!(unimplemented(reqwest::StatusCode::NOT_IMPLEMENTED, "{}"));
        assert!(unimplemented(
            reqwest::StatusCode::BAD_REQUEST,
            r#"{"error":"MethodNotImplemented"}"#
        ));
        assert!(!unimplemented(
            reqwest::StatusCode::NOT_FOUND,
            r#"{"error":"SpaceNotFound"}"#
        ));
        assert!(!unimplemented(
            reqwest::StatusCode::BAD_REQUEST,
            r#"{"error":"InvalidDelegationToken"}"#
        ));
    }

    #[test]
    fn a_space_must_be_a_space_named_by_did() {
        assert!(parse_space("at://did:plc:group/space/org.atgrp.members/self").is_ok());
        assert!(parse_space("at:space/did:plc:group/org.atgrp.members/self").is_ok());
        assert_eq!(
            parse_space("at://did:plc:group/space/org.atgrp.members/self/did:plc:u/c/r")
                .unwrap_err()
                .code(),
            "BAD_INPUT"
        );
        assert_eq!(parse_space("not a space").unwrap_err().code(), "BAD_INPUT");
    }

    #[test]
    fn a_credential_is_never_served_past_its_time_or_to_another_caller() {
        let space = "at://did:plc:cachetest/space/org.atgrp.members/self".to_string();
        let alice = (
            "did:plc:alice-cache".to_string(),
            OAUTH_SESSION.to_string(),
            space.clone(),
        );
        let bob = (
            "did:plc:bob-cache".to_string(),
            OAUTH_SESSION.to_string(),
            space.clone(),
        );
        let live = Arc::new(Credential {
            token: Zeroizing::new("t".into()),
            key: crate::spaces::authority::random_key().unwrap(),
            form: UriForm::AtSpace,
            use_until: Instant::now() + Duration::from_secs(60),
        });
        remember(alice.clone(), live);
        assert!(cached(&alice).is_some());
        assert!(cached(&bob).is_none());

        let stale = Arc::new(Credential {
            token: Zeroizing::new("t".into()),
            key: crate::spaces::authority::random_key().unwrap(),
            form: UriForm::AtSpace,
            use_until: Instant::now() - Duration::from_secs(1),
        });
        remember(alice.clone(), stale);
        assert!(cached(&alice).is_none());
        forget(&alice);
    }

    fn app_session(dpop_key_id: &str) -> crate::repo::PdsAuth {
        crate::repo::PdsAuth::Dpop {
            api_client_id: "client".into(),
            dpop_key_id: dpop_key_id.into(),
            encryption_key: crate::plugin::encryption::Keyring::new([7; 32], None),
        }
    }

    #[test]
    fn two_app_sessions_for_one_did_dont_share_a_credential() {
        let did = "did:plc:twosessions";
        let space = SpaceUri::parse("at://did:plc:cachetest/space/org.atgrp.members/self").unwrap();
        let first = cache_key(did, &app_session("key-one"), &space);
        let second = cache_key(did, &app_session("key-two"), &space);
        assert_ne!(first, second);
        remember(
            first.clone(),
            Arc::new(Credential {
                token: Zeroizing::new("t".into()),
                key: crate::spaces::authority::random_key().unwrap(),
                form: UriForm::AtSpace,
                use_until: Instant::now() + Duration::from_secs(60),
            }),
        );
        assert!(cached(&first).is_some());
        assert!(cached(&second).is_none());
        forget(&first);
        assert!(cached(&first).is_none());
    }

    /// An OAuth session for `did` whose PDS is the returned mock server, as
    /// `plugin::host::caller`'s tests build one.
    async fn caller_on_mock_pds(did: &str) -> (CallerSession, wiremock::MockServer) {
        use atrium_common::store::Store;
        use serde_json::json;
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
        let pds = wiremock::MockServer::start().await;
        let pds_url = pds.uri();
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(
                "/.well-known/oauth-authorization-server",
            ))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!({
                "issuer": pds_url,
                "authorization_endpoint": format!("{pds_url}/authorize"),
                "token_endpoint": format!("{pds_url}/token"),
                "scopes_supported": ["atproto"],
                "response_types_supported": ["code"],
            })))
            .mount(&pds)
            .await;
        let dpop_key = crate::oauth::client_keys::generate_client_key("test")
            .unwrap()
            .private_jwk;
        let session: atrium_oauth::store::session::Session = serde_json::from_value(json!({
            "dpop_key": dpop_key,
            "token_set": {
                "iss": pds_url, "sub": did, "aud": pds_url, "scope": null,
                "refresh_token": null, "access_token": "caller-access-token",
                "token_type": "DPoP", "expires_at": null,
            },
        }))
        .unwrap();
        let store = crate::auth::oauth_store::DbSessionStore::new_with_table(
            state.db.clone(),
            state.db_backend,
            crate::linked_repos::client::LINKED_SESSIONS_TABLE,
            state.config.keyring(),
        );
        let did_value = atrium_api::types::string::Did::new(did.to_string()).unwrap();
        Store::set(&store, did_value.clone(), session)
            .await
            .unwrap();
        let session = state.linked_repos_client.restore(&did_value).await.unwrap();
        let caller = CallerSession {
            did: did.to_string(),
            delegate_did: None,
            claims: Arc::new(crate::auth::Claims::internal(did.to_string())),
            pds_auth: Arc::new(crate::repo::PdsAuth::OAuth(Arc::new(session))),
            delegate_pds_auth: None,
            read_only: false,
            app_state: state,
            refusals: Default::default(),
        };
        (caller, pds)
    }

    /// The whole path: a delegation token from the caller's PDS, a credential
    /// from a host that predates `authorizeSpaceSync`, and two reads on the
    /// group's PDS signed with it, which share one exchange.
    #[tokio::test]
    async fn a_member_reads_a_remote_space_as_themselves() {
        use serde_json::json;
        use wiremock::matchers::{header, method, path, query_param};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let member = "did:plc:remotemember";
        let group = "did:plc:remotegroup";
        let (mut caller, member_pds) = caller_on_mock_pds(member).await;
        let host = MockServer::start().await;
        let plc = MockServer::start().await;
        caller.app_state.config.plc_url = plc.uri();
        Mock::given(method("GET"))
            .and(path(format!("/{group}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": group,
                "service": [{
                    "id": "#atproto_pds",
                    "type": "AtprotoPersonalDataServer",
                    "serviceEndpoint": host.uri(),
                }],
            })))
            .mount(&plc)
            .await;

        Mock::given(method("GET"))
            .and(path("/xrpc/com.atproto.space.getDelegationToken"))
            .and(query_param(
                "space",
                format!("at:space/{group}/org.atgrp.members/self"),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "token": "dt" })))
            .expect(1)
            .mount(&member_pds)
            .await;
        Mock::given(method("POST"))
            .and(path("/xrpc/com.atproto.space.authorizeSpaceSync"))
            .respond_with(ResponseTemplate::new(501).set_body_json(json!({
                "error": "MethodNotImplemented",
            })))
            .expect(1)
            .mount(&host)
            .await;
        Mock::given(method("POST"))
            .and(path("/xrpc/com.atproto.space.getSpaceCredential"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "credential": "cred" })))
            .expect(1)
            .mount(&host)
            .await;
        Mock::given(method("GET"))
            .and(path("/xrpc/com.atproto.space.getRecord"))
            .and(header("authorization", "Atproto-Space-Credential cred"))
            .and(query_param("repo", group))
            .and(query_param("rkey", member))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "uri": "x", "value": { "roles": ["member"] },
            })))
            .expect(1)
            .mount(&host)
            .await;
        Mock::given(method("GET"))
            .and(path("/xrpc/com.atproto.space.getRecord"))
            .and(query_param("rkey", "did:plc:nobody"))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({
                "error": "RecordNotFound",
            })))
            .expect(1)
            .mount(&host)
            .await;

        let space = format!("at://{group}/space/org.atgrp.members/self");
        let found = get_record(Some(&caller), &space, group, "org.atgrp.membership", member)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(found["value"]["roles"][0], "member");
        let missing = get_record(
            Some(&caller),
            &space,
            group,
            "org.atgrp.membership",
            "did:plc:nobody",
        )
        .await
        .unwrap();
        assert!(missing.is_none());
        forget(&cache_key(
            member,
            &caller.pds_auth,
            &SpaceUri::parse(&space).unwrap(),
        ));
    }

    #[test]
    fn only_a_raster_image_is_an_image() {
        assert!(is_raster_image("image/png"));
        assert!(is_raster_image("image/webp"));
        assert!(is_raster_image("image/avif"));
        assert!(!is_raster_image("image/svg+xml"));
        assert!(!is_raster_image("image/bmp"));
        assert!(!is_raster_image("image/x-icon"));
        assert!(!is_raster_image("image/"));
        assert!(!is_raster_image("text/html"));
        assert!(!is_raster_image(""));
    }

    /// An image blob comes from the repo's PDS with the caller's credential,
    /// checked against its CID; anything else is refused.
    #[tokio::test]
    async fn a_member_reads_an_image_blob_as_themselves() {
        use serde_json::json;
        use wiremock::matchers::{header, method, path, query_param};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let member = "did:plc:blobmember";
        let group = "did:plc:blobgroup";
        let (mut caller, member_pds) = caller_on_mock_pds(member).await;
        let host = MockServer::start().await;
        let plc = MockServer::start().await;
        caller.app_state.config.plc_url = plc.uri();
        Mock::given(method("GET"))
            .and(path(format!("/{group}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": group,
                "service": [{
                    "id": "#atproto_pds",
                    "type": "AtprotoPersonalDataServer",
                    "serviceEndpoint": host.uri(),
                }],
            })))
            .mount(&plc)
            .await;
        Mock::given(method("GET"))
            .and(path("/xrpc/com.atproto.space.getDelegationToken"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "token": "dt" })))
            .expect(1)
            .mount(&member_pds)
            .await;
        Mock::given(method("POST"))
            .and(path("/xrpc/com.atproto.space.authorizeSpaceSync"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "credential": "cred" })))
            .expect(1)
            .mount(&host)
            .await;

        let png = b"\x89PNG fixture".to_vec();
        let svg = b"<svg/>".to_vec();
        let big = vec![0u8; MAX_IMAGE_BYTES + 1];
        let cid_of = |bytes: &[u8]| crate::cid_verify::raw_cid(bytes).unwrap().to_string();
        let (png_cid, svg_cid, big_cid) = (cid_of(&png), cid_of(&svg), cid_of(&big));
        let wrong_cid = cid_of(b"other bytes");
        let missing_cid = cid_of(b"missing");
        for (cid, body, mime) in [
            (&png_cid, png.clone(), "image/png"),
            (&wrong_cid, png.clone(), "image/png"),
            (&svg_cid, svg, "image/svg+xml"),
            (&big_cid, big, "image/png"),
        ] {
            Mock::given(method("GET"))
                .and(path("/xrpc/com.atproto.space.getBlob"))
                .and(header("authorization", "Atproto-Space-Credential cred"))
                .and(query_param("repo", group))
                .and(query_param("cid", cid.as_str()))
                .respond_with(ResponseTemplate::new(200).set_body_raw(body, mime))
                .mount(&host)
                .await;
        }
        Mock::given(method("GET"))
            .and(path("/xrpc/com.atproto.space.getBlob"))
            .and(query_param("cid", missing_cid.as_str()))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({
                "error": "BlobNotFound",
            })))
            .mount(&host)
            .await;

        let space = format!("at://{group}/space/org.atgrp.meta/self");
        let read = async |cid: &str| get_image(Some(&caller), &space, group, cid).await;
        let found = read(&png_cid).await.unwrap().unwrap();
        assert_eq!(found.bytes.as_ref(), png.as_slice());
        assert_eq!(found.mime_type, "image/png");
        assert!(read(&missing_cid).await.unwrap().is_none());
        for refused in [&wrong_cid, &svg_cid, &big_cid] {
            assert_eq!(read(refused).await.err().unwrap().code(), "PDS_ERROR");
        }
        assert_eq!(read("not-a-cid").await.err().unwrap().code(), "BAD_INPUT");
        assert_eq!(
            get_image(None, &space, group, &png_cid)
                .await
                .err()
                .unwrap()
                .code(),
            "NO_SESSION"
        );
        forget(&cache_key(
            member,
            &caller.pds_auth,
            &SpaceUri::parse(&space).unwrap(),
        ));
    }

    /// The writer set comes from the space's host with the caller's
    /// credential, from `listRepos` on a host that predates `listWriters`.
    #[tokio::test]
    async fn the_writer_set_comes_from_the_space_host() {
        use serde_json::json;
        use wiremock::matchers::{header, method, path, query_param};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let member = "did:plc:writersmember";
        let group = "did:plc:writersgroup";
        let (mut caller, member_pds) = caller_on_mock_pds(member).await;
        let host = MockServer::start().await;
        let plc = MockServer::start().await;
        caller.app_state.config.plc_url = plc.uri();
        Mock::given(method("GET"))
            .and(path(format!("/{group}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": group,
                "service": [{
                    "id": "#atproto_pds",
                    "type": "AtprotoPersonalDataServer",
                    "serviceEndpoint": host.uri(),
                }],
            })))
            .mount(&plc)
            .await;
        Mock::given(method("GET"))
            .and(path("/xrpc/com.atproto.space.getDelegationToken"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "token": "dt" })))
            .mount(&member_pds)
            .await;
        Mock::given(method("POST"))
            .and(path("/xrpc/com.atproto.space.authorizeSpaceSync"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "credential": "cred" })))
            .expect(1)
            .mount(&host)
            .await;
        Mock::given(method("GET"))
            .and(path("/xrpc/com.atproto.space.listWriters"))
            .respond_with(ResponseTemplate::new(501).set_body_json(json!({
                "error": "MethodNotImplemented",
            })))
            .expect(1)
            .mount(&host)
            .await;
        Mock::given(method("GET"))
            .and(path("/xrpc/com.atproto.space.listRepos"))
            .and(header("authorization", "Atproto-Space-Credential cred"))
            .and(query_param("limit", "1000"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "repos": [{ "repo": member, "repoRev": "3l2", "spaceRev": "3l3" }],
            })))
            .expect(1)
            .mount(&host)
            .await;

        let space = format!("at://{group}/space/org.atgrp.members/self");
        let writers = list_writers(Some(&caller), &space, Some(5000), None)
            .await
            .unwrap();
        assert_eq!(writers["repos"][0]["repo"], member);
        forget(&cache_key(
            member,
            &caller.pds_auth,
            &SpaceUri::parse(&space).unwrap(),
        ));
    }

    /// A write goes to the caller's own PDS, into their own repo, in the
    /// space-ref form it takes: `at:space/` first, then the earlier form on
    /// a PDS that refuses it.
    #[tokio::test]
    async fn a_member_writes_to_their_own_repo_through_their_pds() {
        use serde_json::json;
        use wiremock::matchers::{body_partial_json, method, path};
        use wiremock::{Mock, ResponseTemplate};

        let member = "did:plc:spacewriter";
        let group = "did:plc:spacewritegroup";
        let (caller, pds) = caller_on_mock_pds(member).await;
        let space = format!("at://{group}/space/com.example.board/self");
        Mock::given(method("POST"))
            .and(path("/xrpc/com.atproto.space.createRecord"))
            .and(body_partial_json(json!({
                "space": format!("at:space/{group}/com.example.board/self"),
                "repo": member,
                "collection": "com.example.post",
                "record": { "text": "hi" },
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "uri": "at://x/com.example.post/1", "cid": "bafy",
            })))
            .expect(1)
            .mount(&pds)
            .await;
        Mock::given(method("POST"))
            .and(path("/xrpc/com.atproto.space.putRecord"))
            .and(body_partial_json(json!({
                "space": format!("at:space/{group}/com.example.board/self"),
            })))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({
                "error": "InvalidRequest", "message": "Input/space must be a space-ref",
            })))
            .expect(1)
            .mount(&pds)
            .await;
        Mock::given(method("POST"))
            .and(path("/xrpc/com.atproto.space.putRecord"))
            .and(body_partial_json(json!({
                "space": SpaceUri::parse(&space).unwrap().to_form(UriForm::Legacy),
                "repo": member,
                "rkey": "1",
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "uri": "at://x/com.example.post/1", "cid": "bafz",
            })))
            .expect(1)
            .mount(&pds)
            .await;
        Mock::given(method("POST"))
            .and(path("/xrpc/com.atproto.space.deleteRecord"))
            .and(body_partial_json(json!({ "repo": member, "rkey": "1" })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .expect(1)
            .mount(&pds)
            .await;

        let write = |rkey: Option<&'static str>, record: Option<Value>| SpaceWrite {
            space: space.as_str(),
            collection: "com.example.post",
            rkey,
            record,
            validate: None,
        };
        let created = create_record(Some(&caller), write(None, Some(json!({ "text": "hi" }))))
            .await
            .unwrap();
        assert_eq!(created["cid"], "bafy");
        let put = put_record(
            Some(&caller),
            write(Some("1"), Some(json!({ "text": "hey" }))),
        )
        .await
        .unwrap();
        assert_eq!(put["cid"], "bafz");
        delete_record(Some(&caller), write(Some("1"), None))
            .await
            .unwrap();
    }

    /// No session, a query's read-only one, or a bad collection writes
    /// nothing.
    #[tokio::test]
    async fn a_space_write_needs_a_session_that_may_write() {
        use wiremock::matchers::any;
        use wiremock::{Mock, ResponseTemplate};

        let (mut caller, pds) = caller_on_mock_pds("did:plc:spacereadonly").await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(&pds)
            .await;
        let write = |collection: &'static str| SpaceWrite {
            space: "at://did:plc:g/space/com.example.board/self",
            collection,
            rkey: None,
            record: Some(serde_json::json!({})),
            validate: None,
        };

        let err = create_record(None, write("com.example.post"))
            .await
            .unwrap_err();
        assert_eq!(err.code(), "NO_SESSION");
        let err = create_record(Some(&caller), write("not an nsid"))
            .await
            .unwrap_err();
        assert_eq!(err.code(), "BAD_INPUT");
        caller.read_only = true;
        let err = create_record(Some(&caller), write("com.example.post"))
            .await
            .unwrap_err();
        assert_eq!(err.code(), "NO_SESSION");
    }

    /// With no session there's nothing to read as.
    #[tokio::test]
    async fn no_session_reads_nothing() {
        let err = list_caller_spaces(None, None, None, None, None)
            .await
            .unwrap_err();
        assert_eq!(err.code(), "NO_SESSION");
        let err = get_record(
            None,
            "at://did:plc:g/space/org.atgrp.members/self",
            "did:plc:g",
            "c",
            "r",
        )
        .await
        .unwrap_err();
        assert_eq!(err.code(), "NO_SESSION");
    }

    /// `spaceType` goes out under its current name, and the caller's PDS
    /// answer comes back as sent.
    #[tokio::test]
    async fn the_callers_spaces_come_from_their_own_pds() {
        use serde_json::json;
        use wiremock::matchers::{method, path, query_param};
        use wiremock::{Mock, ResponseTemplate};
        let (caller, pds) = caller_on_mock_pds("did:plc:lister").await;
        Mock::given(method("GET"))
            .and(path("/xrpc/com.atproto.space.listSpaces"))
            .and(query_param("spaceType", "org.atgrp.members"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "spaces": [{ "space": "at:space/did:plc:g/org.atgrp.members/self" }],
            })))
            .expect(1)
            .mount(&pds)
            .await;
        let listed = list_caller_spaces(Some(&caller), Some("org.atgrp.members"), None, None, None)
            .await
            .unwrap();
        assert_eq!(
            listed["spaces"][0]["space"],
            "at:space/did:plc:g/org.atgrp.members/self"
        );
    }

    /// `caller` with `group`'s PDS at a fresh mock host, and a delegation
    /// token from the caller's PDS.
    async fn remote_group(
        caller: &mut CallerSession,
        member_pds: &wiremock::MockServer,
        group: &str,
    ) -> (wiremock::MockServer, wiremock::MockServer) {
        use serde_json::json;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let host = MockServer::start().await;
        let plc = MockServer::start().await;
        caller.app_state.config.plc_url = plc.uri();
        Mock::given(method("GET"))
            .and(path(format!("/{group}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": group,
                "service": [{
                    "id": "#atproto_pds",
                    "type": "AtprotoPersonalDataServer",
                    "serviceEndpoint": host.uri(),
                }],
            })))
            .mount(&plc)
            .await;
        Mock::given(method("GET"))
            .and(path("/xrpc/com.atproto.space.getDelegationToken"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "token": "dt" })))
            .mount(member_pds)
            .await;
        (host, plc)
    }

    /// A host that answers `listWriters` with a bare 404 is asked for
    /// `listRepos`.
    #[tokio::test]
    async fn a_host_without_list_writers_is_asked_for_list_repos() {
        use serde_json::json;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};

        let member = "did:plc:fallbackmember";
        let group = "did:plc:fallbackgroup";
        let (mut caller, member_pds) = caller_on_mock_pds(member).await;
        let (host, _plc) = remote_group(&mut caller, &member_pds, group).await;
        Mock::given(method("POST"))
            .and(path("/xrpc/com.atproto.space.authorizeSpaceSync"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "credential": "cred" })))
            .mount(&host)
            .await;
        Mock::given(method("GET"))
            .and(path("/xrpc/com.atproto.space.listWriters"))
            .respond_with(ResponseTemplate::new(404).set_body_string("Not Found"))
            .expect(1)
            .mount(&host)
            .await;
        Mock::given(method("GET"))
            .and(path("/xrpc/com.atproto.space.listRepos"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "repos": [{ "did": member, "rev": "3l2" }],
            })))
            .expect(1)
            .mount(&host)
            .await;

        let space = format!("at://{group}/space/org.atgrp.members/self");
        let writers = list_writers(Some(&caller), &space, None, None)
            .await
            .unwrap();
        assert_eq!(writers["repos"][0]["did"], member);
        forget(&cache_key(
            member,
            &caller.pds_auth,
            &SpaceUri::parse(&space).unwrap(),
        ));
    }

    /// A space that's gone is not taken for a host without the method.
    #[tokio::test]
    async fn a_missing_space_is_not_found_rather_than_a_fallback() {
        use serde_json::json;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};

        let member = "did:plc:gonemember";
        let group = "did:plc:gonegroup";
        let (mut caller, member_pds) = caller_on_mock_pds(member).await;
        let (host, _plc) = remote_group(&mut caller, &member_pds, group).await;
        Mock::given(method("POST"))
            .and(path("/xrpc/com.atproto.space.authorizeSpaceSync"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "credential": "cred" })))
            .mount(&host)
            .await;
        Mock::given(method("GET"))
            .and(path("/xrpc/com.atproto.space.listWriters"))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!({
                "error": "SpaceNotFound",
            })))
            .mount(&host)
            .await;
        Mock::given(method("GET"))
            .and(path("/xrpc/com.atproto.space.listRepos"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "repos": [] })))
            .expect(0)
            .mount(&host)
            .await;

        let space = format!("at://{group}/space/org.atgrp.members/self");
        let err = list_writers(Some(&caller), &space, None, None)
            .await
            .unwrap_err();
        assert_eq!(err.code(), "NOT_FOUND");
        forget(&cache_key(
            member,
            &caller.pds_auth,
            &SpaceUri::parse(&space).unwrap(),
        ));
    }

    /// Answers past the limits are refused rather than read whole: a list
    /// read past `MAX_READ_ANSWER`, and a credential exchange past
    /// `MAX_CREDENTIAL_ANSWER`.
    #[tokio::test]
    async fn a_too_large_answer_is_refused() {
        use serde_json::json;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};

        let member = "did:plc:largemember";
        let group = "did:plc:largegroup";
        let (mut caller, member_pds) = caller_on_mock_pds(member).await;
        let (host, _plc) = remote_group(&mut caller, &member_pds, group).await;
        Mock::given(method("POST"))
            .and(path("/xrpc/com.atproto.space.authorizeSpaceSync"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "credential": "cred" })))
            .mount(&host)
            .await;
        Mock::given(method("GET"))
            .and(path("/xrpc/com.atproto.space.listWriters"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "repos": [],
                "padding": "x".repeat(MAX_READ_ANSWER),
            })))
            .mount(&host)
            .await;
        let space = format!("at://{group}/space/org.atgrp.members/self");
        let err = list_writers(Some(&caller), &space, None, None)
            .await
            .unwrap_err();
        assert_eq!(err.code(), "PDS_ERROR");
        assert!(err.to_string().contains("more than"), "{err}");
        forget(&cache_key(
            member,
            &caller.pds_auth,
            &SpaceUri::parse(&space).unwrap(),
        ));

        let other = "did:plc:largecredentialgroup";
        let (host, _plc) = remote_group(&mut caller, &member_pds, other).await;
        Mock::given(method("POST"))
            .and(path("/xrpc/com.atproto.space.authorizeSpaceSync"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "credential": "cred",
                "padding": "x".repeat(MAX_CREDENTIAL_ANSWER),
            })))
            .mount(&host)
            .await;
        let space = format!("at://{other}/space/org.atgrp.members/self");
        let err = list_writers(Some(&caller), &space, None, None)
            .await
            .unwrap_err();
        assert_eq!(err.code(), "PDS_ERROR");
        assert!(err.to_string().contains("authorizeSpaceSync"), "{err}");
    }

    /// An OAuth session's grant isn't known here, so a write goes to the
    /// caller's PDS, and that PDS's scope refusal comes back as
    /// `NOT_AUTHORIZED`.
    #[tokio::test]
    async fn a_write_with_an_unknown_grant_is_left_to_the_pds() {
        use serde_json::json;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};

        let member = "did:plc:unknowngrant";
        let (caller, pds) = caller_on_mock_pds(member).await;
        assert!(
            caller
                .pds_auth
                .granted_scopes(&caller.app_state)
                .await
                .unwrap()
                .is_none()
        );
        Mock::given(method("POST"))
            .and(path("/xrpc/com.atproto.space.putRecord"))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({
                "error": "InsufficientScope",
            })))
            .expect(1)
            .mount(&pds)
            .await;
        let err = put_record(
            Some(&caller),
            SpaceWrite {
                space: "at://did:plc:unknowngrantgroup/space/com.example.board/self",
                collection: "com.example.post",
                rkey: Some("1"),
                record: Some(json!({ "text": "hi" })),
                validate: None,
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err.code(), "NOT_AUTHORIZED", "{err}");
    }
}
