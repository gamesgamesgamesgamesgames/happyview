//! Host imports that act as the calling script's user: repo writes, blob
//! uploads and XRPC calls issued with the caller's own credentials. Each one
//! goes through the instance's own PDS and XRPC paths, so DPoP nonce
//! handling, token refresh and the local XRPC handlers are shared rather than
//! reimplemented.

use std::collections::HashMap;

use axum::body::Bytes;
use axum::response::{IntoResponse, Response};
use http_body_util::BodyExt;
use serde_json::{Value, json};

use crate::AppState;
use crate::auth::Claims;
use crate::error::AppError;

use happyview_plugin_sdk::wire::{
    CallerAccount, CallerBlobUpload, CallerEmail, CallerPdsProcedure, CallerRecordCreate,
    CallerRecordDelete, CallerRecordPut, CallerXrpcProcedure, CallerXrpcQuery, RecordRef,
};

use crate::plugin::caller::{CallerSession, check_writable_repo};
use crate::repo::PdsAuth;
use crate::repo::pds::ProxiedError;

#[derive(Debug, thiserror::Error)]
pub enum CallerError {
    /// The user's session is gone or was refused. It has to stay distinct all
    /// the way out: a dead session is a 401 the client can act on, and folding
    /// it in with everything else reports it as a 500 the client cannot.
    #[error("{0}")]
    Auth(String),
    #[error("{0}")]
    WritableRepo(String),
    /// There is a session, but not one this call may act with.
    #[error("{0}")]
    NoSession(String),
    #[error("PDS returned {status}: {body}")]
    Pds { status: u16, body: String },
    /// The account's DID document names another PDS than the session's. The
    /// fix is signing in again, not retrying, so it has a code of its own.
    #[error("{0}")]
    AccountMoved(String),
    #[error("XRPC returned {status}: {body}")]
    Xrpc { status: u16, body: String },
    #[error("{0}")]
    Validation(String),
    #[error("{0}")]
    Other(String),
}

impl CallerError {
    /// The envelope code a guest sees. A write refused for pointing at the
    /// wrong repo and one the PDS rejected are different problems with
    /// different fixes, so they never share a code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Auth(_) => "AUTH_REQUIRED",
            Self::WritableRepo(_) => "WRITABLE_REPO",
            Self::NoSession(_) => "NO_SESSION",
            Self::Pds { .. } => "PDS_ERROR",
            Self::AccountMoved(_) => "ACCOUNT_MOVED",
            Self::Xrpc { .. } => "XRPC_ERROR",
            Self::Validation(_) => "BAD_INPUT",
            Self::Other(_) => "HOST_ERROR",
        }
    }
}

/// `{repo, collection, rkey?, record, validate?}`, the body
/// `com.atproto.repo.createRecord` takes. `validate` is sent only when the
/// caller chose one: without it the PDS validates a record whose lexicon it
/// knows or can resolve and accepts one whose lexicon it cannot, where
/// `true` would refuse that second record.
pub fn create_body(
    repo: &str,
    collection: &str,
    rkey: Option<&str>,
    record: &Value,
    validate: Option<bool>,
) -> Value {
    let mut body = json!({
        "repo": repo,
        "collection": collection,
        "record": record,
    });
    if let Some(rkey) = rkey {
        body["rkey"] = json!(rkey);
    }
    if let Some(validate) = validate {
        body["validate"] = json!(validate);
    }
    body
}

/// `{repo, collection, rkey, record, validate?, swapRecord?}`, the body
/// `com.atproto.repo.putRecord` takes. `swapRecord` is the caller's
/// no-create guarantee and is sent only when they supplied one; `validate`
/// as for [`create_body`].
fn put_body(
    repo: &str,
    collection: &str,
    rkey: &str,
    record: &Value,
    swap_cid: Option<&str>,
    validate: Option<bool>,
) -> Value {
    let mut body = json!({
        "repo": repo,
        "collection": collection,
        "rkey": rkey,
        "record": record,
    });
    if let Some(cid) = swap_cid {
        body["swapRecord"] = json!(cid);
    }
    if let Some(validate) = validate {
        body["validate"] = json!(validate);
    }
    body
}

/// `{repo, collection, rkey}`, the body `com.atproto.repo.deleteRecord` takes.
fn delete_body(repo: &str, collection: &str, rkey: &str) -> Value {
    json!({
        "repo": repo,
        "collection": collection,
        "rkey": rkey,
    })
}

/// Required fields the lexicon names must be present and non-null. The PDS
/// checks this too; doing it here means the error names the field rather than
/// arriving as an opaque `InvalidRequest` after a round trip.
pub fn validate_required_fields(record: &Value, schema: &Value) -> Result<(), String> {
    let Some(required) = schema.get("required").and_then(|v| v.as_array()) else {
        return Ok(());
    };
    for field in required {
        let Some(name) = field.as_str() else {
            continue;
        };
        if record.get(name).is_none_or(Value::is_null) {
            return Err(format!("missing required field '{name}'"));
        }
    }
    Ok(())
}

/// A PDS write that never produced a response. `AppError` carries a status
/// only when the failure was itself a PDS status, so anything else reports 0
/// rather than a guessed code.
fn pds_failure(e: AppError) -> CallerError {
    match e {
        AppError::Auth(msg) => CallerError::Auth(msg),
        AppError::XrpcError { code, message, .. }
            if code == crate::oauth::pds_write::ACCOUNT_MOVED =>
        {
            CallerError::AccountMoved(message)
        }
        AppError::PdsError(status, body) => CallerError::Pds {
            status: status.as_u16(),
            body: String::from_utf8_lossy(&body).into_owned(),
        },
        other => CallerError::Pds {
            status: 0,
            body: other.to_string(),
        },
    }
}

/// A local XRPC handler that refused before producing a response. The status
/// is the one the same failure would have reached an HTTP client with, taken
/// from `AppError`'s own rendering so the two cannot drift.
fn xrpc_failure(e: AppError) -> CallerError {
    let body = e.to_string();
    CallerError::Xrpc {
        status: e.into_response().status().as_u16(),
        body,
    }
}

/// Split `at://{did}/{collection}/{rkey}` into its three parts.
fn parse_at_uri(uri: &str) -> Result<(String, String, String), CallerError> {
    let invalid = || CallerError::Validation(format!("invalid AT URI: {uri}"));
    let rest = uri.strip_prefix("at://").ok_or_else(invalid)?;
    let mut parts = rest.splitn(3, '/');
    let (Some(did), Some(collection), Some(rkey)) = (parts.next(), parts.next(), parts.next())
    else {
        return Err(invalid());
    };
    if did.is_empty() || collection.is_empty() || rkey.is_empty() {
        return Err(invalid());
    }
    Ok((did.to_string(), collection.to_string(), rkey.to_string()))
}

