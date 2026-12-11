//! Reading a permissioned repo from the user's own PDS.
//!
//! Used to verify a migration and to sync a repo once it is
//! [`native`](crate::spaces::host_mode::HostMode::Native).
//!
//! A read goes through one of the author's sessions, HappyView acting as an
//! OAuth *client* against their PDS, or a space credential HappyView issues
//! itself as the space's host (`spaces::repo_access`).

use crate::AppState;
use crate::error::AppError;
use crate::spaces::commit::{SignedCommit, SpaceVerifyingKey, decode_lex_bytes};
use crate::spaces::space_mac;

/// What an oplog entry did to its record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpAction {
    Create,
    Update,
    Delete,
}

/// One entry from `listRepoOps`.
#[derive(Debug, Clone)]
pub struct RepoOp {
    pub rev: String,
    pub action: OpAction,
    pub collection: String,
    pub rkey: String,
    pub cid: Option<String>,
    pub prev: Option<String>,
    /// Inlined record value. Absent for a delete, when the caller asked for
    /// metadata only, or when a later op has superseded this one.
    pub value: Option<serde_json::Value>,
}

/// Parse one page of a `listRepoOps` response into its ops and next cursor.
///
/// An `opEntry` carries no action: it is implied by which CIDs are null. A null
/// `cid` is a delete, a null `prev` a create, and both present an update. Both
/// the reference PDS and ZDS send this shape.
///
/// A malformed entry fails the whole page. Skipping it would apply the rest,
/// and the set hash would then disagree for a reason no log explains.
pub fn parse_repo_ops_page(
    body: &serde_json::Value,
) -> Result<(Vec<RepoOp>, Option<String>), AppError> {
    let entries = body
        .get("ops")
        .and_then(|v| v.as_array())
        .ok_or_else(|| AppError::Internal("listRepoOps returned no ops array".into()))?;

    let str_field = |op: &serde_json::Value, field: &str| -> Result<String, AppError> {
        op.get(field)
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or_else(|| AppError::Internal(format!("listRepoOps entry is missing {field}")))
    };
    let nullable_cid = |op: &serde_json::Value, field: &str| {
        op.get(field).and_then(|v| v.as_str()).map(str::to_string)
    };

    let mut ops = Vec::with_capacity(entries.len());
    for op in entries {
        let cid = nullable_cid(op, "cid");
        let prev = nullable_cid(op, "prev");
        let action = match (&cid, &prev) {
            (None, Some(_)) => OpAction::Delete,
            (Some(_), None) => OpAction::Create,
            (Some(_), Some(_)) => OpAction::Update,
            (None, None) => {
                return Err(AppError::Internal(
                    "listRepoOps entry has neither cid nor prev".into(),
                ));
            }
        };
        ops.push(RepoOp {
            rev: str_field(op, "rev")?,
            action,
            collection: str_field(op, "collection")?,
            rkey: str_field(op, "rkey")?,
            cid,
            prev,
            value: op.get("value").filter(|v| !v.is_null()).cloned(),
        });
    }

    let cursor = body
        .get("cursor")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    Ok((ops, cursor))
}

/// Walk every page of `listRepoOps` from `since`, via `fetch`.
///
/// `fetch` performs one request with the given query parameters. Kept separate
/// from the transport so the paging itself can be driven against a real host
/// without an OAuth session.
///
/// Reading only the first page does more than slow sync down: the next sync
/// starts from the same cursor, gets the same page, and never catches up.
pub async fn collect_repo_ops<F, Fut>(
    space_uri: &str,
    author_did: &str,
    since: Option<&str>,
    mut fetch: F,
) -> Result<Vec<RepoOp>, AppError>
where
    F: FnMut(Vec<(&'static str, String)>) -> Fut,
    Fut: std::future::Future<Output = Result<serde_json::Value, AppError>>,
{
    let mut all: Vec<RepoOp> = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut params = vec![
            ("space", space_uri.to_string()),
            ("repo", author_did.to_string()),
        ];
        match &cursor {
            None => {
                if let Some(s) = since {
                    params.push(("since", s.to_string()));
                }
            }
            Some(c) => {
                params.push(("cursor", c.clone()));
                // Also the last rev seen, as `since`. The spec gives `cursor`
                // precedence, so a conforming host ignores it; pds.js ignores
                // `cursor` instead and pages by `since` alone, and without this
                // re-serves the first page forever.
                if let Some(last) = all.last() {
                    params.push(("since", last.rev.clone()));
                }
            }
        }

        let (ops, next) = parse_repo_ops_page(&fetch(params).await?)?;
        all.extend(ops);

        match next {
            Some(next) if Some(&next) == cursor.as_ref() => {
                return Err(AppError::Internal(
                    "listRepoOps returned the same cursor twice".into(),
                ));
            }
            Some(next) => cursor = Some(next),
            None => return Ok(all),
        }
    }
}

fn decode_32(value: &serde_json::Value, field: &str) -> Result<[u8; 32], AppError> {
    decode_lex_bytes(value, field)?
        .try_into()
        .map_err(|_| AppError::Internal(format!("commit {field} is not 32 bytes")))
}

/// Parse a `signedCommit` as it appears in a `getLatestCommit` response.
pub fn parse_signed_commit(commit: &serde_json::Value) -> Result<SignedCommit, AppError> {
    let ver = commit.get("ver").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
    Ok(SignedCommit {
        ver,
        hash: decode_32(commit, "hash")?,
        ikm: decode_32(commit, "ikm")?,
        sig: decode_lex_bytes(commit, "sig")?,
        mac: decode_32(commit, "mac")?,
        rev: str_field(commit, "rev")?,
    })
}

/// Parse a proposal 0016 `commit`, which carries `data` where a signed commit
/// carried `hash`.
pub fn parse_mac_commit(commit: &serde_json::Value) -> Result<space_mac::Commit, AppError> {
    let ver = commit.get("ver").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
    Ok(space_mac::Commit {
        ver,
        repo: str_field(commit, "repo")?,
        space: str_field(commit, "space")?,
        rev: str_field(commit, "rev")?,
        data: decode_32(commit, "data")?,
    })
}

fn str_field(commit: &serde_json::Value, field: &str) -> Result<String, AppError> {
    commit
        .get(field)
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| AppError::Internal(format!("commit is missing {field}")))
}

/// A commit from a repo's host, after it has been authenticated.
#[derive(Debug, Clone)]
pub enum VerifiedCommit {
    /// The pre-0016 shape, signed by the author's `#atproto` key.
    Signed(SignedCommit),
    /// The 0016 shape, authenticated by the MAC its response carried.
    Mac(space_mac::Commit),
}