pub async fn create_record(
    caller: &CallerSession,
    spec: CallerRecordCreate,
) -> Result<RecordRef, CallerError> {
    let repo = spec
        .repo
        .unwrap_or_else(|| caller.default_repo().to_string());
    check_writable_repo(&repo, &caller.did, caller.delegate_did.as_deref())
        .map_err(CallerError::WritableRepo)?;
    crate::lexicon::record_key::check(
        &caller.app_state,
        &repo,
        &spec.collection,
        spec.rkey.as_deref(),
    )
    .await
    .map_err(CallerError::Validation)?;
    // Checked here unless the caller asked for no validation at all.
    if spec.validate != Some(false) {
        check_against_lexicon(caller, &spec.collection, &spec.record).await?;
    }
    let record = with_type(spec.record, &spec.collection);
    let body = create_body(
        &repo,
        &spec.collection,
        spec.rkey.as_deref(),
        &record,
        spec.validate,
    );
    let caller = caller.clone();
    to_completion(async move {
        let result = post(&caller, &repo, "com.atproto.repo.createRecord", &body).await?;
        let reference = record_ref(&result)?;
        let written = Written {
            repo: &repo,
            collection: &spec.collection,
            rkey: spec.rkey.as_deref(),
        };
        mirror_write(&caller, written, &reference, &record).await;
        Ok(reference)
    })
    .await
}

pub async fn put_record(
    caller: &CallerSession,
    spec: CallerRecordPut,
) -> Result<RecordRef, CallerError> {
    let (repo, collection, rkey) = parse_at_uri(&spec.uri)?;
    check_writable_repo(&repo, &caller.did, caller.delegate_did.as_deref())
        .map_err(CallerError::WritableRepo)?;
    crate::lexicon::record_key::check(&caller.app_state, &repo, &collection, Some(&rkey))
        .await
        .map_err(CallerError::Validation)?;
    // Checked here unless the caller asked for no validation at all.
    if spec.validate != Some(false) {
        check_against_lexicon(caller, &collection, &spec.record).await?;
    }
    let record = with_type(spec.record, &collection);
    let body = put_body(
        &repo,
        &collection,
        &rkey,
        &record,
        spec.swap_cid.as_deref(),
        spec.validate,
    );
    let caller = caller.clone();
    to_completion(async move {
        let result = post(&caller, &repo, "com.atproto.repo.putRecord", &body).await?;
        let reference = record_ref(&result)?;
        let written = Written {
            repo: &repo,
            collection: &collection,
            rkey: Some(&rkey),
        };
        mirror_write(&caller, written, &reference, &record).await;
        Ok(reference)
    })
    .await
}

pub async fn delete_record(
    caller: &CallerSession,
    spec: CallerRecordDelete,
) -> Result<(), CallerError> {
    let (repo, collection, rkey) = parse_at_uri(&spec.uri)?;
    check_writable_repo(&repo, &caller.did, caller.delegate_did.as_deref())
        .map_err(CallerError::WritableRepo)?;
    let body = delete_body(&repo, &collection, &rkey);
    let caller = caller.clone();
    to_completion(async move {
        post(&caller, &repo, "com.atproto.repo.deleteRecord", &body).await?;
        let state = &caller.app_state;
        if let Err(e) = super::mirror_network_delete(&state.records, &spec.uri).await {
            tracing::warn!(uri = %spec.uri, "record deleted on the PDS but still in the index: {e}");
        }
        Ok(())
    })
    .await
}

/// A write and its index mirror, run as a task of their own so that a
/// script stopped partway (past its request time, or its client gone) can't
/// leave a record the PDS accepted out of the index.
async fn to_completion<T: Send + 'static>(
    write: impl std::future::Future<Output = Result<T, CallerError>> + Send + 'static,
) -> Result<T, CallerError> {
    tokio::spawn(tracing::Instrument::instrument(
        write,
        tracing::Span::current(),
    ))
    .await
    .map_err(|e| CallerError::Other(format!("record write task failed: {e}")))?
}

/// Where a write was sent: the repo and collection, and the record key when
/// the caller chose one.
#[derive(Clone, Copy)]
struct Written<'a> {
    repo: &'a str,
    collection: &'a str,
    rkey: Option<&'a str>,
}

/// The PDS has accepted the write, so the index is told what it holds.
/// A mirror that fails leaves the index stale until Jetstream echoes the
/// record; it never turns an accepted write into an error the script would
/// have to undo.
async fn mirror_write(
    caller: &CallerSession,
    written: Written<'_>,
    reference: &RecordRef,
    record: &Value,
) {
    let state = &caller.app_state;
    // The row is keyed by what the PDS answered, which only the write itself
    // vouches for. An answer naming any other record is not indexed.
    if !super::records::reply_names_written(
        &reference.uri,
        written.repo,
        written.collection,
        written.rkey,
    ) {
        tracing::warn!(
            uri = %reference.uri,
            repo = written.repo,
            collection = written.collection,
            "the PDS answered a write with another record's uri; its index row is not written"
        );
        return;
    }
    let (did, collection, rkey) = match parse_at_uri(&reference.uri) {
        Ok(parts) => parts,
        Err(e) => {
            tracing::warn!(
                uri = %reference.uri,
                "record written to the PDS but its index row not written: {e}"
            );
            return;
        }
    };
    let mirrored = super::mirror_network_write(
        &state.records,
        super::NetworkWrite {
            uri: &reference.uri,
            did: &did,
            collection: &collection,
            rkey: &rkey,
            record,
            cid: &reference.cid,
        },
    )
    .await;
    if let Err(e) = mirrored {
        tracing::warn!(uri = %reference.uri, "record written to the PDS but its index mirror failed: {e}");
    }
}

/// A record carries `$type = collection` on the wire, and a PDS fills it in
/// when absent, so the body the index mirrors has to carry it too or the row's
/// body would not match the version its `cid` describes.
fn with_type(mut record: Value, collection: &str) -> Value {
    if let Some(obj) = record.as_object_mut()
        && !obj.contains_key("$type")
    {
        obj.insert("$type".to_string(), json!(collection));
    }
    record
}

/// Returns the PDS's blob reference verbatim, so the guest can drop it into a
/// record field unchanged.
pub async fn upload_blob(
    caller: &CallerSession,
    spec: CallerBlobUpload,
) -> Result<Value, CallerError> {
    // A blob goes to the repo a record write would default to, so a record
    // a delegated script writes can reference it.
    let repo = caller.default_repo();
    crate::repo::upload_blob_to_pds(
        &caller.app_state,
        repo,
        auth_for(caller, repo)?,
        &spec.mime_type,
        Bytes::from(spec.bytes),
    )
    .await
    .map_err(pds_failure)
}

/// The caller's account as their PDS reports it: the DID and handle, and
/// nothing else `getSession` returns. The email address has its own import
/// and capability, [`get_email`].
pub async fn get_session(
    caller: &CallerSession,
    _spec: Value,
) -> Result<CallerAccount, CallerError> {
    let body = own_session(caller).await?;
    Ok(CallerAccount {
        did: caller.did.clone(),
        handle: session_text(&body, "handle"),
    })
}

/// The caller's email address and whether it is confirmed, as their PDS
/// reports it. Behind `caller:email` rather than `caller:read`, so a plugin
/// that starts reading it has a capability to declare and a new consent to
/// ask for.
pub async fn get_email(caller: &CallerSession, _spec: Value) -> Result<CallerEmail, CallerError> {
    let body = own_session(caller).await?;
    Ok(email_from_session(&body))
}

/// `com.atproto.server.getSession` as the caller, checked against the account
/// the session belongs to.
///
/// A service-auth caller is refused. Its token proves who it is acting for,
/// but it carries no credentials of its own, so the runner lends it the
/// user's own sign-in to this instance. Writes have long worked that way, but
/// the user never handed that sign-in to the calling service, and their
/// account details aren't the service's to read through it.
async fn own_session(caller: &CallerSession) -> Result<Value, CallerError> {
    if caller.claims.service_auth_lxm().is_some() {
        return Err(CallerError::NoSession(
            "a service-auth caller's account can't be read: the session it runs with is \
             the user's own sign-in to this instance, not one the calling service holds"
                .into(),
        ));
    }
    let response = caller
        .pds_auth
        .get_with_headers(
            &caller.app_state,
            &caller.did,
            "com.atproto.server.getSession",
            "",
            &[],
        )
        .await
        .map_err(pds_failure)?;
    let status = response.status();
    let bytes = response.bytes().await.map_err(|e| CallerError::Pds {
        status: 0,
        body: e.to_string(),
    })?;
    if !status.is_success() {
        return Err(CallerError::Pds {
            status: status.as_u16(),
            body: String::from_utf8_lossy(&bytes).into_owned(),
        });
    }
    let body: Value = serde_json::from_slice(&bytes).map_err(|e| CallerError::Pds {
        status: status.as_u16(),
        body: format!("getSession answered with something that isn't JSON: {e}"),
    })?;
    check_session_did(&caller.did, &body)?;
    Ok(body)
}

/// A `getSession` body naming a different account, or none, is refused rather
/// than believed.
fn check_session_did(did: &str, body: &Value) -> Result<(), CallerError> {
    match session_text(body, "did") {
        Some(reported) if reported == did => Ok(()),
        other => Err(CallerError::Pds {
            status: 200,
            body: format!(
                "getSession named {} rather than the caller, {did}",
                other.as_deref().unwrap_or("no account")
            ),
        }),
    }
}

fn session_text(body: &Value, key: &str) -> Option<String> {
    body.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// The address, and its confirmation only alongside one.
fn email_from_session(body: &Value) -> CallerEmail {
    let email = session_text(body, "email");
    CallerEmail {
        email_confirmed: email
            .as_ref()
            .and_then(|_| body.get("emailConfirmed").and_then(Value::as_bool)),
        email,
    }
}

/// Unlike every other `host_caller_*` import, this one runs with no
/// [`CallerSession`] at all: a query needs no PDS auth, and a query,
/// record-event or label script has no session to lend. `caller_did` stands
/// in for a session's claims when there is no session; a fully anonymous call
/// still reaches a registered local handler or the proxy.
pub async fn xrpc_query(
    app_state: &AppState,
    caller: Option<&CallerSession>,
    caller_did: Option<&str>,
    spec: CallerXrpcQuery,
) -> Result<Value, CallerError> {
    let mut params: HashMap<String, Value> = spec.params.into_iter().collect();
    let internal_claims;
    let claims: Option<&Claims> = match caller {
        Some(session) => Some(session.claims.as_ref()),
        None => {
            internal_claims = caller_did.map(|did| Claims::internal(did.to_string()));
            internal_claims.as_ref()
        }
    };
    let response =
        crate::xrpc::local::execute_local_query(app_state, &spec.method, &mut params, claims)
            .await
            .map_err(xrpc_failure)?;
    response_json(response).await
}

pub async fn xrpc_procedure(
    caller: &CallerSession,
    spec: CallerXrpcProcedure,
) -> Result<Value, CallerError> {
    // A procedure the call reaches would run with the caller's full session,
    // so a query's read-only one can't start it.
    caller.check_may_write().map_err(CallerError::NoSession)?;
    let mut params: HashMap<String, Value> = spec.params.into_iter().collect();
    let response = crate::xrpc::local::execute_local_procedure(
        &caller.app_state,
        &spec.method,
        &caller.claims,
        &spec.input,
        &mut params,
    )
    .await
    .map_err(xrpc_failure)?;
    response_json(response).await
}

/// `method` sent to the caller's own PDS, which relays it to `spec.proxy` with
/// service auth for them. The PDS is the one the caller's session names; the
/// plugin only names the service, and `method` must be an NSID, so the call
/// can't be sent anywhere else. It counts against the run's HTTP budget in
/// `usage`, as `host_http_request` does, and its answer is read no further
/// than that budget and [`MAX_HTTP_RESPONSE_SIZE`](super::MAX_HTTP_RESPONSE_SIZE) allow.
pub async fn pds_procedure(
    caller: &CallerSession,
    spec: CallerPdsProcedure,
    usage: &mut super::ResourceUsage,
) -> Result<Value, CallerError> {
    happyview_nsid::validate_nsid(&spec.method).map_err(|e| {
        CallerError::Validation(format!("method {:?} is not an NSID: {e}", spec.method))
    })?;
    check_proxy(&spec.proxy)?;
    if caller.claims.service_auth_lxm().is_some() {
        return Err(CallerError::NoSession(
            "a service-auth caller can't send a procedure through the user's PDS: the \
             session it runs with is the user's own sign-in to this instance, not one the \
             calling service holds"
                .into(),
        ));
    }
    let auth = auth_for(caller, &caller.did)?;
    check_rpc_scope(caller, auth, &spec.method, &spec.proxy).await?;

    let sent = serde_json::to_vec(&spec.input).map_or(0, |b| b.len() as u64);
    let limit = super::http::charge(usage, sent).map_err(limit_failure)?;
    let within = super::MAX_HTTP_REQUEST_DURATION;
    let exchange = auth.post_json_via_proxy(
        &caller.app_state,
        &caller.did,
        &spec.method,
        &spec.input,
        &spec.proxy,
        usize::try_from(limit).unwrap_or(usize::MAX),
    );
    let (status, bytes) = match tokio::time::timeout(within, exchange).await {
        Ok(Ok(answer)) => answer,
        Ok(Err(ProxiedError::TooLarge(read))) => {
            return Err(limit_failure(super::http::over_limit(usage, limit, read)));
        }
        Ok(Err(ProxiedError::Failed(e))) => return Err(pds_failure(e)),
        Err(_) => return Err(limit_failure(super::http::HttpError::TimedOut(within))),
    };
    usage.http_bytes_transferred += bytes.len() as u64;
    pds_answer(status, &bytes)
}

fn limit_failure(e: super::http::HttpError) -> CallerError {
    CallerError::Other(e.to_string())
}

/// `proxy` as `atproto-proxy` carries it, `<did>#<service id>`.
fn check_proxy(proxy: &str) -> Result<(), CallerError> {
    let invalid = |why: &str| {
        CallerError::Validation(format!(
            "proxy {proxy:?} {why}; it must be <did>#<service id>"
        ))
    };
    let (did, service) = proxy.split_once('#').ok_or_else(|| invalid("has no '#'"))?;
    if service.is_empty()
        || !service
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(invalid("has no valid service id"));
    }
    atrium_api::types::string::Did::new(did.to_string())
        .map_err(|_| invalid("has no valid DID"))?;
    Ok(())
}