impl VerifiedCommit {
    pub fn rev(&self) -> &str {
        match self {
            Self::Signed(c) => &c.rev,
            Self::Mac(c) => &c.rev,
        }
    }

    /// The sha256 of the repo's LtHash state.
    pub fn hash(&self) -> &[u8; 32] {
        match self {
            Self::Signed(c) => &c.hash,
            Self::Mac(c) => &c.data,
        }
    }
}

/// Resolve the key a repo's commits are signed with: the **author's** account
/// key.
///
/// This is not `credential::resolve_space_key`, which prefers
/// `#atproto_space` and answers a different question. A space *credential* is
/// signed by the space authority; a repo *commit* is signed by the account whose
/// records it summarises, always with that account's `#atproto` key.
pub async fn author_signing_key(
    http: &reqwest::Client,
    plc_url: &str,
    author_did: &str,
) -> Result<SpaceVerifyingKey, AppError> {
    let did_doc = crate::profile::resolve_did_document(http, plc_url, author_did).await?;
    signing_key_from_doc(&did_doc, author_did)
}

fn signing_key_from_doc(
    did_doc: &crate::profile::DidDocument,
    author_did: &str,
) -> Result<SpaceVerifyingKey, AppError> {
    let vm = did_doc
        .verification_method
        .iter()
        .find(|v| v.id.ends_with("#atproto"))
        .ok_or_else(|| {
            AppError::Auth(format!(
                "author {author_did} has no #atproto verification method"
            ))
        })?;
    let multibase = vm.public_key_multibase.as_deref().ok_or_else(|| {
        AppError::Auth("#atproto verification method missing publicKeyMultibase".into())
    })?;
    crate::spaces::credential::multikey_to_space_key(multibase)
}

/// The current commit for a repo on its host, authenticated.
///
/// Hosts are mid-transition between two commit models, so this accepts both
/// and lets the host's answer pick the check. When the author publishes a
/// `#atproto_kem` key we always ask for a MAC: under OAuth 0016 makes it
/// optional, but it is what ties the answer to the author's DID document, as
/// the signature did. A host that predates 0016 ignores the header.
pub async fn get_verified_commit(
    state: &AppState,
    session: &crate::HappyViewOAuthSession,
    space_uri: &str,
    author_did: &str,
) -> Result<VerifiedCommit, AppError> {
    verified_commit_via(state, space_uri, author_did, |space, want| async move {
        let params = [
            ("space", space),
            // `repo`, not `did`: ZDS answers InvalidRequest "Missing
            // repo" without it.
            ("repo", author_did.to_string()),
        ];
        let request = crate::repo::pds::pds_get_json(
            state,
            session,
            "com.atproto.space.getLatestCommit",
            &params,
        );
        let (body, received) = crate::http_retry::with_headers(want, request).await;
        Ok((body?, received))
    })
    .await
}

/// [`get_verified_commit`], reaching the host with `access`.
pub async fn get_verified_commit_with(
    state: &AppState,
    access: &crate::spaces::repo_access::RepoAccess,
    space: &crate::spaces::types::Space,
    space_uri: &str,
    author_did: &str,
    refresh: crate::spaces::repo_access::TokenRefresh,
) -> Result<VerifiedCommit, AppError> {
    verified_commit_via(state, space_uri, author_did, |space_ref, want| async move {
        let params = [("space", space_ref), ("repo", author_did.to_string())];
        access
            .get_json_with(
                refresh,
                state,
                space,
                author_did,
                "com.atproto.space.getLatestCommit",
                &params,
                want,
            )
            .await
    })
    .await
}

/// Ask for the commit with `fetch`, given the space in the form the author's
/// host takes and the headers to send, and authenticate the answer.
async fn verified_commit_via<F, Fut>(
    state: &AppState,
    space_uri: &str,
    author_did: &str,
    fetch: F,
) -> Result<VerifiedCommit, AppError>
where
    F: Fn(
        String,
        Vec<(
            atrium_xrpc::http::HeaderName,
            atrium_xrpc::http::HeaderValue,
        )>,
    ) -> Fut,
    Fut: std::future::Future<
            Output = Result<(serde_json::Value, atrium_xrpc::http::HeaderMap), AppError>,
        >,
{
    let did_doc =
        crate::profile::resolve_did_document(&state.http, &state.config.plc_url, author_did)
            .await?;
    let exchange = space_mac::author_kem_key(&did_doc)?.map(|key| space_mac::encapsulate(&key));
    let want = exchange
        .as_ref()
        .map(space_mac::commit_mac_request_headers)
        .transpose()?;
    let pds = crate::profile::find_service_endpoint(&did_doc, "atproto_pds");

    // The space named in the form the author's host takes.
    let fetch = &fetch;
    let (body, headers) = crate::spaces::pds_support::with_space_uri_form(
        state,
        pds.as_deref(),
        space_uri,
        |space| {
            let want = want.clone().unwrap_or_default();
            async move { fetch(space, want).await }
        },
    )
    .await?;

    let commit = body
        .get("commit")
        .ok_or_else(|| AppError::Internal("getLatestCommit returned no commit".into()))?;
    verify_remote_commit(
        commit,
        space_uri,
        author_did,
        &did_doc,
        exchange.as_ref(),
        &headers,
    )
}

/// Authenticate a commit as one of the two shapes a host may answer with.
pub fn verify_remote_commit(
    commit: &serde_json::Value,
    space_uri: &str,
    author_did: &str,
    did_doc: &crate::profile::DidDocument,
    exchange: Option<&space_mac::Encapsulation>,
    headers: &axum::http::HeaderMap,
) -> Result<VerifiedCommit, AppError> {
    if commit.get("data").is_none() {
        let commit = parse_signed_commit(commit)?;
        let key = signing_key_from_doc(did_doc, author_did)?;
        // Signed commits predate `at:space/`, so their signature covers the
        // `at://…/space/…` form; a host that signs over `at:space/` is read
        // too.
        let legacy = crate::spaces::canonical_uri(space_uri);
        crate::spaces::commit::verify_commit(&commit, &legacy, author_did, &key).or_else(|e| {
            crate::spaces::commit::verify_commit(
                &commit,
                &crate::spaces::UriForm::AtSpace.write(&legacy),
                author_did,
                &key,
            )
            .map_err(|_| e)
        })?;
        return Ok(VerifiedCommit::Signed(commit));
    }

    let commit = parse_mac_commit(commit)?;
    let exchange = exchange.ok_or_else(|| {
        AppError::Auth(format!(
            "author {author_did} publishes no #atproto_kem key, so their host's commit \
             cannot be authenticated"
        ))
    })?;
    space_mac::verify_commit_response(&commit, space_uri, author_did, exchange, headers)?;
    Ok(VerifiedCommit::Mac(commit))
}