/// The session must grant `rpc:<method>?aud=<proxy>` where its scopes are
/// known here. Where they aren't, the PDS still decides.
async fn check_rpc_scope(
    caller: &CallerSession,
    auth: &PdsAuth,
    method: &str,
    proxy: &str,
) -> Result<(), CallerError> {
    let Some(scopes) = auth
        .granted_scopes(&caller.app_state)
        .await
        .map_err(pds_failure)?
    else {
        return Ok(());
    };
    let granted = happyview_scopes::ScopePermissions::parse(&scopes);
    let required = crate::xrpc::scope_check::required_for(method, &Value::Null, Some(proxy));
    crate::xrpc::scope_check::check(&granted, &required, method).map_err(|e| match e {
        AppError::Forbidden(message) => CallerError::NoSession(message),
        other => CallerError::Other(other.to_string()),
    })
}

/// A collection with no uploaded lexicon is left to the PDS to judge: this
/// instance's registry is not the authority on somebody else's schema.
async fn check_against_lexicon(
    caller: &CallerSession,
    collection: &str,
    record: &Value,
) -> Result<(), CallerError> {
    let Some(schema) = caller
        .app_state
        .lexicons
        .get(collection)
        .await
        .and_then(|l| l.record_schema)
    else {
        return Ok(());
    };
    validate_required_fields(record, &schema).map_err(CallerError::Validation)
}

/// Every write to a PDS as the caller gets its credentials here, so a query's
/// read-only session is refused in one place.
fn auth_for<'a>(caller: &'a CallerSession, repo: &str) -> Result<&'a PdsAuth, CallerError> {
    caller.check_may_write().map_err(CallerError::NoSession)?;
    caller.auth_for(repo).map_err(|did| {
        CallerError::NoSession(format!(
            "{did} has no session with this app, so nothing can sign a write to its \
             repo; the account has to sign in to the app again"
        ))
    })
}

async fn post(
    caller: &CallerSession,
    repo: &str,
    method: &str,
    body: &Value,
) -> Result<Value, CallerError> {
    let response = auth_for(caller, repo)?
        .post_json(&caller.app_state, repo, method, body)
        .await
        .map_err(pds_failure)?;
    pds_json(response).await
}

async fn pds_json(response: reqwest::Response) -> Result<Value, CallerError> {
    let status = response.status().as_u16();
    let bytes = response
        .bytes()
        .await
        .map_err(|e| CallerError::Other(format!("failed to read PDS response: {e}")))?;
    pds_answer(status, &bytes)
}

fn pds_answer(status: u16, bytes: &[u8]) -> Result<Value, CallerError> {
    if !(200..300).contains(&status) {
        return Err(CallerError::Pds {
            status,
            body: String::from_utf8_lossy(bytes).into_owned(),
        });
    }
    if bytes.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(bytes).map_err(|e| CallerError::Other(format!("invalid PDS JSON: {e}")))
}

async fn response_json(response: Response) -> Result<Value, CallerError> {
    let status = response.status().as_u16();
    let bytes = response
        .into_body()
        .collect()
        .await
        .map_err(|e| CallerError::Other(format!("failed to read response body: {e}")))?
        .to_bytes();
    if !(200..300).contains(&status) {
        return Err(CallerError::Xrpc {
            status,
            body: String::from_utf8_lossy(&bytes).into_owned(),
        });
    }
    if bytes.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&bytes)
        .map_err(|e| CallerError::Other(format!("invalid XRPC JSON: {e}")))
}

/// A write whose response carries no URI leaves the guest with nothing to
/// reference, so it is an error rather than an empty ref.
fn record_ref(result: &Value) -> Result<RecordRef, CallerError> {
    let uri = result
        .get("uri")
        .and_then(|v| v.as_str())
        .ok_or_else(|| CallerError::Other("PDS response has no uri".into()))?;
    Ok(RecordRef {
        uri: uri.to_string(),
        cid: result
            .get("cid")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::host::ResourceUsage;

    #[test]
    fn create_body_omits_an_absent_rkey() {
        let body = create_body(
            "did:plc:me",
            "app.bsky.feed.post",
            None,
            &json!({"a": 1}),
            Some(true),
        );
        assert_eq!(
            body,
            json!({
                "repo": "did:plc:me",
                "collection": "app.bsky.feed.post",
                "record": {"a": 1},
                "validate": true,
            })
        );
    }

    #[test]
    fn create_body_carries_rkey_and_validate_false() {
        let body = create_body(
            "did:plc:me",
            "app.bsky.feed.post",
            Some("abc"),
            &json!({"a": 1}),
            Some(false),
        );
        assert_eq!(body["rkey"], "abc");
        assert_eq!(body["validate"], false);
    }

    /// No flag is the PDS's own default: it validates a record whose lexicon
    /// it knows or can resolve, and accepts one whose lexicon it cannot. An
    /// explicit `true` refuses that second record outright.
    #[test]
    fn a_write_that_leaves_validation_to_the_pds_sends_no_flag() {
        let create = create_body("did:plc:me", "app.test.rec", None, &json!({"a": 1}), None);
        assert!(create.get("validate").is_none(), "{create}");
        let put = put_body(
            "did:plc:me",
            "app.test.rec",
            "abc",
            &json!({"a": 1}),
            None,
            None,
        );
        assert!(put.get("validate").is_none(), "{put}");
    }

    #[test]
    fn put_body_omits_swap_record_unless_asked() {
        let body = put_body(
            "did:plc:me",
            "app.bsky.feed.post",
            "abc",
            &json!({"a": 1}),
            None,
            Some(true),
        );
        assert!(body.get("swapRecord").is_none());
        assert_eq!(body["rkey"], "abc");

        let guarded = put_body(
            "did:plc:me",
            "app.bsky.feed.post",
            "abc",
            &json!({"a": 1}),
            Some("bafy"),
            Some(true),
        );
        assert_eq!(guarded["swapRecord"], "bafy");
    }

    #[test]
    fn a_record_without_a_type_gets_its_collection_as_one() {
        let typed = with_type(json!({"a": 1}), "app.bsky.feed.post");
        assert_eq!(typed, json!({"$type": "app.bsky.feed.post", "a": 1}));
        let body = create_body("did:plc:me", "app.bsky.feed.post", None, &typed, Some(true));
        assert_eq!(body["record"]["$type"], "app.bsky.feed.post");
    }

    #[test]
    fn an_existing_type_is_left_alone() {
        let record = json!({"$type": "app.bsky.feed.like", "a": 1});
        assert_eq!(with_type(record.clone(), "app.bsky.feed.post"), record);
        assert_eq!(
            with_type(json!("scalar"), "app.bsky.feed.post"),
            json!("scalar")
        );
    }

    #[test]
    fn delete_body_names_repo_collection_and_rkey() {
        assert_eq!(
            delete_body("did:plc:me", "app.bsky.feed.post", "abc"),
            json!({"repo": "did:plc:me", "collection": "app.bsky.feed.post", "rkey": "abc"})
        );
    }

    #[test]
    fn at_uris_split_into_repo_collection_and_rkey() {
        let (did, collection, rkey) =
            parse_at_uri("at://did:plc:me/app.bsky.feed.post/abc").unwrap();
        assert_eq!(did, "did:plc:me");
        assert_eq!(collection, "app.bsky.feed.post");
        assert_eq!(rkey, "abc");
    }

    #[test]
    fn malformed_at_uris_are_refused() {
        for uri in [
            "https://example.com/a/b",
            "at://did:plc:me/app.bsky.feed.post",
            "at://did:plc:me//abc",
            "at:///app.bsky.feed.post/abc",
        ] {
            let err = parse_at_uri(uri).expect_err(uri);
            assert_eq!(err.code(), "BAD_INPUT", "{uri}");
            assert!(err.to_string().contains(uri), "{uri}");
        }
    }

    #[test]
    fn required_fields_must_be_present_and_non_null() {
        let schema = json!({"required": ["text", "createdAt"]});
        assert!(
            validate_required_fields(&json!({"text": "hi", "createdAt": "now"}), &schema).is_ok()
        );

        let missing = validate_required_fields(&json!({"text": "hi"}), &schema).unwrap_err();
        assert!(missing.contains("createdAt"), "{missing}");

        let null =
            validate_required_fields(&json!({"text": "hi", "createdAt": Value::Null}), &schema)
                .unwrap_err();
        assert!(null.contains("createdAt"), "{null}");
    }

    #[test]
    fn a_schema_without_required_accepts_anything() {
        assert!(validate_required_fields(&json!({}), &json!({"type": "object"})).is_ok());
    }

    #[test]
    fn a_dead_session_stays_an_auth_failure_through_the_pds_path() {
        let err = pds_failure(AppError::Auth("DPoP session not found".into()));
        assert_eq!(err.code(), "AUTH_REQUIRED");
        assert_eq!(err.to_string(), "DPoP session not found");
    }

    #[test]
    fn a_moved_account_keeps_its_own_code_through_the_pds_path() {
        let err = pds_failure(crate::oauth::pds_write::account_moved());
        assert_eq!(err.code(), "ACCOUNT_MOVED");
        assert_eq!(
            err.to_string(),
            "the account moved to another PDS; sign in again"
        );
    }

    #[test]
    fn a_pds_status_survives_the_blob_path() {
        let err = pds_failure(AppError::PdsError(
            axum::http::StatusCode::PAYLOAD_TOO_LARGE,
            axum::body::Bytes::from_static(b"BlobTooLarge"),
        ));
        assert_eq!(err.code(), "PDS_ERROR");
        assert!(matches!(err, CallerError::Pds { status: 413, .. }));
        assert!(err.to_string().contains("BlobTooLarge"), "{err}");
    }

    /// A transport failure never reached a PDS, so there is no status to
    /// report and none is invented.
    #[test]
    fn a_blob_failure_without_a_status_reports_zero() {
        let err = pds_failure(AppError::Internal("connection refused".into()));
        assert!(matches!(err, CallerError::Pds { status: 0, .. }));
        assert!(err.to_string().contains("connection refused"), "{err}");
    }

    #[test]
    fn xrpc_failures_carry_the_status_the_handler_would_have_returned() {
        for (error, expected) in [
            (AppError::BadRequest("no such param".into()), 400),
            (AppError::NotFound("no such method".into()), 404),
            (AppError::Auth("expired".into()), 401),
        ] {
            let err = xrpc_failure(error);
            assert_eq!(err.code(), "XRPC_ERROR");
            assert!(
                matches!(err, CallerError::Xrpc { status, .. } if status == expected),
                "expected {expected}, got {err:?}"
            );
        }
    }

    #[test]
    fn error_codes_separate_the_four_failure_kinds() {
        assert_eq!(
            CallerError::WritableRepo("nope".into()).code(),
            "WRITABLE_REPO"
        );
        let pds = CallerError::Pds {
            status: 400,
            body: "InvalidSwap".into(),
        };
        assert_eq!(pds.code(), "PDS_ERROR");
        assert!(pds.to_string().contains("400"), "{pds}");
        assert!(pds.to_string().contains("InvalidSwap"), "{pds}");

        let xrpc = CallerError::Xrpc {
            status: 502,
            body: "upstream".into(),
        };
        assert_eq!(xrpc.code(), "XRPC_ERROR");
        assert!(xrpc.to_string().contains("502"), "{xrpc}");

        assert_eq!(CallerError::Validation("bad".into()).code(), "BAD_INPUT");
        assert_eq!(CallerError::Other("boom".into()).code(), "HOST_ERROR");
    }

    /// The account and the address are read from the same body but handed
    /// out separately, the confirmation only alongside an address, and a body
    /// naming another account, or none, is refused.
    #[test]
    fn a_session_is_split_into_the_account_and_its_email() {
        let full = json!({
            "did": "did:plc:me", "handle": "me.test", "email": "me@example.com",
            "emailConfirmed": true, "emailAuthFactor": false, "active": true,
            "didDoc": {"id": "did:plc:me"},
        });
        check_session_did("did:plc:me", &full).unwrap();
        assert_eq!(
            serde_json::to_value(email_from_session(&full)).unwrap(),
            json!({"email": "me@example.com", "email_confirmed": true})
        );

        // Neither transition:email nor account:email: the PDS leaves the
        // address out.
        let bare = json!({"did": "did:plc:me", "handle": "me.test"});
        assert_eq!(
            serde_json::to_value(email_from_session(&bare)).unwrap(),
            json!({})
        );
        // A confirmation flag with no address means nothing.
        let flag_only = json!({"did": "did:plc:me", "email": "", "emailConfirmed": true});
        assert_eq!(email_from_session(&flag_only), CallerEmail::default());

        for body in [
            json!({"did": "did:plc:other"}),
            json!({"handle": "me.test"}),
        ] {
            let err = check_session_did("did:plc:me", &body).unwrap_err();
            assert_eq!(err.code(), "PDS_ERROR", "{body}");
        }
    }

    /// A service-auth caller runs with the user's own sign-in to this
    /// instance, lent by the runner, so neither its account nor its address is
    /// read: both are refused before anything reaches a PDS. (The in-process
    /// PDS would answer `not_served`, a `PDS_ERROR`, had the call got there.)
    #[tokio::test]
    async fn a_service_auth_caller_reads_no_account() {
        let mut state = crate::test_support::test_state_with_pool(
            crate::test_support::migrated_memory_pool().await,
        );
        state.test = Some(std::sync::Arc::new(crate::testing::TestHarness::new(
            "a.test.lua",
        )));
        for lxm in [None, Some("app.test.doThing".to_string())] {
            let caller = CallerSession {
                did: "did:plc:alice".into(),
                delegate_did: None,
                claims: std::sync::Arc::new(Claims::service_auth_for_test(
                    "did:plc:alice".into(),
                    lxm,
                )),
                pds_auth: std::sync::Arc::new(crate::repo::test_pds_auth(&state).unwrap()),
                app_state: state.clone(),
                refusals: Default::default(),
                delegate_pds_auth: None,
                read_only: false,
            };
            let err = get_session(&caller, json!({})).await.unwrap_err();
            assert_eq!(err.code(), "NO_SESSION", "{err}");
            let err = get_email(&caller, json!({})).await.unwrap_err();
            assert_eq!(err.code(), "NO_SESSION", "{err}");
        }
    }

    /// A stub `atrium_oauth` session, as `plugin::host::jobs`'s tests build
    /// one, whose PDS is the returned mock server: the dashboard's cookie
    /// path, which acts with `PdsAuth::OAuth` rather than DPoP.
    async fn cookie_caller(did: &str) -> (CallerSession, wiremock::MockServer) {
        use atrium_common::store::Store;
        let state = crate::test_support::test_state_with_pool(
            crate::test_support::migrated_memory_pool().await,
        );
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
                "refresh_token": null, "access_token": "cookie-access-token",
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
            claims: std::sync::Arc::new(Claims::internal(did.to_string())),
            pds_auth: std::sync::Arc::new(crate::repo::PdsAuth::OAuth(std::sync::Arc::new(
                session,
            ))),
            app_state: state,
            refusals: Default::default(),
            delegate_pds_auth: None,
            read_only: false,
        };
        (caller, pds)
    }

    fn write_reply(method: &str, uri: &str) -> wiremock::Mock {
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path(format!("/xrpc/{method}")))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_json(json!({ "uri": uri, "cid": "bafyreply" })),
            )
            .up_to_n_times(1)
    }

    async fn indexed(caller: &CallerSession, uri: &str) -> bool {
        let row: Option<(String,)> =
            crate::db::query_as("SELECT uri FROM happyview_records WHERE uri = ?")
                .bind(uri)
                .fetch_optional(&caller.app_state.db)
                .await
                .unwrap();
        row.is_some()
    }

    /// The index row is keyed by the PDS's answer, so an answer naming any
    /// record but the one written must not be indexed: another account's, in
    /// another collection, or at another key than the caller chose.
    #[tokio::test]
    async fn a_reply_naming_another_record_is_not_indexed() {
        let (caller, pds) = cookie_caller("did:plc:alice").await;
        let create = |rkey: &str| -> CallerRecordCreate {
            serde_json::from_value(json!({
                "collection": "app.test.rec", "rkey": rkey,
                "record": {"text": "hi"}, "validate": false,
            }))
            .unwrap()
        };

        let elsewhere = [
            "at://did:plc:victim/app.test.rec/1",
            "at://did:plc:alice/app.test.other/1",
            "at://did:plc:alice/app.test.rec/2",
        ];
        for uri in elsewhere {
            write_reply("com.atproto.repo.createRecord", uri)
                .mount(&pds)
                .await;
            create_record(&caller, create("1")).await.unwrap();
            assert!(!indexed(&caller, uri).await, "{uri} was indexed");
        }

        // With no rkey chosen, the PDS picks one, but it must still be one.
        let no_rkey: CallerRecordCreate = serde_json::from_value(json!({
            "collection": "app.test.rec", "record": {"text": "hi"}, "validate": false,
        }))
        .unwrap();
        write_reply(
            "com.atproto.repo.createRecord",
            "at://did:plc:alice/app.test.rec/a/b",
        )
        .mount(&pds)
        .await;
        create_record(&caller, no_rkey.clone()).await.unwrap();
        let rows: (i64,) = crate::db::query_as(
            "SELECT COUNT(*) FROM happyview_records WHERE uri LIKE 'at://did:plc:alice/app.test.rec/a%'",
        )
        .fetch_one(&caller.app_state.db)
        .await
        .unwrap();
        assert_eq!(rows.0, 0, "a malformed record key was indexed");

        write_reply(
            "com.atproto.repo.putRecord",
            "at://did:plc:victim/app.test.rec/1",
        )
        .mount(&pds)
        .await;
        put_record(
            &caller,
            serde_json::from_value(json!({
                "uri": "at://did:plc:alice/app.test.rec/1",
                "record": {"text": "hi"}, "validate": false,
            }))
            .unwrap(),
        )
        .await
        .unwrap();
        assert!(!indexed(&caller, "at://did:plc:victim/app.test.rec/1").await);

        // The answer for the record written is still indexed.
        write_reply(
            "com.atproto.repo.createRecord",
            "at://did:plc:alice/app.test.rec/1",
        )
        .mount(&pds)
        .await;
        create_record(&caller, create("1")).await.unwrap();
        assert!(indexed(&caller, "at://did:plc:alice/app.test.rec/1").await);
    }

    fn get_session_mock(body: Value) -> wiremock::Mock {
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(
                "/xrpc/com.atproto.server.getSession",
            ))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(body))
    }

    /// The cookie path reads the same account, and the address only through
    /// its own call.
    #[tokio::test]
    async fn a_cookie_caller_reads_their_account_and_email_apart() {
        let did = "did:plc:cookiecaller";
        let (caller, pds) = cookie_caller(did).await;
        get_session_mock(json!({
            "did": did, "handle": "cookie.test", "email": "cookie@example.com",
            "emailConfirmed": true,
        }))
        .expect(2)
        .mount(&pds)
        .await;

        let account = get_session(&caller, json!({})).await.unwrap();
        assert_eq!(
            serde_json::to_value(&account).unwrap(),
            json!({"did": did, "handle": "cookie.test"})
        );
        let email = get_email(&caller, json!({})).await.unwrap();
        assert_eq!(
            serde_json::to_value(&email).unwrap(),
            json!({"email": "cookie@example.com", "email_confirmed": true})
        );
    }

    /// Whatever path the session came by, a reply about someone else hands
    /// out neither their account nor their address.
    #[tokio::test]
    async fn a_session_naming_another_account_is_refused_on_the_cookie_path() {
        let did = "did:plc:cookiecaller2";
        let (caller, pds) = cookie_caller(did).await;
        get_session_mock(json!({
            "did": "did:plc:someoneelse", "handle": "else.test", "email": "else@example.com",
        }))
        .mount(&pds)
        .await;

        let err = get_session(&caller, json!({})).await.unwrap_err();
        assert_eq!(err.code(), "PDS_ERROR", "{err}");
        let err = get_email(&caller, json!({})).await.unwrap_err();
        assert_eq!(err.code(), "PDS_ERROR", "{err}");
        assert!(!err.to_string().contains("else@example.com"), "{err}");
    }

    const JOIN: &str = "com.example.group.requestJoin";
    const GROUPS: &str = "did:web:groups.example#example_group";

    fn pds_call(method: &str, proxy: &str) -> CallerPdsProcedure {
        CallerPdsProcedure {
            method: method.into(),
            input: json!({ "group": "g1" }),
            proxy: proxy.into(),
        }
    }

    #[test]
    fn a_proxy_names_a_did_and_a_service() {
        for proxy in [
            GROUPS,
            "did:plc:abcdefghijklmnopqrstuvwx#atproto_labeler",
            "did:web:localhost%3A8080#svc-1",
        ] {
            check_proxy(proxy).unwrap_or_else(|e| panic!("{proxy}: {e}"));
        }
        for proxy in [
            "",
            "did:web:groups.example",
            "did:web:groups.example#",
            "#example_group",
            "https://elsewhere.example#example_group",
            "https://elsewhere.example/xrpc#example_group",
            "did:web:elsewhere.example/path#example_group",
            "did:web:elsewhere.example?x=1#example_group",
            "user@elsewhere.example#example_group",
            "did:web:groups.example#a#b",
            "did:web:groups.example#a b",
            "did:web:groups.example#a\r\nhost: elsewhere.example",
            "did:web:groups.example#a/../b",
        ] {
            let err = check_proxy(proxy).expect_err(proxy);
            assert_eq!(err.code(), "BAD_INPUT", "{proxy:?}");
        }
    }

    /// The call goes to the PDS the session names, carrying the proxy, and a
    /// later write from the same session goes to the PDS itself, with none.
    #[tokio::test]
    async fn a_pds_procedure_reaches_the_callers_pds_with_the_proxy() {
        let (caller, pds) = cookie_caller("did:plc:pdsprocedure").await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path(format!("/xrpc/{JOIN}")))
            .and(wiremock::matchers::header("atproto-proxy", GROUPS))
            .and(wiremock::matchers::body_json(json!({ "group": "g1" })))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(json!({ "status": "pending" })),
            )
            .expect(1)
            .mount(&pds)
            .await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path(
                "/xrpc/com.atproto.repo.createRecord",
            ))
            .and(|r: &wiremock::Request| !r.headers.contains_key("atproto-proxy"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(
                json!({ "uri": "at://did:plc:pdsprocedure/app.test.rec/1", "cid": "bafy" }),
            ))
            .expect(1)
            .mount(&pds)
            .await;

        let mut usage = ResourceUsage::default();
        let answer = pds_procedure(&caller, pds_call(JOIN, GROUPS), &mut usage)
            .await
            .unwrap();
        assert_eq!(answer, json!({ "status": "pending" }));
        assert_eq!(usage.http_requests, 1);
        assert!(usage.http_bytes_transferred > 0);

        let create: CallerRecordCreate = serde_json::from_value(json!({
            "collection": "app.test.rec", "rkey": "1", "record": {}, "validate": false,
        }))
        .unwrap();
        create_record(&caller, create).await.unwrap();
    }

    /// A method or proxy that could point the request anywhere but the
    /// caller's PDS is refused before anything is sent.
    #[tokio::test]
    async fn a_pds_procedure_that_could_go_elsewhere_sends_nothing() {
        let (caller, pds) = cookie_caller("did:plc:pdsprocedurebad").await;
        wiremock::Mock::given(wiremock::matchers::any())
            .respond_with(wiremock::ResponseTemplate::new(500))
            .expect(0)
            .mount(&pds)
            .await;

        for method in [
            "",
            "../com.atproto.server.deleteAccount",
            "https://elsewhere.example/xrpc/com.example.do",
            "com.example.group.requestJoin?aud=x",
            "com.example.group/requestJoin",
            "@elsewhere.example",
        ] {
            let err = pds_procedure(
                &caller,
                pds_call(method, GROUPS),
                &mut ResourceUsage::default(),
            )
            .await
            .expect_err(method);
            assert_eq!(err.code(), "BAD_INPUT", "{method:?}");
        }
        for proxy in ["did:web:groups.example", "https://elsewhere.example#x"] {
            let err = pds_procedure(
                &caller,
                pds_call(JOIN, proxy),
                &mut ResourceUsage::default(),
            )
            .await
            .expect_err(proxy);
            assert_eq!(err.code(), "BAD_INPUT", "{proxy:?}");
        }
    }

    /// The call is one of the run's requests, refused once they are spent,
    /// and its answer is read no further than what is left of the run's
    /// transfer budget.
    #[tokio::test]
    async fn a_pds_procedure_counts_against_the_runs_budget() {
        let (caller, pds) = cookie_caller("did:plc:pdsprocedurebudget").await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path(format!("/xrpc/{JOIN}")))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_json(json!({ "status": "pending", "padding": "x".repeat(4096) })),
            )
            .expect(1)
            .mount(&pds)
            .await;

        let mut spent = ResourceUsage {
            http_requests: crate::plugin::host::MAX_HTTP_REQUESTS,
            ..Default::default()
        };
        let err = pds_procedure(&caller, pds_call(JOIN, GROUPS), &mut spent)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Too many requests"), "{err}");

        let mut nearly_full = ResourceUsage {
            http_bytes_transferred: crate::plugin::host::MAX_HTTP_TOTAL_TRANSFER - 1024,
            ..Default::default()
        };
        let err = pds_procedure(&caller, pds_call(JOIN, GROUPS), &mut nearly_full)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Transfer limit exceeded"), "{err}");
        assert!(nearly_full.http_bytes_transferred > crate::plugin::host::MAX_HTTP_TOTAL_TRANSFER);
    }

    /// A query's read-only session and a service-auth caller's lent one
    /// can't send a procedure through the user's PDS.
    #[tokio::test]
    async fn a_pds_procedure_needs_the_callers_own_writable_session() {
        let (mut caller, pds) = cookie_caller("did:plc:pdsprocedureno").await;
        wiremock::Mock::given(wiremock::matchers::any())
            .respond_with(wiremock::ResponseTemplate::new(500))
            .expect(0)
            .mount(&pds)
            .await;

        caller.read_only = true;
        let err = pds_procedure(
            &caller,
            pds_call(JOIN, GROUPS),
            &mut ResourceUsage::default(),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code(), "NO_SESSION", "{err}");

        caller.read_only = false;
        caller.claims = std::sync::Arc::new(Claims::service_auth_for_test(
            caller.did.clone(),
            Some(JOIN.to_string()),
        ));
        let err = pds_procedure(
            &caller,
            pds_call(JOIN, GROUPS),
            &mut ResourceUsage::default(),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code(), "NO_SESSION", "{err}");
    }

    /// The refusal message reaches the guest verbatim, so it has to survive
    /// the trip through `CallerError`.
    #[test]
    fn a_foreign_repo_is_refused_with_the_shared_message() {
        let err = CallerError::WritableRepo(
            check_writable_repo("did:plc:other", "did:plc:me", None).unwrap_err(),
        );
        assert!(err.to_string().contains("did:plc:other"), "{err}");
        assert!(err.to_string().contains("linked_repos"), "{err}");
    }

    /// The path `happyview.record` takes: a write answered by the in-process PDS
    /// is mirrored into the index with the CID the fake computed.
    #[tokio::test]
    async fn a_test_runs_write_reaches_the_fake_and_is_mirrored() {
        let harness = std::sync::Arc::new(crate::testing::TestHarness::new("a.test.lua"));
        let mut state = crate::test_support::test_state_with_pool(
            crate::test_support::migrated_memory_pool().await,
        );
        state.test = Some(harness.clone());
        let caller = CallerSession {
            did: "did:plc:alice".into(),
            delegate_did: None,
            claims: std::sync::Arc::new(Claims::internal("did:plc:alice".into())),
            pds_auth: std::sync::Arc::new(crate::repo::test_pds_auth(&state).unwrap()),
            app_state: state.clone(),
            refusals: Default::default(),
            delegate_pds_auth: None,
            read_only: false,
        };
        let reference = create_record(
            &caller,
            serde_json::from_value(json!({
                "collection": "app.test.rec", "rkey": "1", "record": {"text": "hi"}, "validate": false,
            }))
            .unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(
            harness.pds().writes()[0].cid.as_deref(),
            Some(reference.cid.as_str())
        );
        let (cid,): (String,) =
            crate::db::query_as("SELECT cid FROM happyview_records WHERE uri = ?")
                .bind(&reference.uri)
                .fetch_one(&state.db)
                .await
                .unwrap();
        assert_eq!(cid, reference.cid);
    }

    /// An unindexed collection never sees a Jetstream echo, so the mirrored
    /// row is the only copy a script's `db.get` can find. It must be stored,
    /// and readable, even though `indexed_at` stays unset.
    #[tokio::test]
    async fn a_write_into_an_unindexed_collection_stays_readable() {
        let harness = std::sync::Arc::new(crate::testing::TestHarness::new("a.test.lua"));
        let mut state = crate::test_support::test_state_with_pool(
            crate::test_support::migrated_memory_pool().await,
        );
        state.test = Some(harness.clone());
        let parsed = crate::lexicon::ParsedLexicon::parse(
            json!({
                "lexicon": 1,
                "id": "app.test.quiet",
                "defs": {"main": {"type": "record", "key": "tid"}},
            }),
            1,
            None,
        )
        .unwrap();
        state.lexicons.upsert_unindexed(parsed).await;
        assert!(!state.lexicons.is_indexed("app.test.quiet"));

        let caller = CallerSession {
            did: "did:plc:alice".into(),
            delegate_did: None,
            claims: std::sync::Arc::new(Claims::internal("did:plc:alice".into())),
            pds_auth: std::sync::Arc::new(crate::repo::test_pds_auth(&state).unwrap()),
            app_state: state.clone(),
            refusals: Default::default(),
            delegate_pds_auth: None,
            read_only: false,
        };
        let reference = create_record(
            &caller,
            serde_json::from_value(json!({
                "collection": "app.test.quiet", "rkey": "1", "record": {"text": "hi"}, "validate": false,
            }))
            .unwrap(),
        )
        .await
        .unwrap();

        let got = crate::plugin::host::records_get(
            &state.db,
            state.db_backend,
            &crate::record_store::CollectionIds::default(),
            &reference.uri,
        )
        .await
        .unwrap()
        .expect("the mirrored row is readable");
        assert_eq!(got["cid"], reference.cid.as_str());
        assert_eq!(got["record"]["text"], "hi");

        let (indexed_at,): (Option<String>,) =
            crate::db::query_as("SELECT indexed_at FROM happyview_records WHERE uri = ?")
                .bind(&reference.uri)
                .fetch_one(&state.db)
                .await
                .unwrap();
        assert_eq!(indexed_at, None);
    }

    /// A create or put away from a collection's literal record key is refused
    /// before anything reaches the PDS.
    #[tokio::test]
    async fn a_write_away_from_a_literal_key_never_reaches_the_pds() {
        let did = "did:plc:literalcaller";
        let (caller, pds) = cookie_caller(did).await;
        let parsed = crate::lexicon::ParsedLexicon::parse(
            json!({
                "lexicon": 1,
                "id": "app.test.profile",
                "defs": {"main": {"type": "record", "key": "literal:self"}},
            }),
            1,
            None,
        )
        .unwrap();
        caller.app_state.lexicons.upsert(parsed).await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(wiremock::ResponseTemplate::new(500))
            .expect(0)
            .mount(&pds)
            .await;

        for create in [
            json!({ "collection": "app.test.profile", "rkey": "other", "record": {} }),
            json!({ "collection": "app.test.profile", "record": {} }),
        ] {
            let create: CallerRecordCreate = serde_json::from_value(create).unwrap();
            let err = create_record(&caller, create).await.unwrap_err();
            assert_eq!(err.code(), "BAD_INPUT", "{err}");
        }
        let put: CallerRecordPut = serde_json::from_value(json!({
            "uri": format!("at://{did}/app.test.profile/other"), "record": {},
        }))
        .unwrap();
        assert_eq!(
            put_record(&caller, put).await.unwrap_err().code(),
            "BAD_INPUT"
        );
    }

    /// A query's session reads as the caller but never writes: every write
    /// is refused with `NO_SESSION` before anything reaches the PDS, and the
    /// account read still goes through.
    #[tokio::test]
    async fn a_read_only_session_reads_but_never_writes() {
        let did = "did:plc:querycaller";
        let (mut caller, pds) = cookie_caller(did).await;
        caller.read_only = true;
        get_session_mock(json!({ "did": did, "handle": "query.test" }))
            .expect(1)
            .mount(&pds)
            .await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(wiremock::ResponseTemplate::new(500))
            .expect(0)
            .mount(&pds)
            .await;

        let account = get_session(&caller, json!({})).await.unwrap();
        assert_eq!(account.handle.as_deref(), Some("query.test"));

        let create: CallerRecordCreate =
            serde_json::from_value(json!({ "collection": "app.test.rec", "record": {} })).unwrap();
        let err = create_record(&caller, create).await.unwrap_err();
        assert_eq!(err.code(), "NO_SESSION", "{err}");
        let put: CallerRecordPut = serde_json::from_value(json!({
            "uri": format!("at://{did}/app.test.rec/1"), "record": {},
        }))
        .unwrap();
        assert_eq!(
            put_record(&caller, put).await.unwrap_err().code(),
            "NO_SESSION"
        );
        let delete: CallerRecordDelete =
            serde_json::from_value(json!({ "uri": format!("at://{did}/app.test.rec/1") })).unwrap();
        assert_eq!(
            delete_record(&caller, delete).await.unwrap_err().code(),
            "NO_SESSION"
        );
        let blob: CallerBlobUpload =
            serde_json::from_value(json!({ "mime_type": "text/plain", "bytes": "hi" })).unwrap();
        assert_eq!(
            upload_blob(&caller, blob).await.unwrap_err().code(),
            "NO_SESSION"
        );
        let procedure: CallerXrpcProcedure =
            serde_json::from_value(json!({ "method": "app.test.doThing", "input": {} })).unwrap();
        assert_eq!(
            xrpc_procedure(&caller, procedure).await.unwrap_err().code(),
            "NO_SESSION"
        );
    }
}