/// A blob that a record in the author's repo in the space references, as
/// their own PDS serves it through `com.atproto.space.getBlob`.
///
/// Proposal 0016 stores a space blob on the authoring repo's host, which
/// serves it only through `space.getBlob`, authenticated as the repo's account
/// or with a space credential. Public `sync.getBlob` won't serve a blob that
/// only space records reference. Answers the bytes and their media type, after
/// checking that the bytes hash to `cid`.
pub async fn get_blob(
    state: &AppState,
    session: &(impl atrium_xrpc::XrpcClient + Sync),
    space_uri: &str,
    author_did: &str,
    cid: &str,
) -> Result<(axum::body::Bytes, String), AppError> {
    let pds = atrium_xrpc::XrpcClient::base_uri(session);
    let (bytes, content_type) =
        crate::spaces::pds_support::with_space_uri_form(state, Some(&pds), space_uri, |space| {
            let params = [
                ("space", space),
                ("repo", author_did.to_string()),
                ("cid", cid.to_string()),
            ];
            async move {
                crate::repo::pds::pds_get_bytes(session, "com.atproto.space.getBlob", &params).await
            }
        })
        .await?;
    check_blob_cid(&bytes, cid)?;
    Ok((bytes, content_type))
}

/// A blob from the author's PDS through `com.atproto.space.getBlob`, read with
/// a space credential HappyView issues itself as the space's host.
///
/// For when HappyView holds no OAuth session for the author, which is most
/// authors: a space credential grants whole-space read, and HappyView, as the
/// space's authority, is its issuer. The credential is bound to a key made for
/// this one request, and the request is signed with it, addressed to the
/// author's DID, as Proposal 0016's repo reads require.
///
/// Only a space HappyView holds an authority key for can be read this way: a
/// space on a DID of its own (signed with its `#atproto` key), or one on the
/// instance's DID (its `#atproto_space` key). A space anchored on its creator's
/// DID has no key a PDS would accept.
pub async fn get_blob_as_host(
    state: &AppState,
    space: &crate::spaces::types::Space,
    author_did: &str,
    cid: &str,
) -> Result<(axum::body::Bytes, String), AppError> {
    get_blob_as_host_via(state, space, author_did, cid, None).await
}

/// [`get_blob_as_host`], asking `pds` rather than the PDS the author's DID
/// document names, when one is given. For interop tests, where the document
/// names an address only reachable inside the PDS's own network.
#[doc(hidden)]
pub async fn get_blob_as_host_via(
    state: &AppState,
    space: &crate::spaces::types::Space,
    author_did: &str,
    cid: &str,
    pds: Option<&str>,
) -> Result<(axum::body::Bytes, String), AppError> {
    // Settled before anything is resolved: a space with no key HappyView
    // holds is never read this way.
    let key = host_credential_key(state, space).await?;
    let pds = match pds {
        Some(pds) => pds.to_string(),
        None => {
            crate::profile::resolve_pds_endpoint(&state.http, &state.config.plc_url, author_did)
                .await?
        }
    };
    let space_uri = crate::spaces::lifecycle::space_uri(space);

    let (bytes, content_type) = crate::spaces::pds_support::with_space_uri_form(
        state,
        Some(&pds),
        &space_uri,
        |space_ref| {
            let (pds, key) = (&pds, &key);
            async move {
                let params = [
                    ("space", space_ref),
                    ("repo", author_did.to_string()),
                    ("cid", cid.to_string()),
                ];
                let resp = host_get(
                    state,
                    space,
                    key,
                    author_did,
                    pds,
                    "com.atproto.space.getBlob",
                    &params,
                    axum::http::HeaderMap::new(),
                )
                .await?;
                let content_type = resp
                    .headers()
                    .get(axum::http::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("application/octet-stream")
                    .to_string();
                let bytes = crate::http_retry::read_limited(
                    resp,
                    crate::spaces::blob_store::REMOTE_BLOB_MAX_BYTES,
                )
                .await
                .map_err(|e| AppError::BadGateway(format!("failed to read blob body: {e}")))?;
                Ok((bytes, content_type))
            }
        },
    )
    .await?;
    check_blob_cid(&bytes, cid)?;
    Ok((bytes, content_type))
}

/// A key HappyView issues space credentials with as a space's host, and the
/// key id it names.
#[derive(Clone)]
pub struct HostKey {
    key: p256::ecdsa::SigningKey,
    kid: &'static str,
}

#[cfg(test)]
impl HostKey {
    pub(crate) fn for_test() -> Self {
        Self {
            key: p256::ecdsa::SigningKey::from_slice(&[0x31u8; 32]).unwrap(),
            kid: crate::spaces::authority::SIGNING_KID,
        }
    }
}

/// The key HappyView issues a space credential for `space` with, as its
/// host, and the key id to name it by. Only a space HappyView holds an
/// authority key for has one: a space on a DID of its own, or one on the
/// instance's DID. A space anchored on its creator's DID has no key a PDS
/// would accept.
pub(crate) async fn host_credential_key(
    state: &AppState,
    space: &crate::spaces::types::Space,
) -> Result<HostKey, AppError> {
    let keyring = state
        .config
        .keyring()
        .ok_or_else(|| AppError::Internal("TOKEN_ENCRYPTION_KEY not configured".into()))?;
    match crate::spaces::authority::signing_key(
        &state.db,
        state.db_backend,
        &keyring,
        &space.authority_did,
    )
    .await?
    {
        Some(key) => Ok(HostKey {
            key,
            kid: crate::spaces::authority::SIGNING_KID,
        }),
        None if crate::spaces::auth::is_instance_authority(
            &state.db,
            state.db_backend,
            &state.config.public_url,
            space,
        )
        .await =>
        {
            Ok(HostKey {
                key: crate::spaces::service::load_signing_key(
                    &state.db,
                    state.db_backend,
                    &keyring,
                )
                .await?,
                kid: crate::spaces::authority::LEGACY_SIGNING_KID,
            })
        }
        None => Err(AppError::Auth(format!(
            "HappyView holds no authority key for {} to issue a credential with",
            space.authority_did
        ))),
    }
}

/// A GET of a space query on `pds`, authenticated with a space credential
/// HappyView issues itself as the space's host. `params` must carry `space`,
/// in the form `pds` takes: the credential is issued for that value. The
/// credential is bound to a key made for this one request, and the request is
/// signed with it, addressed to `author_did`, as Proposal 0016's repo reads
/// require. `extra` is added to the request.
///
/// Answers the response when it succeeded. A refusal is an error worded as
/// [`crate::repo::pds::pds_get_json`] words one, so a refusal of the space
/// URI's form is recognised.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn host_get(
    state: &AppState,
    space: &crate::spaces::types::Space,
    host_key: &HostKey,
    author_did: &str,
    pds: &str,
    method: &str,
    params: &[(&str, String)],
    extra: axum::http::HeaderMap,
) -> Result<reqwest::Response, AppError> {
    crate::testing::identity::refuse_forged_pds(pds, "reading a space repo").map_err(
        |message| AppError::XrpcError {
            status: axum::http::StatusCode::NOT_IMPLEMENTED,
            code: "MethodNotImplemented",
            message,
        },
    )?;
    let space_ref = params
        .iter()
        .find(|(k, _)| *k == "space")
        .map(|(_, v)| v.clone())
        .ok_or_else(|| AppError::Internal("a host read names no space".into()))?;

    let bound = crate::spaces::authority::random_key()?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let claims = crate::spaces::credential::SpaceCredentialClaims {
        iss: space.authority_did.clone(),
        sub: space_ref,
        iat: now,
        exp: now + HOST_CREDENTIAL_TTL_SECS,
        jti: crate::spaces::credential::make_jti(),
        cnf: Some(crate::spaces::credential::Confirmation {
            kid: crate::spaces::http_signature::did_key(bound.verifying_key()),
        }),
    };
    let token =
        crate::spaces::credential::sign_credential_with_kid(&claims, &host_key.key, host_key.kid)?;
    credential_get(
        state, &token, &bound, author_did, pds, method, params, extra,
    )
    .await
}

/// A GET of a space query on `pds` with a space credential already held,
/// bound to `bound`: the request is signed with it, addressed to
/// `author_did`. The newer scheme first, then the `Atproto-Space` one for a
/// host from before it. Answers as [`host_get`] does.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn credential_get(
    state: &AppState,
    token: &str,
    bound: &p256::ecdsa::SigningKey,
    author_did: &str,
    pds: &str,
    method: &str,
    params: &[(&str, String)],
    extra: axum::http::HeaderMap,
) -> Result<reqwest::Response, AppError> {
    crate::testing::identity::refuse_forged_pds(pds, "reading a space repo").map_err(
        |message| AppError::XrpcError {
            status: axum::http::StatusCode::NOT_IMPLEMENTED,
            code: "MethodNotImplemented",
            message,
        },
    )?;
    let url = format!("{}/xrpc/{method}", pds.trim_end_matches('/'));
    // The Nov 12 scheme first. A host from before it names the credential
    // `Atproto-Space`, signed as simplespace syncers sign, and refuses the
    // newer scheme by name.
    let send = |legacy: bool| {
        let authorization = if legacy {
            format!("Atproto-Space {token}")
        } else {
            format!("Atproto-Space-Credential {token}")
        };
        let mut headers = if legacy {
            crate::spaces::http_signature::sign_legacy(bound, &authorization, Some(author_did))
        } else {
            crate::spaces::http_signature::sign(bound, &authorization, author_did)
        };
        for (name, value) in &extra {
            headers.insert(name.clone(), value.clone());
        }
        state.http.get(&url).query(params).headers(headers).send()
    };
    let mut resp = send(false)
        .await
        .map_err(|e| AppError::BadGateway(format!("{method} failed: {e}")))?;
    if resp.status().is_client_error() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !body.contains("Unsupported authorization type") {
            return Err(AppError::Internal(format!(
                "PDS query failed: {status} {body}"
            )));
        }
        resp = send(true)
            .await
            .map_err(|e| AppError::BadGateway(format!("{method} failed: {e}")))?;
    }
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(AppError::Internal(format!(
            "PDS query failed: {status} {body}"
        )));
    }
    Ok(resp)
}

/// How long a credential HappyView issues itself lasts: one request's worth.
const HOST_CREDENTIAL_TTL_SECS: u64 = 60;

/// Refuse bytes that don't hash to the CID they were asked for.
///
/// A blob is content-addressed, so this is the whole of what can be checked
/// about the answer. It also catches a JSON blob that came back re-serialized
/// rather than byte for byte.
pub fn check_blob_cid(bytes: &[u8], cid: &str) -> Result<(), AppError> {
    let wanted: cid::Cid = cid
        .parse()
        .map_err(|_| AppError::BadRequest(format!("not a CID: {cid}")))?;
    let got = crate::cid_verify::raw_cid(bytes)
        .ok_or_else(|| AppError::Internal("failed to compute a blob CID".into()))?;
    // A blob CID is raw sha2-256, so the multihash is the content's identity
    // whichever codec the caller's CID named.
    if got.hash() != wanted.hash() {
        return Err(AppError::BadGateway(format!(
            "the repo host's bytes for blob {cid} don't match its CID"
        )));
    }
    Ok(())
}

/// A repo's full operation log since `since`, inlining record values,
/// reaching its host with `access`.
pub async fn list_repo_ops(
    state: &AppState,
    access: &crate::spaces::repo_access::RepoAccess,
    space: &crate::spaces::types::Space,
    space_uri: &str,
    author_did: &str,
    since: Option<&str>,
    refresh: crate::spaces::repo_access::TokenRefresh,
) -> Result<Vec<RepoOp>, AppError> {
    // The host the access calls.
    let pds = access.pds();
    collect_repo_ops_in_host_form(
        state,
        Some(&pds),
        space_uri,
        author_did,
        since,
        |params| async move {
            access
                .get_json_with(
                    refresh,
                    state,
                    space,
                    author_did,
                    "com.atproto.space.listRepoOps",
                    &params,
                    Vec::new(),
                )
                .await
                .map(|(body, _)| body)
        },
    )
    .await
}

/// [`collect_repo_ops`], naming the space in the form `pds` takes. The first
/// page settles the form; later pages are sent in it, so a failure partway
/// through neither restarts the listing nor changes what is remembered.
pub(crate) async fn collect_repo_ops_in_host_form<F, Fut>(
    state: &AppState,
    pds: Option<&str>,
    space_uri: &str,
    author_did: &str,
    since: Option<&str>,
    fetch: F,
) -> Result<Vec<RepoOp>, AppError>
where
    F: Fn(Vec<(&'static str, String)>) -> Fut,
    Fut: std::future::Future<Output = Result<serde_json::Value, AppError>>,
{
    let chosen: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
    let (chosen, fetch) = (&chosen, &fetch);
    collect_repo_ops(space_uri, author_did, since, |mut params| async move {
        let settled = chosen.lock().expect("not poisoned").clone();
        if let Some(space) = settled {
            set_param(&mut params, "space", space);
            return fetch(params).await;
        }
        crate::spaces::pds_support::with_space_uri_form(state, pds, space_uri, |space| {
            let mut params = params.clone();
            set_param(&mut params, "space", space.clone());
            async move {
                let page = fetch(params).await?;
                *chosen.lock().expect("not poisoned") = Some(space);
                Ok(page)
            }
        })
        .await
    })
    .await
}

fn set_param(params: &mut [(&'static str, String)], name: &str, value: String) {
    for (k, v) in params.iter_mut() {
        if *k == name {
            *v = value.clone();
        }
    }
}

/// The last op for each record, in log order.
///
/// A window of the oplog can touch one record several times, and the host
/// withholds the value of every op but the latest. Applying only each record's
/// final op is what the index needs, and it is the only order in which every op
/// applied carries a value.
pub fn latest_op_per_record(ops: &[RepoOp]) -> Vec<&RepoOp> {
    let mut last: std::collections::HashMap<(&str, &str), usize> = std::collections::HashMap::new();
    for (i, op) in ops.iter().enumerate() {
        last.insert((op.collection.as_str(), op.rkey.as_str()), i);
    }
    ops.iter()
        .enumerate()
        .filter(|(i, op)| last[&(op.collection.as_str(), op.rkey.as_str())] == *i)
        .map(|(_, op)| op)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spaces::commit::{encode_lex_bytes, sign_commit, verify_commit};
    use crate::spaces::lthash::{LtHashState, record_element};

    const SPACE: &str = "at://did:plc:auth/space/com.example.forum/main";
    const AUTHOR: &str = "did:plc:author";

    fn commit_json(c: &SignedCommit) -> serde_json::Value {
        serde_json::json!({
            "ver": c.ver,
            "hash": encode_lex_bytes(&c.hash),
            "ikm": encode_lex_bytes(&c.ikm),
            "sig": encode_lex_bytes(&c.sig),
            "mac": encode_lex_bytes(&c.mac),
            "rev": c.rev,
        })
    }

    /// A page in the shape both real hosts send: no `action`, and a superseded
    /// op with its value withheld.
    fn oplog_page() -> serde_json::Value {
        serde_json::json!({
            "ops": [
                { "rev": "3a", "collection": "com.example.note", "rkey": "a", "cid": "bafya", "prev": null },
                { "rev": "3b", "collection": "com.example.note", "rkey": "b", "cid": "bafyb", "prev": null,
                  "value": { "$type": "com.example.note", "text": "b" } },
                { "rev": "3c", "collection": "com.example.note", "rkey": "b", "cid": "bafyb2", "prev": "bafyb",
                  "value": { "$type": "com.example.note", "text": "b2" } },
                { "rev": "3d", "collection": "com.example.note", "rkey": "a", "cid": null, "prev": "bafya" },
            ]
        })
    }

    #[test]
    fn an_ops_action_is_implied_by_which_cids_are_null() {
        let (ops, cursor) = parse_repo_ops_page(&oplog_page()).expect("parses");
        let actions: Vec<OpAction> = ops.iter().map(|o| o.action).collect();
        assert_eq!(
            actions,
            [
                OpAction::Create,
                OpAction::Create,
                OpAction::Update,
                OpAction::Delete
            ]
        );
        assert_eq!(ops.len(), 4, "no entry may be dropped");
        assert!(cursor.is_none());
    }

    /// Checks a self-issued `space.getBlob` request the way the reference PDS
    /// does: a credential issued by the space's authority for the space, bound
    /// to the key that signed the request, addressed to the author.
    struct VerifiesHostCredential {
        authority_key: crate::spaces::commit::SpaceVerifyingKey,
        space: String,
        author: String,
        body: Vec<u8>,
    }

    impl wiremock::Respond for VerifiesHostCredential {
        fn respond(&self, req: &wiremock::Request) -> wiremock::ResponseTemplate {
            let refuse = |why: &str| {
                wiremock::ResponseTemplate::new(401)
                    .set_body_json(serde_json::json!({ "error": "AuthRequired", "message": why }))
            };
            let mut headers = axum::http::HeaderMap::new();
            for (name, value) in req.headers.iter() {
                if let (Ok(name), Ok(value)) = (
                    axum::http::HeaderName::from_bytes(name.as_str().as_bytes()),
                    axum::http::HeaderValue::from_bytes(value.as_bytes()),
                ) {
                    headers.append(name, value);
                }
            }
            let Some(token) = headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("Atproto-Space-Credential "))
            else {
                return refuse("no space credential");
            };
            let Ok(claims) =
                crate::spaces::credential::verify_credential_with_key(token, &self.authority_key)
            else {
                return refuse("credential not signed by the authority");
            };
            if claims.sub != self.space {
                return refuse("credential names another space");
            }
            let Some(cnf) = claims.cnf else {
                return refuse("credential is not bound");
            };
            if crate::spaces::http_signature::verify(&headers, &cnf.kid).is_err() {
                return refuse("request not signed by the bound key");
            }
            if headers
                .get("atproto-space-audience")
                .and_then(|v| v.to_str().ok())
                != Some(self.author.as_str())
            {
                return refuse("not addressed to the author");
            }
            wiremock::ResponseTemplate::new(200)
                .insert_header("content-type", "image/png")
                .set_body_bytes(self.body.clone())
        }
    }

    /// With no OAuth session for the author, HappyView reads the blob from
    /// the author's PDS with a credential it issues itself as the space's
    /// authority.
    #[tokio::test]
    async fn a_host_reads_a_blob_with_a_credential_it_issues_itself() {
        use wiremock::matchers::{method, path};
        let mut state = crate::test_support::test_state_with_pool(
            crate::test_support::migrated_memory_pool().await,
        );
        state.test = Some(std::sync::Arc::new(crate::testing::TestHarness::new(
            "src/a.test.lua",
        )));
        let creator = "did:plc:hostcredcreator";
        let authority =
            crate::spaces::authority::create(&state, creator, "com.example.forum", "main", None)
                .await
                .expect("a space DID");
        let keyring = state.config.keyring().unwrap();
        let signing = crate::spaces::authority::signing_key(
            &state.db,
            state.db_backend,
            &keyring,
            &authority,
        )
        .await
        .unwrap()
        .expect("the authority's key");
        let space = crate::spaces::types::Space {
            id: "sp-hostcred".into(),
            did: authority.clone(),
            authority_did: authority.clone(),
            creator_did: creator.into(),
            type_nsid: "com.example.forum".into(),
            skey: "main".into(),
            display_name: None,
            description: None,
            read_policy: crate::spaces::types::Policy::MemberList,
            write_policy: crate::spaces::types::Policy::MemberList,
            app_access: crate::spaces::types::AppAccess::Open,
            config: Default::default(),
            revision: None,
            created_at: crate::db::now_rfc3339(),
            updated_at: crate::db::now_rfc3339(),
        };

        let bytes = b"a blob only a space record references".to_vec();
        let cid = crate::cid_verify::raw_cid(&bytes).unwrap().to_string();
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(method("GET"))
            .and(path(format!("/{AUTHOR}")))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "id": AUTHOR,
                    "service": [{
                        "id": "#atproto_pds",
                        "type": "AtprotoPersonalDataServer",
                        "serviceEndpoint": server.uri(),
                    }],
                })),
            )
            .mount(&server)
            .await;
        wiremock::Mock::given(method("GET"))
            .and(path("/xrpc/com.atproto.space.getBlob"))
            .respond_with(VerifiesHostCredential {
                authority_key: crate::spaces::commit::SpaceVerifyingKey::P256(
                    *signing.verifying_key(),
                ),
                space: crate::spaces::UriForm::AtSpace
                    .write(&crate::spaces::lifecycle::space_uri(&space)),
                author: AUTHOR.into(),
                body: bytes.clone(),
            })
            .expect(1)
            .mount(&server)
            .await;
        state.config.plc_url = server.uri();

        let (got, content_type) = get_blob_as_host(&state, &space, AUTHOR, &cid)
            .await
            .expect("the PDS accepts the credential");
        assert_eq!(got.to_vec(), bytes);
        assert_eq!(content_type, "image/png");
    }

    /// A space anchored on its creator's DID has no authority key a PDS would
    /// accept, so HappyView doesn't try.
    #[tokio::test]
    async fn a_space_without_an_authority_key_is_not_read_as_host() {
        let state = crate::test_support::test_state_with_pool(
            crate::test_support::migrated_memory_pool().await,
        );
        let space = crate::spaces::types::Space {
            id: "sp-nokey".into(),
            did: "did:plc:creatoronly".into(),
            authority_did: "did:plc:creatoronly".into(),
            creator_did: "did:plc:creatoronly".into(),
            type_nsid: "com.example.forum".into(),
            skey: "main".into(),
            display_name: None,
            description: None,
            read_policy: crate::spaces::types::Policy::MemberList,
            write_policy: crate::spaces::types::Policy::MemberList,
            app_access: crate::spaces::types::AppAccess::Open,
            config: Default::default(),
            revision: None,
            created_at: crate::db::now_rfc3339(),
            updated_at: crate::db::now_rfc3339(),
        };
        let err = get_blob_as_host(&state, &space, AUTHOR, "bafkreiblob")
            .await
            .expect_err("no key to issue with");
        assert!(matches!(err, AppError::Auth(_)), "{err:?}");
    }

    #[test]
    fn a_blob_is_accepted_only_when_its_bytes_hash_to_the_cid() {
        let bytes = b"hello permissioned blob";
        let cid = crate::cid_verify::raw_cid(bytes).unwrap().to_string();
        check_blob_cid(bytes, &cid).expect("the bytes are the CID's");

        let err = check_blob_cid(b"something else", &cid).expect_err("different bytes");
        assert!(matches!(err, AppError::BadGateway(_)), "{err:?}");

        let err = check_blob_cid(bytes, "not-a-cid").expect_err("no CID to check");
        assert!(matches!(err, AppError::BadRequest(_)), "{err:?}");
    }

    #[test]
    fn a_malformed_op_fails_the_page_rather_than_being_skipped() {
        let mut page = oplog_page();
        page["ops"][1].as_object_mut().unwrap().remove("rkey");
        assert!(parse_repo_ops_page(&page).is_err());

        let mut page = oplog_page();
        page["ops"][0]["cid"] = serde_json::Value::Null;
        assert!(
            parse_repo_ops_page(&page).is_err(),
            "an op with neither cid nor prev describes nothing"
        );
    }

    #[test]
    fn only_each_records_final_op_is_applied() {
        let (ops, _) = parse_repo_ops_page(&oplog_page()).unwrap();
        let latest: Vec<&str> = latest_op_per_record(&ops)
            .iter()
            .map(|o| o.rev.as_str())
            .collect();
        // `a` was created (value withheld) then deleted; `b` created then updated.
        assert_eq!(latest, ["3c", "3d"]);
    }

    #[tokio::test]
    async fn every_page_is_collected_following_the_cursor() {
        let requests = std::sync::Mutex::new(Vec::new());
        let ops = collect_repo_ops(SPACE, AUTHOR, Some("3start"), |params| {
            let page = requests.lock().unwrap().len();
            requests.lock().unwrap().push(params);
            async move {
                Ok(match page {
                    0 => serde_json::json!({ "ops": [
                        { "rev": "3a", "collection": "c.n", "rkey": "a", "cid": "bafya", "prev": null }
                    ], "cursor": "3a/0" }),
                    _ => serde_json::json!({ "ops": [
                        { "rev": "3b", "collection": "c.n", "rkey": "b", "cid": "bafyb", "prev": null }
                    ] }),
                })
            }
        })
        .await
        .expect("collects");

        assert_eq!(ops.len(), 2);
        let requests = requests.into_inner().unwrap();
        assert_eq!(requests.len(), 2);
        assert!(requests[0].contains(&("since", "3start".to_string())));
        assert!(requests[1].contains(&("cursor", "3a/0".to_string())));
        assert!(
            requests[1].contains(&("since", "3a".to_string())),
            "a continuation also carries the last rev, for hosts that ignore cursor"
        );
    }

    #[tokio::test]
    async fn a_cursor_that_does_not_advance_is_an_error_not_a_hang() {
        let result = collect_repo_ops(SPACE, AUTHOR, None, |_| async {
            Ok(serde_json::json!({ "ops": [], "cursor": "stuck" }))
        })
        .await;
        assert!(result.is_err());
    }

    #[test]
    fn a_commit_from_the_wire_verifies_against_the_signing_key() {
        let signing = p256::ecdsa::SigningKey::from_slice(&[0x61u8; 32]).unwrap();
        let key = SpaceVerifyingKey::P256(*signing.verifying_key());

        let original = sign_commit(&[0xAAu8; 32], SPACE, AUTHOR, "3krev", &signing).unwrap();
        let parsed = parse_signed_commit(&commit_json(&original)).expect("parses");

        assert_eq!(parsed.rev, original.rev);
        assert_eq!(parsed.hash, original.hash);
        verify_commit(&parsed, SPACE, AUTHOR, &key).expect("a round-tripped commit must verify");
    }

    #[test]
    fn a_commit_missing_a_field_is_rejected_rather_than_defaulted() {
        // A commit we cannot fully parse is not evidence of anything, and
        // defaulting a field would let it verify against the wrong bytes.
        for field in ["hash", "ikm", "sig", "mac", "rev"] {
            let signing = p256::ecdsa::SigningKey::from_slice(&[0x61u8; 32]).unwrap();
            let c = sign_commit(&[0xAAu8; 32], SPACE, AUTHOR, "3krev", &signing).unwrap();
            let mut json = commit_json(&c);
            json.as_object_mut().unwrap().remove(field);
            assert!(
                parse_signed_commit(&json).is_err(),
                "a commit without {field} must not parse"
            );
        }
    }

    #[test]
    fn a_hash_disagreeing_with_our_records_is_detectable() {
        // The migration's agreement check: the hash the PDS signed is compared
        // against a fold over the records we sent.
        let signing = p256::ecdsa::SigningKey::from_slice(&[0x61u8; 32]).unwrap();
        let key = SpaceVerifyingKey::P256(*signing.verifying_key());

        let mut ours = LtHashState::new();
        ours.add(&record_element("com.example.note", "a", "bafyaaa"));
        ours.add(&record_element("com.example.note", "b", "bafybbb"));

        // The PDS reports a repo holding only the first record.
        let mut theirs = LtHashState::new();
        theirs.add(&record_element("com.example.note", "a", "bafyaaa"));

        let commit = sign_commit(&theirs.hash(), SPACE, AUTHOR, "3krev", &signing).unwrap();

        // The commit is authentic but does not describe the record set we
        // replayed.
        verify_commit(&commit, SPACE, AUTHOR, &key).expect("authentic");
        assert_ne!(
            commit.hash,
            ours.hash(),
            "a set-hash mismatch must be visible after the signature verifies"
        );
    }

    /// A DID document for `AUTHOR` publishing the given keys as multikeys.
    fn did_doc(
        signing: Option<&p256::ecdsa::SigningKey>,
        kem: Option<&p256::SecretKey>,
    ) -> crate::profile::DidDocument {
        use p256::elliptic_curve::sec1::ToSec1Point;
        let multikey = |point: &[u8]| {
            let mut bytes = vec![0x80, 0x24];
            bytes.extend_from_slice(point);
            multibase::encode(multibase::Base::Base58Btc, bytes)
        };
        let mut methods = Vec::new();
        if let Some(key) = signing {
            methods.push(serde_json::json!({
                "id": format!("{AUTHOR}#atproto"),
                "type": "Multikey",
                "publicKeyMultibase": multikey(key.verifying_key().to_sec1_point(true).as_bytes()),
            }));
        }
        if let Some(key) = kem {
            methods.push(serde_json::json!({
                "id": format!("{AUTHOR}#atproto_kem"),
                "type": "Multikey",
                "publicKeyMultibase": multikey(key.public_key().to_sec1_point(true).as_bytes()),
            }));
        }
        serde_json::from_value(serde_json::json!({ "verificationMethod": methods })).unwrap()
    }

    fn kem_key() -> p256::SecretKey {
        p256::SecretKey::from_slice(&[0x11u8; 32]).unwrap()
    }

    /// A 0016 commit, and the MAC header its host would send for `exchange`.
    fn mac_commit(
        exchange: &space_mac::Encapsulation,
        data: [u8; 32],
    ) -> (serde_json::Value, axum::http::HeaderMap) {
        use base64::Engine;
        let commit = space_mac::Commit {
            ver: 1,
            repo: AUTHOR.into(),
            space: SPACE.into(),
            rev: "3krev".into(),
            data,
        };
        let mac = space_mac::commit_mac(&exchange.shared_secret, &commit).unwrap();
        let header = format!(
            "type=\"atproto-space-repo\", ver=1, mac=:{}:",
            base64::engine::general_purpose::STANDARD.encode(mac)
        );
        let json = serde_json::json!({
            "ver": 1,
            "repo": AUTHOR,
            "space": SPACE,
            "rev": "3krev",
            "data": encode_lex_bytes(&data),
        });
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            space_mac::MAC_HEADER,
            axum::http::HeaderValue::from_str(&header).unwrap(),
        );
        (json, headers)
    }

    #[test]
    fn a_0016_commit_verifies_by_its_mac() {
        let doc = did_doc(None, Some(&kem_key()));
        let exchange = space_mac::encapsulate(&space_mac::author_kem_key(&doc).unwrap().unwrap());
        let (json, header) = mac_commit(&exchange, [0xAA; 32]);

        let commit = verify_remote_commit(&json, SPACE, AUTHOR, &doc, Some(&exchange), &header)
            .expect("a MACed commit must verify");
        assert!(matches!(commit, VerifiedCommit::Mac(_)));
        assert_eq!(commit.hash(), &[0xAA; 32]);
        assert_eq!(commit.rev(), "3krev");
    }

    /// A 0016 commit, and the headers a Nov 12 host would answer it with.
    fn nov12_commit(
        exchange: &space_mac::Encapsulation,
        data: [u8; 32],
    ) -> (serde_json::Value, axum::http::HeaderMap) {
        use base64::Engine;
        use hmac::{KeyInit, Mac};
        let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
        let covered = format!(
            r#"ver=1, repo="{AUTHOR}", space="{SPACE}", rev="3krev", data=:{}:"#,
            b64(&data)
        );
        let params = format!(
            r#"("atproto-space-commit";sf);keyid="{}";tag="atproto-space-commit""#,
            exchange.key_share
        );
        let base =
            format!("\"atproto-space-commit\";sf: {covered}\n\"@signature-params\": {params}");
        let mut mac =
            <hmac::Hmac<sha2::Sha256> as KeyInit>::new_from_slice(&exchange.export_secret).unwrap();
        mac.update(base.as_bytes());
        let mut headers = axum::http::HeaderMap::new();
        for (name, value) in [
            ("atproto-space-commit", covered),
            ("signature-input", format!("mac={params}")),
            (
                "signature",
                format!("mac=:{}:", b64(&mac.finalize().into_bytes())),
            ),
        ] {
            headers.insert(name, axum::http::HeaderValue::from_str(&value).unwrap());
        }
        let json = serde_json::json!({
            "ver": 1,
            "repo": AUTHOR,
            "space": SPACE,
            "rev": "3krev",
            "data": encode_lex_bytes(&data),
        });
        (json, headers)
    }

    #[test]
    fn a_0016_commit_verifies_by_its_nov12_mac() {
        let doc = did_doc(None, Some(&kem_key()));
        let exchange = space_mac::encapsulate(&space_mac::author_kem_key(&doc).unwrap().unwrap());
        let (json, headers) = nov12_commit(&exchange, [0xAA; 32]);
        let commit = verify_remote_commit(&json, SPACE, AUTHOR, &doc, Some(&exchange), &headers)
            .expect("a Nov 12 MAC must verify");
        assert!(matches!(commit, VerifiedCommit::Mac(_)));
        assert_eq!(commit.hash(), &[0xAA; 32]);

        // Under another exchange, or for another body, it doesn't.
        let other = space_mac::encapsulate(&space_mac::author_kem_key(&doc).unwrap().unwrap());
        assert!(verify_remote_commit(&json, SPACE, AUTHOR, &doc, Some(&other), &headers).is_err());
        let (tampered, _) = nov12_commit(&exchange, [0xAB; 32]);
        assert!(
            verify_remote_commit(&tampered, SPACE, AUTHOR, &doc, Some(&exchange), &headers)
                .is_err()
        );
    }

    #[test]
    fn a_0016_commit_is_refused_without_a_mac_or_a_kem_key() {
        let doc = did_doc(None, Some(&kem_key()));
        let exchange = space_mac::encapsulate(&space_mac::author_kem_key(&doc).unwrap().unwrap());
        let (json, header) = mac_commit(&exchange, [0xAA; 32]);

        // The host ignored the request for a MAC.
        assert!(
            verify_remote_commit(
                &json,
                SPACE,
                AUTHOR,
                &doc,
                Some(&exchange),
                &axum::http::HeaderMap::new()
            )
            .is_err()
        );
        // The author publishes no KEM key, so no MAC could be asked for.
        assert!(
            verify_remote_commit(&json, SPACE, AUTHOR, &did_doc(None, None), None, &header)
                .is_err()
        );
        // A MAC computed under another exchange is not this request's.
        let other = space_mac::encapsulate(&space_mac::author_kem_key(&doc).unwrap().unwrap());
        assert!(verify_remote_commit(&json, SPACE, AUTHOR, &doc, Some(&other), &header).is_err());
    }

    #[test]
    fn a_signed_commit_still_verifies_when_a_mac_was_asked_for() {
        // A host that predates 0016 ignores the request header and answers with
        // the signed shape.
        let signing = p256::ecdsa::SigningKey::from_slice(&[0x61u8; 32]).unwrap();
        let doc = did_doc(Some(&signing), Some(&kem_key()));
        let exchange = space_mac::encapsulate(&space_mac::author_kem_key(&doc).unwrap().unwrap());
        let signed = sign_commit(&[0xAAu8; 32], SPACE, AUTHOR, "3krev", &signing).unwrap();

        let commit = verify_remote_commit(
            &commit_json(&signed),
            SPACE,
            AUTHOR,
            &doc,
            Some(&exchange),
            &axum::http::HeaderMap::new(),
        )
        .expect("a signed commit must verify");
        assert!(matches!(commit, VerifiedCommit::Signed(_)));
        assert_eq!(commit.hash(), &[0xAA; 32]);
    }

    /// A host's pages of one op each, `pages` long, naming the space as
    /// asked; `answer` decides each request from its space and cursor.
    async fn listed(
        state: &AppState,
        answer: impl Fn(&str, Option<&str>) -> Result<serde_json::Value, AppError>,
    ) -> (Result<Vec<RepoOp>, AppError>, Vec<(String, Option<String>)>) {
        let sent = std::sync::Mutex::new(Vec::new());
        let result = collect_repo_ops_in_host_form(
            state,
            Some("https://pds.example"),
            SPACE,
            AUTHOR,
            None,
            |params| {
                let get = |name: &str| {
                    params
                        .iter()
                        .find(|(k, _)| *k == name)
                        .map(|(_, v)| v.clone())
                };
                let (space, cursor) = (get("space").unwrap(), get("cursor"));
                sent.lock().unwrap().push((space.clone(), cursor.clone()));
                let answer = answer(&space, cursor.as_deref());
                async move { answer }
            },
        )
        .await;
        (result, sent.into_inner().unwrap())
    }

    fn page(rev: &str, cursor: Option<&str>) -> serde_json::Value {
        serde_json::json!({
            "ops": [{
                "rev": rev, "collection": "com.example.note", "rkey": rev,
                "cid": "bafyreidefdycgbfy3oglcb6ism3eqhyp5llsrpzxjsuac2gsy4mtrtx244",
                "prev": null, "value": { "text": rev },
            }],
            "cursor": cursor,
        })
    }

    fn form_refusal() -> AppError {
        AppError::Internal(
            "PDS query failed: InvalidRequest: Invalid space-ref format: space".into(),
        )
    }

    #[tokio::test]
    async fn a_listing_settles_its_form_on_the_first_page() {
        let state = crate::test_support::test_state_with_pool(
            crate::test_support::migrated_memory_pool().await,
        );
        let new = crate::spaces::UriForm::AtSpace.write(SPACE);
        // A host taking only the earlier form: page 1 falls back, page 2 is
        // sent in the form page 1 settled.
        let (result, sent) = listed(&state, |space, cursor| {
            if space.starts_with("at:space/") {
                return Err(form_refusal());
            }
            Ok(match cursor {
                None => page("3a", Some("c1")),
                Some(_) => page("3b", None),
            })
        })
        .await;
        assert_eq!(result.unwrap().len(), 2);
        assert_eq!(
            sent,
            [
                (new.clone(), None),
                (SPACE.to_string(), None),
                (SPACE.to_string(), Some("c1".into()))
            ]
        );

        // A host that took page 1 in at:space/ and fails page 2 on something
        // naming the space: the listing fails, without starting over in the
        // earlier form or remembering it.
        let state = crate::test_support::test_state_with_pool(
            crate::test_support::migrated_memory_pool().await,
        );
        let (result, sent) = listed(&state, |_, cursor| match cursor {
            None => Ok(page("3a", Some("c1"))),
            Some(_) => Err(form_refusal()),
        })
        .await;
        assert!(result.is_err());
        assert_eq!(sent, [(new.clone(), None), (new, Some("c1".into()))]);
        assert_eq!(
            crate::spaces::pds_support::space_uri_form(
                &state.db,
                state.db_backend,
                "https://pds.example"
            )
            .await
            .unwrap(),
            crate::spaces::UriForm::AtSpace
        );
    }

    #[test]
    fn a_matching_hash_confirms_the_handoff() {
        let signing = p256::ecdsa::SigningKey::from_slice(&[0x61u8; 32]).unwrap();
        let key = SpaceVerifyingKey::P256(*signing.verifying_key());

        let mut fold = LtHashState::new();
        fold.add(&record_element("com.example.note", "a", "bafyaaa"));

        let commit = sign_commit(&fold.hash(), SPACE, AUTHOR, "3krev", &signing).unwrap();
        verify_commit(&commit, SPACE, AUTHOR, &key).expect("authentic");
        assert_eq!(commit.hash, fold.hash());
    }
}
